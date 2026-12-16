#![windows_subsystem = "windows"]
#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use edgeflow_core::audio_wasapi::{spawn_wasapi_mixer, AudioClockRing};
use edgeflow_core::hid_forward::{
    init_hook_context, run_hook_loop, ActiveScreen, DeviceConn, HookContext, PhoneDisplay,
    TopologyStateMachine,
};
use edgeflow_core::transport::{spawn_tcp_control_server, spawn_udp_multiplexer};
use edgeflow_core::win32::{enable_per_monitor_dpi, to_wide, VirtualScreenRect};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const WS_BORDER: u32 = 0x0080_0000;
const ES_MULTILINE: u32 = 0x0004;
const ES_READONLY: u32 = 0x0800;
const ES_AUTOVSCROLL: u32 = 0x0040;
const BS_PUSHBUTTON: u32 = 0x0000_0000;

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_USER: u32 = 0x0400;
const WM_TRAYICON: u32 = WM_USER + 1;
const WM_APP_LOG: u32 = WM_USER + 2;

const SW_SHOW: i32 = 5;
const SW_HIDE: i32 = 0;
const SW_RESTORE: i32 = 9;
const WM_LBUTTONDBLCLK: usize = 0x0203;

const ID_BTN_CONNECT: usize = 1001;
const ID_BTN_TOGGLE: usize = 1002;
const ID_BTN_VCAM: usize = 1003;
const ID_BTN_TRAY: usize = 1004;
const ID_EDIT_LOG: usize = 1005;

const NIM_ADD: u32 = 0x0000_0000;
const NIM_DELETE: u32 = 0x0000_0002;
const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;

#[repr(C)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct PAINTSTRUCT {
    hdc: *mut c_void,
    fErase: i32,
    rcPaint: RECT,
    fRestore: i32,
    fIncUpdate: i32,
    rgbReserved: [u8; 32],
}

#[repr(C)]
struct WNDCLASSEXW {
    cbSize: u32,
    style: u32,
    lpfnWndProc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: *mut c_void,
    hIcon: *mut c_void,
    hCursor: *mut c_void,
    hbrBackground: *mut c_void,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
    hIconSm: *mut c_void,
}

#[repr(C)]
struct NOTIFYICONDATAW {
    cbSize: u32,
    hWnd: *mut c_void,
    uID: u32,
    uFlags: u32,
    uCallbackMessage: u32,
    hIcon: *mut c_void,
    szTip: [u16; 128],
    dwState: u32,
    dwStateMask: u32,
    szInfo: [u16; 256],
    uVersion: u32,
    szInfoTitle: [u16; 64],
    dwInfoFlags: u32,
    guidItem: [u8; 16],
    hBalloonIcon: *mut c_void,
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
    fn SendMessageW(hWnd: *mut c_void, Msg: u32, wParam: usize, lParam: isize) -> isize;
    fn PostMessageW(hWnd: *mut c_void, Msg: u32, wParam: usize, lParam: isize) -> i32;
    fn SetWindowTextW(hWnd: *mut c_void, lpString: *const u16) -> i32;
    fn GetMessageW(lpMsg: *mut edgeflow_core::win32::MSG, hWnd: *mut c_void, min: u32, max: u32) -> i32;
    fn TranslateMessage(lpMsg: *const edgeflow_core::win32::MSG) -> i32;
    fn DispatchMessageW(lpMsg: *const edgeflow_core::win32::MSG) -> isize;
    fn LoadCursorW(hInstance: *mut c_void, lpCursorName: *const u16) -> *mut c_void;
    fn LoadIconW(hInstance: *mut c_void, lpIconName: *const u16) -> *mut c_void;
    fn SetForegroundWindow(hWnd: *mut c_void) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> *mut c_void;
    fn CreatePen(iStyle: i32, cWidth: i32, color: u32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
    fn DeleteObject(ho: *mut c_void) -> i32;
    fn RoundRect(hdc: *mut c_void, left: i32, top: i32, right: i32, bottom: i32, w: i32, h: i32) -> i32;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetBkColor(hdc: *mut c_void, color: u32) -> u32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn CreateFontW(
        cHeight: i32, cWidth: i32, cEscapement: i32, cOrientation: i32, cWeight: i32,
        bItalic: u32, bUnderline: u32, bStrikeOut: u32, iCharSet: u32, iOutPrecision: u32,
        iClipPrecision: u32, iQuality: u32, iPitchAndFamily: u32, pszFaceName: *const u16,
    ) -> *mut c_void;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dwMessage: u32, lpData: *const NOTIFYICONDATAW) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
}

struct AppState {
    hwnd: usize,
    log_hwnd: usize,
    toggle_btn_hwnd: usize,
    hook_ctx: Arc<Mutex<HookContext>>,
    left_label: String,
    right_label: String,
    left_rtt_ms: f64,
    right_rtt_ms: f64,
    log_lines: Vec<String>,
}

static APP: OnceLock<Arc<Mutex<AppState>>> = OnceLock::new();

fn push_log(msg: &str) {
    if let Some(app_arc) = APP.get() {
        let hwnd = {
            let mut app = app_arc.lock().unwrap();
            app.log_lines.push(msg.to_string());
            if app.log_lines.len() > 80 {
                app.log_lines.remove(0);
            }
            app.hwnd
        };
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as *mut c_void, WM_APP_LOG, 0, 0); }
        }
    }
}

fn find_adb() -> String {
    let sdk_adb = r"E:\Android\Sdk\platform-tools\adb.exe";
    if std::path::Path::new(sdk_adb).exists() {
        sdk_adb.to_string()
    } else {
        "adb.exe".to_string()
    }
}

fn connect_daemon(addr: &str, target: ActiveScreen) -> Option<(DeviceConn, PhoneDisplay, f64)> {
    let mut stream = TcpStream::connect_timeout(&addr.parse().ok()?, Duration::from_millis(1000)).ok()?;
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
    let width = u32::from_be_bytes([ack[1], ack[2], ack[3], ack[4]]);
    let height = u32::from_be_bytes([ack[5], ack[6], ack[7], ack[8]]);

    let t0 = Instant::now();
    let mut ping = [0u8; 9];
    ping[0] = 0x02;
    let _ = stream.write_all(&ping);
    let _ = stream.flush();
    let mut pong = [0u8; 17];
    let rtt = if stream.read_exact(&mut pong).is_ok() {
        t0.elapsed().as_secs_f64() * 1000.0
    } else { 0.0 };

    Some((DeviceConn::from_stream(stream, target), PhoneDisplay { connected: true, width: width as i32, height: height as i32 }, rtt))
}

fn silent_deploy_and_connect() {
    thread::spawn(|| {
        let adb = find_adb();
        push_log("正在静默扫描已连接的无线 ADB 设备...");
        let out = Command::new(&adb)
            .args(["devices"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        let Ok(out) = out else {
            push_log("[错误] 无法执行 adb.exe，请检查 Android SDK 路径。");
            return;
        };

        let text = String::from_utf8_lossy(&out.stdout);
        let mut serials = Vec::new();
        for line in text.lines().skip(1) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[1] == "device" {
                serials.push(parts[0].to_string());
            }
        }

        if serials.is_empty() {
            push_log("[提示] 未检测到在线 ADB 设备，请确认手机与电脑处于同一局域网并开启无线调试。");
            return;
        }

        let apk_path = r"e:\Codex项目目录\Gemini项目\EdgeFlow\android-agent\app\build\outputs\apk\debug\app-debug.apk";
        for (idx, serial) in serials.iter().take(2).enumerate() {
            let port = if idx == 0 { 27183 } else { 27185 };
            let side = if idx == 0 { "左侧" } else { "右侧" };
            push_log(&format!("[{}] 部署 app_process64 代理 -> {} (端口 {})", side, serial, port));

            let _ = Command::new(&adb)
                .args(["-s", serial, "push", apk_path, "/data/local/tmp/edgeflow-agent.apk"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = Command::new(&adb)
                .args(["-s", serial, "shell", "pkill -f com.edgeflow.agent.EdgeFlowAgent || true"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = Command::new(&adb)
                .args(["-s", serial, "forward", &format!("tcp:{}", port), "tcp:27183"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = Command::new(&adb)
                .args(["-s", serial, "shell", "nohup sh -c 'CLASSPATH=/data/local/tmp/edgeflow-agent.apk app_process64 /system/bin com.edgeflow.agent.EdgeFlowAgent --port 27183 --audio-port 27184 >/data/local/tmp/edgeflow.log 2>&1' >/dev/null 2>&1 &"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();

            thread::sleep(Duration::from_millis(450));
            let addr = format!("127.0.0.1:{}", port);
            let target = if idx == 0 { ActiveScreen::LeftPhone } else { ActiveScreen::RightPhone };
            if let Some((conn, disp, rtt)) = connect_daemon(&addr, target) {
                if let Some(app_arc) = APP.get() {
                    let mut app = app_arc.lock().unwrap();
                    {
                        let mut ctx = app.hook_ctx.lock().unwrap();
                        if idx == 0 {
                            ctx.topology.left_phone = disp;
                            ctx.left_conn = Some(conn);
                        } else {
                            ctx.topology.right_phone = disp;
                            ctx.right_conn = Some(conn);
                        }
                    }
                    if idx == 0 {
                        app.left_label = serial.clone();
                        app.left_rtt_ms = rtt;
                    } else {
                        app.right_label = serial.clone();
                        app.right_rtt_ms = rtt;
                    }
                    let hwnd = app.hwnd;
                    drop(app);
                    push_log(&format!("[{}] 已连接 {} ({}x{}, RTT {:.2}ms)", side, serial, disp.width, disp.height, rtt));
                    unsafe { InvalidateRect(hwnd as *mut c_void, null_mut(), 0); }
                }
            } else {
                push_log(&format!("[{}] 连接 {} 失败", side, serial));
            }
        }
    });
}

fn register_vcam_silent() {
    thread::spawn(|| {
        let dll = r"e:\Codex项目目录\Gemini项目\EdgeFlow\pc-vcam-dshow\build\edgeflow_vcam_x64.dll";
        if !std::path::Path::new(dll).exists() {
            push_log("[虚拟相机] 未找到 edgeflow_vcam_x64.dll");
            return;
        }
        let st = Command::new("regsvr32.exe")
            .args(["/s", dll])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        match st {
            Ok(s) if s.success() => push_log("[虚拟相机] EdgeFlow Wireless Camera 注册成功 (微信/腾讯会议可直接调用)"),
            _ => push_log("[虚拟相机] regsvr32 注册返回非零状态（部分系统需管理员权限）"),
        }
    });
}

unsafe fn draw_topology(hdc: *mut c_void, hwnd: *mut c_void) {
    let app_arc = APP.get().unwrap();
    let (active, enabled, left_ok, left_w, left_h, left_lbl, left_rtt, right_ok, right_w, right_h, right_lbl, right_rtt, pc_w, pc_h) = {
        let app = app_arc.lock().unwrap();
        let ctx = app.hook_ctx.lock().unwrap();
        (
            ctx.topology.active,
            ctx.enabled,
            ctx.topology.left_phone.connected,
            ctx.topology.left_phone.width,
            ctx.topology.left_phone.height,
            app.left_label.clone(),
            app.left_rtt_ms,
            ctx.topology.right_phone.connected,
            ctx.topology.right_phone.width,
            ctx.topology.right_phone.height,
            app.right_label.clone(),
            app.right_rtt_ms,
            ctx.topology.pc_rect.width,
            ctx.topology.pc_rect.height,
        )
    };

    let bg_brush = CreateSolidBrush(0x0017110F); // #0F1117 BGR
    let full = RECT { left: 0, top: 0, right: 900, bottom: 600 };
    FillRect(hdc, &full, bg_brush);
    DeleteObject(bg_brush);

    let font_title = CreateFontW(-20, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Segoe UI").as_ptr());
    let font_sub = CreateFontW(-13, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Segoe UI").as_ptr());

    SetBkMode(hdc, 1); // TRANSPARENT
    SelectObject(hdc, font_title);
    SetTextColor(hdc, 0x00FFFFFF);
    let mut r_hdr = RECT { left: 24, top: 16, right: 780, bottom: 44 };
    let hdr_txt = to_wide("EdgeFlow 2.0  —  跨端双向 HID 与音视频互联中心");
    DrawTextW(hdc, hdr_txt.as_ptr(), -1, &mut r_hdr, 0);

    SelectObject(hdc, font_sub);
    SetTextColor(hdc, 0x00B0A494);
    let mut r_sub = RECT { left: 24, top: 44, right: 780, bottom: 66 };
    let sub_txt = to_wide(&format!(
        "穿屏状态: {}   |   随时切回电脑: 快速连按两下 Esc 或 Ctrl+Alt+Esc",
        if enabled { "已开启 (45px 边缘推压)" } else { "已暂停" }
    ));
    DrawTextW(hdc, sub_txt.as_ptr(), -1, &mut r_sub, 0);

    // Draw 3 screen cards
    let cards = [
        (24, 80, 210, 225, active == ActiveScreen::LeftPhone, left_ok, format!("左侧手机\n{}\n{}x{}\nRTT: {:.1}ms", left_lbl, left_w, left_h, left_rtt)),
        (254, 80, 546, 225, active == ActiveScreen::Pc, true, format!("Windows PC 主屏\n{}x{}\n虚拟相机: Local\\EdgeFlowVCamShm\nWASAPI 混音: 48kHz Stereo", pc_w, pc_h)),
        (566, 80, 776, 225, active == ActiveScreen::RightPhone, right_ok, format!("右侧手机\n{}\n{}x{}\nRTT: {:.1}ms", right_lbl, right_w, right_h, right_rtt)),
    ];

    for (l, t, r, b, is_active, is_conn, txt) in cards {
        let fill_col = if is_active { 0x003B281B } else { 0x00261C18 };
        let border_col = if is_active { 0x00F6823B } else if is_conn { 0x0081B910 } else { 0x00453830 };
        let br = CreateSolidBrush(fill_col);
        let pen = CreatePen(0, if is_active { 2 } else { 1 }, border_col);
        SelectObject(hdc, br);
        SelectObject(hdc, pen);
        RoundRect(hdc, l, t, r, b, 14, 14);
        DeleteObject(br);
        DeleteObject(pen);

        SetTextColor(hdc, if is_conn { 0x00F5F5F5 } else { 0x00888888 });
        let mut tr = RECT { left: l + 12, top: t + 18, right: r - 12, bottom: b - 12 };
        let w = to_wide(&txt);
        DrawTextW(hdc, w.as_ptr(), -1, &mut tr, 0x0001); // DT_CENTER
    }

    DeleteObject(font_title);
    DeleteObject(font_sub);
    let _ = hwnd;
}

unsafe extern "system" fn wnd_proc(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize {
    static mut LOG_BG_BRUSH: *mut c_void = null_mut();

    match msg {
        WM_CREATE => {
            LOG_BG_BRUSH = CreateSolidBrush(0x001E1713);
            let font_btn = CreateFontW(-14, 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, to_wide("Segoe UI").as_ptr());

            let btns = [
                (ID_BTN_CONNECT, "连接 / 部署双机", 24, 242, 175, 36),
                (ID_BTN_TOGGLE, "暂停边缘穿屏", 214, 242, 175, 36),
                (ID_BTN_VCAM, "注册虚拟摄像头", 404, 242, 175, 36),
                (ID_BTN_TRAY, "最小化到托盘", 594, 242, 182, 36),
            ];
            for (id, title, x, y, w, h) in btns {
                let b = CreateWindowExW(
                    0, to_wide("BUTTON").as_ptr(), to_wide(title).as_ptr(),
                    WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON,
                    x, y, w, h, hwnd, id as *mut c_void, null_mut(), null_mut(),
                );
                SendMessageW(b, 0x0030, font_btn as usize, 1); // WM_SETFONT
                if id == ID_BTN_TOGGLE {
                    if let Some(app_arc) = APP.get() {
                        app_arc.lock().unwrap().toggle_btn_hwnd = b as usize;
                    }
                }
            }

            let edit = CreateWindowExW(
                0, to_wide("EDIT").as_ptr(), to_wide("").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL,
                24, 294, 752, 195, hwnd, ID_EDIT_LOG as *mut c_void, null_mut(), null_mut(),
            );
            SendMessageW(edit, 0x0030, font_btn as usize, 1);
            if let Some(app_arc) = APP.get() {
                app_arc.lock().unwrap().log_hwnd = edit as usize;
            }

            SetTimer(hwnd, 1, 250, null_mut());
            0
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let hdc = w_param as *mut c_void;
            SetTextColor(hdc, 0x00E6E0D8);
            SetBkColor(hdc, 0x001E1713);
            LOG_BG_BRUSH as isize
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            draw_topology(hdc, hwnd);
            EndPaint(hwnd, &ps);
            0
        }
        WM_TIMER => {
            InvalidateRect(hwnd, null_mut(), 0);
            0
        }
        WM_APP_LOG => {
            if let Some(app_arc) = APP.get() {
                let (edit_hwnd, text) = {
                    let app = app_arc.lock().unwrap();
                    (app.log_hwnd, app.log_lines.join("\r\n"))
                };
                if edit_hwnd != 0 {
                    SetWindowTextW(edit_hwnd as *mut c_void, to_wide(&text).as_ptr());
                }
            }
            0
        }
        WM_COMMAND => {
            let id = w_param & 0xFFFF;
            match id {
                ID_BTN_CONNECT => silent_deploy_and_connect(),
                ID_BTN_TOGGLE => {
                    if let Some(app_arc) = APP.get() {
                        let (btn_hwnd, now_enabled) = {
                            let app = app_arc.lock().unwrap();
                            let mut ctx = app.hook_ctx.lock().unwrap();
                            ctx.enabled = !ctx.enabled;
                            (app.toggle_btn_hwnd, ctx.enabled)
                        };
                        let label = if now_enabled { "暂停边缘穿屏" } else { "开启边缘穿屏" };
                        SetWindowTextW(btn_hwnd as *mut c_void, to_wide(label).as_ptr());
                        push_log(if now_enabled { "[状态] 边缘穿屏已开启" } else { "[状态] 边缘穿屏已暂停" });
                        InvalidateRect(hwnd, null_mut(), 0);
                    }
                }
                ID_BTN_VCAM => register_vcam_silent(),
                ID_BTN_TRAY => {
                    ShowWindow(hwnd, SW_HIDE);
                }
                _ => {}
            }
            0
        }
        WM_TRAYICON => {
            if (l_param as usize) == WM_LBUTTONDBLCLK {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            0
        }
        WM_CLOSE => {
            PostQuitMessage(0);
            0
        }
        WM_DESTROY => {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: 0,
                uCallbackMessage: 0,
                hIcon: null_mut(),
                szTip: [0; 128],
                dwState: 0,
                dwStateMask: 0,
                szInfo: [0; 256],
                uVersion: 0,
                szInfoTitle: [0; 64],
                dwInfoFlags: 0,
                guidItem: [0; 16],
                hBalloonIcon: null_mut(),
            };
            Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

fn main() {
    enable_per_monitor_dpi();
    let pc_rect = VirtualScreenRect::query();
    let left_ring = AudioClockRing::new();
    let right_ring = AudioClockRing::new();
    spawn_wasapi_mixer(left_ring.clone(), right_ring);
    spawn_udp_multiplexer("0.0.0.0:27200", left_ring);
    spawn_tcp_control_server("0.0.0.0:27201");

    let hook_ctx = Arc::new(Mutex::new(HookContext::new(TopologyStateMachine::new(pc_rect))));
    init_hook_context(hook_ctx.clone());
    thread::spawn(|| run_hook_loop());

    let app_state = Arc::new(Mutex::new(AppState {
        hwnd: 0,
        log_hwnd: 0,
        toggle_btn_hwnd: 0,
        hook_ctx,
        left_label: "未连接".to_string(),
        right_label: "未连接".to_string(),
        left_rtt_ms: 0.0,
        right_rtt_ms: 0.0,
        log_lines: vec![
            "[EdgeFlow 2.0] GUI 主控已启动 (无控制台窗口)".to_string(),
            "[传输] UDP 27200 / TCP 27201 / Local\\EdgeFlowVCamShm / WASAPI 48kHz 已就绪".to_string(),
        ],
    }));
    let _ = APP.set(app_state.clone());

    unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let cls_name = to_wide("EdgeFlow2MainWnd");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0x0003,
            lpfnWndProc: wnd_proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: LoadIconW(null_mut(), 32512 as *const u16),
            hCursor: LoadCursorW(null_mut(), 32512 as *const u16),
            hbrBackground: CreateSolidBrush(0x0017110F),
            lpszMenuName: null_mut(),
            lpszClassName: cls_name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            to_wide("EdgeFlow 2.0 — 跨端双向 HID 与音视频互联").as_ptr(),
            WS_OVERLAPPEDWINDOW & !0x0004_0000 & !0x0001_0000, // fixed size
            160, 120, 816, 545,
            null_mut(), null_mut(), hinst, null_mut(),
        );
        app_state.lock().unwrap().hwnd = hwnd as usize;

        let mut tip = [0u16; 128];
        for (i, ch) in "EdgeFlow 2.0 (双击恢复窗口)".encode_utf16().enumerate().take(127) {
            tip[i] = ch;
        }
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: LoadIconW(null_mut(), 32512 as *const u16),
            szTip: tip,
            dwState: 0,
            dwStateMask: 0,
            szInfo: [0; 256],
            uVersion: 0,
            szInfoTitle: [0; 64],
            dwInfoFlags: 0,
            guidItem: [0; 16],
            hBalloonIcon: null_mut(),
        };
        Shell_NotifyIconW(NIM_ADD, &nid);

        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        PostMessageW(hwnd, WM_APP_LOG, 0, 0);

        // Auto-deploy & connect to wireless ADB devices silently
        silent_deploy_and_connect();

        let mut msg: edgeflow_core::win32::MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
