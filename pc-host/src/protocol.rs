use std::io::{Read, Result, Write};

pub const PROTOCOL_VERSION: u32 = 1;

pub const MSG_HELLO_REQ: u8 = 0x01;
pub const MSG_PING: u8 = 0x02;
pub const MSG_MOUSE_EVENT: u8 = 0x03;
pub const MSG_KEY_EVENT: u8 = 0x04;
pub const MSG_CLIPBOARD_SYNC: u8 = 0x05;
pub const MSG_AUDIO_CTRL: u8 = 0x06;

pub const MSG_HELLO_ACK: u8 = 0x81;
pub const MSG_PONG: u8 = 0x82;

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

#[derive(Debug, Clone, Copy)]
pub struct HelloAck {
    pub width: u32,
    pub height: u32,
    pub dpi: u16,
    pub sdk_int: u8,
    pub audio_ok: bool,
}

pub fn write_hello_req<W: Write>(w: &mut W) -> Result<()> {
    let mut buf = [0u8; 5];
    buf[0] = MSG_HELLO_REQ;
    buf[1..5].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    w.write_all(&buf)?;
    w.flush()
}

pub fn read_hello_ack<R: Read>(r: &mut R) -> Result<HelloAck> {
    let mut buf = [0u8; 13];
    r.read_exact(&mut buf)?;
    if buf[0] != MSG_HELLO_ACK {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Expected HELLO_ACK (0x81), got 0x{:02x}", buf[0]),
        ));
    }
    Ok(HelloAck {
        width: u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]),
        height: u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]),
        dpi: u16::from_be_bytes([buf[9], buf[10]]),
        sdk_int: buf[11],
        audio_ok: buf[12] != 0,
    })
}

pub fn write_ping<W: Write>(w: &mut W, ts_ns: u64) -> Result<()> {
    let mut buf = [0u8; 9];
    buf[0] = MSG_PING;
    buf[1..9].copy_from_slice(&ts_ns.to_be_bytes());
    w.write_all(&buf)?;
    w.flush()
}

pub fn write_mouse_event<W: Write>(
    w: &mut W,
    action: u8,
    x: u16,
    y: u16,
    button_state: u8,
    action_button: u8,
    scroll_v: i16,
    scroll_h: i16,
    meta_state: u16,
    seq: u32,
) -> Result<()> {
    let mut buf = [0u8; 18];
    buf[0] = MSG_MOUSE_EVENT;
    buf[1] = action;
    buf[2..4].copy_from_slice(&x.to_be_bytes());
    buf[4..6].copy_from_slice(&y.to_be_bytes());
    buf[6] = button_state;
    buf[7] = action_button;
    buf[8..10].copy_from_slice(&scroll_v.to_be_bytes());
    buf[10..12].copy_from_slice(&scroll_h.to_be_bytes());
    buf[12..14].copy_from_slice(&meta_state.to_be_bytes());
    buf[14..18].copy_from_slice(&seq.to_be_bytes());
    w.write_all(&buf)
}

pub fn write_key_event<W: Write>(
    w: &mut W,
    action: u8,
    android_keycode: u16,
    scan_code: u16,
    meta_state: u16,
    repeat_count: u16,
) -> Result<()> {
    let mut buf = [0u8; 10];
    buf[0] = MSG_KEY_EVENT;
    buf[1] = action;
    buf[2..4].copy_from_slice(&android_keycode.to_be_bytes());
    buf[4..6].copy_from_slice(&scan_code.to_be_bytes());
    buf[6..8].copy_from_slice(&meta_state.to_be_bytes());
    buf[8..10].copy_from_slice(&repeat_count.to_be_bytes());
    w.write_all(&buf)
}

pub fn write_audio_ctrl<W: Write>(w: &mut W, enable: bool) -> Result<()> {
    let buf = [MSG_AUDIO_CTRL, if enable { 1 } else { 0 }];
    w.write_all(&buf)?;
    w.flush()
}

/// Maps Windows Virtual-Key codes (VK_*) to Android KeyEvent.KEYCODE_* constants.
pub fn vk_to_android_keycode(vk: u32) -> u16 {
    match vk {
        0x08 => 67,  // VK_BACK -> KEYCODE_DEL
        0x09 => 61,  // VK_TAB -> KEYCODE_TAB
        0x0D => 66,  // VK_RETURN -> KEYCODE_ENTER
        0x10 | 0xA0 => 59, // VK_SHIFT / LSHIFT -> KEYCODE_SHIFT_LEFT
        0xA1 => 60,  // VK_RSHIFT -> KEYCODE_SHIFT_RIGHT
        0x11 | 0xA2 => 113, // VK_CONTROL / LCONTROL -> KEYCODE_CTRL_LEFT
        0xA3 => 114, // VK_RCONTROL -> KEYCODE_CTRL_RIGHT
        0x12 | 0xA4 => 57, // VK_MENU / LMENU -> KEYCODE_ALT_LEFT
        0xA5 => 58,  // VK_RMENU -> KEYCODE_ALT_RIGHT
        0x14 => 115, // VK_CAPITAL -> KEYCODE_CAPS_LOCK
        0x1B => 111, // VK_ESCAPE -> KEYCODE_ESCAPE
        0x20 => 62,  // VK_SPACE -> KEYCODE_SPACE
        0x21 => 92,  // VK_PRIOR (PgUp) -> KEYCODE_PAGE_UP
        0x22 => 93,  // VK_NEXT (PgDn) -> KEYCODE_PAGE_DOWN
        0x23 => 123, // VK_END -> KEYCODE_MOVE_END
        0x24 => 122, // VK_HOME -> KEYCODE_MOVE_HOME
        0x25 => 21,  // VK_LEFT -> KEYCODE_DPAD_LEFT
        0x26 => 19,  // VK_UP -> KEYCODE_DPAD_UP
        0x27 => 22,  // VK_RIGHT -> KEYCODE_DPAD_RIGHT
        0x28 => 20,  // VK_DOWN -> KEYCODE_DPAD_DOWN
        0x2D => 124, // VK_INSERT -> KEYCODE_INSERT
        0x2E => 112, // VK_DELETE -> KEYCODE_FORWARD_DEL
        0x30..=0x39 => (7 + (vk - 0x30)) as u16,  // '0'..'9' -> KEYCODE_0..KEYCODE_9 (7..16)
        0x41..=0x5A => (29 + (vk - 0x41)) as u16, // 'A'..'Z' -> KEYCODE_A..KEYCODE_Z (29..54)
        0x5B => 117, // VK_LWIN -> KEYCODE_META_LEFT
        0x5C => 118, // VK_RWIN -> KEYCODE_META_RIGHT
        0x60..=0x69 => (144 + (vk - 0x60)) as u16, // NUMPAD 0..9
        0x6A => 155, // NUMPAD *
        0x6B => 157, // NUMPAD +
        0x6D => 156, // NUMPAD -
        0x6E => 158, // NUMPAD .
        0x6F => 154, // NUMPAD /
        0x70..=0x7B => (131 + (vk - 0x70)) as u16, // F1..F12
        0xBA => 74,  // VK_OEM_1 (;) -> KEYCODE_SEMICOLON
        0xBB => 70,  // VK_OEM_PLUS (=) -> KEYCODE_EQUALS
        0xBC => 55,  // VK_OEM_COMMA (,) -> KEYCODE_COMMA
        0xBD => 69,  // VK_OEM_MINUS (-) -> KEYCODE_MINUS
        0xBE => 56,  // VK_OEM_PERIOD (.) -> KEYCODE_PERIOD
        0xBF => 76,  // VK_OEM_2 (/) -> KEYCODE_SLASH
        0xC0 => 68,  // VK_OEM_3 (`) -> KEYCODE_GRAVE
        0xDB => 71,  // VK_OEM_4 ([) -> KEYCODE_LEFT_BRACKET
        0xDC => 73,  // VK_OEM_5 (\) -> KEYCODE_BACKSLASH
        0xDD => 72,  // VK_OEM_6 (]) -> KEYCODE_RIGHT_BRACKET
        0xDE => 75,  // VK_OEM_7 (') -> KEYCODE_APOSTROPHE
        0xAD => 164, // VK_VOLUME_MUTE
        0xAE => 25,  // VK_VOLUME_DOWN
        0xAF => 24,  // VK_VOLUME_UP
        0xB0 => 87,  // VK_MEDIA_NEXT_TRACK
        0xB1 => 88,  // VK_MEDIA_PREV_TRACK
        0xB3 => 85,  // VK_MEDIA_PLAY_PAUSE
        _ => 0,
    }
}
