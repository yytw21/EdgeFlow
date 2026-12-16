use std::io::Write;
use std::net::TcpStream;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, OnceLock};

use crate::protocol::{
    vk_to_android_keycode, write_key_event, write_mouse_event, BTN_BACK, BTN_FORWARD, BTN_LEFT,
    BTN_MIDDLE, BTN_RIGHT, META_ALT, META_CTRL, META_META, META_SHIFT, MOUSE_ACTION_DOWN,
    MOUSE_ACTION_HOVER_EXIT, MOUSE_ACTION_HOVER_MOVE, MOUSE_ACTION_MOVE, MOUSE_ACTION_SCROLL,
    MOUSE_ACTION_UP,
};
use crate::topology::{ActiveScreen, TopologyStateMachine, TopologyTransition};
use crate::win32::*;

pub struct DeviceConn {
    pub stream: TcpStream,
    pub seq: u32,
}

pub struct HookContext {
    pub topology: TopologyStateMachine,
    pub left_conn: Option<DeviceConn>,
    pub right_conn: Option<DeviceConn>,
    pub last_pc_x: i32,
    pub last_pc_y: i32,
    pub has_last_pc: bool,
    pub button_state: u8,
    pub mod_shift: bool,
    pub mod_ctrl: bool,
    pub mod_alt: bool,
    pub mod_meta: bool,
}

impl HookContext {
    fn meta_mask(&self) -> u16 {
        let mut m = 0;
        if self.mod_shift { m |= META_SHIFT; }
        if self.mod_ctrl { m |= META_CTRL; }
        if self.mod_alt { m |= META_ALT; }
        if self.mod_meta { m |= META_META; }
        m
    }

    fn conn_mut(&mut self, target: ActiveScreen) -> Option<&mut DeviceConn> {
        match target {
            ActiveScreen::LeftPhone => self.left_conn.as_mut(),
            ActiveScreen::RightPhone => self.right_conn.as_mut(),
            ActiveScreen::Pc => None,
        }
    }
}

static HOOK_CTX: OnceLock<Arc<Mutex<HookContext>>> = OnceLock::new();

pub fn init_hook_context(ctx: Arc<Mutex<HookContext>>) {
    let _ = HOOK_CTX.set(ctx);
}

unsafe extern "system" fn low_level_mouse_proc(code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    if code < HC_ACTION {
        return CallNextHookEx(null_mut(), code, w_param, l_param);
    }

    let ms = &*(l_param as *const MSLLHOOKSTRUCT);
    if (ms.flags & LLMHF_INJECTED) != 0 {
        return CallNextHookEx(null_mut(), code, w_param, l_param);
    }

    let Some(ctx_arc) = HOOK_CTX.get() else {
        return CallNextHookEx(null_mut(), code, w_param, l_param);
    };

    let msg = w_param as UINT;
    let mut suppress = false;
    let mut warp_cursor: Option<(i32, i32)> = None;

    if let Ok(mut ctx) = ctx_arc.try_lock() {
        match msg {
            WM_MOUSEMOVE => {
                let active_before = ctx.topology.active;
                let (dx, dy) = if active_before == ActiveScreen::Pc {
                    let d = if ctx.has_last_pc {
                        (ms.pt.x - ctx.last_pc_x, ms.pt.y - ctx.last_pc_y)
                    } else {
                        (0, 0)
                    };
                    ctx.last_pc_x = ms.pt.x;
                    ctx.last_pc_y = ms.pt.y;
                    ctx.has_last_pc = true;
                    d
                } else {
                    let (ax, ay) = ctx.topology.anchor_point();
                    (ms.pt.x - ax, ms.pt.y - ay)
                };

                let transition = ctx.topology.on_mouse_move(ms.pt.x, ms.pt.y, dx, dy);
                match transition {
                    TopologyTransition::None => {}
                    TopologyTransition::EnteredPhone {
                        target,
                        phone_x,
                        phone_y,
                        anchor_x,
                        anchor_y,
                    } => {
                        println!("[EdgeFlow] Crossed edge -> {} at ({}, {})", target.label(), phone_x, phone_y);
                        ctx.button_state = 0;
                        let meta = ctx.meta_mask();
                        if let Some(conn) = ctx.conn_mut(target) {
                            conn.seq = conn.seq.wrapping_add(1);
                            let seq = conn.seq;
                            let _ = write_mouse_event(
                                &mut conn.stream,
                                MOUSE_ACTION_HOVER_MOVE,
                                phone_x.clamp(0, 65535) as u16,
                                phone_y.clamp(0, 65535) as u16,
                                0, 0, 0, 0, meta, seq,
                            );
                            let _ = conn.stream.flush();
                        }
                        warp_cursor = Some((anchor_x, anchor_y));
                        suppress = true;
                    }
                    TopologyTransition::ReturnedToPc { from, pc_x, pc_y } => {
                        println!("[EdgeFlow] Crossed edge <- {} back to PC ({}, {})", from.label(), pc_x, pc_y);
                        let meta = ctx.meta_mask();
                        if let Some(conn) = ctx.conn_mut(from) {
                            conn.seq = conn.seq.wrapping_add(1);
                            let seq = conn.seq;
                            let _ = write_mouse_event(
                                &mut conn.stream,
                                MOUSE_ACTION_HOVER_EXIT,
                                0, 0, 0, 0, 0, 0, meta, seq,
                            );
                            let _ = conn.stream.flush();
                        }
                        ctx.button_state = 0;
                        ctx.last_pc_x = pc_x;
                        ctx.last_pc_y = pc_y;
                        warp_cursor = Some((pc_x, pc_y));
                        suppress = true;
                    }
                    TopologyTransition::MovedOnPhone {
                        target,
                        phone_x,
                        phone_y,
                    } => {
                        let btn_state = ctx.button_state;
                        let meta = ctx.meta_mask();
                        let action = if btn_state != 0 {
                            MOUSE_ACTION_MOVE
                        } else {
                            MOUSE_ACTION_HOVER_MOVE
                        };
                        if let Some(conn) = ctx.conn_mut(target) {
                            conn.seq = conn.seq.wrapping_add(1);
                            let seq = conn.seq;
                            let _ = write_mouse_event(
                                &mut conn.stream,
                                action,
                                phone_x.clamp(0, 65535) as u16,
                                phone_y.clamp(0, 65535) as u16,
                                btn_state, 0, 0, 0, meta, seq,
                            );
                            let _ = conn.stream.flush();
                        }
                        let (ax, ay) = ctx.topology.anchor_point();
                        warp_cursor = Some((ax, ay));
                        suppress = true;
                    }
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let target = ctx.topology.active;
                if target != ActiveScreen::Pc {
                    let (is_down, btn_bit) = match msg {
                        WM_LBUTTONDOWN => (true, BTN_LEFT),
                        WM_LBUTTONUP => (false, BTN_LEFT),
                        WM_RBUTTONDOWN => (true, BTN_RIGHT),
                        WM_RBUTTONUP => (false, BTN_RIGHT),
                        WM_MBUTTONDOWN => (true, BTN_MIDDLE),
                        WM_MBUTTONUP => (false, BTN_MIDDLE),
                        WM_XBUTTONDOWN => {
                            let xb = (ms.mouseData >> 16) & 0xFFFF;
                            (true, if xb == 1 { BTN_BACK } else { BTN_FORWARD })
                        }
                        WM_XBUTTONUP => {
                            let xb = (ms.mouseData >> 16) & 0xFFFF;
                            (false, if xb == 1 { BTN_BACK } else { BTN_FORWARD })
                        }
                        _ => (false, 0),
                    };
                    if is_down {
                        ctx.button_state |= btn_bit;
                    } else {
                        ctx.button_state &= !btn_bit;
                    }
                    let px = ctx.topology.vx.clamp(0.0, 65535.0) as u16;
                    let py = ctx.topology.vy.clamp(0.0, 65535.0) as u16;
                    let btn_state = ctx.button_state;
                    let meta = ctx.meta_mask();
                    let action = if is_down { MOUSE_ACTION_DOWN } else { MOUSE_ACTION_UP };
                    if let Some(conn) = ctx.conn_mut(target) {
                        conn.seq = conn.seq.wrapping_add(1);
                        let seq = conn.seq;
                        let _ = write_mouse_event(
                            &mut conn.stream,
                            action, px, py, btn_state, btn_bit, 0, 0, meta, seq,
                        );
                        let _ = conn.stream.flush();
                    }
                    suppress = true;
                }
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let target = ctx.topology.active;
                if target != ActiveScreen::Pc {
                    let delta = ((ms.mouseData >> 16) & 0xFFFF) as i16;
                    let (sv, sh) = if msg == WM_MOUSEWHEEL {
                        (delta, 0)
                    } else {
                        (0, delta)
                    };
                    let px = ctx.topology.vx.clamp(0.0, 65535.0) as u16;
                    let py = ctx.topology.vy.clamp(0.0, 65535.0) as u16;
                    let btn_state = ctx.button_state;
                    let meta = ctx.meta_mask();
                    if let Some(conn) = ctx.conn_mut(target) {
                        conn.seq = conn.seq.wrapping_add(1);
                        let seq = conn.seq;
                        let _ = write_mouse_event(
                            &mut conn.stream,
                            MOUSE_ACTION_SCROLL, px, py, btn_state, 0, sv, sh, meta, seq,
                        );
                        let _ = conn.stream.flush();
                    }
                    suppress = true;
                }
            }
            _ => {}
        }
    }

    if let Some((wx, wy)) = warp_cursor {
        SetCursorPos(wx, wy);
    }

    if suppress {
        1
    } else {
        CallNextHookEx(null_mut(), code, w_param, l_param)
    }
}

unsafe extern "system" fn low_level_keyboard_proc(code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    if code < HC_ACTION {
        return CallNextHookEx(null_mut(), code, w_param, l_param);
    }

    let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
    let is_up = (kb.flags & LLKHF_UP) != 0
        || w_param as UINT == WM_KEYUP
        || w_param as UINT == WM_SYSKEYUP;

    let Some(ctx_arc) = HOOK_CTX.get() else {
        return CallNextHookEx(null_mut(), code, w_param, l_param);
    };

    let mut suppress = false;
    let mut warp_cursor: Option<(i32, i32)> = None;

    if let Ok(mut ctx) = ctx_arc.try_lock() {
        // Track modifier state regardless of active screen
        match kb.vkCode {
            0x10 | 0xA0 | 0xA1 => ctx.mod_shift = !is_up,
            0x11 | 0xA2 | 0xA3 => ctx.mod_ctrl = !is_up,
            0x12 | 0xA4 | 0xA5 => ctx.mod_alt = !is_up,
            0x5B | 0x5C => ctx.mod_meta = !is_up,
            _ => {}
        }

        // Emergency return to PC: Ctrl + Alt + Home (0x24) or Pause (0x13)
        let is_emergency = (!is_up && kb.vkCode == 0x24 && ctx.mod_ctrl && ctx.mod_alt)
            || (!is_up && kb.vkCode == 0x13);

        if is_emergency && ctx.topology.active != ActiveScreen::Pc {
            if let Some(TopologyTransition::ReturnedToPc { from, pc_x, pc_y }) =
                ctx.topology.force_return_to_pc()
            {
                println!("[EdgeFlow] Emergency hotkey -> returned from {} to PC", from.label());
                let meta = ctx.meta_mask();
                if let Some(conn) = ctx.conn_mut(from) {
                    conn.seq = conn.seq.wrapping_add(1);
                    let seq = conn.seq;
                    let _ = write_mouse_event(
                        &mut conn.stream,
                        MOUSE_ACTION_HOVER_EXIT,
                        0, 0, 0, 0, 0, 0, meta, seq,
                    );
                    let _ = conn.stream.flush();
                }
                ctx.button_state = 0;
                ctx.last_pc_x = pc_x;
                ctx.last_pc_y = pc_y;
                warp_cursor = Some((pc_x, pc_y));
                suppress = true;
            }
        } else if ctx.topology.active != ActiveScreen::Pc {
            let target = ctx.topology.active;
            let android_kc = vk_to_android_keycode(kb.vkCode);
            if android_kc > 0 {
                let meta = ctx.meta_mask();
                let action = if is_up { 1 } else { 0 };
                if let Some(conn) = ctx.conn_mut(target) {
                    let _ = write_key_event(
                        &mut conn.stream,
                        action,
                        android_kc,
                        kb.scanCode as u16,
                        meta,
                        0,
                    );
                    let _ = conn.stream.flush();
                }
            }
            suppress = true;
        }
    }

    if let Some((wx, wy)) = warp_cursor {
        SetCursorPos(wx, wy);
    }

    if suppress {
        1
    } else {
        CallNextHookEx(null_mut(), code, w_param, l_param)
    }
}

pub fn run_hook_loop() {
    unsafe {
        timeBeginPeriod(1);
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);

        let hmod = GetModuleHandleW(null_mut());
        let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, low_level_mouse_proc, hmod, 0);
        let kbd_hook = SetWindowsHookExW(WH_KEYBOARD_LL, low_level_keyboard_proc, hmod, 0);

        if mouse_hook.is_null() || kbd_hook.is_null() {
            eprintln!(
                "[EdgeFlow] Failed to install hooks! err={}",
                GetLastError()
            );
            return;
        }

        println!("[EdgeFlow] WH_MOUSE_LL + WH_KEYBOARD_LL hooks active (TIME_CRITICAL).");
        println!("[EdgeFlow] Move cursor to LEFT screen edge -> OPPO | RIGHT screen edge -> Xiaomi");
        println!("[EdgeFlow] Emergency return hotkey: Ctrl+Alt+Home or Pause");

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        UnhookWindowsHookEx(mouse_hook);
        UnhookWindowsHookEx(kbd_hook);
        timeEndPeriod(1);
    }
}
