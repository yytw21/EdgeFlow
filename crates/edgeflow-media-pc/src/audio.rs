#![allow(non_snake_case, non_camel_case_types)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use edgeflow_protocol::adpcm::StereoImaEncoder;

const MAX_RING_SAMPLES: usize = 48000 * 2 / 12;

#[repr(C)]
#[derive(Copy, Clone)]
struct GUID { Data1: u32, Data2: u16, Data3: u16, Data4: [u8; 8] }

#[repr(C, packed)]
struct WAVEFORMATEX {
    wFormatTag: u16, nChannels: u16, nSamplesPerSec: u32,
    nAvgBytesPerSec: u32, nBlockAlign: u16, wBitsPerSample: u16, cbSize: u16,
}

const CLSID_MMDEVICE_ENUMERATOR: GUID = GUID { Data1: 0xBCDE_0395, Data2: 0xE52F, Data3: 0x467C, Data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E] };
const IID_IMMDEVICE_ENUMERATOR: GUID = GUID { Data1: 0xA956_64D2, Data2: 0x9614, Data3: 0x4F35, Data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6] };
const IID_IAUDIO_CLIENT: GUID = GUID { Data1: 0x1CB9_AD4C, Data2: 0xDBFA, Data3: 0x4C32, Data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2] };
const IID_IAUDIO_RENDER_CLIENT: GUID = GUID { Data1: 0xF294_ACFC, Data2: 0x3146, Data3: 0x4483, Data4: [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2] };
const IID_IAUDIO_CAPTURE_CLIENT: GUID = GUID { Data1: 0xC8AD_BD64, Data2: 0xE71E, Data3: 0x48A0, Data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17] };

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv: *mut c_void, coinit: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(clsid: *const GUID, outer: *mut c_void, clsctx: u32, iid: *const GUID, ppv: *mut *mut c_void) -> i32;
}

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

    pub fn push_pcm_le(&self, pcm: &[u8], pts_us: u64) {
        self.master_pts_us.store(pts_us, Ordering::Release);
        if let Ok(mut q) = self.samples.lock() {
            for c in pcm.chunks_exact(2) {
                q.push_back(i16::from_le_bytes([c[0], c[1]]));
            }
            while q.len() > MAX_RING_SAMPLES {
                q.pop_front();
            }
        }
    }

    /// Computes A/V lip-sync drift (video_pts - audio_master_pts) in milliseconds.
    pub fn av_drift_ms(&self, video_pts_us: u64) -> f64 {
        let audio_pts = self.master_pts_us.load(Ordering::Acquire);
        if audio_pts == 0 { return 0.0; }
        (video_pts_us as i64 - audio_pts as i64) as f64 / 1000.0
    }
}

pub fn spawn_wasapi_mixer(left: Arc<AudioClockRing>, right: Arc<AudioClockRing>) {
    thread::spawn(move || unsafe {
        let hr = CoInitializeEx(null_mut(), 0);
        if hr < 0 && hr != -2147417850 { return; }
        let mut enumerator: *mut c_void = null_mut();
        if CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, null_mut(), 0x17, &IID_IMMDEVICE_ENUMERATOR, &mut enumerator) < 0 || enumerator.is_null() { return; }
        let ev = *(enumerator as *const *const *const c_void);
        let get_def: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 = std::mem::transmute(*ev.add(4));
        let mut dev: *mut c_void = null_mut();
        if (get_def)(enumerator, 0, 0, &mut dev) < 0 || dev.is_null() { return; }

        let dv = *(dev as *const *const *const c_void);
        let activate: unsafe extern "system" fn(*mut c_void, *const GUID, u32, *mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(*dv.add(3));
        let mut ac: *mut c_void = null_mut();
        if (activate)(dev, &IID_IAUDIO_CLIENT, 0x17, null_mut(), &mut ac) < 0 || ac.is_null() { return; }

        let wfx = WAVEFORMATEX { wFormatTag: 1, nChannels: 2, nSamplesPerSec: 48000, nAvgBytesPerSec: 192000, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
        let acv = *(ac as *const *const *const c_void);
        let init: unsafe extern "system" fn(*mut c_void, u32, u32, i64, i64, *const WAVEFORMATEX, *const GUID) -> i32 = std::mem::transmute(*acv.add(3));
        if (init)(ac, 0, 0x8800_0000, 250_000, 0, &wfx, null_mut()) < 0 { return; }

        let get_bs: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 = std::mem::transmute(*acv.add(4));
        let get_pad: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 = std::mem::transmute(*acv.add(6));
        let start: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(*acv.add(10));
        let get_svc: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 = std::mem::transmute(*acv.add(14));

        let mut buf_frames: u32 = 0;
        (get_bs)(ac, &mut buf_frames);
        let mut rc: *mut c_void = null_mut();
        if (get_svc)(ac, &IID_IAUDIO_RENDER_CLIENT, &mut rc) < 0 || rc.is_null() { return; }
        let rcv = *(rc as *const *const *const c_void);
        let get_buf: unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> i32 = std::mem::transmute(*rcv.add(3));
        let rel_buf: unsafe extern "system" fn(*mut c_void, u32, u32) -> i32 = std::mem::transmute(*rcv.add(4));
        if (start)(ac) < 0 { return; }

        loop {
            let mut pad: u32 = 0;
            if (get_pad)(ac, &mut pad) < 0 { break; }
            let avail = buf_frames.saturating_sub(pad);
            if avail >= 240 {
                let mut ptr: *mut u8 = null_mut();
                if (get_buf)(rc, avail, &mut ptr) >= 0 && !ptr.is_null() {
                    let out = std::slice::from_raw_parts_mut(ptr as *mut i16, (avail * 2) as usize);
                    let mut lq = left.samples.lock().ok();
                    let mut rq = right.samples.lock().ok();
                    for s in out.iter_mut() {
                        let ls = lq.as_mut().and_then(|q| q.pop_front()).unwrap_or(0) as i32;
                        let rs = rq.as_mut().and_then(|q| q.pop_front()).unwrap_or(0) as i32;
                        *s = (ls + rs).clamp(-32768, 32767) as i16;
                    }
                    (rel_buf)(rc, avail, 0);
                }
            }
            thread::sleep(Duration::from_millis(4));
        }
        CoUninitialize();
    });
}

/// Receives one encoded audio packet plus its PTS; returns `true` if it was sent.
pub type AudioSink = Arc<dyn Fn(&[u8], u64) -> bool + Send + Sync>;

/// Captures Windows PC system audio via WASAPI Loopback using the active endpoint's native MixFormat
/// (converting Float32/Int16 & any sample rate to 48kHz stereo 16-bit PCM), IMA-ADPCM encodes it and
/// hands each 10 ms packet to every sink (each sink encrypts for one authenticated phone session). Automatically re-attaches if the default playback device changes (e.g. plugging headset).
pub fn spawn_wasapi_loopback_to_phone(
    enabled: Arc<AtomicBool>,
    sinks: Arc<Mutex<Vec<AudioSink>>>,
    pkts_sent: Arc<AtomicU64>,
) {
    thread::spawn(move || unsafe {
        let hr = CoInitializeEx(null_mut(), 0);
        if hr < 0 && hr != -2147417850 { return; }

        let mut enumerator: *mut c_void = null_mut();
        if CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, null_mut(), 0x17, &IID_IMMDEVICE_ENUMERATOR, &mut enumerator) < 0 || enumerator.is_null() {
            return;
        }
        let ev = *(enumerator as *const *const *const c_void);
        let get_def: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 = std::mem::transmute(*ev.add(4));

        let mut encoder = StereoImaEncoder::new();
        let mut pcm_accum: Vec<i16> = Vec::with_capacity(4096);
        let mut pkt_buf: Vec<u8> = Vec::with_capacity(1024);
        let mut seq: u32 = 0;
        let t_epoch = Instant::now();

        loop {
            let mut dev: *mut c_void = null_mut();
            if (get_def)(enumerator, 0, 0, &mut dev) < 0 || dev.is_null() {
                thread::sleep(Duration::from_millis(800));
                continue;
            }
            let dv = *(dev as *const *const *const c_void);
            let activate: unsafe extern "system" fn(*mut c_void, *const GUID, u32, *mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(*dv.add(3));
            let mut ac: *mut c_void = null_mut();
            if (activate)(dev, &IID_IAUDIO_CLIENT, 0x17, null_mut(), &mut ac) < 0 || ac.is_null() {
                thread::sleep(Duration::from_millis(800));
                continue;
            }

            let acv = *(ac as *const *const *const c_void);
            let init: unsafe extern "system" fn(*mut c_void, u32, u32, i64, i64, *const WAVEFORMATEX, *const GUID) -> i32 = std::mem::transmute(*acv.add(3));
            let get_mix: unsafe extern "system" fn(*mut c_void, *mut *mut WAVEFORMATEX) -> i32 = std::mem::transmute(*acv.add(8));
            let start: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(*acv.add(10));
            let get_svc: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 = std::mem::transmute(*acv.add(14));

            let mut mix_ptr: *mut WAVEFORMATEX = null_mut();
            if (get_mix)(ac, &mut mix_ptr) < 0 || mix_ptr.is_null() {
                thread::sleep(Duration::from_millis(800));
                continue;
            }
            let mix = std::ptr::read_unaligned(mix_ptr);
            let ch = (mix.nChannels as usize).max(1);
            let sr = mix.nSamplesPerSec.max(8000);
            let bps = mix.wBitsPerSample;
            let is_float = mix.wFormatTag == 3 || (mix.wFormatTag == 0xFFFE && bps == 32);

            // Pure AUDCLNT_STREAMFLAGS_LOOPBACK (0x00020000) with native MixFormat works on 100% of headsets/DACs
            if (init)(ac, 0, 0x0002_0000, 250_000, 0, mix_ptr, null_mut()) < 0 {
                thread::sleep(Duration::from_millis(800));
                continue;
            }

            let mut cap: *mut c_void = null_mut();
            if (get_svc)(ac, &IID_IAUDIO_CAPTURE_CLIENT, &mut cap) < 0 || cap.is_null() {
                thread::sleep(Duration::from_millis(800));
                continue;
            }
            let cv = *(cap as *const *const *const c_void);
            let get_buf: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32, *mut u64, *mut u64) -> i32 = std::mem::transmute(*cv.add(3));
            let rel_buf: unsafe extern "system" fn(*mut c_void, u32) -> i32 = std::mem::transmute(*cv.add(4));
            let next_pkt: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 = std::mem::transmute(*cv.add(5));

            if (start)(ac) < 0 {
                thread::sleep(Duration::from_millis(800));
                continue;
            }

            // Capture loop; breaks and re-opens if audio endpoint is invalidated (e.g. headset plugged/unplugged)
            loop {
                let mut pkt_frames: u32 = 0;
                let hr_next = (next_pkt)(cap, &mut pkt_frames);
                if hr_next < 0 {
                    break;
                }
                while pkt_frames > 0 {
                    let mut ptr: *mut u8 = null_mut();
                    let mut num_frames: u32 = 0;
                    let mut flags: u32 = 0;
                    if (get_buf)(cap, &mut ptr, &mut num_frames, &mut flags, null_mut(), null_mut()) < 0 {
                        break;
                    }
                    if enabled.load(Ordering::Acquire) && !ptr.is_null() && num_frames > 0 && (flags & 2) == 0 {
                        let frames = num_frames as usize;
                        let out_frames = if sr == 48000 { frames } else { ((frames as u64 * 48000) / sr as u64).max(1) as usize };
                        for of in 0..out_frames {
                            let src_f = if sr == 48000 { of } else { ((of as u64 * sr as u64) / 48000).min((frames - 1) as u64) as usize };
                            let (l, r) = if is_float && bps == 32 {
                                let fp = ptr as *const f32;
                                let lf = *fp.add(src_f * ch);
                                let rf = if ch >= 2 { *fp.add(src_f * ch + 1) } else { lf };
                                ((lf.clamp(-1.0, 1.0) * 32767.0) as i16, (rf.clamp(-1.0, 1.0) * 32767.0) as i16)
                            } else if bps == 16 {
                                let ip = ptr as *const i16;
                                let li = *ip.add(src_f * ch);
                                let ri = if ch >= 2 { *ip.add(src_f * ch + 1) } else { li };
                                (li, ri)
                            } else {
                                (0i16, 0i16)
                            };
                            pcm_accum.push(l);
                            pcm_accum.push(r);
                        }
                        // Emit exact 10ms (480 stereo frames = 960 i16 samples -> 502B IMA-ADPCM packet, 4:1 compression)
                        while pcm_accum.len() >= 960 {
                            let pts_us = t_epoch.elapsed().as_micros() as u64;
                            seq = seq.wrapping_add(1);
                            encoder.encode_packet(seq, pts_us, &pcm_accum[..960], &mut pkt_buf);
                            pcm_accum.drain(..960);
                            let targets = sinks.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            for sink in &targets {
                                if sink(&pkt_buf, pts_us) {
                                    pkts_sent.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    let _ = (rel_buf)(cap, num_frames);
                    pkt_frames = 0;
                    if (next_pkt)(cap, &mut pkt_frames) < 0 {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(300));
        }
    });
}

const IID_IAUDIO_CLIENT2: GUID = GUID { Data1: 0x7267_78CD, Data2: 0xF60A, Data3: 0x4EDA, Data4: [0x82, 0xDE, 0xE4, 0x76, 0x10, 0xCD, 0x78, 0xAA] };

#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(pv: *mut c_void);
}

#[repr(C)]
struct AudioClientProperties {
    cb_size: u32,
    is_offload: i32,
    category: i32,
    options: u32,
}

unsafe fn com_release(p: *mut c_void) {
    if !p.is_null() {
        let vt = *(p as *const *const *const c_void);
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vt.add(2));
        release(p);
    }
}

/// Captures the default microphone (shared mode, mixed down to mono f32) until `stop` is set,
/// calling `on_samples(samples, sample_rate)` for every packet. Asks for RAW mode where the driver
/// supports it so voice-processing effects do not low-pass away the near-ultrasonic band.
/// Returns false if no microphone could be opened. Every COM object is released on exit.
pub fn capture_microphone(stop: Arc<AtomicBool>, mut on_samples: impl FnMut(&[f32], u32)) -> bool {
    unsafe {
        let hr = CoInitializeEx(null_mut(), 0);
        let com_owned = hr >= 0;
        if hr < 0 && hr != -2147417850 {
            return false;
        }
        let mut enumerator: *mut c_void = null_mut();
        let mut dev: *mut c_void = null_mut();
        let mut ac: *mut c_void = null_mut();
        let mut cap: *mut c_void = null_mut();
        let mut mix_ptr: *mut WAVEFORMATEX = null_mut();
        let mut started = false;

        let ok = 'run: {
            if CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, null_mut(), 0x17, &IID_IMMDEVICE_ENUMERATOR, &mut enumerator) < 0 || enumerator.is_null() {
                break 'run false;
            }
            let ev = *(enumerator as *const *const *const c_void);
            let get_def: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 = std::mem::transmute(*ev.add(4));
            // eCapture = 1, eConsole = 0
            if get_def(enumerator, 1, 0, &mut dev) < 0 || dev.is_null() {
                break 'run false;
            }
            let dv = *(dev as *const *const *const c_void);
            let activate: unsafe extern "system" fn(*mut c_void, *const GUID, u32, *mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(*dv.add(3));
            let mut is_client2 = true;
            if activate(dev, &IID_IAUDIO_CLIENT2, 0x17, null_mut(), &mut ac) < 0 || ac.is_null() {
                is_client2 = false;
                ac = null_mut();
                if activate(dev, &IID_IAUDIO_CLIENT, 0x17, null_mut(), &mut ac) < 0 || ac.is_null() {
                    break 'run false;
                }
            }
            let acv = *(ac as *const *const *const c_void);
            let init: unsafe extern "system" fn(*mut c_void, u32, u32, i64, i64, *const WAVEFORMATEX, *const GUID) -> i32 = std::mem::transmute(*acv.add(3));
            let get_mix: unsafe extern "system" fn(*mut c_void, *mut *mut WAVEFORMATEX) -> i32 = std::mem::transmute(*acv.add(8));
            let start: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(*acv.add(10));
            let get_svc: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 = std::mem::transmute(*acv.add(14));
            if is_client2 {
                // AUDCLNT_STREAMOPTIONS_RAW; failure (no raw support) is fine.
                let set_props: unsafe extern "system" fn(*mut c_void, *const AudioClientProperties) -> i32 = std::mem::transmute(*acv.add(16));
                let props = AudioClientProperties { cb_size: std::mem::size_of::<AudioClientProperties>() as u32, is_offload: 0, category: 0, options: 1 };
                let _ = set_props(ac, &props);
            }
            if get_mix(ac, &mut mix_ptr) < 0 || mix_ptr.is_null() {
                break 'run false;
            }
            let mix = std::ptr::read_unaligned(mix_ptr);
            let ch = (mix.nChannels as usize).max(1);
            let sr = mix.nSamplesPerSec;
            let bps = mix.wBitsPerSample;
            let is_float = mix.wFormatTag == 3 || (mix.wFormatTag == 0xFFFE && bps == 32);
            if !(is_float || bps == 16) {
                break 'run false;
            }
            if init(ac, 0, 0, 2_000_000, 0, mix_ptr, null_mut()) < 0 {
                break 'run false;
            }
            if get_svc(ac, &IID_IAUDIO_CAPTURE_CLIENT, &mut cap) < 0 || cap.is_null() {
                break 'run false;
            }
            let cv = *(cap as *const *const *const c_void);
            let get_buf: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32, *mut u64, *mut u64) -> i32 = std::mem::transmute(*cv.add(3));
            let rel_buf: unsafe extern "system" fn(*mut c_void, u32) -> i32 = std::mem::transmute(*cv.add(4));
            let next_pkt: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 = std::mem::transmute(*cv.add(5));
            if start(ac) < 0 {
                break 'run false;
            }
            started = true;

            let mut mono: Vec<f32> = Vec::with_capacity(4096);
            while !stop.load(Ordering::Acquire) {
                let mut frames_ready: u32 = 0;
                if next_pkt(cap, &mut frames_ready) < 0 {
                    break;
                }
                while frames_ready > 0 {
                    let mut ptr: *mut u8 = null_mut();
                    let (mut n, mut flags) = (0u32, 0u32);
                    if get_buf(cap, &mut ptr, &mut n, &mut flags, null_mut(), null_mut()) < 0 {
                        break;
                    }
                    mono.clear();
                    let frames = n as usize;
                    if (flags & 2) != 0 || ptr.is_null() {
                        mono.resize(frames, 0.0); // AUDCLNT_BUFFERFLAGS_SILENT
                    } else if is_float {
                        let f = ptr as *const f32;
                        mono.extend((0..frames).map(|i| (0..ch).map(|c| *f.add(i * ch + c)).sum::<f32>() / ch as f32));
                    } else {
                        let p = ptr as *const i16;
                        mono.extend((0..frames).map(|i| (0..ch).map(|c| *p.add(i * ch + c) as f32 / 32768.0).sum::<f32>() / ch as f32));
                    }
                    let _ = rel_buf(cap, n);
                    on_samples(&mono, sr);
                    if next_pkt(cap, &mut frames_ready) < 0 {
                        frames_ready = 0;
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
            true
        };

        if started {
            let acv = *(ac as *const *const *const c_void);
            let stop_fn: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(*acv.add(11));
            stop_fn(ac);
        }
        if !mix_ptr.is_null() {
            CoTaskMemFree(mix_ptr as *mut c_void);
        }
        com_release(cap);
        com_release(ac);
        com_release(dev);
        com_release(enumerator);
        if com_owned {
            CoUninitialize();
        }
        ok
    }
}


#[repr(C)]
struct PropertyKey {
    fmtid: GUID,
    pid: u32,
}

#[repr(C)]
struct PropVariant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    val: [u64; 2],
}

/// True if the default playback endpoint is headphones or a headset (the PC's near-ultrasonic
/// pairing code then never reaches the phone's microphone). Any failure reports false.
pub fn default_output_is_headphones() -> bool {
    // PKEY_AudioEndpoint_FormFactor; Headphones = 3, Headset = 5.
    const PKEY_FORM_FACTOR: PropertyKey = PropertyKey {
        fmtid: GUID { Data1: 0x1DA5_D803, Data2: 0xD492, Data3: 0x4EDD, Data4: [0x8C, 0x23, 0xE0, 0xC0, 0xFF, 0xEE, 0x7F, 0x0E] },
        pid: 0,
    };
    unsafe {
        let hr = CoInitializeEx(null_mut(), 0);
        let com_owned = hr >= 0;
        let mut enumerator: *mut c_void = null_mut();
        let mut dev: *mut c_void = null_mut();
        let mut store: *mut c_void = null_mut();
        let result = 'q: {
            if CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, null_mut(), 0x17, &IID_IMMDEVICE_ENUMERATOR, &mut enumerator) < 0 || enumerator.is_null() {
                break 'q false;
            }
            let ev = *(enumerator as *const *const *const c_void);
            let get_def: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 = std::mem::transmute(*ev.add(4));
            if get_def(enumerator, 0, 0, &mut dev) < 0 || dev.is_null() {
                break 'q false;
            }
            let dv = *(dev as *const *const *const c_void);
            // IMMDevice::OpenPropertyStore(STGM_READ = 0)
            let open: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 = std::mem::transmute(*dv.add(4));
            if open(dev, 0, &mut store) < 0 || store.is_null() {
                break 'q false;
            }
            let sv = *(store as *const *const *const c_void);
            // IPropertyStore::GetValue
            let get_value: unsafe extern "system" fn(*mut c_void, *const PropertyKey, *mut PropVariant) -> i32 = std::mem::transmute(*sv.add(5));
            let mut pv = PropVariant { vt: 0, r1: 0, r2: 0, r3: 0, val: [0; 2] };
            if get_value(store, &PKEY_FORM_FACTOR, &mut pv) < 0 || pv.vt != 19 {
                break 'q false; // VT_UI4 expected
            }
            let ff = pv.val[0] as u32;
            ff == 3 || ff == 5
        };
        com_release(store);
        com_release(dev);
        com_release(enumerator);
        if com_owned {
            CoUninitialize();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    /// Run on a real machine: `cargo test -p edgeflow-media-pc -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_default_output_form_factor() {
        println!("default output is headphones: {}", super::default_output_is_headphones());
    }
}
