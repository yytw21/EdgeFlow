//! Plays the PC's pairing code as a near-ultrasonic loop while the pairing dialog is open
//! (see `edgeflow_protocol::acoustic`). Uses winmm `PlaySoundW` with an in-memory WAV so no
//! audio device handling is needed here.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use edgeflow_protocol::acoustic::{encode_frame, wav_pcm16_mono};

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
