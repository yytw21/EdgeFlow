//! Near-ultrasonic acoustic channel for pairing ("声波配对").
//!
//! While the pairing dialogs are open, each side plays its own one-time code as continuous-phase
//! 12-FSK: the PC in 17.5-18.9 kHz, the phone in 15.9-17.3 kHz (both at once, see the band
//! constants). Each side listens to the other band with its microphone and fills the code in by
//! itself; the users still check the device details and tap "确认设备".
//!
//! Why this is a security feature and not just convenience: the code is bound to the handshake
//! transcript, so a man in the middle sees different codes on its two legs. A remote attacker
//! cannot make the phone hear anything, and sound does not travel through walls the way Wi-Fi
//! does. Hearing the code therefore shows the phone is physically next to the PC it handshook with.
//! A wrongly heard code just fails the normal constant-time comparison (and counts as an attempt).
//!
//! Frame: `SYNC (200 ms) | 7 data symbols x 80 ms | silence (120 ms)`, repeated.
//! The data symbols are the 6 digits plus a weighted check digit. Each digit moves the data tone
//! by `1 + digit` places (mod 11), so two neighbouring symbols never use the same tone. Symbol
//! edges are then simply tone changes, which survives room echo without guard intervals.
//!
//! The Kotlin decoder (`android-app/.../pairing/AcousticDecoder.kt`) mirrors this file and is
//! tested against a WAV fixture produced here (`EDGEFLOW_WRITE_ACOUSTIC_FIXTURE`).

use std::f32::consts::PI;

/// PC -> phone band: 17 500 - 18 875 Hz.
pub const BAND_PC_TO_PHONE: f32 = 17_500.0;
/// Phone -> PC band: 15 875 - 17 250 Hz. Both directions play at the same time; the 250 Hz guard
/// (10 Goertzel bins) keeps even a device's own, much louder playback out of the band it listens
/// to (Hann sidelobes are below -65 dB there), and each band's noise floor is estimated only from
/// its own tones.
pub const BAND_PHONE_TO_PC: f32 = 15_875.0;
pub const TONE_BASE_HZ: f32 = BAND_PC_TO_PHONE;
pub const TONE_STEP_HZ: f32 = 125.0;
/// Tone 0 is SYNC, tones 1..=11 carry data.
pub const NUM_TONES: usize = 12;
pub const SYNC_MS: u32 = 200;
pub const SYMBOL_MS: u32 = 80;
pub const TAIL_MS: u32 = 120;
pub const AMPLITUDE: f32 = 0.5;

const DATA_TONES: u8 = 11;
const CHECK_WEIGHTS: [u32; 6] = [1, 3, 7, 9, 1, 3];
const WINDOW_MS: u32 = 40;
const HOP_MS: u32 = 10;
/// A tone must win this many hops to count as a symbol.
const MIN_RUN_HOPS: usize = 3;
/// Undecided hops in a row that mark the end of a frame (the tail is 12 hops long).
const SILENCE_HOPS: usize = 7;
/// Peak tone power over the median of the other tones (about 9 dB). Spurious labels in pure noise
/// are harmless: a symbol needs several consecutive hops, a frame needs a valid check digit, and a
/// code needs two identical frames.
const DOMINANCE: f32 = 8.0;
/// Hops whose tone powers are averaged before deciding.
const SMOOTH_HOPS: usize = 3;
/// Identical decodes needed before a code is reported.
const CONFIRMATIONS: u32 = 2;

pub fn tone_hz(index: usize) -> f32 {
    band_tone_hz(BAND_PC_TO_PHONE, index)
}

pub fn band_tone_hz(base_hz: f32, index: usize) -> f32 {
    base_hz + TONE_STEP_HZ * index as f32
}

/// Weighted mod-10 check digit. All weights are coprime with 10, so every single-digit error
/// changes the check digit.
pub fn check_digit(digits: &[u8; 6]) -> u8 {
    (digits.iter().zip(CHECK_WEIGHTS).map(|(&d, w)| d as u32 * w).sum::<u32>() % 10) as u8
}

fn parse_code(code: &str) -> Option<[u8; 6]> {
    let b = code.as_bytes();
    if b.len() != 6 || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut d = [0u8; 6];
    for (o, c) in d.iter_mut().zip(b) {
        *o = c - b'0';
    }
    Some(d)
}

/// Tone sequence of one frame: `[SYNC, t1..t7]`, data tones in 1..=11.
pub fn code_to_tones(code: &str) -> Option<[u8; 8]> {
    let d = parse_code(code)?;
    let mut symbols = [0u8; 7];
    symbols[..6].copy_from_slice(&d);
    symbols[6] = check_digit(&d);
    let mut tones = [0u8; 8];
    let mut prev = 0u8; // virtual previous data value
    for (i, s) in symbols.iter().enumerate() {
        let v = (prev + 1 + s) % DATA_TONES;
        tones[i + 1] = v + 1;
        prev = v;
    }
    Some(tones)
}

/// Inverse of [`code_to_tones`] for the 7 data tones. `None` if any step or the check digit is invalid.
pub fn tones_to_code(data_tones: &[u8]) -> Option<String> {
    if data_tones.len() != 7 {
        return None;
    }
    let mut prev = 0u8;
    let mut symbols = [0u8; 7];
    for (o, &t) in symbols.iter_mut().zip(data_tones) {
        if !(1..=DATA_TONES).contains(&t) {
            return None;
        }
        let v = t - 1;
        let d = (v + DATA_TONES - prev - 1) % DATA_TONES;
        if d > 9 {
            return None;
        }
        *o = d;
        prev = v;
    }
    let digits: [u8; 6] = symbols[..6].try_into().ok()?;
    if check_digit(&digits) != symbols[6] {
        return None;
    }
    Some(digits.iter().map(|d| (b'0' + d) as char).collect())
}

/// Renders one frame as mono f32 samples (continuous phase, 10 ms fades, trailing silence).
pub fn encode_frame(code: &str, sample_rate: u32) -> Option<Vec<f32>> {
    encode_frame_band(code, sample_rate, BAND_PC_TO_PHONE)
}

/// [`encode_frame`] in an explicit band (see [`BAND_PC_TO_PHONE`], [`BAND_PHONE_TO_PC`]).
pub fn encode_frame_band(code: &str, sample_rate: u32, base_hz: f32) -> Option<Vec<f32>> {
    let tones = code_to_tones(code)?;
    let ms = |m: u32| (sample_rate as u64 * m as u64 / 1000) as usize;
    let mut out = Vec::new();
    let mut phase = 0f32;
    for (i, &t) in tones.iter().enumerate() {
        let n = ms(if i == 0 { SYNC_MS } else { SYMBOL_MS });
        let step = 2.0 * PI * band_tone_hz(base_hz, t as usize) / sample_rate as f32;
        for _ in 0..n {
            out.push(phase.sin() * AMPLITUDE);
            phase = (phase + step) % (2.0 * PI);
        }
    }
    let fade = ms(10).min(out.len() / 2);
    for i in 0..fade {
        let g = 0.5 - 0.5 * (PI * i as f32 / fade as f32).cos();
        out[i] *= g;
        let j = out.len() - 1 - i;
        out[j] *= g;
    }
    out.extend(std::iter::repeat_n(0.0, ms(TAIL_MS)));
    Some(out)
}

/// 16-bit PCM mono WAV image (used for in-memory playback on Windows and for test fixtures).
pub fn wav_pcm16_mono(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&sample_rate.to_le_bytes());
    w.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    w
}

/// Streaming decoder: feed microphone samples in any chunk size.
pub struct AcousticDecoder {
    win: usize,
    hop: usize,
    window: Vec<f32>,
    coeffs: [f32; NUM_TONES],
    buf: Vec<f32>,
    history: [[f32; NUM_TONES]; SMOOTH_HOPS],
    hist_pos: usize,
    cand: Option<u8>,
    cand_hops: usize,
    committed: Option<u8>,
    silence: usize,
    symbols: Vec<u8>,
    last_code: Option<String>,
    repeats: u32,
}

impl AcousticDecoder {
    /// Decoder for the PC -> phone band.
    pub fn new(sample_rate: u32) -> Self {
        Self::new_band(sample_rate, BAND_PC_TO_PHONE)
    }

    pub fn new_band(sample_rate: u32, base_hz: f32) -> Self {
        let win = (sample_rate * WINDOW_MS / 1000) as usize;
        let hop = (sample_rate * HOP_MS / 1000) as usize;
        let window = (0..win).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / (win - 1) as f32).cos()).collect();
        let mut coeffs = [0f32; NUM_TONES];
        for (k, c) in coeffs.iter_mut().enumerate() {
            *c = 2.0 * (2.0 * PI * band_tone_hz(base_hz, k) / sample_rate as f32).cos();
        }
        Self {
            win,
            hop,
            window,
            coeffs,
            buf: Vec::with_capacity(win * 2),
            history: [[0.0; NUM_TONES]; SMOOTH_HOPS],
            hist_pos: 0,
            cand: None,
            cand_hops: 0,
            committed: None,
            silence: 0,
            symbols: Vec::new(),
            last_code: None,
            repeats: 0,
        }
    }

    /// Returns a code once it has been decoded [`CONFIRMATIONS`] times in a row.
    pub fn push(&mut self, samples: &[f32]) -> Option<String> {
        let mut found = None;
        for &s in samples {
            self.buf.push(s);
            if self.buf.len() == self.win {
                let label = self.classify();
                if let Some(code) = self.on_label(label) {
                    found = Some(code);
                }
                self.buf.drain(..self.hop);
            }
        }
        found
    }

    fn classify(&mut self) -> Option<u8> {
        let mut p = [0f32; NUM_TONES];
        for (k, pk) in p.iter_mut().enumerate() {
            let c = self.coeffs[k];
            let (mut s1, mut s2) = (0f32, 0f32);
            for (x, w) in self.buf.iter().zip(&self.window) {
                let s0 = x * w + c * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            *pk = s1 * s1 + s2 * s2 - c * s1 * s2;
        }
        // Average the tone powers over the last SMOOTH_HOPS hops: noise power estimates become
        // much steadier (about 5 dB better detection) at the cost of slightly blurred symbol edges.
        self.history[self.hist_pos] = p;
        self.hist_pos = (self.hist_pos + 1) % SMOOTH_HOPS;
        let mut avg = [0f32; NUM_TONES];
        for h in &self.history {
            for (a, v) in avg.iter_mut().zip(h) {
                *a += v;
            }
        }
        let (best, &pmax) = avg.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
        let mut others: Vec<f32> = avg.iter().enumerate().filter(|(k, _)| *k != best).map(|(_, v)| *v).collect();
        others.sort_by(f32::total_cmp);
        let median = others[others.len() / 2];
        // Absolute floor: ignore digital silence / a muted microphone.
        let floor = 1e-10 * (SMOOTH_HOPS * self.win * self.win) as f32;
        (pmax > floor && pmax > DOMINANCE * median.max(f32::MIN_POSITIVE)).then_some(best as u8)
    }

    /// Symbol segmentation. A tone becomes a symbol once it wins [`MIN_RUN_HOPS`] hops without a
    /// different tone in between; undecided hops (fading, noise bursts) are skipped rather than
    /// splitting the symbol. Neighbouring symbols always differ, so a symbol is only committed when
    /// it differs from the previous one. A long undecided stretch is the frame tail: start over.
    fn on_label(&mut self, label: Option<u8>) -> Option<String> {
        match label {
            None => {
                self.silence += 1;
                if self.silence >= SILENCE_HOPS {
                    self.symbols.clear();
                    self.cand = None;
                    self.cand_hops = 0;
                    self.committed = None;
                }
                None
            }
            Some(t) => {
                self.silence = 0;
                if self.cand == Some(t) {
                    self.cand_hops += 1;
                } else {
                    self.cand = Some(t);
                    self.cand_hops = 1;
                }
                if self.cand_hops >= MIN_RUN_HOPS && self.committed != Some(t) {
                    self.committed = Some(t);
                    self.symbols.push(t);
                    return self.try_frame();
                }
                None
            }
        }
    }

    fn try_frame(&mut self) -> Option<String> {
        let n = self.symbols.len();
        if n > 64 {
            self.symbols.drain(..n - 8);
        }
        let n = self.symbols.len();
        // Seven data symbols, preceded either by SYNC or by the silence of the previous frame's
        // tail (the sequence restarts there). Multipath can fade any single tone, SYNC included.
        if n < 7 || self.symbols[n - 7..].contains(&0) || (n > 7 && self.symbols[n - 8] != 0) {
            return None;
        }
        let code = tones_to_code(&self.symbols[n - 7..]);
        self.symbols.clear();
        let code = code?;
        if self.last_code.as_deref() == Some(code.as_str()) {
            self.repeats += 1;
        } else {
            self.last_code = Some(code.clone());
            self.repeats = 1;
        }
        (self.repeats >= CONFIRMATIONS).then_some(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
        }
    }

    /// Simulates a room: attenuation, a 25 ms echo (60 %), broadband noise and loud speech-band hum.
    fn through_room(clean: &[f32], fs: u32, gain: f32, noise: f32, seed: u64) -> Vec<f32> {
        through_room_echo(clean, fs, gain, noise, 0.6, seed)
    }

    fn through_room_echo(clean: &[f32], fs: u32, gain: f32, noise: f32, echo_gain: f32, seed: u64) -> Vec<f32> {
        let echo = (fs as usize) * 25 / 1000;
        let mut rng = Rng(seed);
        (0..clean.len() + echo)
            .map(|i| {
                let direct = clean.get(i).copied().unwrap_or(0.0);
                let reflected = if i >= echo { clean.get(i - echo).copied().unwrap_or(0.0) * echo_gain } else { 0.0 };
                let t = i as f32 / fs as f32;
                let hum = 0.3 * (2.0 * PI * 220.0 * t).sin() + 0.2 * (2.0 * PI * 1250.0 * t).sin();
                gain * (direct + reflected) + noise * rng.next() + hum
            })
            .collect()
    }

    fn repeated(code: &str, fs: u32, times: usize) -> Vec<f32> {
        let frame = encode_frame(code, fs).unwrap();
        let mut v = vec![0.0; fs as usize / 10];
        for _ in 0..times {
            v.extend_from_slice(&frame);
        }
        v
    }

    #[test]
    fn check_digit_catches_every_single_digit_error() {
        let base = [3, 6, 3, 0, 7, 1];
        let c = check_digit(&base);
        for i in 0..6 {
            for d in 0..10u8 {
                if d != base[i] {
                    let mut x = base;
                    x[i] = d;
                    assert_ne!(check_digit(&x), c);
                }
            }
        }
    }

    #[test]
    fn tone_mapping_round_trips_and_never_repeats_a_tone() {
        for code in ["000000", "999999", "123456", "363071", "100001"] {
            let t = code_to_tones(code).unwrap();
            assert_eq!(t[0], 0);
            for w in t[1..].windows(2) {
                assert_ne!(w[0], w[1]);
            }
            assert_eq!(tones_to_code(&t[1..]).as_deref(), Some(code));
        }
        assert!(code_to_tones("12345").is_none());
        assert!(code_to_tones("12a456").is_none());
    }

    #[test]
    fn decodes_through_a_noisy_room_at_common_sample_rates() {
        for (fs, seed) in [(48_000u32, 1u64), (44_100, 2)] {
            let rx = through_room(&repeated("363071", fs, 3), fs, 0.02, 0.01, seed);
            let mut dec = AcousticDecoder::new(fs);
            let mut got = None;
            for chunk in rx.chunks(997) {
                if let Some(c) = dec.push(chunk) {
                    got = Some(c);
                    break;
                }
            }
            assert_eq!(got.as_deref(), Some("363071"), "fs={fs}");
        }
    }

    #[test]
    fn decodes_faint_signal_buried_in_louder_noise() {
        // Tone at about -50 dBFS, broadband noise at about -39 dBFS RMS (louder than the tone in the
        // time domain), plus loud hum. Weak echo only: a strong echo at this level can cancel single
        // tones completely (frequency-selective fading); the user then just moves the phone.
        let fs = 48_000;
        let rx = through_room_echo(&repeated("907214", fs, 4), fs, 0.006, 0.02, 0.2, 3);
        let mut dec = AcousticDecoder::new(fs);
        assert_eq!(dec.push(&rx).as_deref(), Some("907214"));
    }

    #[test]
    fn needs_two_matching_frames() {
        let fs = 48_000;
        let mut dec = AcousticDecoder::new(fs);
        assert_eq!(dec.push(&repeated("123456", fs, 1)), None);
        assert_eq!(dec.push(&repeated("123456", fs, 1)).as_deref(), Some("123456"));
    }

    #[test]
    fn corrupted_frame_and_plain_noise_are_ignored() {
        let fs = 48_000;
        // Swap one data tone for another valid-looking one: the check digit must catch it.
        let mut tones = code_to_tones("123456").unwrap();
        let orig = tones[3];
        tones[3] = (1..=11u8).find(|&t| t != orig && t != tones[2] && t != tones[4]).unwrap();
        let ms = |m: u32| (fs * m / 1000) as usize;
        let mut sig = Vec::new();
        for _ in 0..3 {
            for (i, &t) in tones.iter().enumerate() {
                let n = ms(if i == 0 { SYNC_MS } else { SYMBOL_MS });
                sig.extend((0..n).map(|j| 0.5 * (2.0 * PI * tone_hz(t as usize) * j as f32 / fs as f32).sin()));
            }
            sig.extend(std::iter::repeat_n(0.0, ms(TAIL_MS)));
        }
        assert_eq!(AcousticDecoder::new(fs).push(&sig), None);

        let mut rng = Rng(9);
        let noise: Vec<f32> = (0..fs as usize * 5).map(|_| rng.next() * 0.5).collect();
        assert_eq!(AcousticDecoder::new(fs).push(&noise), None);
    }

    /// Both directions at once, as during a real pairing: each device hears its own playback far
    /// louder (+26 dB) than the other side's, and must still decode the other side's band.
    #[test]
    fn both_directions_play_simultaneously() {
        let fs = 48_000;
        let mk = |code: &str, base: f32| {
            let f = encode_frame_band(code, fs, base).unwrap();
            let mut v = vec![0.0; 4_800];
            for _ in 0..3 {
                v.extend_from_slice(&f);
            }
            v
        };
        let pc = mk("363071", BAND_PC_TO_PHONE);
        let phone = mk("152574", BAND_PHONE_TO_PC);
        let n = pc.len().max(phone.len());
        let at = |v: &Vec<f32>, i: usize| v.get(i).copied().unwrap_or(0.0);
        let mut rng = Rng(11);
        // Phone microphone: its own speaker loud, the PC quiet.
        let at_phone: Vec<f32> = (0..n).map(|i| 0.02 * at(&pc, i) + 0.4 * at(&phone, i) + 0.003 * rng.next()).collect();
        // PC microphone: its own speaker loud, the phone quiet.
        let at_pc: Vec<f32> = (0..n).map(|i| 0.4 * at(&pc, i) + 0.02 * at(&phone, i) + 0.003 * rng.next()).collect();
        assert_eq!(AcousticDecoder::new_band(fs, BAND_PC_TO_PHONE).push(&at_phone).as_deref(), Some("363071"));
        assert_eq!(AcousticDecoder::new_band(fs, BAND_PHONE_TO_PC).push(&at_pc).as_deref(), Some("152574"));
        // And neither decoder picks up its own device's playback as a code.
        assert_eq!(AcousticDecoder::new_band(fs, BAND_PHONE_TO_PC).push(&pc).as_deref(), None);
        assert_eq!(AcousticDecoder::new_band(fs, BAND_PC_TO_PHONE).push(&phone).as_deref(), None);
    }

    /// Writes the WAV fixture the Kotlin decoder test reads:
    /// `EDGEFLOW_WRITE_ACOUSTIC_FIXTURE=path cargo test -p edgeflow-protocol acoustic`
    #[test]
    fn write_cross_language_fixture() {
        let fs = 48_000;
        let rx = through_room(&repeated("363071", fs, 2), fs, 0.05, 0.01, 7);
        let wav = wav_pcm16_mono(&rx, fs);
        assert_eq!(&wav[..4], b"RIFF");
        if let Ok(path) = std::env::var("EDGEFLOW_WRITE_ACOUSTIC_FIXTURE") {
            std::fs::write(path, &wav).unwrap();
        }
        // Clean single frame in the phone -> PC band: the Kotlin encoder must reproduce it.
        let phone = wav_pcm16_mono(&encode_frame_band("152574", fs, BAND_PHONE_TO_PC).unwrap(), fs);
        if let Ok(path) = std::env::var("EDGEFLOW_WRITE_ACOUSTIC_FIXTURE_PHONE") {
            std::fs::write(path, &phone).unwrap();
        }
        // The fixture itself must decode on the Rust side too (after 16-bit quantisation).
        let pcm: Vec<f32> = wav[44..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        assert_eq!(AcousticDecoder::new(fs).push(&pcm).as_deref(), Some("363071"));
    }
}
