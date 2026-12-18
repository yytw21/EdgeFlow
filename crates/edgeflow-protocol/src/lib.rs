pub mod acoustic;
pub mod adpcm;
pub mod scan_pair;
pub mod secure;
pub mod trust;
pub mod edgelink;

use std::io::{Read, Result, Write};

pub const UDP_MAGIC: u16 = 0xEF20;
pub const UDP_HEADER_LEN: usize = 16;
pub const UDP_MTU_PAYLOAD: usize = 1334; // 16 + 1334 = 1350 bytes

pub const STREAM_UDP_HELLO: u8 = 0x00;   // PC -> Phone stateful firewall hole-punch heartbeat
pub const STREAM_HID_FORWARD: u8 = 0x01; // PC -> Android HID + Drag cursor bubble
pub const STREAM_HID_REVERSE: u8 = 0x02; // Android -> PC 120Hz touchpad / IMU AirMouse
pub const STREAM_VIDEO_NALU: u8 = 0x03;  // Android -> PC H.264/H.265 + FEC
pub const STREAM_AUDIO_PCM: u8 = 0x04;   // Bidirectional 48kHz 10ms audio

pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_EOF: u8 = 0x02;
pub const FLAG_FEC_PARITY: u8 = 0x04;
pub const FLAG_ENCRYPTED: u8 = 0x08;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpHeader {
    pub magic: u16,
    pub stream_id: u8,
    pub flags: u8,
    pub seq_num: u32,
    pub pts_us: u64,
}

impl UdpHeader {
    pub fn encode(&self, out: &mut [u8; UDP_HEADER_LEN]) {
        out[0..2].copy_from_slice(&self.magic.to_be_bytes());
        out[2] = self.stream_id;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.seq_num.to_be_bytes());
        out[8..16].copy_from_slice(&self.pts_us.to_be_bytes());
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < UDP_HEADER_LEN {
            return None;
        }
        let magic = u16::from_be_bytes([buf[0], buf[1]]);
        if magic != UDP_MAGIC {
            return None;
        }
        Some(Self {
            magic,
            stream_id: buf[2],
            flags: buf[3],
            seq_num: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
            pts_us: u64::from_be_bytes([
                buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
            ]),
        })
    }
}

/// TCP message types carried inside the EdgeLink/3 encrypted session
/// (handshake types 0x01-0x06 live in [`secure`]).
pub const TCP_TOPOLOGY_SYNC: u8 = 0x10;
pub const TCP_CAM_CTRL: u8 = 0x20;
pub const TCP_PLI_REQ: u8 = 0x21;
pub const TCP_DRAG_FILE_START: u8 = 0x30;
pub const TCP_DRAG_FILE_CHUNK: u8 = 0x31;
pub const TCP_DRAG_FILE_COMMIT_DROP: u8 = 0x32;
pub const TCP_DRAG_FILE_ABORT: u8 = 0x33;
pub const TCP_PING: u8 = 0x40;
pub const TCP_PONG: u8 = 0x41;
pub const TCP_NOTIFICATION: u8 = 0x50;
pub const TCP_CLIPBOARD_SYNC: u8 = 0x51;
pub const TCP_HID_REVERSE: u8 = 0x52;
pub const TCP_VIDEO_NALU: u8 = 0x53;
pub const TCP_VIDEO_JPEG: u8 = 0x54;
pub const TCP_CAM_ROTATE: u8 = 0x55;
pub const TCP_KEY_IME_STATE: u8 = 0x56;
/// Phone -> PC reverse HID with the phone's send timestamp: `[pts_us: u64 BE][HID payload]`.
pub const TCP_HID_REVERSE_TS: u8 = 0x57;
pub const TCP_L1_HID_INPUT: u8 = 0x60;
pub const TCP_TIER_UPDATE: u8 = 0x61;
pub const TCP_ADB_PORT_REPORT: u8 = 0x62;

pub fn write_tcp_frame<W: Write>(w: &mut W, msg_type: u8, payload: &[u8]) -> Result<()> {
    let total_len = (1 + payload.len()) as u32;
    w.write_all(&total_len.to_be_bytes())?;
    w.write_all(&[msg_type])?;
    if !payload.is_empty() {
        w.write_all(payload)?;
    }
    Ok(())
}

pub fn read_tcp_frame<R: Read>(r: &mut R) -> Result<(u8, Vec<u8>)> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let total_len = u32::from_be_bytes(len_buf) as usize;
    if total_len == 0 || total_len > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid TCP frame length",
        ));
    }
    let mut msg_type = [0u8; 1];
    r.read_exact(&mut msg_type)?;
    let mut payload = vec![0u8; total_len - 1];
    if !payload.is_empty() {
        r.read_exact(&mut payload)?;
    }
    Ok((msg_type[0], payload))
}

/// Lightweight systematic FEC (GF(2) XOR block parity over K data shards -> 1 parity shard)
/// Recovers any 1 lost packet per block of K packets with zero retransmission delay.
pub struct FecBlock {
    pub group_id: u32,
    pub k: usize,
    pub shard_len: usize,
    shards: Vec<Option<Vec<u8>>>,
    parity: Option<Vec<u8>>,
}

impl FecBlock {
    pub fn new(group_id: u32, k: usize, shard_len: usize) -> Self {
        Self {
            group_id,
            k,
            shard_len,
            shards: vec![None; k],
            parity: None,
        }
    }

    pub fn compute_parity(data_shards: &[&[u8]]) -> Vec<u8> {
        let max_len = data_shards.iter().map(|s| s.len()).max().unwrap_or(0);
        let mut parity = vec![0u8; max_len];
        for shard in data_shards {
            for (i, &b) in shard.iter().enumerate() {
                parity[i] ^= b;
            }
        }
        parity
    }

    pub fn insert_data(&mut self, index: usize, data: Vec<u8>) {
        if index < self.k {
            self.shard_len = self.shard_len.max(data.len());
            self.shards[index] = Some(data);
        }
    }

    pub fn insert_parity(&mut self, parity: Vec<u8>) {
        self.shard_len = self.shard_len.max(parity.len());
        self.parity = Some(parity);
    }

    /// Attempts to recover a single missing data shard using XOR parity.
    pub fn try_recover(&mut self) -> bool {
        let missing: Vec<usize> = self
            .shards
            .iter()
            .enumerate()
            .filter_map(|(i, s)| if s.is_none() { Some(i) } else { None })
            .collect();
        if missing.is_empty() {
            return true;
        }
        if missing.len() > 1 {
            return false;
        }
        let Some(ref parity) = self.parity else {
            return false;
        };
        let mut recovered = vec![0u8; self.shard_len];
        for (i, &b) in parity.iter().enumerate() {
            recovered[i] ^= b;
        }
        for (idx, shard_opt) in self.shards.iter().enumerate() {
            if idx != missing[0] {
                if let Some(ref s) = shard_opt {
                    for (i, &b) in s.iter().enumerate() {
                        recovered[i] ^= b;
                    }
                }
            }
        }
        self.shards[missing[0]] = Some(recovered);
        true
    }

    pub fn assemble(&self) -> Option<Vec<u8>> {
        if self.shards.iter().any(|s| s.is_none()) {
            return None;
        }
        let mut out = Vec::with_capacity(self.k * self.shard_len);
        for s in self.shards.iter().flatten() {
            out.extend_from_slice(s);
        }
        Some(out)
    }
}

// Reverse HID events (Stream 0x02)
#[derive(Debug, Clone, Copy)]
pub enum ReverseHidEvent {
    Move { dx: f32, dy: f32 },
    Scroll { dx: f32, dy: f32 },
    Button { button: u8, down: bool },
    Gesture { kind: u8 },
    TextChar { utf16: u16 },
    Key { vk: u16, down: bool },
}

impl ReverseHidEvent {
    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.is_empty() {
            return None;
        }
        match payload[0] {
            0x01 if payload.len() >= 9 => Some(Self::Move {
                dx: f32::from_be_bytes([payload[1], payload[2], payload[3], payload[4]]),
                dy: f32::from_be_bytes([payload[5], payload[6], payload[7], payload[8]]),
            }),
            0x02 if payload.len() >= 9 => Some(Self::Scroll {
                dx: f32::from_be_bytes([payload[1], payload[2], payload[3], payload[4]]),
                dy: f32::from_be_bytes([payload[5], payload[6], payload[7], payload[8]]),
            }),
            0x03 if payload.len() >= 3 => Some(Self::Button {
                button: payload[1],
                down: payload[2] != 0,
            }),
            0x04 if payload.len() >= 2 => Some(Self::Gesture { kind: payload[1] }),
            0x05 if payload.len() >= 3 => Some(Self::TextChar {
                utf16: u16::from_be_bytes([payload[1], payload[2]]),
            }),
            0x06 if payload.len() >= 4 => Some(Self::Key {
                vk: u16::from_be_bytes([payload[1], payload[2]]),
                down: payload[3] != 0,
            }),
            _ => None,
        }
    }
}

// Forward HID constants (PC -> Android daemon)
pub const MOUSE_ACTION_HOVER_MOVE: u8 = 0;
pub const MOUSE_ACTION_DOWN: u8 = 1;
pub const MOUSE_ACTION_MOVE: u8 = 2;
pub const MOUSE_ACTION_UP: u8 = 3;
pub const MOUSE_ACTION_SCROLL: u8 = 4;
pub const MOUSE_ACTION_HOVER_EXIT: u8 = 5;

pub const BTN_LEFT: u8 = 1;
pub const BTN_RIGHT: u8 = 2;
pub const BTN_MIDDLE: u8 = 4;
pub const BTN_BACK: u8 = 8;
pub const BTN_FORWARD: u8 = 16;

pub const META_SHIFT: u16 = 1;
pub const META_CTRL: u16 = 2;
pub const META_ALT: u16 = 4;
pub const META_META: u16 = 8;

pub fn encode_forward_mouse(
    action: u8,
    x: u16,
    y: u16,
    button_state: u8,
    action_button: u8,
    scroll_v: i16,
    scroll_h: i16,
    meta_state: u16,
    seq: u32,
) -> [u8; 18] {
    let mut buf = [0u8; 18];
    buf[0] = 0x03;
    buf[1] = action;
    buf[2..4].copy_from_slice(&x.to_be_bytes());
    buf[4..6].copy_from_slice(&y.to_be_bytes());
    buf[6] = button_state;
    buf[7] = action_button;
    buf[8..10].copy_from_slice(&scroll_v.to_be_bytes());
    buf[10..12].copy_from_slice(&scroll_h.to_be_bytes());
    buf[12..14].copy_from_slice(&meta_state.to_be_bytes());
    buf[14..18].copy_from_slice(&seq.to_be_bytes());
    buf
}

pub fn encode_forward_key(
    action: u8,
    android_keycode: u16,
    scan_code: u16,
    meta_state: u16,
    repeat_count: u16,
) -> [u8; 10] {
    let mut buf = [0u8; 10];
    buf[0] = 0x04;
    buf[1] = action;
    buf[2..4].copy_from_slice(&android_keycode.to_be_bytes());
    buf[4..6].copy_from_slice(&scan_code.to_be_bytes());
    buf[6..8].copy_from_slice(&meta_state.to_be_bytes());
    buf[8..10].copy_from_slice(&repeat_count.to_be_bytes());
    buf
}

pub fn vk_to_android_keycode(vk: u32) -> u16 {
    match vk {
        0x08 => 67,
        0x09 => 61,
        0x0D => 66,
        0x10 | 0xA0 => 59,
        0xA1 => 60,
        0x11 | 0xA2 => 113,
        0xA3 => 114,
        0x12 | 0xA4 => 57,
        0xA5 => 58,
        0x14 => 115,
        0x1B => 111,
        0x20 => 62,
        0x21 => 92,
        0x22 => 93,
        0x23 => 123,
        0x24 => 122,
        0x25 => 21,
        0x26 => 19,
        0x27 => 22,
        0x28 => 20,
        0x2D => 124,
        0x2E => 112,
        0x30..=0x39 => (7 + (vk - 0x30)) as u16,
        0x41..=0x5A => (29 + (vk - 0x41)) as u16,
        0x5B => 117,
        0x5C => 118,
        0x70..=0x7B => (131 + (vk - 0x70)) as u16,
        0xBA => 74,
        0xBB => 70,
        0xBC => 55,
        0xBD => 69,
        0xBE => 56,
        0xBF => 76,
        0xC0 => 68,
        0xDB => 71,
        0xDC => 73,
        0xDD => 72,
        0xDE => 75,
        0xAD => 164,
        0xAE => 25,
        0xAF => 24,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_udp_header_and_fec_recovery() {
        let h = UdpHeader {
            magic: UDP_MAGIC,
            stream_id: STREAM_VIDEO_NALU,
            flags: FLAG_KEYFRAME | FLAG_FEC_PARITY,
            seq_num: 99,
            pts_us: 1_234_567,
        };
        let mut raw = [0u8; UDP_HEADER_LEN];
        h.encode(&mut raw);
        assert_eq!(UdpHeader::decode(&raw), Some(h));

        let s0 = vec![10u8, 20, 30, 40];
        let s1 = vec![50u8, 60, 70, 80];
        let s2 = vec![90u8, 100, 110, 120];
        let parity = FecBlock::compute_parity(&[&s0, &s1, &s2]);

        let mut blk = FecBlock::new(1, 3, 4);
        blk.insert_data(0, s0.clone());
        // shard 1 lost!
        blk.insert_data(2, s2.clone());
        blk.insert_parity(parity);
        assert!(blk.try_recover());
        let assembled = blk.assemble().unwrap();
        assert_eq!(assembled, [s0, s1, s2].concat());
    }
}
