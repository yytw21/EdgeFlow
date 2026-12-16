#![allow(non_snake_case)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Read;
use std::net::TcpStream;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::win32::*;

const MAX_RING_SAMPLES: usize = 48000 * 2 / 10; // 100ms max buffer per phone to bound latency

pub type SharedRing = Arc<Mutex<VecDeque<i16>>>;

pub fn spawn_audio_receiver(label: &'static str, addr: String, ring: SharedRing) {
    thread::spawn(move || loop {
        match TcpStream::connect(&addr) {
            Ok(mut stream) => {
                let _ = stream.set_nodelay(true);
                let mut hdr = [0u8; 10];
                if stream.read_exact(&mut hdr).is_err() {
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
                let sr = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
                let ch = u16::from_be_bytes([hdr[4], hdr[5]]);
                let bits = u16::from_be_bytes([hdr[6], hdr[7]]);
                println!("[AudioRX:{}] Connected ({}Hz, {}ch, {}bit)", label, sr, ch, bits);

                let mut len_buf = [0u8; 2];
                let mut pcm_buf = vec![0u8; 8192];
                loop {
                    if stream.read_exact(&mut len_buf).is_err() {
                        break;
                    }
                    let nbytes = u16::from_be_bytes(len_buf) as usize;
                    if nbytes == 0 || nbytes > pcm_buf.len() {
                        break;
                    }
                    if stream.read_exact(&mut pcm_buf[..nbytes]).is_err() {
                        break;
                    }
                    if let Ok(mut q) = ring.lock() {
                        for chunk in pcm_buf[..nbytes].chunks_exact(2) {
                            q.push_back(i16::from_le_bytes([chunk[0], chunk[1]]));
                        }
                        while q.len() > MAX_RING_SAMPLES {
                            q.pop_front();
                        }
                    }
                }
                println!("[AudioRX:{}] Disconnected, retrying...", label);
            }
            Err(_) => {}
        }
        thread::sleep(Duration::from_millis(800));
    });
}

// Minimal COM vtable helpers for WASAPI shared-mode rendering
#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    base: IUnknownVtbl,
    enum_audio_endpoints: *const c_void,
    get_default_audio_endpoint:
        unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IMMDeviceVtbl {
    base: IUnknownVtbl,
    activate: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        DWORD,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
}

#[repr(C)]
struct IAudioClientVtbl {
    base: IUnknownVtbl,
    initialize: unsafe extern "system" fn(
        *mut c_void,
        u32,
        u32,
        i64,
        i64,
        *const WAVEFORMATEX,
        *const GUID,
    ) -> HRESULT,
    get_buffer_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    get_stream_latency: *const c_void,
    get_current_padding: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    is_format_supported: *const c_void,
    get_mix_format: *const c_void,
    get_device_period: *const c_void,
    start: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    stop: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    reset: *const c_void,
    set_event_handle: *const c_void,
    get_service: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IAudioRenderClientVtbl {
    base: IUnknownVtbl,
    get_buffer: unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> HRESULT,
    release_buffer: unsafe extern "system" fn(*mut c_void, u32, DWORD) -> HRESULT,
}

pub fn spawn_wasapi_mixer(left_ring: SharedRing, right_ring: SharedRing) {
    thread::spawn(move || unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let hr = CoInitializeEx(null_mut(), COINIT_MULTITHREADED);
        if hr < 0 && hr != -2147417850 {
            eprintln!("[WASAPI] CoInitializeEx failed: 0x{:08x}", hr);
            return;
        }

        let mut enumerator: *mut c_void = null_mut();
        let hr = CoCreateInstance(
            &CLSID_MMDEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut enumerator,
        );
        if hr < 0 || enumerator.is_null() {
            eprintln!("[WASAPI] CoCreateInstance(MMDeviceEnumerator) failed: 0x{:08x}", hr);
            return;
        }

        let mut device: *mut c_void = null_mut();
        let enum_vtbl = &**(enumerator as *const *const IMMDeviceEnumeratorVtbl);
        let hr = (enum_vtbl.get_default_audio_endpoint)(enumerator, 0, 0, &mut device);
        if hr < 0 || device.is_null() {
            eprintln!("[WASAPI] GetDefaultAudioEndpoint failed: 0x{:08x}", hr);
            return;
        }

        let mut audio_client: *mut c_void = null_mut();
        let dev_vtbl = &**(device as *const *const IMMDeviceVtbl);
        let hr = (dev_vtbl.activate)(device, &IID_IAUDIO_CLIENT, CLSCTX_ALL, null_mut(), &mut audio_client);
        if hr < 0 || audio_client.is_null() {
            eprintln!("[WASAPI] IMMDevice::Activate(IAudioClient) failed: 0x{:08x}", hr);
            return;
        }

        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 48000 * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };

        let ac_vtbl = &**(audio_client as *const *const IAudioClientVtbl);
        let buffer_duration_100ns: i64 = 250_000; // 25ms shared-mode buffer
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let hr = (ac_vtbl.initialize)(
            audio_client,
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            buffer_duration_100ns,
            0,
            &wfx,
            null_mut(),
        );
        if hr < 0 {
            eprintln!("[WASAPI] IAudioClient::Initialize failed: 0x{:08x}", hr);
            return;
        }

        let mut buf_frames: u32 = 0;
        (ac_vtbl.get_buffer_size)(audio_client, &mut buf_frames);

        let mut render_client: *mut c_void = null_mut();
        let hr = (ac_vtbl.get_service)(audio_client, &IID_IAUDIO_RENDER_CLIENT, &mut render_client);
        if hr < 0 || render_client.is_null() {
            eprintln!("[WASAPI] GetService(IAudioRenderClient) failed: 0x{:08x}", hr);
            return;
        }

        let rc_vtbl = &**(render_client as *const *const IAudioRenderClientVtbl);
        let hr = (ac_vtbl.start)(audio_client);
        if hr < 0 {
            eprintln!("[WASAPI] IAudioClient::Start failed: 0x{:08x}", hr);
            return;
        }

        println!("[WASAPI] Low-latency mixer started (48kHz stereo, buffer={} frames)", buf_frames);

        loop {
            let mut padding: u32 = 0;
            if (ac_vtbl.get_current_padding)(audio_client, &mut padding) < 0 {
                break;
            }
            let avail_frames = buf_frames.saturating_sub(padding);
            if avail_frames >= 240 {
                let mut data_ptr: *mut u8 = null_mut();
                if (rc_vtbl.get_buffer)(render_client, avail_frames, &mut data_ptr) >= 0
                    && !data_ptr.is_null()
                {
                    let out_samples = std::slice::from_raw_parts_mut(
                        data_ptr as *mut i16,
                        (avail_frames * 2) as usize,
                    );
                    let mut lq = left_ring.lock().ok();
                    let mut rq = right_ring.lock().ok();
                    for s in out_samples.iter_mut() {
                        let ls = lq.as_mut().and_then(|q| q.pop_front()).unwrap_or(0) as i32;
                        let rs = rq.as_mut().and_then(|q| q.pop_front()).unwrap_or(0) as i32;
                        *s = (ls + rs).clamp(-32768, 32767) as i16;
                    }
                    (rc_vtbl.release_buffer)(render_client, avail_frames, 0);
                }
            }
            thread::sleep(Duration::from_millis(4));
        }

        CoUninitialize();
    });
}
