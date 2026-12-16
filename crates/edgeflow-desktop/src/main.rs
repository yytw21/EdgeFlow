#![windows_subsystem = "windows"]
#![allow(non_snake_case, non_camel_case_types)]

mod cam_preview;
mod config;
mod acoustic_tx;
mod edgelink_pc;
mod pair_dialog;
mod qr;
mod ui_gdiplus;
mod web_ui;

use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use edgeflow_hid_pc::edge_drop::{spawn_edge_drop_strips, EdgeDropEvent, EdgeSide};
use edgeflow_hid_pc::forward::{
    init_hook_context, run_hook_loop, ActiveScreen, DeviceConn, HookContext, PhoneDisplay,
    TopologyStateMachine,
};
use edgeflow_hid_pc::win32::{enable_per_monitor_dpi, to_wide, VirtualScreenRect, MSG};
use edgeflow_media_pc::audio::{spawn_wasapi_loopback_to_phone, spawn_wasapi_mixer, AudioClockRing, AudioSink};
use edgeflow_net::{drag_commit_payload, start_drag_file_preupload, ActiveDragTransfer};
use edgeflow_protocol::edgelink::detect_pocketfs_path;
use edgeflow_protocol::{
    TCP_CAM_CTRL, TCP_CLIPBOARD_SYNC, TCP_DRAG_FILE_ABORT, TCP_DRAG_FILE_COMMIT_DROP, TCP_NOTIFICATION,
};

/// Locks a mutex, recovering the data if a panicking thread poisoned it (one crashed worker
/// must not take the whole UI down with cascading `unwrap` panics).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WIN_W: i32 = 860;
const WIN_H: i32 = 540;
const SIDEBAR_W: i32 = 176;

const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_THICKFRAME: u32 = 0x0004_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_CAPTION: u32 = 0x00C0_0000;

const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONDBLCLK: usize = 0x0203;
const WM_USER: u32 = 0x0400;
const WM_TRAYICON: u32 = WM_USER + 1;

const SW_SHOW: i32 = 5;
const SW_HIDE: i32 = 0;
const SW_RESTORE: i32 = 9;
const NIM_ADD: u32 = 0;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 1;
const NIF_ICON: u32 = 2;
const NIF_TIP: u32 = 4;

#[repr(C)]
#[derive(Copy, Clone)]
struct RECT { left: i32, top: i32, right: i32, bottom: i32 }
impl RECT {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

#[repr(C)]
struct POINT { x: i32, y: i32 }

#[repr(C)]
struct MINMAXINFO {
    ptReserved: POINT,
    ptMaxSize: POINT,
    ptMaxPosition: POINT,
    ptMinTrackSize: POINT,
    ptMaxTrackSize: POINT,
}

#[repr(C)]
struct PAINTSTRUCT { hdc: *mut c_void, fErase: i32, rcPaint: RECT, fRestore: i32, fIncUpdate: i32, rgbReserved: [u8; 32] }

#[repr(C)]
struct WNDCLASSEXW {
    cbSize: u32, style: u32,
    lpfnWndProc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
    cbClsExtra: i32, cbWndExtra: i32, hInstance: *mut c_void, hIcon: *mut c_void,
    hCursor: *mut c_void, hbrBackground: *mut c_void, lpszMenuName: *const u16,
    lpszClassName: *const u16, hIconSm: *mut c_void,
}

#[repr(C)]
struct NOTIFYICONDATAW {
    cbSize: u32, hWnd: *mut c_void, uID: u32, uFlags: u32, uCallbackMessage: u32,
    hIcon: *mut c_void, szTip: [u16; 128], dwState: u32, dwStateMask: u32,
    szInfo: [u16; 256], uVersion: u32, szInfoTitle: [u16; 64], dwInfoFlags: u32,
    guidItem: [u8; 16], hBalloonIcon: *mut c_void,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> u16;
    fn CreateWindowExW(
        dwExStyle: u32, lpClassName: *const u16, lpWindowName: *const u16, dwStyle: u32,
        x: i32, y: i32, nWidth: i32, nHeight: i32, hWndParent: *mut c_void,
        hMenu: *mut c_void, hInstance: *mut c_void, lpParam: *mut c_void,
    ) -> *mut c_void;
    fn DefWindowProcW(hWnd: *mut c_void, Msg: u32, wParam: usize, lParam: isize) -> isize;
    fn ShowWindow(hWnd: *mut c_void, nCmdShow: i32) -> i32;
    fn UpdateWindow(hWnd: *mut c_void) -> i32;
    fn PostQuitMessage(nExitCode: i32);
    fn BeginPaint(hWnd: *mut c_void, lpPaint: *mut PAINTSTRUCT) -> *mut c_void;
    fn EndPaint(hWnd: *mut c_void, lpPaint: *const PAINTSTRUCT) -> i32;
    fn InvalidateRect(hWnd: *mut c_void, lpRect: *const RECT, bErase: i32) -> i32;
    fn FillRect(hDC: *mut c_void, lprc: *const RECT, hbr: *mut c_void) -> i32;
    fn DrawTextW(hdc: *mut c_void, lpchText: *const u16, cchText: i32, lprc: *mut RECT, format: u32) -> i32;
    fn SetTimer(hWnd: *mut c_void, nIDEvent: usize, uElapse: u32, lpTimerFunc: *const c_void) -> usize;
    fn GetMessageW(lpMsg: *mut MSG, hWnd: *mut c_void, min: u32, max: u32) -> i32;
    fn TranslateMessage(lpMsg: *const MSG) -> i32;
    fn DispatchMessageW(lpMsg: *const MSG) -> isize;
    fn LoadCursorW(hInstance: *mut c_void, lpCursorName: *const u16) -> *mut c_void;
    fn LoadIconW(hInstance: *mut c_void, lpIconName: *const u16) -> *mut c_void;
    fn LoadImageW(hInst: *mut c_void, name: *const u16, img_type: u32, cx: i32, cy: i32, fuLoad: u32) -> *mut c_void;
    fn SetForegroundWindow(hWnd: *mut c_void) -> i32;
    fn GetClientRect(hWnd: *mut c_void, lpRect: *mut RECT) -> i32;
    fn OpenClipboard(hWndNewOwner: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(uFormat: u32) -> *mut c_void;
    fn SetClipboardData(uFormat: u32, hMem: *mut c_void) -> *mut c_void;
    fn GetForegroundWindow() -> *mut c_void;
    fn GetKeyState(nVirtKey: i32) -> i16;
    fn SendMessageTimeoutW(
        hWnd: *mut c_void, Msg: u32, wParam: usize, lParam: isize,
        fuFlags: u32, uTimeout: u32, lpdwResult: *mut usize,
    ) -> isize;
}

#[link(name = "imm32")]
extern "system" {
    fn ImmGetDefaultIMEWnd(hWnd: *mut c_void) -> *mut c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
    fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> *mut c_void;
    fn GlobalLock(hMem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(hMem: *mut c_void) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn CreateCompatibleBitmap(hdc: *mut c_void, cx: i32, cy: i32) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn BitBlt(hdc: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, src: *mut c_void, x1: i32, y1: i32, rop: u32) -> i32;
    fn CreateSolidBrush(color: u32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
    fn DeleteObject(ho: *mut c_void) -> i32;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn CreateFontW(
        cHeight: i32, cWidth: i32, cEscapement: i32, cOrientation: i32, cWeight: i32,
        bItalic: u32, bUnderline: u32, bStrikeOut: u32, iCharSet: u32, iOutPrecision: u32,
        iClipPrecision: u32, iQuality: u32, iPitchAndFamily: u32, pszFaceName: *const u16,
    ) -> *mut c_void;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: *mut c_void, attr: u32, pv: *const u32, cb: u32) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dwMessage: u32, lpData: *const NOTIFYICONDATAW) -> i32;
}

// Sidebar navigation rects
const NAV_TABS: [(u8, &str, RECT); 4] = [
    (0, "设备与键鼠", RECT { left: 16, top: 88, right: 160, bottom: 130 }),
    (1, "相机与音频", RECT { left: 16, top: 140, right: 160, bottom: 182 }),
    (2, "通知与剪贴板", RECT { left: 16, top: 192, right: 160, bottom: 234 }),
    (3, "设置与托盘", RECT { left: 16, top: 244, right: 160, bottom: 286 }),
];

// Tab 0 (Devices & HID) controls
const RC_CARD_L: RECT = RECT { left: 204, top: 88, right: 378, bottom: 292 };
const RC_CARD_R: RECT = RECT { left: 650, top: 88, right: 824, bottom: 292 };
const RC_T0_EDGE: RECT = RECT { left: 204, top: 306, right: 422, bottom: 356 };
const RC_T0_SYNC: RECT = RECT { left: 438, top: 306, right: 598, bottom: 356 };
const RC_T0_SWAP: RECT = RECT { left: 614, top: 306, right: 824, bottom: 356 };
const RC_T0_QR_L2: RECT = RECT { left: 204, top: 368, right: 400, bottom: 412 };
const RC_T0_HOTSPOT: RECT = RECT { left: 416, top: 368, right: 612, bottom: 412 };
const RC_T0_POCKETFS: RECT = RECT { left: 628, top: 368, right: 824, bottom: 412 };

// Tab 1 (Camera & Bidirectional Audio) controls
const RC_T1_CS: RECT      = RECT { left: 204, top: 108, right: 504, bottom: 164 };
const RC_T1_LENS: RECT    = RECT { left: 520, top: 108, right: 664, bottom: 164 };
const RC_T1_TORCH: RECT   = RECT { left: 680, top: 108, right: 824, bottom: 164 };
const RC_T1_VCAM: RECT    = RECT { left: 204, top: 180, right: 504, bottom: 228 };
const RC_T1_PREVIEW: RECT = RECT { left: 520, top: 180, right: 824, bottom: 228 };
const RC_T1_PH2PC: RECT   = RECT { left: 204, top: 282, right: 504, bottom: 342 };
const RC_T1_PC2PH: RECT   = RECT { left: 520, top: 282, right: 824, bottom: 342 };
const RC_T1_SEL_L: RECT   = RECT { left: 204, top: 382, right: 504, bottom: 428 };
const RC_T1_SEL_R: RECT   = RECT { left: 520, top: 382, right: 824, bottom: 428 };

// Tab 2 (Notifications & Clipboard) controls
const RC_T2_SEND_NOTIF: RECT = RECT { left: 204, top: 96, right: 416, bottom: 144 };
const RC_T2_SYNC_CLIP: RECT  = RECT { left: 432, top: 96, right: 644, bottom: 144 };

// Tab 3 (Settings & Tray) controls
const RC_T3_TRAY: RECT = RECT { left: 204, top: 278, right: 396, bottom: 326 };
const RC_T3_QR_L2: RECT = RECT { left: 410, top: 278, right: 610, bottom: 326 };
const RC_T3_HOTSPOT: RECT = RECT { left: 624, top: 278, right: 824, bottom: 326 };
const RC_T3_POCKETFS: RECT = RECT { left: 204, top: 342, right: 416, bottom: 388 };
const RC_QR_CLOSE: RECT = RECT { left: 460, top: 390, right: 580, bottom: 428 };

struct AppState {
    hwnd: usize,
    tab: u8,
    hover_x: i32,
    hover_y: i32,
    hook_ctx: Arc<Mutex<HookContext>>,
    left_name: String,
    right_name: String,
    left_serial: String,
    right_serial: String,
    left_ip: String,
    right_ip: String,
    left_rtt_ms: f64,
    right_rtt_ms: f64,
    left_tier: String,
    right_tier: String,
    left_session: Option<edgelink_pc::SlotSessionHandle>,
    right_session: Option<edgelink_pc::SlotSessionHandle>,
    qr_overlay: Option<(String, String)>,
    audio_ring: Arc<AudioClockRing>,
    pocketfs_path: Option<std::path::PathBuf>,
    center_stage_on: bool,
    phone_to_pc_audio: Arc<AtomicBool>,
    pc_to_phone_audio: Arc<AtomicBool>,
    pc_audio_sinks: Arc<Mutex<Vec<AudioSink>>>,
    pc_audio_pkts: Arc<AtomicU64>,
    /// Force the two-sided code prompt on every connection, even for trusted phones.
    always_verify: bool,
    /// Play the PC pairing code as near-ultrasound so the phone can fill it in by itself.
    acoustic_pairing: bool,
    left_selected: bool,  // default true (left device selected by default)
    right_selected: bool, // can be toggled independently for multi-device selection
    notifications: Vec<String>,
    toast: String,
    active_drag: Option<(usize, ActiveDragTransfer)>,
    cam_rot: u8,
    zoom_level: f32,
    torch_on: bool,
}

static APP: OnceLock<Arc<Mutex<AppState>>> = OnceLock::new();

fn set_toast(msg: &str) {
    if let Some(a) = APP.get() {
        let hwnd = { let mut g = a.lock().unwrap_or_else(PoisonError::into_inner); g.toast = msg.to_string(); g.hwnd };
        if hwnd != 0 { unsafe { InvalidateRect(hwnd as *mut c_void, null_mut(), 0); } }
    }
}

fn read_pc_clipboard() -> Option<String> {
    unsafe {
        if OpenClipboard(null_mut()) == 0 { return None; }
        let h = GetClipboardData(13); // CF_UNICODETEXT
        let mut res = None;
        if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut len = 0;
                while *p.add(len) != 0 && len < 4096 { len += 1; }
                res = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        res
    }
}

fn write_pc_clipboard(text: &str) {
    let w = to_wide(text);
    let bytes = w.len() * 2;
    unsafe {
        if OpenClipboard(null_mut()) == 0 { return; }
        EmptyClipboard();
        let h = GlobalAlloc(0x0002, bytes); // GMEM_MOVEABLE
        if !h.is_null() {
            let dst = GlobalLock(h) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                GlobalUnlock(h);
                SetClipboardData(13, h);
            }
        }
        CloseClipboard();
    }
}

fn persist_config(g: &AppState) {
    config::EdgeFlowConfig {
        left_serial: g.left_serial.clone(),
        right_serial: g.right_serial.clone(),
        left_selected: g.left_selected,
        right_selected: g.right_selected,
        phone_to_pc_audio: g.phone_to_pc_audio.load(Ordering::Acquire),
        pc_to_phone_audio: g.pc_to_phone_audio.load(Ordering::Acquire),
        always_verify: g.always_verify,
        acoustic_pairing: g.acoustic_pairing,
    }
    .save();
}

fn connect_daemon(addr: &str, target: ActiveScreen) -> Option<(DeviceConn, PhoneDisplay, f64)> {
    let mut stream = TcpStream::connect_timeout(&addr.parse().ok()?, Duration::from_millis(900)).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    let mut req = [0u8; 5];
    req[0] = 0x01;
    req[1..5].copy_from_slice(&1u32.to_be_bytes());
    stream.write_all(&req).ok()?;
    stream.flush().ok()?;
    let mut ack = [0u8; 13];
    stream.read_exact(&mut ack).ok()?;
    if ack[0] != 0x81 { return None; }
    let w = u32::from_be_bytes([ack[1], ack[2], ack[3], ack[4]]);
    let h = u32::from_be_bytes([ack[5], ack[6], ack[7], ack[8]]);

    let t0 = Instant::now();
    let mut ping = [0u8; 9];
    ping[0] = 0x02;
    let _ = stream.write_all(&ping);
    let _ = stream.flush();
    let mut pong = [0u8; 17];
    let rtt = if stream.read_exact(&mut pong).is_ok() { t0.elapsed().as_secs_f64() * 1000.0 } else { 0.0 };

    Some((DeviceConn::from_stream(stream, target), PhoneDisplay { connected: true, width: w as i32, height: h as i32 }, rtt))
}

fn silent_sync_devices() {
    if let Some(a) = APP.get() {
        let ring = lock(a).audio_ring.clone();
        edgelink_pc::connect_peers(ring, true);
    }
}

/// Queries Windows' true CapsLock state and foreground IME Chinese/English conversion mode.
/// Returns flags: bit0 = caps_on, bit1 = chinese_ime_on, bit2 = ime_known.
fn query_windows_key_ime_state() -> u8 {
    unsafe {
        let caps = (GetKeyState(0x14) & 1) != 0;
        let mut flags: u8 = if caps { 1 } else { 0 };
        let fg = GetForegroundWindow();
        if !fg.is_null() {
            let ime_wnd = ImmGetDefaultIMEWnd(fg);
            if !ime_wnd.is_null() {
                let mut conv_mode: usize = 0;
                // WM_IME_CONTROL = 0x0283, IMC_GETCONVERSIONMODE = 0x0001, SMTO_ABORTIFHUNG = 0x0002
                if SendMessageTimeoutW(ime_wnd, 0x0283, 0x0001, 0, 0x0002, 40, &mut conv_mode) != 0 {
                    flags |= 4; // ime_known
                    if (conv_mode & 0x0001) != 0 {
                        flags |= 2; // IME_CMODE_NATIVE -> Chinese mode
                    }
                }
            }
        }
        flags
    }
}

fn handle_edge_drop(ev: EdgeDropEvent) {
    let Some(a) = APP.get() else { return; };
    let slot_of = |side: EdgeSide| if side == EdgeSide::Left { 0 } else { 1 };
    match ev {
        EdgeDropEvent::Enter { side, file_path } => {
            let Some(session) = edgelink_pc::session_for_slot(slot_of(side)) else {
                set_toast("该侧没有已连接的手机");
                return;
            };
            set_toast("正在跨屏预传原片 (加密通道)...");
            let sink: edgeflow_net::FrameSink = Box::new(move |t, p| session.send_blocking(t, p));
            if let Some(xfer) = start_drag_file_preupload(sink, file_path) {
                lock(a).active_drag = Some((slot_of(side), xfer));
            }
        }
        EdgeDropEvent::Drop { side, .. } => {
            let drag = lock(a).active_drag.take();
            if let Some((slot, xfer)) = drag {
                if slot == slot_of(side) {
                    if let Some(session) = edgelink_pc::session_for_slot(slot) {
                        // Wait off the OLE drag thread until the last chunk is queued; the commit
                        // then follows it on the same ordered, encrypted channel.
                        thread::spawn(move || {
                            let wait_start = std::time::Instant::now();
                            while !xfer.done.load(Ordering::Acquire) && wait_start.elapsed() < Duration::from_secs(120) {
                                thread::sleep(Duration::from_millis(20));
                            }
                            if xfer.done.load(Ordering::Acquire)
                                && session.send_blocking(TCP_DRAG_FILE_COMMIT_DROP, drag_commit_payload(xfer.file_id, 540, 1200))
                            {
                                set_toast("原片已直投至手机相册第 1 格");
                            } else {
                                xfer.aborted.store(true, Ordering::Release);
                                set_toast("原片传输失败");
                            }
                        });
                    }
                } else {
                    xfer.aborted.store(true, Ordering::Release);
                }
            }
        }
        EdgeDropEvent::Leave { .. } => {
            if let Some((slot, xfer)) = lock(a).active_drag.take() {
                if !xfer.done.load(Ordering::Acquire) {
                    xfer.aborted.store(true, Ordering::Release);
                } else if let Some(session) = edgelink_pc::session_for_slot(slot) {
                    session.send_blocking(TCP_DRAG_FILE_ABORT, xfer.file_id.to_be_bytes().to_vec());
                }
            }
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 { (r as u32) | ((g as u32) << 8) | ((b as u32) << 16) }

#[inline]
fn s_x(x: i32, w: i32) -> i32 { (x * w + WIN_W / 2) / WIN_W }
#[inline]
fn s_y(y: i32, h: i32) -> i32 { (y * h + WIN_H / 2) / WIN_H }
#[inline]
fn sr(r: RECT, w: i32, h: i32) -> RECT {
    RECT { left: s_x(r.left, w), top: s_y(r.top, h), right: s_x(r.right, w), bottom: s_y(r.bottom, h) }
}

unsafe fn draw_grad_card(
    hdc: *mut c_void,
    r: RECT,
    radius: i32,
    top_col: u32,
    bot_col: u32,
    border_col: u32,
    border_alpha: u8,
    bw: f32,
) {
    ui_gdiplus::draw_aa_grad_round_box(
        hdc, r.left, r.top, r.right, r.bottom, radius, top_col, bot_col, 255, border_col, border_alpha, bw,
    );
}

unsafe fn draw_dot(hdc: *mut c_void, cx: i32, cy: i32, rad: i32, color: u32) {
    ui_gdiplus::draw_aa_dot(hdc, cx, cy, rad, color);
}

unsafe fn draw_glow_dot(hdc: *mut c_void, cx: i32, cy: i32, rad: i32, color: u32) {
    ui_gdiplus::draw_aa_dot_alpha(hdc, cx, cy, (rad * 2).max(5), color, 58);
    ui_gdiplus::draw_aa_dot(hdc, cx, cy, rad, color);
}

unsafe fn draw_switch_scaled(hdc: *mut c_void, x: i32, y: i32, scale: f32, on: bool) {
    let sw = (40.0 * scale).round() as i32;
    let sh = (22.0 * scale).round() as i32;
    let r = sh / 2;
    let (top_c, bot_c, border_c) = if on {
        (rgb(56, 139, 253), rgb(37, 99, 235), rgb(96, 165, 250))
    } else {
        (rgb(44, 53, 72), rgb(35, 42, 58), rgb(64, 76, 102))
    };
    draw_grad_card(hdc, RECT { left: x, top: y, right: x + sw, bottom: y + sh }, r, top_c, bot_c, border_c, 180, 1.0);
    let knob_r = ((sh - 6) / 2).max(4);
    let kx = if on { x + sw - r } else { x + r };
    draw_dot(hdc, kx, y + r, knob_r, rgb(255, 255, 255));
}

const DT_CENTER_VCENTER: u32 = 0x0001 | 0x0004 | 0x0020; // DT_CENTER | DT_VCENTER | DT_SINGLELINE
const DT_LEFT_VCENTER: u32 = 0x0004 | 0x0020; // DT_VCENTER | DT_SINGLELINE

unsafe fn render_frame(hdc: *mut c_void, w: i32, h: i32) {
    let app_arc = APP.get().unwrap();
    let (tab, active, edge_on, cs_on, ph2pc, pc2ph, toast, l_ok, l_name, l_rtt, r_ok, r_name, r_rtt, pc_w, pc_h, notifs, l_sel, r_sel, l_tier, r_tier, local_fp, qr_overlay, has_pocketfs, hx, hy) = {
        let g = app_arc.lock().unwrap_or_else(PoisonError::into_inner);
        let c = g.hook_ctx.lock().unwrap_or_else(PoisonError::into_inner);
        // The encrypted session is the single source of truth for "online".
        let l_conn = g.left_session.as_ref().is_some_and(|s| s.is_alive());
        let r_conn = g.right_session.as_ref().is_some_and(|s| s.is_alive());
        (
            g.tab, c.topology.active, c.enabled, g.center_stage_on, g.phone_to_pc_audio.load(Ordering::Acquire),
            g.pc_to_phone_audio.load(Ordering::Acquire), g.toast.clone(),
            l_conn, g.left_name.clone(), g.left_rtt_ms,
            r_conn, g.right_name.clone(), g.right_rtt_ms,
            c.topology.pc_rect.width, c.topology.pc_rect.height, g.notifications.clone(),
            g.left_selected, g.right_selected,
            g.left_tier.clone(), g.right_tier.clone(),
            edgelink_pc::local_fingerprint(),
            g.qr_overlay.clone(),
            g.pocketfs_path.is_some(),
            g.hover_x, g.hover_y,
        )
    };

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp);

    // Deep obsidian gradient background + glass sidebar at full native resolution (w x h)
    ui_gdiplus::draw_aa_grad_rect(mem_dc, 0, 0, w, h, rgb(10, 13, 21), rgb(15, 20, 32), 255);
    ui_gdiplus::draw_aa_grad_rect(mem_dc, 0, 0, s_x(SIDEBAR_W, w), h, rgb(14, 18, 28), rgb(11, 14, 22), 255);
    ui_gdiplus::draw_aa_line(mem_dc, s_x(SIDEBAR_W, w), 0, s_x(SIDEBAR_W, w), h, rgb(42, 54, 78), 110, 1.0);

    let f_scale = (h as f32 / WIN_H as f32).clamp(0.85, 2.2);
    let fh = |px: i32| -((px as f32 * f_scale).round() as i32);
    let f_brand = CreateFontW(fh(20), 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Segoe UI").as_ptr());
    let f_h2 = CreateFontW(fh(17), 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Segoe UI").as_ptr());
    let f_btn = CreateFontW(fh(13), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Segoe UI").as_ptr());
    let f_sub = CreateFontW(fh(12), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Segoe UI").as_ptr());
    SetBkMode(mem_dc, 1);

    let S = |r: RECT| sr(r, w, h);
    let SX = |x: i32| s_x(x, w);
    let SY = |y: i32| s_y(y, h);
    let R = |rad: i32| ((rad as f32) * f_scale).round().max(4.0) as i32;

    // Sidebar Brand with glowing accent dot
    draw_glow_dot(mem_dc, SX(30), SY(40), (5.5 * f_scale) as i32, rgb(56, 189, 248));
    SelectObject(mem_dc, f_brand);
    SetTextColor(mem_dc, rgb(248, 250, 255));
    let mut rb = S(RECT { left: 46, top: 24, right: 168, bottom: 56 });
    DrawTextW(mem_dc, to_wide("EdgeFlow").as_ptr(), -1, &mut rb, DT_LEFT_VCENTER);

    // Sidebar Tabs with gradient active pill & hover highlight
    SelectObject(mem_dc, f_btn);
    for (id, label, rc) in NAV_TABS {
        let sel = tab == id;
        let hov = !sel && rc.contains(hx, hy);
        let drc = S(rc);
        if sel {
            draw_grad_card(mem_dc, drc, R(11), rgb(34, 72, 146), rgb(24, 52, 108), rgb(96, 165, 250), 190, 1.2);
            let pill = S(RECT { left: rc.left + 4, top: rc.top + 10, right: rc.left + 7, bottom: rc.bottom - 10 });
            draw_grad_card(mem_dc, pill, 2, rgb(56, 189, 248), rgb(59, 130, 246), rgb(56, 189, 248), 0, 0.0);
            SetTextColor(mem_dc, rgb(255, 255, 255));
        } else if hov {
            draw_grad_card(mem_dc, drc, R(11), rgb(24, 31, 46), rgb(20, 26, 39), rgb(55, 72, 102), 120, 1.0);
            SetTextColor(mem_dc, rgb(226, 232, 240));
        } else {
            SetTextColor(mem_dc, rgb(148, 163, 184));
        }
        let mut tr = S(RECT { left: rc.left + 16, top: rc.top, right: rc.right - 8, bottom: rc.bottom });
        DrawTextW(mem_dc, to_wide(label).as_ptr(), -1, &mut tr, DT_LEFT_VCENTER);
    }

    // Content Area by Active Tab
    match tab {
        0 => {
            SelectObject(mem_dc, f_h2);
            SetTextColor(mem_dc, rgb(244, 247, 255));
            let mut rt = S(RECT { left: 204, top: 24, right: 820, bottom: 52 });
            DrawTextW(mem_dc, to_wide("多屏设备拓扑与双向键鼠").as_ptr(), -1, &mut rt, DT_LEFT_VCENTER);

            SelectObject(mem_dc, f_sub);
            SetTextColor(mem_dc, rgb(135, 150, 175));
            let mut rs = S(RECT { left: 204, top: 54, right: 820, bottom: 76 });
            DrawTextW(mem_dc, to_wide("鼠标抵住边缘即可穿屏 · 点击左/右手机卡片可单选或多选目标设备").as_ptr(), -1, &mut rs, DT_LEFT_VCENTER);

            // Topology connector lines between Left Phone <-> PC <-> Right Phone
            let cy_link = SY(190);
            ui_gdiplus::draw_aa_line(mem_dc, SX(378), cy_link, SX(394), cy_link, if l_ok { rgb(56, 189, 248) } else { rgb(52, 64, 88) }, if l_ok { 210 } else { 90 }, 2.0 * f_scale);
            ui_gdiplus::draw_aa_line(mem_dc, SX(634), cy_link, SX(650), cy_link, if r_ok { rgb(56, 189, 248) } else { rgb(52, 64, 88) }, if r_ok { 210 } else { 90 }, 2.0 * f_scale);

            // 3 Topology Device Cards
            let rc_l = RC_CARD_L;
            let rc_pc = RECT { left: 394, top: 88, right: 634, bottom: 292 };
            let rc_r = RC_CARD_R;

            let tier_label = |t: &str| match t {
                "L2" => "L2 原生光标",
                "L1" => "L1 兼容光标",
                _ => "L0 音视频反控",
            };
            for (rc, act, ok, is_pc, sel, title, sub, badge_txt) in [
                (rc_l, active == ActiveScreen::LeftPhone, l_ok, false, l_sel, if l_ok { l_name.as_str() } else { "左侧设备" }, if l_ok { online_meta(0, l_rtt) } else { "等待连接".to_string() }, tier_label(&l_tier)),
                (rc_pc, active == ActiveScreen::Pc, true, true, false, "本机 Windows", format!("{} × {}", pc_w, pc_h), ""),
                (rc_r, active == ActiveScreen::RightPhone, r_ok, false, r_sel, if r_ok { r_name.as_str() } else { "右侧设备" }, if r_ok { online_meta(1, r_rtt) } else { "等待连接".to_string() }, tier_label(&r_tier)),
            ] {
                let hov = !is_pc && rc.contains(hx, hy);
                let (top_c, bot_c) = if act {
                    (rgb(26, 46, 86), rgb(18, 30, 56))
                } else if hov {
                    (rgb(26, 33, 48), rgb(19, 24, 36))
                } else {
                    (rgb(22, 27, 39), rgb(17, 21, 31))
                };
                let (border_col, border_a, bw) = if act {
                    (rgb(59, 130, 246), 240, 2.0)
                } else if sel {
                    (rgb(56, 189, 248), 210, 1.6)
                } else if hov {
                    (rgb(88, 114, 160), 180, 1.2)
                } else if ok {
                    (rgb(48, 68, 102), 180, 1.0)
                } else {
                    (rgb(38, 46, 64), 140, 1.0)
                };
                draw_grad_card(mem_dc, S(rc), R(16), top_c, bot_c, border_col, border_a, bw * f_scale.min(1.4));

                let cx = (rc.left + rc.right) / 2;
                if is_pc {
                    draw_grad_card(mem_dc, S(RECT { left: cx - 50, top: 118, right: cx + 50, bottom: 178 }), R(8), rgb(14, 20, 32), rgb(10, 14, 24), rgb(59, 130, 246), 220, 1.8);
                    draw_grad_card(mem_dc, S(RECT { left: cx - 18, top: 183, right: cx + 18, bottom: 188 }), 3, rgb(59, 130, 246), rgb(37, 99, 235), rgb(59, 130, 246), 0, 0.0);
                } else {
                    draw_grad_card(mem_dc, S(RECT { left: cx - 22, top: 114, right: cx + 22, bottom: 186 }), R(9), rgb(14, 20, 32), rgb(10, 14, 24), if ok { rgb(56, 189, 248) } else { rgb(66, 76, 98) }, 220, 1.6);
                    if ok {
                        draw_glow_dot(mem_dc, SX(rc.left + 20), SY(rc.top + 20), (4.0 * f_scale) as i32, rgb(34, 197, 94));
                    } else {
                        draw_dot(mem_dc, SX(rc.left + 20), SY(rc.top + 20), (3.5 * f_scale) as i32, rgb(94, 104, 124));
                    }
                    if sel {
                        let badge = RECT { left: rc.right - 66, top: rc.top + 10, right: rc.right - 10, bottom: rc.top + 30 };
                        draw_grad_card(mem_dc, S(badge), R(9), rgb(22, 68, 118), rgb(16, 48, 86), rgb(56, 189, 248), 180, 1.0);
                        SelectObject(mem_dc, f_sub);
                        SetTextColor(mem_dc, rgb(186, 230, 253));
                        let mut rb = S(badge);
                        DrawTextW(mem_dc, to_wide("✓ 已选").as_ptr(), -1, &mut rb, DT_CENTER_VCENTER);
                    }
                }
                SelectObject(mem_dc, f_btn);
                SetTextColor(mem_dc, rgb(245, 248, 255));
                let mut t1 = S(RECT { left: rc.left + 8, top: 204, right: rc.right - 8, bottom: 230 });
                DrawTextW(mem_dc, to_wide(title).as_ptr(), -1, &mut t1, DT_CENTER_VCENTER);
                SelectObject(mem_dc, f_sub);
                SetTextColor(mem_dc, if ok { rgb(74, 222, 128) } else { rgb(125, 138, 160) });
                let mut t2 = S(RECT { left: rc.left + 8, top: 232, right: rc.right - 8, bottom: 254 });
                DrawTextW(mem_dc, to_wide(&sub).as_ptr(), -1, &mut t2, DT_CENTER_VCENTER);
                if !is_pc && ok {
                    let tier_pill = RECT { left: cx - 54, top: 258, right: cx + 54, bottom: 280 };
                    let (t_fill, t_border, t_txt) = if badge_txt.starts_with("L2") {
                        (rgb(18, 58, 92), rgb(56, 189, 248), rgb(125, 211, 252))
                    } else if badge_txt.starts_with("L1") {
                        (rgb(56, 48, 20), rgb(234, 179, 8), rgb(253, 224, 71))
                    } else {
                        (rgb(34, 42, 58), rgb(100, 116, 139), rgb(148, 163, 184))
                    };
                    draw_grad_card(mem_dc, S(tier_pill), R(8), t_fill, t_fill, t_border, 150, 1.0);
                    SetTextColor(mem_dc, t_txt);
                    let mut t3 = S(tier_pill);
                    DrawTextW(mem_dc, to_wide(badge_txt).as_ptr(), -1, &mut t3, DT_CENTER_VCENTER);
                }
            }

            // Action Row 1 for Tab 0
            let hov_edge = RC_T0_EDGE.contains(hx, hy);
            draw_grad_card(
                mem_dc,
                S(RC_T0_EDGE),
                R(12),
                if hov_edge { rgb(28, 35, 50) } else { rgb(22, 27, 39) },
                rgb(17, 21, 31),
                if edge_on { rgb(59, 130, 246) } else { rgb(48, 58, 80) },
                if edge_on { 210 } else { 150 },
                1.2,
            );
            SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(238, 242, 252));
            let mut re = S(RECT { left: RC_T0_EDGE.left + 16, top: RC_T0_EDGE.top, right: RC_T0_EDGE.right - 56, bottom: RC_T0_EDGE.bottom });
            DrawTextW(mem_dc, to_wide("边缘键鼠穿屏").as_ptr(), -1, &mut re, DT_LEFT_VCENTER);
            draw_switch_scaled(mem_dc, SX(RC_T0_EDGE.right - 56), SY(RC_T0_EDGE.top + 14), f_scale, edge_on);

            let hov_sync = RC_T0_SYNC.contains(hx, hy);
            draw_grad_card(
                mem_dc,
                S(RC_T0_SYNC),
                R(12),
                if hov_sync { rgb(59, 130, 246) } else { rgb(44, 112, 242) },
                rgb(29, 78, 216),
                rgb(96, 165, 250),
                200,
                1.0,
            );
            SetTextColor(mem_dc, rgb(255, 255, 255));
            let mut rsy = S(RC_T0_SYNC);
            DrawTextW(mem_dc, to_wide("刷新连接设备").as_ptr(), -1, &mut rsy, DT_CENTER_VCENTER);

            let hov_swap = RC_T0_SWAP.contains(hx, hy);
            draw_grad_card(
                mem_dc,
                S(RC_T0_SWAP),
                R(12),
                if hov_swap { rgb(36, 44, 62) } else { rgb(28, 35, 50) },
                rgb(20, 25, 37),
                rgb(64, 80, 110),
                170,
                1.0,
            );
            SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(228, 235, 248));
            let mut rsw = S(RC_T0_SWAP);
            DrawTextW(mem_dc, to_wide("左右设备互换").as_ptr(), -1, &mut rsw, DT_CENTER_VCENTER);

            // Connection Methods Row 2 on Home Tab
            for (rc, lbl, tcol, bcol, brd) in [
                (RC_T0_QR_L2, "无线扫码激活 L2", rgb(34, 72, 146), rgb(24, 52, 108), rgb(96, 165, 250)),
                (RC_T0_HOTSPOT, "热点直连二维码", rgb(21, 114, 58), rgb(16, 86, 44), rgb(52, 211, 153)),
            ] {
                let hov = rc.contains(hx, hy);
                draw_grad_card(mem_dc, S(rc), R(11), if hov { brd } else { tcol }, bcol, brd, if hov { 240 } else { 170 }, 1.1);
                SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(255, 255, 255));
                let mut rl = S(rc);
                DrawTextW(mem_dc, to_wide(lbl).as_ptr(), -1, &mut rl, DT_CENTER_VCENTER);
            }
            if has_pocketfs {
                let hov = RC_T0_POCKETFS.contains(hx, hy);
                draw_grad_card(mem_dc, S(RC_T0_POCKETFS), R(11), if hov { rgb(30, 74, 138) } else { rgb(22, 54, 104) }, rgb(16, 38, 76), rgb(56, 189, 248), 180, 1.1);
                SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(240, 249, 255));
                let mut rp = S(RC_T0_POCKETFS);
                DrawTextW(mem_dc, to_wide("联动挂载 Z: 盘").as_ptr(), -1, &mut rp, DT_CENTER_VCENTER);
            }

            {
                // New phones are verified in a separate two-sided pairing dialog; show this PC's key
                // fingerprint so users can cross-check it on the phone.
                let banner = RECT { left: 204, top: 422, right: 824, bottom: 460 };
                draw_grad_card(mem_dc, S(banner), R(11), rgb(24, 46, 86), rgb(18, 34, 66), rgb(56, 189, 248), 210, 1.2);
                SelectObject(mem_dc, f_sub); SetTextColor(mem_dc, rgb(220, 232, 255));
                let mut rfp = S(RECT { left: banner.left + 14, top: banner.top, right: banner.right - 10, bottom: banner.bottom });
                DrawTextW(mem_dc, to_wide(&format!("🔒 新设备需双端输入一次性验证码 · 本机指纹 {}", local_fp)).as_ptr(), -1, &mut rfp, DT_LEFT_VCENTER);
            }
        }
        1 => {
            SelectObject(mem_dc, f_h2); SetTextColor(mem_dc, rgb(244, 247, 255));
            let mut rt = S(RECT { left: 204, top: 24, right: 820, bottom: 52 });
            DrawTextW(mem_dc, to_wide("无线高清虚拟摄像头与双向音频").as_ptr(), -1, &mut rt, DT_LEFT_VCENTER);

            SelectObject(mem_dc, f_sub); SetTextColor(mem_dc, rgb(135, 150, 175));
            let mut r1 = S(RECT { left: 204, top: 74, right: 820, bottom: 96 });
            DrawTextW(mem_dc, to_wide("虚拟摄像头 (微信 / 腾讯会议 / OBS 直认 EdgeFlow Wireless Camera)").as_ptr(), -1, &mut r1, DT_LEFT_VCENTER);

            draw_grad_card(mem_dc, S(RC_T1_CS), R(12), rgb(24, 30, 44), rgb(18, 22, 33), if cs_on { rgb(59, 130, 246) } else { rgb(48, 58, 80) }, 190, 1.1);
            SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(238, 242, 252));
            let mut rcs = S(RECT { left: RC_T1_CS.left + 16, top: RC_T1_CS.top, right: RC_T1_CS.right - 56, bottom: RC_T1_CS.bottom });
            DrawTextW(mem_dc, to_wide("Center Stage 智能跟拍").as_ptr(), -1, &mut rcs, DT_LEFT_VCENTER);
            draw_switch_scaled(mem_dc, SX(RC_T1_CS.right - 56), SY(RC_T1_CS.top + 17), f_scale, cs_on);

            for (rc, lbl) in [(RC_T1_LENS, "前/后摄切换"), (RC_T1_TORCH, "旋转画面 90°")] {
                let hov = rc.contains(hx, hy);
                draw_grad_card(mem_dc, S(rc), R(12), if hov { rgb(36, 44, 62) } else { rgb(28, 35, 50) }, rgb(20, 25, 37), rgb(64, 80, 110), 170, 1.0);
                SetTextColor(mem_dc, rgb(228, 235, 248));
                let mut rl = S(rc);
                DrawTextW(mem_dc, to_wide(lbl).as_ptr(), -1, &mut rl, DT_CENTER_VCENTER);
            }

            draw_grad_card(mem_dc, S(RC_T1_VCAM), R(12), rgb(44, 112, 242), rgb(29, 78, 216), rgb(96, 165, 250), 200, 1.0);
            SetTextColor(mem_dc, rgb(255, 255, 255));
            let mut rvc = S(RC_T1_VCAM);
            DrawTextW(mem_dc, to_wide("注册虚拟摄像头驱动").as_ptr(), -1, &mut rvc, DT_CENTER_VCENTER);

            draw_grad_card(mem_dc, S(RC_T1_PREVIEW), R(12), rgb(21, 114, 58), rgb(16, 86, 44), rgb(52, 211, 153), 190, 1.0);
            SetTextColor(mem_dc, rgb(255, 255, 255));
            let mut rpv = S(RC_T1_PREVIEW);
            DrawTextW(mem_dc, to_wide("打开摄像头实时窗口").as_ptr(), -1, &mut rpv, DT_CENTER_VCENTER);

            SelectObject(mem_dc, f_sub); SetTextColor(mem_dc, rgb(135, 150, 175));
            let mut r2 = S(RECT { left: 204, top: 250, right: 820, bottom: 272 });
            DrawTextW(mem_dc, to_wide("双向低延迟音频互联 (48kHz 立体声)").as_ptr(), -1, &mut r2, DT_LEFT_VCENTER);

            for (rc, lbl, st) in [(RC_T1_PH2PC, "手机声音 → 电脑/耳机", ph2pc), (RC_T1_PC2PH, "电脑声音 → 手机/耳机", pc2ph)] {
                draw_grad_card(mem_dc, S(rc), R(12), rgb(24, 30, 44), rgb(18, 22, 33), if st { rgb(59, 130, 246) } else { rgb(48, 58, 80) }, 190, 1.1);
                SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(238, 242, 252));
                let mut ra = S(RECT { left: rc.left + 16, top: rc.top, right: rc.right - 56, bottom: rc.bottom });
                DrawTextW(mem_dc, to_wide(lbl).as_ptr(), -1, &mut ra, DT_LEFT_VCENTER);
                draw_switch_scaled(mem_dc, SX(rc.right - 56), SY(rc.top + 19), f_scale, st);
            }

            SelectObject(mem_dc, f_sub); SetTextColor(mem_dc, rgb(135, 150, 175));
            let mut r3 = S(RECT { left: 204, top: 356, right: 820, bottom: 376 });
            DrawTextW(mem_dc, to_wide("音频与控制目标设备（支持同时选中多台，默认左侧）").as_ptr(), -1, &mut r3, DT_LEFT_VCENTER);

            for (rc, lbl, sel) in [
                (RC_T1_SEL_L, format!("{} 左侧 · {}", if l_sel { "✓" } else { "○" }, if l_ok { l_name.as_str() } else { "未连" }), l_sel),
                (RC_T1_SEL_R, format!("{} 右侧 · {}", if r_sel { "✓" } else { "○" }, if r_ok { r_name.as_str() } else { "未连" }), r_sel),
            ] {
                draw_grad_card(mem_dc, S(rc), R(11), if sel { rgb(26, 56, 108) } else { rgb(22, 27, 39) }, if sel { rgb(18, 38, 76) } else { rgb(17, 21, 31) }, if sel { rgb(56, 189, 248) } else { rgb(48, 58, 80) }, 190, if sel { 1.5 } else { 1.0 });
                SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, if sel { rgb(255, 255, 255) } else { rgb(148, 163, 184) });
                let mut rs = S(rc);
                DrawTextW(mem_dc, to_wide(&lbl).as_ptr(), -1, &mut rs, DT_CENTER_VCENTER);
            }
        }
        2 => {
            SelectObject(mem_dc, f_h2); SetTextColor(mem_dc, rgb(244, 247, 255));
            let mut rt = S(RECT { left: 204, top: 24, right: 820, bottom: 52 });
            DrawTextW(mem_dc, to_wide("双端消息通知互通与剪贴板同步").as_ptr(), -1, &mut rt, DT_LEFT_VCENTER);

            for (rc, lbl, primary) in [(RC_T2_SEND_NOTIF, "发送测试通知到手机", true), (RC_T2_SYNC_CLIP, "同步电脑剪贴板到手机", false)] {
                draw_grad_card(mem_dc, S(rc), R(12), if primary { rgb(44, 112, 242) } else { rgb(28, 35, 50) }, if primary { rgb(29, 78, 216) } else { rgb(20, 25, 37) }, if primary { rgb(96, 165, 250) } else { rgb(64, 80, 110) }, 190, 1.0);
                SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(255, 255, 255));
                let mut rl = S(rc);
                DrawTextW(mem_dc, to_wide(lbl).as_ptr(), -1, &mut rl, DT_CENTER_VCENTER);
            }

            let box_rc = RECT { left: 204, top: 164, right: 824, bottom: 430 };
            draw_grad_card(mem_dc, S(box_rc), R(14), rgb(20, 25, 37), rgb(16, 20, 30), rgb(48, 58, 80), 170, 1.0);
            SelectObject(mem_dc, f_sub); SetTextColor(mem_dc, rgb(185, 198, 220));
            let body = if notifs.is_empty() {
                "暂无手机通知 · 在手机端「互联」页开启通知转发或点击发送测试通知即可实时同步到此面板".to_string()
            } else {
                notifs.join("\n\n")
            };
            let mut rb = S(RECT { left: box_rc.left + 16, top: box_rc.top + 16, right: box_rc.right - 16, bottom: box_rc.bottom - 16 });
            DrawTextW(mem_dc, to_wide(&body).as_ptr(), -1, &mut rb, 0x0010); // DT_WORDBREAK
        }
        _ => {
            SelectObject(mem_dc, f_h2); SetTextColor(mem_dc, rgb(244, 247, 255));
            let mut rt = S(RECT { left: 204, top: 24, right: 820, bottom: 52 });
            DrawTextW(mem_dc, to_wide("安全快捷键与系统设置").as_ptr(), -1, &mut rt, DT_LEFT_VCENTER);

            let info_rc = RECT { left: 204, top: 84, right: 824, bottom: 256 };
            draw_grad_card(mem_dc, S(info_rc), R(14), rgb(20, 25, 37), rgb(16, 20, 30), rgb(48, 58, 80), 170, 1.0);
            SelectObject(mem_dc, f_sub); SetTextColor(mem_dc, rgb(195, 206, 226));
            let guide = "• 紧急切回电脑：快速连按两下 Esc / Ctrl+Alt+Esc / Ctrl+Shift+Esc\n\n• 断线防锁死保护：手机断开或超时 250ms 自动释放 Windows 键鼠\n\n• EdgeLink v2 免 ADB：TCP :27210 (ChaCha20 加密) + UDP :27212 (打洞复用)\n\n• 共享信任库：%APPDATA%\\EdgeLink\\peers.json (与 PocketFS 互通一次配对)";
            let mut rg = S(RECT { left: info_rc.left + 18, top: info_rc.top + 18, right: info_rc.right - 18, bottom: info_rc.bottom - 18 });
            DrawTextW(mem_dc, to_wide(guide).as_ptr(), -1, &mut rg, 0x0010);

            for (rc, lbl, tcol, bcol, brd) in [
                (RC_T3_TRAY, "最小化到系统托盘", rgb(28, 35, 50), rgb(20, 25, 37), rgb(64, 80, 110)),
                (RC_T3_QR_L2, "无线扫码激活 L2", rgb(44, 112, 242), rgb(29, 78, 216), rgb(96, 165, 250)),
                (RC_T3_HOTSPOT, "热点直连二维码", rgb(21, 114, 58), rgb(16, 86, 44), rgb(52, 211, 153)),
            ] {
                draw_grad_card(mem_dc, S(rc), R(12), tcol, bcol, brd, 190, 1.0);
                SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(255, 255, 255));
                let mut rtr = S(rc);
                DrawTextW(mem_dc, to_wide(lbl).as_ptr(), -1, &mut rtr, DT_CENTER_VCENTER);
            }
            if has_pocketfs {
                draw_grad_card(mem_dc, S(RC_T3_POCKETFS), R(12), rgb(22, 54, 104), rgb(16, 38, 76), rgb(56, 189, 248), 190, 1.0);
                SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(255, 255, 255));
                let mut rp = S(RC_T3_POCKETFS);
                DrawTextW(mem_dc, to_wide("联动挂载 Z: 盘 (PocketFS)").as_ptr(), -1, &mut rp, DT_CENTER_VCENTER);
            }
        }
    }

    if let Some((ref qr_title, ref qr_payload)) = qr_overlay {
        ui_gdiplus::draw_aa_alpha_rect(mem_dc, 0, 0, w, h, rgb(6, 9, 15), 185);
        let modal = RECT { left: 320, top: 76, right: 720, bottom: 444 };
        draw_grad_card(mem_dc, S(modal), R(16), rgb(22, 28, 42), rgb(15, 19, 30), rgb(56, 189, 248), 230, 1.8);
        SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(255, 255, 255));
        let mut rqt = S(RECT { left: modal.left + 12, top: modal.top + 12, right: modal.right - 12, bottom: modal.top + 44 });
        DrawTextW(mem_dc, to_wide(qr_title).as_ptr(), -1, &mut rqt, DT_CENTER_VCENTER);

        if let Some(m) = qr::encode_qr(qr_payload) {
            let box_size = (232.0 * f_scale) as i32;
            let cell = (box_size / (m.size as i32 + 4)).max(3);
            let total = cell * (m.size as i32 + 4);
            let ox = SX(520) - total / 2;
            let oy = SY(230) - total / 2;
            draw_grad_card(mem_dc, RECT { left: ox - 6, top: oy - 6, right: ox + total + 6, bottom: oy + total + 6 }, R(10), rgb(255, 255, 255), rgb(255, 255, 255), rgb(226, 232, 240), 255, 1.0);
            let black_br = CreateSolidBrush(rgb(15, 18, 25));
            for y in 0..m.size {
                for x in 0..m.size {
                    if m.get(x, y) {
                        let px = ox + ((x as i32) + 2) * cell;
                        let py = oy + ((y as i32) + 2) * cell;
                        FillRect(mem_dc, &RECT { left: px, top: py, right: px + cell, bottom: py + cell }, black_br);
                    }
                }
            }
            DeleteObject(black_br);
        }
        draw_grad_card(mem_dc, S(RC_QR_CLOSE), R(10), rgb(44, 54, 78), rgb(32, 40, 58), rgb(96, 115, 150), 190, 1.0);
        SelectObject(mem_dc, f_btn); SetTextColor(mem_dc, rgb(255, 255, 255));
        let mut rqc = S(RC_QR_CLOSE);
        DrawTextW(mem_dc, to_wide("关闭").as_ptr(), -1, &mut rqc, DT_CENTER_VCENTER);
    }

    // Bottom Status Capsule Bar
    let status_bar = RECT { left: 204, top: 466, right: 824, bottom: 494 };
    draw_grad_card(mem_dc, S(status_bar), R(8), rgb(17, 22, 34), rgb(14, 18, 28), rgb(42, 54, 78), 140, 1.0);
    draw_glow_dot(mem_dc, SX(218), SY(480), (3.2 * f_scale) as i32, if l_ok || r_ok { rgb(34, 197, 94) } else { rgb(56, 189, 248) });
    SelectObject(mem_dc, f_sub);
    SetTextColor(mem_dc, rgb(168, 182, 206));
    let mut rf = S(RECT { left: 230, top: 466, right: 816, bottom: 494 });
    DrawTextW(mem_dc, to_wide(&toast).as_ptr(), -1, &mut rf, DT_LEFT_VCENTER);

    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, 0x00CC_0020);
    DeleteObject(f_brand); DeleteObject(f_h2); DeleteObject(f_btn); DeleteObject(f_sub);
    SelectObject(mem_dc, old_bmp); DeleteObject(mem_bmp); DeleteDC(mem_dc);
}

unsafe extern "system" fn wnd_proc(hwnd: *mut c_void, msg: u32, _wp: usize, lp: isize) -> isize {
    match msg {
        WM_ERASEBKGND => 1,
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lp as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = 700;
            mmi.ptMinTrackSize.y = 450;
            0
        }
        WM_SIZE => {
            InvalidateRect(hwnd, null_mut(), 0);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut cr = RECT { left: 0, top: 0, right: WIN_W, bottom: WIN_H };
            GetClientRect(hwnd, &mut cr);
            render_frame(hdc, cr.right.max(1), cr.bottom.max(1));
            EndPaint(hwnd, &ps);
            0
        }
        WM_TIMER => { InvalidateRect(hwnd, null_mut(), 0); 0 }
        WM_MOUSEMOVE => {
            let mut cr = RECT { left: 0, top: 0, right: WIN_W, bottom: WIN_H };
            GetClientRect(hwnd, &mut cr);
            let raw_x = (lp & 0xFFFF) as i16 as i32;
            let raw_y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let x = raw_x * WIN_W / cr.right.max(1);
            let y = raw_y * WIN_H / cr.bottom.max(1);
            if let Some(a) = APP.get() {
                let mut g = a.lock().unwrap_or_else(PoisonError::into_inner);
                if (g.hover_x - x).abs() > 2 || (g.hover_y - y).abs() > 2 {
                    g.hover_x = x;
                    g.hover_y = y;
                    InvalidateRect(hwnd, null_mut(), 0);
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let mut cr = RECT { left: 0, top: 0, right: WIN_W, bottom: WIN_H };
            GetClientRect(hwnd, &mut cr);
            let raw_x = (lp & 0xFFFF) as i16 as i32;
            let raw_y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let x = raw_x * WIN_W / cr.right.max(1);
            let y = raw_y * WIN_H / cr.bottom.max(1);
            if let Some(a) = APP.get() {
                if a.lock().unwrap_or_else(PoisonError::into_inner).qr_overlay.is_some() {
                    if RC_QR_CLOSE.contains(x, y) {
                        a.lock().unwrap_or_else(PoisonError::into_inner).qr_overlay = None;
                        InvalidateRect(hwnd, null_mut(), 0);
                    }
                    return 0;
                }
                // Sidebar tab switch
                for (id, _, rc) in NAV_TABS {
                    if rc.contains(x, y) {
                        a.lock().unwrap_or_else(PoisonError::into_inner).tab = id;
                        InvalidateRect(hwnd, null_mut(), 0);
                        return 0;
                    }
                }
                let cur_tab = a.lock().unwrap_or_else(PoisonError::into_inner).tab;
                match cur_tab {
                    0 => {
                        if RC_CARD_L.contains(x, y) {
                            toggle_device_selection(0);
                        } else if RC_CARD_R.contains(x, y) {
                            toggle_device_selection(1);
                        } else if RC_T0_EDGE.contains(x, y) {
                            let en = { let g = a.lock().unwrap_or_else(PoisonError::into_inner); let mut c = g.hook_ctx.lock().unwrap_or_else(PoisonError::into_inner); c.enabled = !c.enabled; c.enabled };
                            set_toast(if en { "边缘穿屏已开启 · 抵住边缘轻推即可穿越" } else { "边缘穿屏已暂停" });
                        } else if RC_T0_SYNC.contains(x, y) {
                            silent_sync_devices();
                        } else if RC_T0_SWAP.contains(x, y) {
                            {
                                let mut guard_g = a.lock().unwrap_or_else(PoisonError::into_inner);
                                let g = &mut *guard_g;
                                std::mem::swap(&mut g.left_name, &mut g.right_name);
                                std::mem::swap(&mut g.left_serial, &mut g.right_serial);
                                std::mem::swap(&mut g.left_rtt_ms, &mut g.right_rtt_ms);
                                std::mem::swap(&mut g.left_tier, &mut g.right_tier);
                                std::mem::swap(&mut g.left_session, &mut g.right_session);
                                std::mem::swap(&mut g.left_session, &mut g.right_session);
                                std::mem::swap(&mut g.left_serial, &mut g.right_serial);
                                std::mem::swap(&mut g.left_ip, &mut g.right_ip);
                                std::mem::swap(&mut g.left_tier, &mut g.right_tier);
                                let mut guard_c = g.hook_ctx.lock().unwrap_or_else(PoisonError::into_inner);
                                let c = &mut *guard_c;
                                std::mem::swap(&mut c.topology.left_phone, &mut c.topology.right_phone);
                                std::mem::swap(&mut c.left_conn, &mut c.right_conn);
                                drop(guard_c);
                                refresh_primary_audio_target(g);
                                persist_config(g);
                            }
                            set_toast("已互换左右两侧手机位置");
                        } else if RC_T0_QR_L2.contains(x, y) {
                            let (qr_payload, _pass) = edgelink_pc::start_wireless_adb_qr_wizard();
                            a.lock().unwrap_or_else(PoisonError::into_inner).qr_overlay = Some(("无线调试扫码激活 L2 原生光标".to_string(), qr_payload));
                            InvalidateRect(hwnd, null_mut(), 0);
                        } else if RC_T0_HOTSPOT.contains(x, y) {
                            let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "EdgeFlow".to_string());
                            let qr_payload = format!("WIFI:T:WPA;S:{}-Hotspot;P:edgeflow2026;;", pc_name);
                            a.lock().unwrap_or_else(PoisonError::into_inner).qr_overlay = Some(("Windows 移动热点直连二维码".to_string(), qr_payload));
                            thread::spawn(|| {
                                let _ = Command::new("powershell")
                                    .args(["-NoProfile", "-Command", "$cp=[Windows.Networking.Connectivity.NetworkInformation,Windows.Networking.Connectivity,ContentType=WindowsRuntime]::GetInternetConnectionProfile(); if($cp){$tm=[Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager,Windows.Networking.NetworkOperators,ContentType=WindowsRuntime]::CreateFromConnectionProfile($cp); $null=$tm.StartTetheringAsync()}"])
                                    .creation_flags(CREATE_NO_WINDOW)
                                    .output();
                            });
                            InvalidateRect(hwnd, null_mut(), 0);
                            set_toast("已尝试拉起 Windows 移动热点并生成直连二维码");
                        } else if RC_T0_POCKETFS.contains(x, y) {
                            let p_opt = a.lock().unwrap_or_else(PoisonError::into_inner).pocketfs_path.clone();
                            if let Some(p) = p_opt {
                                thread::spawn(move || { let _ = Command::new(p).spawn(); });
                                set_toast("已联动拉起 PocketFS");
                            }
                        }
                    }
                    1 => {
                        if RC_T1_CS.contains(x, y) {
                            let cs = { let mut g = a.lock().unwrap_or_else(PoisonError::into_inner); g.center_stage_on = !g.center_stage_on; g.center_stage_on };
                            send_cam_ctrl_all(format!("{{\"cmd\":\"center_stage\",\"enabled\":{}}}", cs));
                            set_toast(if cs { "Center Stage 智能跟拍已开启" } else { "Center Stage 智能跟拍已关闭" });
                        } else if RC_T1_LENS.contains(x, y) {
                            send_cam_ctrl_all("{\"cmd\":\"front_back\"}".to_string());
                            set_toast("已发送前/后置摄像头切换指令");
                        } else if RC_T1_TORCH.contains(x, y) {
                            let q = cam_preview::rotate_preview_90();
                            set_toast(&format!("已旋转摄像头画面至 {}°", (q as u32) * 90));
                        } else if RC_T1_VCAM.contains(x, y) {
                            thread::spawn(|| {
                                let dll = config::find_vcam_dll();
                                let _ = Command::new("regsvr32.exe").args(["/s", &dll.to_string_lossy()]).creation_flags(CREATE_NO_WINDOW).status();
                            });
                            set_toast("已注册虚拟摄像头 EdgeFlow Wireless Camera");
                        } else if RC_T1_PREVIEW.contains(x, y) {
                            cam_preview::show_preview_window();
                            set_toast("已打开摄像头实时画面窗口");
                        } else if RC_T1_PH2PC.contains(x, y) {
                            let on = { let g = lock(a); let on = !g.phone_to_pc_audio.load(Ordering::Acquire); g.phone_to_pc_audio.store(on, Ordering::Release); persist_config(&g); on };
                            set_toast(if on { "已开启: 手机声音 → 电脑/耳机" } else { "已关闭: 手机声音 → 电脑/耳机" });
                        } else if RC_T1_PC2PH.contains(x, y) {
                            let on = { let g = a.lock().unwrap_or_else(PoisonError::into_inner); let next = !g.pc_to_phone_audio.load(Ordering::Acquire); g.pc_to_phone_audio.store(next, Ordering::Release); persist_config(&g); next };
                            set_toast(if on { "已开启: 电脑声音 → 手机/耳机 (IMA-ADPCM 384kbps)" } else { "已关闭: 电脑声音 → 手机/耳机" });
                        } else if RC_T1_SEL_L.contains(x, y) {
                            toggle_device_selection(0);
                        } else if RC_T1_SEL_R.contains(x, y) {
                            toggle_device_selection(1);
                        }
                    }
                    2 => {
                        if RC_T2_SEND_NOTIF.contains(x, y) {
                            edgelink_pc::send_to_selected_sessions(
                                TCP_NOTIFICATION,
                                "EdgeFlow 电脑通知|双端加密消息通知互通已连接！".as_bytes(),
                            );
                            set_toast("已发送加密通知到手机状态栏");
                        } else if RC_T2_SYNC_CLIP.contains(x, y) {
                            if let Some(txt) = read_pc_clipboard() {
                                let preview: String = txt.chars().take(28).collect();
                                edgelink_pc::send_to_selected_sessions(TCP_CLIPBOARD_SYNC, txt.as_bytes());
                                set_toast(&format!("已加密同步电脑剪贴板到手机: {}", preview));
                            } else {
                                set_toast("电脑剪贴板为空");
                            }
                        }
                    }
                    3 => {
                        if RC_T3_TRAY.contains(x, y) {
                            ShowWindow(hwnd, SW_HIDE);
                        } else if RC_T3_QR_L2.contains(x, y) {
                            let (qr_payload, _pass) = edgelink_pc::start_wireless_adb_qr_wizard();
                            a.lock().unwrap_or_else(PoisonError::into_inner).qr_overlay = Some(("无线调试扫码激活 L2 原生光标".to_string(), qr_payload));
                            InvalidateRect(hwnd, null_mut(), 0);
                        } else if RC_T3_HOTSPOT.contains(x, y) {
                            let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "EdgeFlow".to_string());
                            let qr_payload = format!("WIFI:T:WPA;S:{}-Hotspot;P:edgeflow2026;;", pc_name);
                            a.lock().unwrap_or_else(PoisonError::into_inner).qr_overlay = Some(("Windows 移动热点直连二维码".to_string(), qr_payload));
                            thread::spawn(|| {
                                let _ = Command::new("powershell")
                                    .args(["-NoProfile", "-Command", "$cp=[Windows.Networking.Connectivity.NetworkInformation,Windows.Networking.Connectivity,ContentType=WindowsRuntime]::GetInternetConnectionProfile(); if($cp){$tm=[Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager,Windows.Networking.NetworkOperators,ContentType=WindowsRuntime]::CreateFromConnectionProfile($cp); $null=$tm.StartTetheringAsync()}"])
                                    .creation_flags(CREATE_NO_WINDOW)
                                    .output();
                            });
                            InvalidateRect(hwnd, null_mut(), 0);
                            set_toast("已尝试拉起 Windows 移动热点并生成直连二维码");
                        } else if RC_T3_POCKETFS.contains(x, y) {
                            let p_opt = a.lock().unwrap_or_else(PoisonError::into_inner).pocketfs_path.clone();
                            if let Some(p) = p_opt {
                                thread::spawn(move || {
                                    let _ = Command::new(p).spawn();
                                });
                                set_toast("已联动拉起 PocketFS (共享 %APPDATA%\\EdgeLink\\peers.json 信任库)");
                            }
                        }
                    }
                    _ => {}
                }
            }
            0
        }
        WM_TRAYICON => {
            if (lp as usize) == WM_LBUTTONDBLCLK { ShowWindow(hwnd, SW_RESTORE); SetForegroundWindow(hwnd); }
            0
        }
        WM_CLOSE | WM_DESTROY => {
            let nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, uFlags: 0, uCallbackMessage: 0, hIcon: null_mut(), szTip: [0; 128], dwState: 0, dwStateMask: 0, szInfo: [0; 256], uVersion: 0, szInfoTitle: [0; 64], dwInfoFlags: 0, guidItem: [0; 16], hBalloonIcon: null_mut() };
            Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, _wp, lp),
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn send_cam_ctrl_all(cmd_json: String) {
    edgelink_pc::send_to_selected_sessions(TCP_CAM_CTRL, cmd_json.as_bytes());
}

fn toggle_device_selection(slot: u8) {
    let Some(a) = APP.get() else { return; };
    let msg = {
        let mut g = a.lock().unwrap_or_else(PoisonError::into_inner);
        if slot == 0 {
            if g.left_selected && !g.right_selected {
                // Keep at least one device selected
                "至少需保留一台已选设备".to_string()
            } else {
                g.left_selected = !g.left_selected;
                refresh_primary_audio_target(&g);
                persist_config(&g);
                selection_summary(&g)
            }
        } else {
            if g.right_selected && !g.left_selected {
                "至少需保留一台已选设备".to_string()
            } else {
                g.right_selected = !g.right_selected;
                refresh_primary_audio_target(&g);
                persist_config(&g);
                selection_summary(&g)
            }
        }
    };
    set_toast(&msg);
}

fn selection_summary(g: &AppState) -> String {
    match (g.left_selected, g.right_selected) {
        (true, true) => format!("当前已同时选中两台设备：{} + {}", g.left_name, g.right_name),
        (true, false) => format!("当前优先设备：左侧 ({})", g.left_name),
        (false, true) => format!("当前优先设备：右侧 ({})", g.right_name),
        (false, false) => "未选中设备".to_string(),
    }
}

/// Card subtitle: RTT plus input latency percentiles once enough samples exist.
fn online_meta(slot: usize, rtt_ms: f64) -> String {
    let (lat, _) = edgelink_pc::latency_summary(slot);
    if lat.count >= 20 {
        format!("在线 · RTT {:.1}ms · 输入 P50 {:.1} / P99 {:.1}ms", rtt_ms, lat.p50_us as f64 / 1000.0, lat.p99_us as f64 / 1000.0)
    } else {
        format!("在线 · RTT {:.1}ms", rtt_ms)
    }
}

fn latency_json(slot: usize) -> String {
    let (l, bound) = edgelink_pc::latency_summary(slot);
    format!(
        "{{\"n\":{},\"p50\":{:.2},\"p90\":{:.2},\"p99\":{:.2},\"max\":{:.2},\"err\":{}}}",
        l.count,
        l.p50_us as f64 / 1000.0,
        l.p90_us as f64 / 1000.0,
        l.p99_us as f64 / 1000.0,
        l.max_us as f64 / 1000.0,
        bound.map(|b| format!("{:.2}", b as f64 / 1000.0)).unwrap_or_else(|| "null".into())
    )
}

/// Rebuilds the PC -> phone audio sinks from the selected, connected sessions.
fn refresh_primary_audio_target(g: &AppState) {
    let mut sinks = lock(&g.pc_audio_sinks);
    sinks.clear();
    if g.left_selected {
        if let Some(s) = g.left_session.as_ref().filter(|s| s.is_alive()) {
            sinks.push(s.audio_sink());
        }
    }
    if g.right_selected {
        if let Some(s) = g.right_session.as_ref().filter(|s| s.is_alive()) {
            sinks.push(s.audio_sink());
        }
    }
}

fn build_state_json() -> String {
    let Some(a) = APP.get() else { return "{}".to_string(); };
    let g = a.lock().unwrap_or_else(PoisonError::into_inner);
    let c = g.hook_ctx.lock().unwrap_or_else(PoisonError::into_inner);
    let active = match c.topology.active {
        ActiveScreen::LeftPhone => "left",
        ActiveScreen::RightPhone => "right",
        ActiveScreen::Pc => "pc",
    };
    let primary = if g.left_selected && g.right_selected { "both" } else if g.right_selected { "right" } else { "left" };
    let notifs_json: Vec<String> = g.notifications.iter().map(|n| format!("\"{}\"", json_escape(n))).collect();
    format!(
        "{{\"left_ok\":{},\"left_name\":\"{}\",\"left_rtt\":{:.2},\"right_ok\":{},\"right_name\":\"{}\",\"right_rtt\":{:.2},\"pc_w\":{},\"pc_h\":{},\"active\":\"{}\",\"primary\":\"{}\",\"left_sel\":{},\"right_sel\":{},\"edge_on\":{},\"ph2pc\":{},\"pc2ph\":{},\"pc_audio_pkts\":{},\"cam_live\":{},\"cam_rot\":{},\"toast\":\"{}\",\"always_verify\":{},\"acoustic_pairing\":{},\"fingerprint\":\"{}\",\"lat\":[{},{}],\"notifs\":[{}]}}",
        g.left_session.as_ref().is_some_and(|s| s.is_alive()),
        json_escape(&g.left_name),
        g.left_rtt_ms,
        g.right_session.as_ref().is_some_and(|s| s.is_alive()),
        json_escape(&g.right_name),
        g.right_rtt_ms,
        c.topology.pc_rect.width,
        c.topology.pc_rect.height,
        active,
        primary,
        g.left_selected,
        g.right_selected,
        c.enabled,
        g.phone_to_pc_audio.load(Ordering::Acquire),
        g.pc_to_phone_audio.load(Ordering::Acquire),
        g.pc_audio_pkts.load(Ordering::Relaxed),
        web_ui::cam_hub().is_streaming(),
        g.cam_rot,
        json_escape(&g.toast),
        g.always_verify,
        g.acoustic_pairing,
        json_escape(&edgelink_pc::local_fingerprint()),
        latency_json(0),
        latency_json(1),
        notifs_json.join(","),
    )
}

fn handle_web_action(cmd: &str) -> String {
    let Some(a) = APP.get() else { return "{\"ok\":false}".to_string(); };
    match cmd {
        "toggle_edge" => {
            let en = { let g = a.lock().unwrap_or_else(PoisonError::into_inner); let mut c = g.hook_ctx.lock().unwrap_or_else(PoisonError::into_inner); c.enabled = !c.enabled; c.enabled };
            set_toast(if en { "边缘穿屏已开启 · 抵住边缘轻推即可穿越" } else { "边缘穿屏已暂停" });
        }
        "sync" => silent_sync_devices(),
        "swap" => {
            {
                let mut guard_g = a.lock().unwrap_or_else(PoisonError::into_inner);
                let g = &mut *guard_g;
                std::mem::swap(&mut g.left_name, &mut g.right_name);
                std::mem::swap(&mut g.left_rtt_ms, &mut g.right_rtt_ms);
                std::mem::swap(&mut g.left_session, &mut g.right_session);
                                std::mem::swap(&mut g.left_serial, &mut g.right_serial);
                                std::mem::swap(&mut g.left_ip, &mut g.right_ip);
                                std::mem::swap(&mut g.left_tier, &mut g.right_tier);
                let mut guard_c = g.hook_ctx.lock().unwrap_or_else(PoisonError::into_inner);
                let c = &mut *guard_c;
                std::mem::swap(&mut c.topology.left_phone, &mut c.topology.right_phone);
                std::mem::swap(&mut c.left_conn, &mut c.right_conn);
                drop(guard_c);
                refresh_primary_audio_target(g);
            }
            set_toast("已互换左右两侧手机位置");
        }
        "primary_left" => toggle_device_selection(0),
        "primary_right" => toggle_device_selection(1),
        "front_back" => {
            send_cam_ctrl_all("{\"cmd\":\"front_back\"}".to_string());
            set_toast("已发送前/后置摄像头切换指令");
        }
        "rotate" => {
            let q = { let mut g = a.lock().unwrap_or_else(PoisonError::into_inner); g.cam_rot = (g.cam_rot + 1) % 4; g.cam_rot };
            set_toast(&format!("已旋转摄像头画面至 {}°", (q as u32) * 90));
        }
        "zoom_in" => {
            let z = { let mut g = a.lock().unwrap_or_else(PoisonError::into_inner); g.zoom_level = (g.zoom_level + 0.5).min(5.0); g.zoom_level };
            send_cam_ctrl_all(format!("{{\"cmd\":\"zoom\",\"ratio\":{:.2}}}", z));
            set_toast(&format!("摄像头变焦倍率 {:.1}x", z));
        }
        "zoom_out" => {
            let z = { let mut g = a.lock().unwrap_or_else(PoisonError::into_inner); g.zoom_level = (g.zoom_level - 0.5).max(0.6); g.zoom_level };
            send_cam_ctrl_all(format!("{{\"cmd\":\"zoom\",\"ratio\":{:.2}}}", z));
            set_toast(&format!("摄像头变焦倍率 {:.1}x", z));
        }
        "torch" => {
            let on = { let mut g = a.lock().unwrap_or_else(PoisonError::into_inner); g.torch_on = !g.torch_on; g.torch_on };
            send_cam_ctrl_all(format!("{{\"cmd\":\"torch\",\"enabled\":{}}}", on));
            set_toast(if on { "已开启手机补光灯" } else { "已关闭手机补光灯" });
        }
        "vcam" => {
            thread::spawn(|| {
                let dll = config::find_vcam_dll();
                let _ = Command::new("regsvr32.exe").args(["/s", &dll.to_string_lossy()]).creation_flags(CREATE_NO_WINDOW).status();
            });
            set_toast("已注册虚拟摄像头 EdgeFlow Wireless Camera");
        }
        "toggle_ph2pc" => {
            let on = { let g = lock(a); let on = !g.phone_to_pc_audio.load(Ordering::Acquire); g.phone_to_pc_audio.store(on, Ordering::Release); persist_config(&g); on };
            set_toast(if on { "已开启: 手机声音 → 电脑/耳机" } else { "已关闭: 手机声音 → 电脑/耳机" });
        }
        "toggle_pc2ph" => {
            let on = { let g = a.lock().unwrap_or_else(PoisonError::into_inner); let next = !g.pc_to_phone_audio.load(Ordering::Acquire); g.pc_to_phone_audio.store(next, Ordering::Release); next };
            set_toast(if on { "已开启: 电脑声音 → 手机喇叭" } else { "已关闭: 电脑声音 → 手机喇叭" });
        }
        "toggle_always_verify" => {
            let on = { let mut g = lock(a); g.always_verify = !g.always_verify; persist_config(&g); g.always_verify };
            set_toast(if on { "已开启：每次连接都需双端输入验证码" } else { "已关闭：受信任设备自动重连" });
        }
        "export_latency" => match edgelink_pc::export_latency_csv() {
            Ok(p) => set_toast(&format!("延迟样本已导出：{}", p.display())),
            Err(e) => set_toast(&format!("导出失败：{e}")),
        },
        "reset_latency" => {
            edgelink_pc::reset_latency();
            set_toast("已清空延迟统计，重新开始采样");
        }
        "toggle_acoustic_pairing" => {
            let on = { let mut g = lock(a); g.acoustic_pairing = !g.acoustic_pairing; persist_config(&g); g.acoustic_pairing };
            set_toast(if on { "已开启声波配对：配对时扬声器播放近超声验证码" } else { "已关闭声波配对" });
        }
        "forget_left" | "forget_right" => {
            let id = { let g = lock(a); if cmd == "forget_left" { g.left_serial.clone() } else { g.right_serial.clone() } };
            if !id.is_empty() && edgelink_pc::forget_device(&id) {
                set_toast("已移除设备信任，下次连接需重新双端验证");
            } else {
                set_toast("该位置没有受信任的设备");
            }
        }
        "send_notif" => {
            let n = edgelink_pc::send_to_selected_sessions(TCP_NOTIFICATION, "EdgeFlow 电脑通知|双端消息通知互通已连接！".as_bytes());
            set_toast(if n > 0 { "已发送测试通知到手机状态栏" } else { "没有已连接的手机" });
        }
        "sync_clip" => {
            if let Some(txt) = read_pc_clipboard() {
                let preview: String = txt.chars().take(28).collect();
                let n = edgelink_pc::send_to_selected_sessions(TCP_CLIPBOARD_SYNC, txt.as_bytes());
                set_toast(&if n > 0 { format!("已同步电脑剪贴板到手机: {}", preview) } else { "没有已连接的手机".to_string() });
            } else {
                set_toast("电脑剪贴板为空");
            }
        }
        _ => {}
    }
    "{\"ok\":true}".to_string()
}

fn main() {
    enable_per_monitor_dpi();
    ui_gdiplus::init_gdiplus();
    let saved_cfg = config::EdgeFlowConfig::load();
    let pc_rect = VirtualScreenRect::query();
    let left_ring = AudioClockRing::new();
    let right_ring = AudioClockRing::new();
    spawn_wasapi_mixer(left_ring.clone(), right_ring);

    let pc_to_phone_audio = Arc::new(AtomicBool::new(saved_cfg.pc_to_phone_audio));
    let pc_audio_sinks: Arc<Mutex<Vec<AudioSink>>> = Arc::new(Mutex::new(Vec::new()));
    let pc_audio_pkts = Arc::new(AtomicU64::new(0));
    spawn_wasapi_loopback_to_phone(pc_to_phone_audio.clone(), pc_audio_sinks.clone(), pc_audio_pkts.clone());

    let hook_ctx = Arc::new(Mutex::new(HookContext::new(TopologyStateMachine::new(pc_rect))));
    init_hook_context(hook_ctx.clone());
    thread::spawn(|| run_hook_loop());

    let pocketfs_path = detect_pocketfs_path(&config::app_root());
    let app_state = Arc::new(Mutex::new(AppState {
        hwnd: 0, tab: 0, hover_x: -1, hover_y: -1, hook_ctx,
        left_name: "左侧设备".to_string(), right_name: "右侧设备".to_string(),
        left_serial: saved_cfg.left_serial, right_serial: saved_cfg.right_serial,
        left_ip: String::new(), right_ip: String::new(),
        left_rtt_ms: 0.0, right_rtt_ms: 0.0,
        left_tier: "L0".to_string(), right_tier: "L0".to_string(),
        left_session: None, right_session: None,
        qr_overlay: None,
        audio_ring: left_ring.clone(), pocketfs_path,
        center_stage_on: true,
        phone_to_pc_audio: Arc::new(AtomicBool::new(saved_cfg.phone_to_pc_audio)),
        pc_to_phone_audio, pc_audio_sinks, pc_audio_pkts,
        always_verify: saved_cfg.always_verify,
        acoustic_pairing: saved_cfg.acoustic_pairing,
        left_selected: saved_cfg.left_selected, right_selected: saved_cfg.right_selected,
        notifications: Vec::new(),
        toast: "正在自动发现并连接设备...".to_string(), active_drag: None,
        cam_rot: 0, zoom_level: 1.0, torch_on: false,
    }));
    let _ = APP.set(app_state.clone());

    edgelink_pc::spawn_reconnect_supervisor(left_ring);
    cam_preview::init_preview_window();
    spawn_edge_drop_strips(pc_rect, Arc::new(handle_edge_drop));
    web_ui::spawn_web_ui_server(Arc::new(build_state_json), Arc::new(handle_web_action));

    unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let ico_path = to_wide(&config::find_icon_path().to_string_lossy());
        let custom_icon = LoadImageW(null_mut(), ico_path.as_ptr(), 1, 0, 0, 0x0010 | 0x0040);
        let app_icon = if custom_icon.is_null() { LoadIconW(null_mut(), 32512 as *const u16) } else { custom_icon };
        let cls = to_wide("EdgeFlow2UltimateUI");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, style: 3, lpfnWndProc: wnd_proc,
            cbClsExtra: 0, cbWndExtra: 0, hInstance: hinst,
            hIcon: app_icon, hCursor: LoadCursorW(null_mut(), 32512 as *const u16),
            hbrBackground: CreateSolidBrush(rgb(15, 18, 25)),
            lpszMenuName: null_mut(), lpszClassName: cls.as_ptr(), hIconSm: app_icon,
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            0, cls.as_ptr(), to_wide("EdgeFlow").as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME,
            160, 120, WIN_W, WIN_H, null_mut(), null_mut(), hinst, null_mut(),
        );
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, 20, &dark, 4);
        app_state.lock().unwrap_or_else(PoisonError::into_inner).hwnd = hwnd as usize;
        SetTimer(hwnd, 1, 300, null_mut());

        let mut tip = [0u16; 128];
        for (i, c) in "EdgeFlow 2.0 (双击恢复)".encode_utf16().enumerate().take(127) { tip[i] = c; }
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP, uCallbackMessage: WM_TRAYICON,
            hIcon: app_icon, szTip: tip, dwState: 0, dwStateMask: 0, szInfo: [0; 256],
            uVersion: 0, szInfoTitle: [0; 64], dwInfoFlags: 0, guidItem: [0; 16], hBalloonIcon: null_mut(),
        };
        Shell_NotifyIconW(NIM_ADD, &nid);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        silent_sync_devices();

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
