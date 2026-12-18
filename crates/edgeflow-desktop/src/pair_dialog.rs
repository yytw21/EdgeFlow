//! Native, always-on-top pairing dialog (PC half of the two-sided verification).
//!
//! Shows the requesting phone's verified identity (name, device id, key fingerprint, IP), the
//! PC's one-time code (to be typed on the phone) and an input box for the code shown on the
//! phone. The link only becomes active when the code typed here is correct, the user clicks
//! 「确认设备」, **and** the phone user does the same on their side.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};

use edgeflow_hid_pc::win32::{to_wide, MSG};
use edgeflow_net::link_session::{
    PairError, PendingPairing, SecureSession, PAIRING_TIMEOUT, PEER_CONFIRMED, PEER_GONE, PEER_REJECTED,
};

type Hwnd = *mut c_void;

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    wnd_proc: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
    cls_extra: i32,
    wnd_extra: i32,
    instance: *mut c_void,
    icon: *mut c_void,
    cursor: *mut c_void,
    background: *mut c_void,
    menu_name: *const u16,
    class_name: *const u16,
    icon_sm: *mut c_void,
}


#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32,
        parent: Hwnd, menu: *mut c_void, inst: *mut c_void, param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn DestroyWindow(h: Hwnd) -> i32;
    fn PostQuitMessage(code: i32);
    fn GetMessageW(m: *mut MSG, h: Hwnd, a: u32, b: u32) -> i32;
    fn IsDialogMessageW(h: Hwnd, m: *mut MSG) -> i32;
    fn TranslateMessage(m: *const MSG) -> i32;
    fn DispatchMessageW(m: *const MSG) -> isize;
    fn SetWindowTextW(h: Hwnd, s: *const u16) -> i32;
    fn GetWindowTextW(h: Hwnd, s: *mut u16, n: i32) -> i32;
    fn EnableWindow(h: Hwnd, en: i32) -> i32;
    fn SendMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
    fn PostMessageW(h: Hwnd, m: u32, w: usize, l: isize) -> i32;
    fn SetTimer(h: Hwnd, id: usize, ms: u32, f: *const c_void) -> usize;
    fn SetWindowLongPtrW(h: Hwnd, idx: i32, v: isize) -> isize;
    fn GetWindowLongPtrW(h: Hwnd, idx: i32) -> isize;
    fn GetSystemMetrics(i: i32) -> i32;
    fn SetForegroundWindow(h: Hwnd) -> i32;
    fn SetFocus(h: Hwnd) -> Hwnd;
    fn ShowWindow(h: Hwnd, cmd: i32) -> i32;
    fn MessageBeep(t: u32) -> i32;
    fn GetDpiForSystem() -> u32;
    fn LoadCursorW(inst: *mut c_void, name: *const u16) -> *mut c_void;
    fn GetSysColorBrush(i: i32) -> *mut c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateFontW(
        h: i32, w: i32, esc: i32, ori: i32, weight: i32, it: u32, ul: u32, so: u32, cs: u32,
        op: u32, cp: u32, q: u32, pf: u32, face: *const u16,
    ) -> *mut c_void;
}

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_SETFONT: u32 = 0x0030;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const EM_LIMITTEXT: u32 = 0x00C5;
const WM_APP_STATUS: u32 = 0x8001;

const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_BORDER: u32 = 0x0080_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_DLGMODALFRAME: u32 = 0x0000_0001;
const ES_CENTER: u32 = 0x0001;
const ES_NUMBER: u32 = 0x2000;
const SS_CENTER: u32 = 0x0001;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const GWLP_USERDATA: i32 = -21;

const ID_EDIT: usize = 101;
const ID_OK: usize = 102;
const ID_REJECT: usize = 103;

// WM_APP_STATUS wparam actions
const ACT_REENABLE: usize = 1;
const ACT_CLOSE_LATER: usize = 2;
/// Text is a code heard from the phone's speaker: put it in the input box.
const ACT_FILL_CODE: usize = 3;
const ACT_INFO: usize = 4;

pub type PairCallback = Box<dyn FnOnce(Result<SecureSession, String>) + Send>;

struct DlgState {
    pending: Arc<Mutex<Option<PendingPairing>>>,
    peer_state: Arc<std::sync::atomic::AtomicU8>,
    on_done: Arc<Mutex<Option<PairCallback>>>,
    busy: Arc<AtomicBool>,
    h_edit: Hwnd,
    h_ok: Hwnd,
    h_reject: Hwnd,
    h_status: Hwnd,
    started: Instant,
    close_at: Option<Instant>,
    last_peer: u8,
    /// Near-ultrasonic playback of the PC code (stopped when the dialog closes).
    sound: Option<u64>,
    /// Microphone listener for the phone's code (stopped when the dialog closes).
    mic_stop: Option<Arc<AtomicBool>>,
    /// Scan-to-pair: the phone proved it scanned this PC's QR code; no code to type.
    scan: bool,
}

fn set_text(h: Hwnd, s: &str) {
    let w = to_wide(s);
    unsafe {
        SetWindowTextW(h, w.as_ptr());
    }
}

fn group_code(code: &str) -> String {
    if code.len() == 6 {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_string()
    }
}

/// Opens the dialog on its own UI thread. `on_done` runs exactly once with the final result.
pub fn show(pending: PendingPairing, on_done: PairCallback) {
    thread::spawn(move || unsafe { run(pending, on_done) });
}

unsafe fn run(pending: PendingPairing, on_done: PairCallback) {
    static REGISTER: Once = Once::new();
    let class = to_wide("EdgeFlowPairDialog");
    let hinst = GetModuleHandleW(null_mut());
    REGISTER.call_once(|| {
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            wnd_proc,
            cls_extra: 0,
            wnd_extra: 0,
            instance: hinst,
            icon: null_mut(),
            cursor: LoadCursorW(null_mut(), 32512 as *const u16),
            background: GetSysColorBrush(15), // COLOR_BTNFACE
            menu_name: null_mut(),
            class_name: class.as_ptr(),
            icon_sm: null_mut(),
        };
        RegisterClassExW(&wc);
    });

    let dpi = GetDpiForSystem().max(96) as i32;
    let s = |v: i32| v * dpi / 96;
    let (w, h) = (s(440), s(494));
    let x = (GetSystemMetrics(0) - w) / 2;
    let y = (GetSystemMetrics(1) - h) / 2;
    let title = to_wide("EdgeFlow · 新设备请求连接");
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_DLGMODALFRAME,
        class.as_ptr(),
        title.as_ptr(),
        WS_CAPTION | WS_SYSMENU,
        x, y, w, h,
        null_mut(), null_mut(), hinst, null_mut(),
    );
    if hwnd.is_null() {
        pending.reject();
        on_done(Err("无法创建配对窗口".into()));
        return;
    }

    let face = to_wide("Microsoft YaHei UI");
    let font = CreateFontW(-s(15), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    let font_bold = CreateFontW(-s(15), 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    let font_code = CreateFontW(-s(40), 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Consolas").as_ptr());
    let font_input = CreateFontW(-s(26), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Consolas").as_ptr());

    let child = |cls: &str, text: &str, style: u32, x: i32, y: i32, cw: i32, ch: i32, id: usize, f: *mut c_void| {
        let hc = CreateWindowExW(
            0,
            to_wide(cls).as_ptr(),
            to_wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            s(x), s(y), s(cw), s(ch),
            hwnd, id as *mut c_void, hinst, null_mut(),
        );
        SendMessageW(hc, WM_SETFONT, f as usize, 1);
        hc
    };

    let info = &pending.info;
    child("STATIC", "以下设备请求与本机建立加密连接：", 0, 20, 14, 400, 22, 0, font_bold);
    let details = format!(
        "设备名称：{}\r\n设备 ID：{}\r\n密钥指纹：{}\r\nIP 地址：{}\r\n控制级别：{}",
        info.name, info.device_id, info.fingerprint, info.ip, info.hid_tier
    );
    child("STATIC", &details, 0, 20, 40, 400, 110, 0, font);
    let scan = pending.is_scan_mode();
    if scan {
        child("STATIC", "📷 这台手机已扫描本机二维码，并通过了密钥验证。", 0, 20, 170, 400, 24, 0, font_bold);
        child(
            "STATIC",
            "请核对上方的设备名称和指纹，确认是你自己的手机后点击「确认设备」。如果不是你刚刚扫码的手机，请点「拒绝」。",
            0, 20, 204, 400, 70, 0, font,
        );
    } else {
        child("STATIC", "① 请在手机上输入本机验证码：", 0, 20, 158, 400, 22, 0, font_bold);
        child("STATIC", &group_code(&pending.local_code), SS_CENTER, 20, 182, 400, 52, 0, font_code);
    }
    let acoustic = !scan && crate::APP.get().map(|a| crate::lock(a).acoustic_pairing).unwrap_or(false);
    let sound = if acoustic { crate::acoustic_tx::start(&pending.local_code) } else { None };
    let sound_hint = if sound.is_some() && edgeflow_media_pc::audio::default_output_is_headphones() {
        "🎧 当前声音输出为耳机，手机听不到声波，请在手机上手动输入此码"
    } else if sound.is_some() {
        "🔊 正在用近超声波播放此码，手机靠近电脑即可自动填入"
    } else {
        "请让手机用户输入此码（或在手机上扫码连接）"
    };
    if !scan {
        child("STATIC", sound_hint, SS_CENTER, 20, 236, 400, 22, 0, font);
        child("STATIC", "② 请输入手机上显示的 6 位验证码：", 0, 20, 266, 400, 22, 0, font_bold);
    }
    let h_edit = child("EDIT", "", WS_TABSTOP | WS_BORDER | ES_NUMBER | ES_CENTER, 120, 292, 200, 40, ID_EDIT, font_input);
    SendMessageW(h_edit, EM_LIMITTEXT, 6, 0);
    if scan {
        ShowWindow(h_edit, 0);
    }
    let h_status = child(
        "STATIC",
        if scan {
            "✅ 扫码验证通过，等待你确认。"
        } else if acoustic {
            "🎤 正在聆听手机播放的声波验证码，也可手动输入。两端都确认后才会建立连接。"
        } else {
            "两端都输入正确验证码并确认后才会建立连接。"
        },
        SS_CENTER, 20, 342, 400, 44, 0, font,
    );
    let h_ok = child("BUTTON", "确认设备", WS_TABSTOP | BS_DEFPUSHBUTTON, 60, 394, 150, 40, ID_OK, font_bold);
    let h_reject = child("BUTTON", "拒绝", WS_TABSTOP, 230, 394, 150, 40, ID_REJECT, font);

    // Messages posted by the listener are only handled by the loop below, after the state exists.
    let mic_stop = acoustic.then(|| {
        let target = hwnd as usize;
        crate::acoustic_tx::listen(
            move |code| post_status(target, ACT_FILL_CODE, code),
            move || post_status(target, ACT_INFO, "未找到可用麦克风，请手动输入手机上的验证码。".into()),
        )
    });
    let state = Box::new(DlgState {
        peer_state: pending.peer_state.clone(),
        pending: Arc::new(Mutex::new(Some(pending))),
        on_done: Arc::new(Mutex::new(Some(on_done))),
        busy: Arc::new(AtomicBool::new(false)),
        h_edit,
        h_ok,
        h_reject,
        h_status,
        started: Instant::now(),
        close_at: None,
        last_peer: 0,
        sound,
        mic_stop,
        scan,
    });
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);

    SetTimer(hwnd, 1, 300, null_mut());
    ShowWindow(hwnd, 5);
    SetForegroundWindow(hwnd);
    SetFocus(if scan { h_ok } else { h_edit });
    MessageBeep(0x40);

    let mut msg: MSG = std::mem::zeroed();
    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
        if IsDialogMessageW(hwnd, &mut msg) == 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn state<'a>(hwnd: Hwnd) -> Option<&'a mut DlgState> {
    (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DlgState).as_mut()
}

/// Posts a status update from a worker thread to the dialog.
fn post_status(hwnd: usize, action: usize, text: String) {
    let ptr = Box::into_raw(Box::new(text));
    unsafe {
        if PostMessageW(hwnd as Hwnd, WM_APP_STATUS, action, ptr as isize) == 0 {
            drop(Box::from_raw(ptr));
        }
    }
}

fn finish(st: &DlgState, result: Result<SecureSession, String>) {
    if let Some(cb) = st.on_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
        cb(result);
    }
}

unsafe fn set_controls(st: &DlgState, enabled: bool) {
    let e = enabled as i32;
    EnableWindow(st.h_edit, e);
    EnableWindow(st.h_ok, e);
}

unsafe fn reject_and_close(hwnd: Hwnd, st: &mut DlgState, reason: &str) {
    if let Some(p) = st.pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
        p.reject();
    }
    finish(st, Err(reason.to_string()));
    DestroyWindow(hwnd);
}

unsafe fn on_confirm(hwnd: Hwnd, st: &mut DlgState) {
    if st.busy.load(Ordering::Acquire) {
        return;
    }
    let mut buf = [0u16; 16];
    let n = GetWindowTextW(st.h_edit, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
    let typed = String::from_utf16_lossy(&buf[..n]);
    let scan = st.scan;
    if !scan && typed.trim().len() != 6 {
        set_text(st.h_status, "请输入手机上显示的完整 6 位验证码");
        MessageBeep(0x30);
        return;
    }
    let Some(pending) = st.pending.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    st.busy.store(true, Ordering::Release);
    set_controls(st, false);
    set_text(st.h_status, if scan { "正在完成配对…" } else { "验证码正确性校验中，等待手机端确认…" });

    let slot = st.pending.clone();
    let on_done = st.on_done.clone();
    let busy = st.busy.clone();
    let hwnd_u = hwnd as usize;
    thread::spawn(move || {
        let result = if scan { pending.confirm_scanned() } else { pending.confirm(&typed) };
        match result {
            Ok(session) => {
                if let Some(cb) = on_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    cb(Ok(session));
                }
                post_status(hwnd_u, ACT_CLOSE_LATER, "✔ 双方已确认，连接已建立".into());
            }
            Err(PairError::WrongCode(p, left)) => {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
                busy.store(false, Ordering::Release);
                post_status(
                    hwnd_u,
                    ACT_REENABLE,
                    format!("✘ 验证码不匹配（可能输错，或存在中间人攻击）。还可尝试 {left} 次"),
                );
            }
            Err(PairError::Failed(msg)) => {
                if let Some(cb) = on_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    cb(Err(msg.clone()));
                }
                post_status(hwnd_u, ACT_CLOSE_LATER, format!("✘ {msg}"));
            }
        }
    });
}

unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_COMMAND => {
            if let Some(st) = state(hwnd) {
                match wp & 0xFFFF {
                    ID_OK => on_confirm(hwnd, st),
                    ID_REJECT => {
                        if !st.busy.load(Ordering::Acquire) {
                            reject_and_close(hwnd, st, "已在电脑端拒绝该设备");
                        }
                    }
                    _ => {}
                }
            }
            0
        }
        WM_APP_STATUS => {
            let text = *Box::from_raw(lp as *mut String);
            if let Some(st) = state(hwnd) {
                if wp == ACT_FILL_CODE {
                    if !st.busy.load(Ordering::Acquire) {
                        set_text(st.h_edit, &text);
                        set_text(st.h_status, "✅ 已通过声波收到手机验证码。请核对上方设备信息，无误后点击「确认设备」。");
                        MessageBeep(0x40);
                    }
                    return 0;
                }
                set_text(st.h_status, &text);
                match wp {
                    ACT_REENABLE => {
                        set_controls(st, true);
                        set_text(st.h_edit, "");
                        SetFocus(st.h_edit);
                        MessageBeep(0x10);
                    }
                    ACT_CLOSE_LATER => {
                        EnableWindow(st.h_reject, 0);
                        st.close_at = Some(Instant::now() + Duration::from_millis(1800));
                    }
                    _ => {}
                }
            }
            0
        }
        WM_TIMER => {
            if let Some(st) = state(hwnd) {
                if let Some(t) = st.close_at {
                    if Instant::now() >= t {
                        DestroyWindow(hwnd);
                    }
                    return 0;
                }
                let peer = st.peer_state.load(Ordering::Acquire);
                if peer != st.last_peer {
                    st.last_peer = peer;
                    match peer {
                        PEER_CONFIRMED if !st.busy.load(Ordering::Acquire) => {
                            set_text(st.h_status, "手机端已确认，请输入手机上的验证码并点击「确认设备」");
                        }
                        PEER_REJECTED | PEER_GONE if !st.busy.load(Ordering::Acquire) => {
                            let reason = if peer == PEER_REJECTED { "手机端拒绝了连接" } else { "手机端已断开" };
                            set_text(st.h_status, &format!("✘ {reason}"));
                            set_controls(st, false);
                            EnableWindow(st.h_reject, 0);
                            st.pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                            finish(st, Err(reason.into()));
                            st.close_at = Some(Instant::now() + Duration::from_millis(2200));
                        }
                        _ => {}
                    }
                }
                if !st.busy.load(Ordering::Acquire) && st.started.elapsed() > PAIRING_TIMEOUT {
                    reject_and_close(hwnd, st, "配对超时");
                }
            }
            0
        }
        WM_CLOSE => {
            if let Some(st) = state(hwnd) {
                if st.busy.load(Ordering::Acquire) && st.close_at.is_none() {
                    return 0; // wait for the in-flight confirmation
                }
                if st.close_at.is_some() {
                    DestroyWindow(hwnd);
                } else {
                    reject_and_close(hwnd, st, "已关闭配对窗口");
                }
            }
            0
        }
        WM_DESTROY => {
            let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut DlgState;
            if !p.is_null() {
                let st = Box::from_raw(p);
                if let Some(t) = st.sound {
                    crate::acoustic_tx::stop(t);
                }
                if let Some(m) = &st.mic_stop {
                    m.store(true, Ordering::Release);
                }
                if let Some(pp) = st.pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    pp.reject();
                }
                finish(&st, Err("配对已取消".into()));
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
