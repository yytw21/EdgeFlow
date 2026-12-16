pub const UDP_MAGIC: u16 = 0xEF20;
pub const UDP_HEADER_LEN: usize = 16;

pub const STREAM_HID_FORWARD: u8 = 0x01; // PC -> Phone
pub const STREAM_HID_REVERSE: u8 = 0x02; // Phone -> PC (Touchpad / AirMouse)
pub const STREAM_VIDEO_NALU: u8 = 0x03;  // Phone -> PC Camera2 H.264
pub const STREAM_AUDIO_PCM: u8 = 0x04;   // Phone -> PC Audio

pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_EOF: u8 = 0x02;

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

/// Reverse HID events sent from Phone (Touchpad / AirMouse) -> PC (Stream 0x02)
#[derive(Debug, Clone, Copy)]
pub enum ReverseHidEvent {
    Move { dx: f32, dy: f32 },
    Scroll { dx: f32, dy: f32 },
    Button { button: u8, down: bool },
    Gesture { kind: u8 }, // 1: SwitchDesktopLeft, 2: SwitchDesktopRight, 3: TaskView
    TextChar { utf16: u16 },
}

impl ReverseHidEvent {
    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.is_empty() {
            return None;
        }
        match payload[0] {
            0x01 if payload.len() >= 9 => {
                let dx = f32::from_be_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let dy = f32::from_be_bytes([payload[5], payload[6], payload[7], payload[8]]);
                Some(Self::Move { dx, dy })
            }
            0x02 if payload.len() >= 9 => {
                let dx = f32::from_be_bytes([payload[1], payload[2], payload[3], payload[4]]);
                let dy = f32::from_be_bytes([payload[5], payload[6], payload[7], payload[8]]);
                Some(Self::Scroll { dx, dy })
            }
            0x03 if payload.len() >= 3 => Some(Self::Button {
                button: payload[1],
                down: payload[2] != 0,
            }),
            0x04 if payload.len() >= 2 => Some(Self::Gesture { kind: payload[1] }),
            0x05 if payload.len() >= 3 => {
                let utf16 = u16::from_be_bytes([payload[1], payload[2]]);
                Some(Self::TextChar { utf16 })
            }
            _ => None,
        }
    }
}

// Forward HID constants (PC -> Phone, compatible with EdgeFlowDaemon)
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
    fn test_udp_header_roundtrip() {
        let h = UdpHeader {
            magic: UDP_MAGIC,
            stream_id: STREAM_VIDEO_NALU,
            flags: FLAG_KEYFRAME | FLAG_EOF,
            seq_num: 4242,
            pts_us: 123_456_789_012,
        };
        let mut buf = [0u8; UDP_HEADER_LEN];
        h.encode(&mut buf);
        let decoded = UdpHeader::decode(&buf).unwrap();
        assert_eq!(h, decoded);
    }
}
