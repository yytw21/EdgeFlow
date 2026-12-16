//! Zero-dependency Stereo IMA-ADPCM 4:1 audio codec with per-packet state header.
//! Compresses 48kHz stereo 16-bit PCM (1.536 Mbps) to ~384 kbps (1 byte per stereo frame).
//! Every packet carries its initial (predictor, step_index) so dropped UDP packets never drift.

pub const AUDIO_PKT_MAGIC: u16 = 0xEF40;
pub const AUDIO_PKT_HEADER_LEN: usize = 22;

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Clone, Copy, Default)]
pub struct ImaChannelState {
    pub pred: i32,
    pub index: i32,
}

impl ImaChannelState {
    #[inline]
    pub fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.index as usize];
        let mut diff = sample as i32 - self.pred;
        let mut code: u8 = 0;
        if diff < 0 {
            code = 8;
            diff = -diff;
        }
        let mut delta = step >> 3;
        if diff >= step {
            code |= 4;
            diff -= step;
            delta += step;
        }
        if diff >= (step >> 1) {
            code |= 2;
            diff -= step >> 1;
            delta += step >> 1;
        }
        if diff >= (step >> 2) {
            code |= 1;
            delta += step >> 2;
        }
        if (code & 8) != 0 {
            self.pred = (self.pred - delta).clamp(-32768, 32767);
        } else {
            self.pred = (self.pred + delta).clamp(-32768, 32767);
        }
        self.index = (self.index + INDEX_TABLE[code as usize]).clamp(0, 88);
        code & 0x0F
    }

    #[inline]
    pub fn decode_nibble(&mut self, code: u8) -> i16 {
        let step = STEP_TABLE[self.index as usize];
        let mut delta = step >> 3;
        if (code & 4) != 0 {
            delta += step;
        }
        if (code & 2) != 0 {
            delta += step >> 1;
        }
        if (code & 1) != 0 {
            delta += step >> 2;
        }
        if (code & 8) != 0 {
            self.pred = (self.pred - delta).clamp(-32768, 32767);
        } else {
            self.pred = (self.pred + delta).clamp(-32768, 32767);
        }
        self.index = (self.index + INDEX_TABLE[(code & 0x0F) as usize]).clamp(0, 88);
        self.pred as i16
    }
}

#[derive(Default)]
pub struct StereoImaEncoder {
    left: ImaChannelState,
    right: ImaChannelState,
}

impl StereoImaEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Encodes interleaved stereo i16 PCM frames into a self-contained UDP audio packet.
    /// `pcm_stereo` length must be even (2 samples per stereo frame).
    pub fn encode_packet(&mut self, seq: u32, pts_us: u64, pcm_stereo: &[i16], out: &mut Vec<u8>) {
        let frames = pcm_stereo.len() / 2;
        out.clear();
        out.reserve(AUDIO_PKT_HEADER_LEN + frames);

        if frames > 0 && self.left.pred == 0 && self.left.index == 0 && self.right.pred == 0 && self.right.index == 0 {
            self.left.pred = pcm_stereo[0] as i32;
            self.right.pred = pcm_stereo[1] as i32;
        }
        out.extend_from_slice(&AUDIO_PKT_MAGIC.to_be_bytes());
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&pts_us.to_be_bytes());
        out.extend_from_slice(&(self.left.pred as i16).to_le_bytes());
        out.push(self.left.index as u8);
        out.extend_from_slice(&(self.right.pred as i16).to_le_bytes());
        out.push(self.right.index as u8);
        out.extend_from_slice(&(frames as u16).to_be_bytes());

        for i in 0..frames {
            let l_nib = self.left.encode_sample(pcm_stereo[i * 2]);
            let r_nib = self.right.encode_sample(pcm_stereo[i * 2 + 1]);
            out.push((l_nib & 0x0F) | ((r_nib & 0x0F) << 4));
        }
    }
}

/// Decodes a self-contained stereo IMA-ADPCM UDP packet back into interleaved i16 PCM.
pub fn decode_adpcm_packet(pkt: &[u8], out_pcm: &mut Vec<i16>) -> Option<(u32, u64)> {
    if pkt.len() < AUDIO_PKT_HEADER_LEN {
        return None;
    }
    let magic = u16::from_be_bytes([pkt[0], pkt[1]]);
    if magic != AUDIO_PKT_MAGIC {
        return None;
    }
    let seq = u32::from_be_bytes([pkt[2], pkt[3], pkt[4], pkt[5]]);
    let pts_us = u64::from_be_bytes([
        pkt[6], pkt[7], pkt[8], pkt[9], pkt[10], pkt[11], pkt[12], pkt[13],
    ]);
    let mut left = ImaChannelState {
        pred: i16::from_le_bytes([pkt[14], pkt[15]]) as i32,
        index: (pkt[16] as i32).clamp(0, 88),
    };
    let mut right = ImaChannelState {
        pred: i16::from_le_bytes([pkt[17], pkt[18]]) as i32,
        index: (pkt[19] as i32).clamp(0, 88),
    };
    let frames = u16::from_be_bytes([pkt[20], pkt[21]]) as usize;
    let payload = &pkt[AUDIO_PKT_HEADER_LEN..];
    let n = frames.min(payload.len());

    out_pcm.clear();
    out_pcm.reserve(n * 2);
    for &b in &payload[..n] {
        out_pcm.push(left.decode_nibble(b & 0x0F));
        out_pcm.push(right.decode_nibble((b >> 4) & 0x0F));
    }
    Some((seq, pts_us))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_adpcm_4to1_roundtrip() {
        let mut enc = StereoImaEncoder::new();
        let mut src = Vec::new();
        for i in 0..480 {
            let t = i as f32 * 0.05;
            let l = (t.sin() * 20000.0) as i16;
            let r = (t.cos() * 18000.0) as i16;
            src.push(l);
            src.push(r);
        }
        let mut pkt = Vec::new();
        enc.encode_packet(42, 123456, &src, &mut pkt);
        // 480 stereo frames = 1920 bytes raw PCM -> 22 + 480 = 502 bytes (~3.8x smaller)
        assert_eq!(pkt.len(), AUDIO_PKT_HEADER_LEN + 480);

        let mut decoded = Vec::new();
        let (seq, pts) = decode_adpcm_packet(&pkt, &mut decoded).unwrap();
        assert_eq!(seq, 42);
        assert_eq!(pts, 123456);
        assert_eq!(decoded.len(), src.len());

        // Check steady-state SNR / waveform closeness (skip first 24 samples of step-size adaptation)
        let max_err = src[48..]
            .iter()
            .zip(decoded[48..].iter())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(max_err < 1600, "unexpected ADPCM error: {}", max_err);
    }
}
