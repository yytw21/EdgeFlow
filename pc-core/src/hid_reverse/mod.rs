use crate::protocol::ReverseHidEvent;
use crate::win32::*;

const KEYEVENTF_UNICODE: DWORD = 0x0004;

pub struct SubPixelInjector {
    acc_x: f32,
    acc_y: f32,
    scroll_acc_x: f32,
    scroll_acc_y: f32,
}

impl SubPixelInjector {
    pub fn new() -> Self {
        Self {
            acc_x: 0.0,
            acc_y: 0.0,
            scroll_acc_x: 0.0,
            scroll_acc_y: 0.0,
        }
    }

    pub fn handle_event(&mut self, ev: ReverseHidEvent) {
        match ev {
            ReverseHidEvent::Move { dx, dy } => {
                self.acc_x += dx;
                self.acc_y += dy;
                let ix = self.acc_x.trunc() as i32;
                let iy = self.acc_y.trunc() as i32;
                self.acc_x -= ix as f32;
                self.acc_y -= iy as f32;
                if ix != 0 || iy != 0 {
                    send_mouse(ix, iy, 0, MOUSEEVENTF_MOVE);
                }
            }
            ReverseHidEvent::Scroll { dx, dy } => {
                self.scroll_acc_x += dx;
                self.scroll_acc_y += dy;
                let iy = self.scroll_acc_y.trunc() as i32;
                let ix = self.scroll_acc_x.trunc() as i32;
                self.scroll_acc_y -= iy as f32;
                self.scroll_acc_x -= ix as f32;
                if iy != 0 {
                    send_mouse(0, 0, iy as DWORD, MOUSEEVENTF_WHEEL);
                }
                if ix != 0 {
                    send_mouse(0, 0, ix as DWORD, MOUSEEVENTF_HWHEEL);
                }
            }
            ReverseHidEvent::Button { button, down } => {
                let flag = match (button, down) {
                    (1, true) => MOUSEEVENTF_LEFTDOWN,
                    (1, false) => MOUSEEVENTF_LEFTUP,
                    (2, true) => MOUSEEVENTF_RIGHTDOWN,
                    (2, false) => MOUSEEVENTF_RIGHTUP,
                    (3, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (3, false) => MOUSEEVENTF_MIDDLEUP,
                    _ => return,
                };
                send_mouse(0, 0, 0, flag);
            }
            ReverseHidEvent::Gesture { kind } => match kind {
                // 1: Ctrl + Win + Left (Previous Virtual Desktop)
                1 => send_combo(&[0x11, 0x5B, 0x25]),
                // 2: Ctrl + Win + Right (Next Virtual Desktop)
                2 => send_combo(&[0x11, 0x5B, 0x27]),
                // 3: Win + Tab (Task View)
                3 => send_combo(&[0x5B, 0x09]),
                _ => {}
            },
            ReverseHidEvent::TextChar { utf16 } => {
                send_unicode_char(utf16);
            }
        }
    }
}

fn send_mouse(dx: i32, dy: i32, mouse_data: DWORD, flags: DWORD) {
    let mut input = INPUT {
        r#type: INPUT_MOUSE,
        u: INPUT_UNION {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(1, &mut input, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_key(vk: WORD, up: bool) {
    let mut input = INPUT {
        r#type: INPUT_KEYBOARD,
        u: INPUT_UNION {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(1, &mut input, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_combo(vks: &[WORD]) {
    for &vk in vks {
        send_key(vk, false);
    }
    for &vk in vks.iter().rev() {
        send_key(vk, true);
    }
}

fn send_unicode_char(ch: u16) {
    let mut inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: ch,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            u: INPUT_UNION {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: ch,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        SendInput(2, inputs.as_mut_ptr(), std::mem::size_of::<INPUT>() as i32);
    }
}
