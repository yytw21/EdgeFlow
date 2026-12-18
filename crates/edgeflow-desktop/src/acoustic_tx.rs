//! Acoustic pairing on the PC (see `edgeflow_protocol::acoustic`):
//! - [`start`] / [`stop`]: loop the PC's code in the PC -> phone band through the speakers
//!   (winmm `PlaySoundW` with an in-memory WAV).
//! - [`listen`]: decode the phone's code from the default microphone in the phone -> PC band.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use edgeflow_media_pc::audio::capture_microphone;
use edgeflow_protocol::acoustic::{encode_frame, wav_pcm16_mono, AcousticDecoder, BAND_PHONE_TO_PC};

#[link(name = "winmm")]
extern "system" {
    fn PlaySoundW(sound: *const u16, hmod: *mut c_void, flags: u32) -> i32;
}

const SND_ASYNC: u32 = 0x0001;
const SND_NODEFAULT: u32 = 0x0002;
const SND_MEMORY: u32 = 0x0004;
const SND_LOOP: u32 = 0x0008;
const SAMPLE_RATE: u32 = 48_000;

/// The WAV image must stay alive while winmm loops over it.
static PLAYING: Mutex<Option<(u64, Box<[u8]>)>> = Mutex::new(None);
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Starts looping `code`. Returns a token for [`stop`], or `None` if the code is malformed or
/// playback could not start. A newer dialog takes over the speaker from an older one.
pub fn start(code: &str) -> Option<u64> {
    let frame = encode_frame(code, SAMPLE_RATE)?;
    let wav: Box<[u8]> = wav_pcm16_mono(&frame, SAMPLE_RATE).into_boxed_slice();
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let mut g = PLAYING.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        PlaySoundW(std::ptr::null(), null_mut(), 0); // stop before freeing the previous image
        if PlaySoundW(wav.as_ptr() as *const u16, null_mut(), SND_MEMORY | SND_ASYNC | SND_LOOP | SND_NODEFAULT) == 0 {
            *g = None;
            return None;
        }
    }
    *g = Some((token, wav));
    Some(token)
}

/// Stops playback if `token` still owns the speaker.
pub fn stop(token: u64) {
    let mut g = PLAYING.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|(t, _)| *t == token) {
        unsafe {
            PlaySoundW(std::ptr::null(), null_mut(), 0);
        }
        *g = None;
    }
}

/// Listens on the default microphone for the phone's code until the returned flag is set.
/// `on_code` runs on the capture thread for every newly decoded code; `on_unavailable` runs once
/// if no microphone can be opened.
pub fn listen(on_code: impl Fn(String) + Send + 'static, on_unavailable: impl FnOnce() + Send + 'static) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    thread::spawn(move || {
        let mut decoder: Option<(u32, AcousticDecoder)> = None;
        let mut last: Option<String> = None;
        let opened = capture_microphone(flag, |samples, rate| {
            if decoder.as_ref().is_none_or(|(r, _)| *r != rate) {
                decoder = Some((rate, AcousticDecoder::new_band(rate, BAND_PHONE_TO_PC)));
            }
            if let Some(code) = decoder.as_mut().and_then(|(_, d)| d.push(samples)) {
                if last.as_deref() != Some(code.as_str()) {
                    last = Some(code.clone());
                    on_code(code);
                }
            }
        });
        if !opened {
            on_unavailable();
        }
    });
    stop
}
