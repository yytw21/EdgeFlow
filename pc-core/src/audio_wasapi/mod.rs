#![allow(non_snake_case)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::win32::*;

const MAX_RING_SAMPLES: usize = 48000 * 2 / 12; // ~83ms adaptive jitter cap

pub struct AudioClockRing {
    pub samples: Mutex<VecDeque<i16>>,
    pub master_pts_us: AtomicU64,
}

impl AudioClockRing {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            samples: Mutex::new(VecDeque::with_capacity(8192)),
            master_pts_us: AtomicU64::new(0),
        })
    }

    pub fn push_pcm_le(&self, pcm_bytes: &[u8], pts_us: u64) {
        self.master_pts_us.store(pts_us, Ordering::Release);
        if let Ok(mut q) = self.samples.lock() {
            for chunk in pcm_bytes.chunks_exact(2) {
                q.push_back(i16::from_le_bytes([chunk[0], chunk[1]]));
            }
            while q.len() > MAX_RING_SAMPLES {
                q.pop_front();
            }
        }
    }
}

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
    get_default_audio_endpoint: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IMMDeviceVtbl {
    base: IUnknownVtbl,
    activate: unsafe extern "system" fn(*mut c_void, *const GUID, DWORD, *mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IAudioClientVtbl {
    base: IUnknownVtbl,
    initialize: unsafe extern "system" fn(*mut c_void, u32, u32, i64, i64, *const WAVEFORMATEX, *const GUID) -> HRESULT,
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

pub fn spawn_wasapi_mixer(left: Arc<AudioClockRing>, right: Arc<AudioClockRing>) {
    thread::spawn(move || unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let hr = CoInitializeEx(null_mut(), COINIT_MULTITHREADED);
        if hr < 0 && hr != -2147417850 {
            return;
        }
        let mut enumerator: *mut c_void = null_mut();
        if CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, null_mut(), CLSCTX_ALL, &IID_IMMDEVICE_ENUMERATOR, &mut enumerator) < 0 || enumerator.is_null() {
            return;
        }
        let mut device: *mut c_void = null_mut();
        let enum_vtbl = &**(enumerator as *const *const IMMDeviceEnumeratorVtbl);
        if (enum_vtbl.get_default_audio_endpoint)(enumerator, 0, 0, &mut device) < 0 || device.is_null() {
            return;
        }
        let mut audio_client: *mut c_void = null_mut();
        let dev_vtbl = &**(device as *const *const IMMDeviceVtbl);
        if (dev_vtbl.activate)(device, &IID_IAUDIO_CLIENT, CLSCTX_ALL, null_mut(), &mut audio_client) < 0 || audio_client.is_null() {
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
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if (ac_vtbl.initialize)(audio_client, AUDCLNT_SHAREMODE_SHARED, flags, 250_000, 0, &wfx, null_mut()) < 0 {
            return;
        }
        let mut buf_frames: u32 = 0;
        (ac_vtbl.get_buffer_size)(audio_client, &mut buf_frames);
        let mut render_client: *mut c_void = null_mut();
        if (ac_vtbl.get_service)(audio_client, &IID_IAUDIO_RENDER_CLIENT, &mut render_client) < 0 || render_client.is_null() {
            return;
        }
        let rc_vtbl = &**(render_client as *const *const IAudioRenderClientVtbl);
        if (ac_vtbl.start)(audio_client) < 0 {
            return;
        }
        println!("[AudioWASAPI] Mixer active (48kHz stereo, {} frames)", buf_frames);

        loop {
            let mut padding: u32 = 0;
            if (ac_vtbl.get_current_padding)(audio_client, &mut padding) < 0 {
                break;
            }
            let avail = buf_frames.saturating_sub(padding);
            if avail >= 240 {
                let mut ptr: *mut u8 = null_mut();
                if (rc_vtbl.get_buffer)(render_client, avail, &mut ptr) >= 0 && !ptr.is_null() {
                    let out = std::slice::from_raw_parts_mut(ptr as *mut i16, (avail * 2) as usize);
                    let mut lq = left.samples.lock().ok();
                    let mut rq = right.samples.lock().ok();
                    for s in out.iter_mut() {
                        let ls = lq.as_mut().and_then(|q| q.pop_front()).unwrap_or(0) as i32;
                        let rs = rq.as_mut().and_then(|q| q.pop_front()).unwrap_or(0) as i32;
                        *s = (ls + rs).clamp(-32768, 32767) as i16;
                    }
                    (rc_vtbl.release_buffer)(render_client, avail, 0);
                }
            }
            thread::sleep(Duration::from_millis(4));
        }
        CoUninitialize();
    });
}
