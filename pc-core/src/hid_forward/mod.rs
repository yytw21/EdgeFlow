use std::io::Write;
use std::net::TcpStream;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::*;
use crate::win32::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveScreen {
    Pc,
    LeftPhone,
    RightPhone,
}

impl ActiveScreen {
    pub fn label(self) -> &'static str {
        match self {
            ActiveScreen::Pc => "PC",
            ActiveScreen::LeftPhone => "LEFT_PHONE (Xiaomi/OPPO)",
            ActiveScreen::RightPhone => "RIGHT_PHONE (OPPO/Xiaomi)",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PhoneDisplay {
    pub connected: bool,
    pub width: i32,
    pub height: i32,
}

impl Default for PhoneDisplay {
    fn default() -> Self {
        Self {
            connected: false,
            width: 1080,
            height: 2400,
        }
    }
}

#[derive(Debug, Clone)]
pub enum TopologyTransition {
    None,
    EnteredPhone {
        target: ActiveScreen,
        phone_x: i32,
        phone_y: i32,
        anchor_x: i32,
        anchor_y: i32,
    },
    ReturnedToPc {
        from: ActiveScreen,
        pc_x: i32,
        pc_y: i32,
    },
    MovedOnPhone {
        target: ActiveScreen,
        phone_x: i32,
        phone_y: i32,
    },
}

/// EdgeFlow 2.0 Topology State Machine with 45px push-pressure anti-accidental-trigger
pub struct TopologyStateMachine {
    pub active: ActiveScreen,
    pub pc_rect: VirtualScreenRect,
    pub left_phone: PhoneDisplay,
    pub right_phone: PhoneDisplay,
    pub vx: f64,
    pub vy: f64,
    pub sensitivity: f64,
    pub push_threshold_px: f64,
    pub push_accum: f64,
    pub edge_resistance: f64,
    pub cooldown: Duration,
    pub last_switch: Instant,
}

impl TopologyStateMachine {
    pub fn new(pc_rect: VirtualScreenRect) -> Self {
        Self {
            active: ActiveScreen::Pc,
            pc_rect,
            left_phone: PhoneDisplay::default(),
            right_phone: PhoneDisplay::default(),
            vx: 0.0,
            vy: 0.0,
            sensitivity: 1.0,
            push_threshold_px: 45.0,
            push_accum: 0.0,
            edge_resistance: 8.0,
            cooldown: Duration::from_millis(160),
            last_switch: Instant::now() - Duration::from_secs(1),
        }
    }

    pub fn anchor_point(&self) -> (i32, i32) {
        (
            self.pc_rect.left + self.pc_rect.width / 2,
            self.pc_rect.top + self.pc_rect.height / 2,
        )
    }

    fn map_y_pc_to_phone(&self, pc_y: i32, phone_h: i32) -> f64 {
        let ratio = ((pc_y - self.pc_rect.top) as f64 / self.pc_rect.height.max(1) as f64)
            .clamp(0.0, 1.0);
        ratio * (phone_h - 1).max(1) as f64
    }

    fn map_y_phone_to_pc(&self, phone_y: f64, phone_h: i32) -> i32 {
        let ratio = (phone_y / (phone_h - 1).max(1) as f64).clamp(0.0, 1.0);
        self.pc_rect.top + (ratio * (self.pc_rect.height - 1).max(1) as f64) as i32
    }

    pub fn on_mouse_move(&mut self, abs_x: i32, abs_y: i32, dx: i32, dy: i32) -> TopologyTransition {
        let now = Instant::now();
        let can_switch = now.duration_since(self.last_switch) >= self.cooldown;

        match self.active {
            ActiveScreen::Pc => {
                if !can_switch {
                    return TopologyTransition::None;
                }
                if self.left_phone.connected && abs_x <= self.pc_rect.left + 1 && dx < 0 {
                    self.push_accum += (-dx) as f64;
                    if self.push_accum >= self.push_threshold_px {
                        self.push_accum = 0.0;
                        let py = self.map_y_pc_to_phone(abs_y, self.left_phone.height);
                        let px = (self.left_phone.width - 2).max(0) as f64;
                        self.active = ActiveScreen::LeftPhone;
                        self.vx = px;
                        self.vy = py;
                        self.last_switch = now;
                        let (ax, ay) = self.anchor_point();
                        return TopologyTransition::EnteredPhone {
                            target: ActiveScreen::LeftPhone,
                            phone_x: px as i32,
                            phone_y: py as i32,
                            anchor_x: ax,
                            anchor_y: ay,
                        };
                    }
                    return TopologyTransition::None;
                }
                if self.right_phone.connected && abs_x >= self.pc_rect.right() - 2 && dx > 0 {
                    self.push_accum += dx as f64;
                    if self.push_accum >= self.push_threshold_px {
                        self.push_accum = 0.0;
                        let py = self.map_y_pc_to_phone(abs_y, self.right_phone.height);
                        let px = 1.0;
                        self.active = ActiveScreen::RightPhone;
                        self.vx = px;
                        self.vy = py;
                        self.last_switch = now;
                        let (ax, ay) = self.anchor_point();
                        return TopologyTransition::EnteredPhone {
                            target: ActiveScreen::RightPhone,
                            phone_x: px as i32,
                            phone_y: py as i32,
                            anchor_x: ax,
                            anchor_y: ay,
                        };
                    }
                    return TopologyTransition::None;
                }
                self.push_accum = 0.0;
                TopologyTransition::None
            }
            ActiveScreen::LeftPhone => {
                self.vx += dx as f64 * self.sensitivity;
                self.vy = (self.vy + dy as f64 * self.sensitivity)
                    .clamp(0.0, (self.left_phone.height - 1).max(0) as f64);
                if can_switch && self.vx >= (self.left_phone.width as f64 + self.edge_resistance) {
                    let pc_y = self.map_y_phone_to_pc(self.vy, self.left_phone.height);
                    self.active = ActiveScreen::Pc;
                    self.last_switch = now;
                    return TopologyTransition::ReturnedToPc {
                        from: ActiveScreen::LeftPhone,
                        pc_x: self.pc_rect.left + 10,
                        pc_y,
                    };
                }
                self.vx = self.vx.clamp(0.0, (self.left_phone.width - 1).max(0) as f64);
                TopologyTransition::MovedOnPhone {
                    target: ActiveScreen::LeftPhone,
                    phone_x: self.vx as i32,
                    phone_y: self.vy as i32,
                }
            }
            ActiveScreen::RightPhone => {
                self.vx += dx as f64 * self.sensitivity;
                self.vy = (self.vy + dy as f64 * self.sensitivity)
                    .clamp(0.0, (self.right_phone.height - 1).max(0) as f64);
                if can_switch && self.vx <= -self.edge_resistance {
                    let pc_y = self.map_y_phone_to_pc(self.vy, self.right_phone.height);
                    self.active = ActiveScreen::Pc;
                    self.last_switch = now;
                    return TopologyTransition::ReturnedToPc {
                        from: ActiveScreen::RightPhone,
                        pc_x: self.pc_rect.right() - 12,
                        pc_y,
                    };
                }
                self.vx = self.vx.clamp(0.0, (self.right_phone.width - 1).max(0) as f64);
                TopologyTransition::MovedOnPhone {
                    target: ActiveScreen::RightPhone,
                    phone_x: self.vx as i32,
                    phone_y: self.vy as i32,
                }
            }
        }
    }

    pub fn force_return_to_pc(&mut self) -> Option<TopologyTransition> {
        if self.active == ActiveScreen::Pc {
            return None;
        }
        let from = self.active;
        self.active = ActiveScreen::Pc;
        self.push_accum = 0.0;
        self.last_switch = Instant::now();
        let (ax, ay) = self.anchor_point();
        Some(TopologyTransition::ReturnedToPc {
            from,
            pc_x: ax,
            pc_y: ay,
        })
    }
}

pub struct DeviceConn {
    tx: SyncSender<Vec<u8>>,
    alive: Arc<AtomicBool>,
    pub seq: u32,
}

impl DeviceConn {
    /// Wraps a TcpStream in a non-blocking bounded channel + background writer thread.
    /// Guarantees WH_MOUSE_LL / WH_KEYBOARD_LL NEVER block on network I/O, and auto-unlocks PC on disconnect.
    pub fn from_stream(mut stream: TcpStream, target: ActiveScreen) -> Self {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(256);
        let alive = Arc::new(AtomicBool::new(true));
        let alive_bg = alive.clone();

        thread::spawn(move || {
            while let Ok(pkt) = rx.recv() {
                if stream.write_all(&pkt).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            alive_bg.store(false, Ordering::Release);
            // Failsafe: if this phone was active, immediately return control to PC!
            if let Some(ctx_arc) = HOOK_CTX.get() {
                if let Ok(mut ctx) = ctx_arc.lock() {
                    match target {
                        ActiveScreen::LeftPhone => ctx.topology.left_phone.connected = false,
                        ActiveScreen::RightPhone => ctx.topology.right_phone.connected = false,
                        ActiveScreen::Pc => {}
                    }
                    if ctx.topology.active == target {
                        ctx.topology.force_return_to_pc();
                        ctx.button_state = 0;
                        ctx.has_last_pc = false;
                    }
                }
            }
        });

        Self { tx, alive, seq: 0 }
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn send_nonblocking(&mut self, pkt: &[u8]) {
        let _ = self.tx.try_send(pkt.to_vec());
    }
}

pub struct HookContext {
    pub enabled: bool,
    pub topology: TopologyStateMachine,
    pub left_conn: Option<DeviceConn>,
    pub right_conn: Option<DeviceConn>,
    pub last_pc_x: i32,
    pub last_pc_y: i32,
    pub has_last_pc: bool,
    pub anchor_x: i32,
    pub anchor_y: i32,
    pub button_state: u8,
    pub mod_shift: bool,
    pub mod_ctrl: bool,
    pub mod_alt: bool,
    pub mod_meta: bool,
    pub last_esc_time: Option<Instant>,
}

impl HookContext {
    pub fn new(topology: TopologyStateMachine) -> Self {
        let (ax, ay) = topology.anchor_point();
        Self {
            enabled: true,
            topology,
            left_conn: None,
            right_conn: None,
            last_pc_x: 0,
            last_pc_y: 0,
            has_last_pc: false,
            anchor_x: ax,
            anchor_y: ay,
            button_state: 0,
            mod_shift: false,
            mod_ctrl: false,
            mod_alt: false,
            mod_meta: false,
            last_esc_time: None,
        }
    }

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
            ActiveScreen::LeftPhone => self.left_conn.as_mut().filter(|c| c.is_alive()),
            ActiveScreen::RightPhone => self.right_conn.as_mut().filter(|c| c.is_alive()),
            ActiveScreen::Pc => None,
        }
    }

    fn ensure_active_alive(&mut self) -> bool {
        if self.topology.active == ActiveScreen::Pc {
            return true;
        }
        let target = self.topology.active;
        let ok = match target {
            ActiveScreen::LeftPhone => self.left_conn.as_ref().map(|c| c.is_alive()).unwrap_or(false),
            ActiveScreen::RightPhone => self.right_conn.as_ref().map(|c| c.is_alive()).unwrap_or(false),
            ActiveScreen::Pc => true,
        };
        if !ok {
            self.topology.force_return_to_pc();
            self.button_state = 0;
            self.has_last_pc = false;
            return false;
        }
        true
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
    let mut update_anchor = false;

    if let Ok(mut ctx) = ctx_arc.try_lock() {
        // Failsafe: if active phone disconnected, immediately unlock PC!
        if !ctx.ensure_active_alive() {
            return CallNextHookEx(null_mut(), code, w_param, l_param);
        }

        match msg {
            WM_MOUSEMOVE => {
                let active_before = ctx.topology.active;
                if active_before == ActiveScreen::Pc && !ctx.enabled {
                    ctx.last_pc_x = ms.pt.x;
                    ctx.last_pc_y = ms.pt.y;
                    ctx.has_last_pc = true;
                    return CallNextHookEx(null_mut(), code, w_param, l_param);
                }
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
                    let raw_dx = ms.pt.x - ctx.anchor_x;
                    let raw_dy = ms.pt.y - ctx.anchor_y;
                    // Guard against DPI/warp spikes so virtual cursor can never get jammed
                    (raw_dx.clamp(-120, 120), raw_dy.clamp(-120, 120))
                };

                match ctx.topology.on_mouse_move(ms.pt.x, ms.pt.y, dx, dy) {
                    TopologyTransition::None => {}
                    TopologyTransition::EnteredPhone {
                        target,
                        phone_x,
                        phone_y,
                        anchor_x,
                        anchor_y,
                    } => {
                        ctx.button_state = 0;
                        let meta = ctx.meta_mask();
                        if let Some(conn) = ctx.conn_mut(target) {
                            conn.seq = conn.seq.wrapping_add(1);
                            let pkt = encode_forward_mouse(
                                MOUSE_ACTION_HOVER_MOVE,
                                phone_x.clamp(0, 65535) as u16,
                                phone_y.clamp(0, 65535) as u16,
                                0, 0, 0, 0, meta, conn.seq,
                            );
                            conn.send_nonblocking(&pkt);
                        }
                        warp_cursor = Some((anchor_x, anchor_y));
                        update_anchor = true;
                        suppress = true;
                    }
                    TopologyTransition::ReturnedToPc { from, pc_x, pc_y } => {
                        let meta = ctx.meta_mask();
                        if let Some(conn) = ctx.conn_mut(from) {
                            conn.seq = conn.seq.wrapping_add(1);
                            let pkt = encode_forward_mouse(
                                MOUSE_ACTION_HOVER_EXIT, 0, 0, 0, 0, 0, 0, meta, conn.seq,
                            );
                            conn.send_nonblocking(&pkt);
                        }
                        ctx.button_state = 0;
                        ctx.has_last_pc = false;
                        warp_cursor = Some((pc_x, pc_y));
                        suppress = true;
                    }
                    TopologyTransition::MovedOnPhone { target, phone_x, phone_y } => {
                        let btn = ctx.button_state;
                        let meta = ctx.meta_mask();
                        let act = if btn != 0 { MOUSE_ACTION_MOVE } else { MOUSE_ACTION_HOVER_MOVE };
                        if let Some(conn) = ctx.conn_mut(target) {
                            conn.seq = conn.seq.wrapping_add(1);
                            let pkt = encode_forward_mouse(
                                act,
                                phone_x.clamp(0, 65535) as u16,
                                phone_y.clamp(0, 65535) as u16,
                                btn, 0, 0, 0, meta, conn.seq,
                            );
                            conn.send_nonblocking(&pkt);
                        }
                        warp_cursor = Some((ctx.anchor_x, ctx.anchor_y));
                        suppress = true;
                    }
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let target = ctx.topology.active;
                if target != ActiveScreen::Pc {
                    let (down, bit) = match msg {
                        WM_LBUTTONDOWN => (true, BTN_LEFT),
                        WM_LBUTTONUP => (false, BTN_LEFT),
                        WM_RBUTTONDOWN => (true, BTN_RIGHT),
                        WM_RBUTTONUP => (false, BTN_RIGHT),
                        WM_MBUTTONDOWN => (true, BTN_MIDDLE),
                        WM_MBUTTONUP => (false, BTN_MIDDLE),
                        WM_XBUTTONDOWN => (true, if ((ms.mouseData >> 16) & 0xFFFF) == 1 { BTN_BACK } else { BTN_FORWARD }),
                        WM_XBUTTONUP => (false, if ((ms.mouseData >> 16) & 0xFFFF) == 1 { BTN_BACK } else { BTN_FORWARD }),
                        _ => (false, 0),
                    };
                    if down { ctx.button_state |= bit; } else { ctx.button_state &= !bit; }
                    let px = ctx.topology.vx.clamp(0.0, 65535.0) as u16;
                    let py = ctx.topology.vy.clamp(0.0, 65535.0) as u16;
                    let btn = ctx.button_state;
                    let meta = ctx.meta_mask();
                    let act = if down { MOUSE_ACTION_DOWN } else { MOUSE_ACTION_UP };
                    if let Some(conn) = ctx.conn_mut(target) {
                        conn.seq = conn.seq.wrapping_add(1);
                        let pkt = encode_forward_mouse(act, px, py, btn, bit, 0, 0, meta, conn.seq);
                        conn.send_nonblocking(&pkt);
                    }
                    suppress = true;
                }
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let target = ctx.topology.active;
                if target != ActiveScreen::Pc {
                    let delta = ((ms.mouseData >> 16) & 0xFFFF) as i16;
                    let (sv, sh) = if msg == WM_MOUSEWHEEL { (delta, 0) } else { (0, delta) };
                    let px = ctx.topology.vx.clamp(0.0, 65535.0) as u16;
                    let py = ctx.topology.vy.clamp(0.0, 65535.0) as u16;
                    let btn = ctx.button_state;
                    let meta = ctx.meta_mask();
                    if let Some(conn) = ctx.conn_mut(target) {
                        conn.seq = conn.seq.wrapping_add(1);
                        let pkt = encode_forward_mouse(MOUSE_ACTION_SCROLL, px, py, btn, 0, sv, sh, meta, conn.seq);
                        conn.send_nonblocking(&pkt);
                    }
                    suppress = true;
                }
            }
            _ => {}
        }
    }

    if let Some((wx, wy)) = warp_cursor {
        SetCursorPos(wx, wy);
        if update_anchor {
            // Read back true cursor position in hook coordinate space (DPI-safe!)
            let mut actual = POINT::default();
            if GetCursorPos(&mut actual) != 0 {
                if let Ok(mut ctx) = ctx_arc.try_lock() {
                    ctx.anchor_x = actual.x;
                    ctx.anchor_y = actual.y;
                }
            }
        }
    }
    if suppress { 1 } else { CallNextHookEx(null_mut(), code, w_param, l_param) }
}

unsafe extern "system" fn low_level_keyboard_proc(code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    if code < HC_ACTION {
        return CallNextHookEx(null_mut(), code, w_param, l_param);
    }
    let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
    let is_up = (kb.flags & LLKHF_UP) != 0 || w_param as UINT == WM_KEYUP || w_param as UINT == WM_SYSKEYUP;
    let Some(ctx_arc) = HOOK_CTX.get() else {
        return CallNextHookEx(null_mut(), code, w_param, l_param);
    };

    let mut suppress = false;
    let mut warp_cursor: Option<(i32, i32)> = None;

    if let Ok(mut ctx) = ctx_arc.try_lock() {
        if !ctx.ensure_active_alive() {
            return CallNextHookEx(null_mut(), code, w_param, l_param);
        }

        match kb.vkCode {
            0x10 | 0xA0 | 0xA1 => ctx.mod_shift = !is_up,
            0x11 | 0xA2 | 0xA3 => ctx.mod_ctrl = !is_up,
            0x12 | 0xA4 | 0xA5 => ctx.mod_alt = !is_up,
            0x5B | 0x5C => ctx.mod_meta = !is_up,
            _ => {}
        }

        // Universal Escape Hatches (guaranteed on every keyboard including compact 98-key!):
        // 1) Double-tap Esc within 450ms
        // 2) Ctrl + Alt + Esc  or  Ctrl + Shift + Esc (Task Manager)
        // 3) Ctrl + Alt + Home  or  Pause
        let mut double_esc = false;
        if !is_up && kb.vkCode == 0x1B {
            let now = Instant::now();
            if let Some(prev) = ctx.last_esc_time {
                if now.duration_since(prev) <= Duration::from_millis(450) {
                    double_esc = true;
                    ctx.last_esc_time = None;
                } else {
                    ctx.last_esc_time = Some(now);
                }
            } else {
                ctx.last_esc_time = Some(now);
            }
        }

        let is_emergency = double_esc
            || (!is_up && kb.vkCode == 0x1B && (ctx.mod_ctrl && (ctx.mod_alt || ctx.mod_shift)))
            || (!is_up && kb.vkCode == 0x24 && ctx.mod_ctrl && ctx.mod_alt)
            || (!is_up && kb.vkCode == 0x13);

        if is_emergency && ctx.topology.active != ActiveScreen::Pc {
            if let Some(TopologyTransition::ReturnedToPc { from, pc_x, pc_y }) = ctx.topology.force_return_to_pc() {
                let meta = ctx.meta_mask();
                if let Some(conn) = ctx.conn_mut(from) {
                    conn.seq = conn.seq.wrapping_add(1);
                    let pkt = encode_forward_mouse(MOUSE_ACTION_HOVER_EXIT, 0, 0, 0, 0, 0, 0, meta, conn.seq);
                    conn.send_nonblocking(&pkt);
                }
                ctx.button_state = 0;
                ctx.has_last_pc = false;
                warp_cursor = Some((pc_x, pc_y));
                // Do NOT suppress Ctrl+Shift+Esc so Task Manager still opens if user wanted it
                suppress = !(kb.vkCode == 0x1B && ctx.mod_ctrl && ctx.mod_shift);
            }
        } else if ctx.topology.active != ActiveScreen::Pc {
            let target = ctx.topology.active;
            let kc = vk_to_android_keycode(kb.vkCode);
            if kc > 0 {
                let meta = ctx.meta_mask();
                if let Some(conn) = ctx.conn_mut(target) {
                    let pkt = encode_forward_key(if is_up { 1 } else { 0 }, kc, kb.scanCode as u16, meta, 0);
                    conn.send_nonblocking(&pkt);
                }
            }
            suppress = true;
        }
    }

    if let Some((wx, wy)) = warp_cursor {
        SetCursorPos(wx, wy);
    }
    if suppress { 1 } else { CallNextHookEx(null_mut(), code, w_param, l_param) }
}

pub fn run_hook_loop() {
    unsafe {
        timeBeginPeriod(1);
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let hmod = GetModuleHandleW(null_mut());
        let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, low_level_mouse_proc, hmod, 0);
        let kbd_hook = SetWindowsHookExW(WH_KEYBOARD_LL, low_level_keyboard_proc, hmod, 0);
        if mouse_hook.is_null() || kbd_hook.is_null() {
            eprintln!("[EdgeFlow2] Failed to install hooks! err={}", GetLastError());
            return;
        }
        println!("[EdgeFlow2] Forward HID hooks active (45px push threshold). Emergency return: Ctrl+Alt+Home or Pause");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_push_threshold_prevents_accidental_cross() {
        let mut t = TopologyStateMachine::new(VirtualScreenRect { left: 0, top: 0, width: 3755, height: 1152 });
        t.left_phone = PhoneDisplay { connected: true, width: 1080, height: 2400 };
        t.cooldown = Duration::from_millis(0);
        // 20px push < 45px threshold -> stays on PC
        assert!(matches!(t.on_mouse_move(0, 500, -20, 0), TopologyTransition::None));
        assert_eq!(t.active, ActiveScreen::Pc);
        // another 30px push -> total 50px >= 45px -> crosses to LeftPhone
        assert!(matches!(t.on_mouse_move(0, 500, -30, 0), TopologyTransition::EnteredPhone { .. }));
        assert_eq!(t.active, ActiveScreen::LeftPhone);
    }
}
