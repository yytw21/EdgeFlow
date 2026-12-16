#![allow(non_snake_case, non_camel_case_types)]

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use edgeflow_hid_pc::win32::{to_wide, MSG};

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_TIMER: u32 = 0x0113;
const WM_USER: u32 = 0x0400;
const WM_NEW_FRAME: u32 = WM_USER + 10;
const SW_SHOW: i32 = 5;
const SW_HIDE: i32 = 0;

#[repr(C)]
struct RECT { left: i32, top: i32, right: i32, bottom: i32 }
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
struct GdiplusStartupInput {
    GdiplusVersion: u32,
    DebugEventCallback: *mut c_void,
    SuppressBackgroundThread: i32,
    SuppressExternalCodecs: i32,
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
    fn BeginPaint(hWnd: *mut c_void, lpPaint: *mut PAINTSTRUCT) -> *mut c_void;
    fn EndPaint(hWnd: *mut c_void, lpPaint: *const PAINTSTRUCT) -> i32;
    fn InvalidateRect(hWnd: *mut c_void, lpRect: *const RECT, bErase: i32) -> i32;
    fn PostMessageW(hWnd: *mut c_void, Msg: u32, wParam: usize, lParam: isize) -> i32;
    fn SetTimer(hWnd: *mut c_void, nIDEvent: usize, uElapse: u32, lpTimerFunc: *const c_void) -> usize;
    fn GetClientRect(hWnd: *mut c_void, lpRect: *mut RECT) -> i32;
    fn GetMessageW(lpMsg: *mut MSG, hWnd: *mut c_void, min: u32, max: u32) -> i32;
    fn TranslateMessage(lpMsg: *const MSG) -> i32;
    fn DispatchMessageW(lpMsg: *const MSG) -> isize;
    fn LoadCursorW(hInstance: *mut c_void, lpCursorName: *const u16) -> *mut c_void;
    fn FillRect(hDC: *mut c_void, lprc: *const RECT, hbr: *mut c_void) -> i32;
    fn DrawTextW(hdc: *mut c_void, lpchText: *const u16, cchText: i32, lprc: *mut RECT, format: u32) -> i32;
    fn SetForegroundWindow(hWnd: *mut c_void) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> *mut c_void;
    fn DeleteObject(ho: *mut c_void) -> i32;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
}

#[link(name = "ole32")]
extern "system" {
    fn CreateStreamOnHGlobal(hGlobal: *mut c_void, fDeleteOnRelease: i32, ppstm: *mut *mut c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
    fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> *mut c_void;
    fn GlobalLock(hMem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(hMem: *mut c_void) -> i32;
}

#[link(name = "gdiplus")]
extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const GdiplusStartupInput, output: *mut c_void) -> i32;
    fn GdipCreateFromHDC(hdc: *mut c_void, graphics: *mut *mut c_void) -> i32;
    fn GdipDeleteGraphics(graphics: *mut c_void) -> i32;
    fn GdipCreateBitmapFromStream(stream: *mut c_void, bitmap: *mut *mut c_void) -> i32;
    fn GdipCreateBitmapFromScan0(width: i32, height: i32, stride: i32, format: i32, scan0: *const u8, bitmap: *mut *mut c_void) -> i32;
    fn GdipImageRotateFlip(image: *mut c_void, rfType: i32) -> i32;
    fn GdipDrawImageRectI(graphics: *mut c_void, image: *mut c_void, x: i32, y: i32, w: i32, h: i32) -> i32;
    fn GdipDisposeImage(image: *mut c_void) -> i32;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: *mut c_void, attr: u32, pv: *const u32, cb: u32) -> i32;
}

struct PreviewState {
    hwnd: usize,
    jpeg: Vec<u8>,
    bgra: Vec<u8>,
    bgra_w: u32,
    bgra_h: u32,
    rotation_quarters: u8, // 0=0°, 1=90°, 2=180°, 3=270°
    visible: bool,
    last_frame_at: Option<Instant>,
}

static PREVIEW: OnceLock<Arc<Mutex<PreviewState>>> = OnceLock::new();

pub fn init_preview_window() {
    let state = Arc::new(Mutex::new(PreviewState {
        hwnd: 0, jpeg: Vec::new(), bgra: Vec::new(), bgra_w: 0, bgra_h: 0, rotation_quarters: 1, visible: false, last_frame_at: None,
    }));
    let _ = PREVIEW.set(state.clone());

    thread::spawn(move || unsafe {
        let mut token: usize = 0;
        let si = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: null_mut(), SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
        GdiplusStartup(&mut token, &si, null_mut());

        let hinst = GetModuleHandleW(null_mut());
        let cls = to_wide("EdgeFlowCamPreviewWnd");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, style: 3, lpfnWndProc: preview_wnd_proc,
            cbClsExtra: 0, cbWndExtra: 0, hInstance: hinst,
            hIcon: null_mut(), hCursor: LoadCursorW(null_mut(), 32512 as *const u16),
            hbrBackground: CreateSolidBrush(0x0018120F),
            lpszMenuName: null_mut(), lpszClassName: cls.as_ptr(), hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            0, cls.as_ptr(), to_wide("EdgeFlow 无线摄像头实时画面").as_ptr(),
            WS_OVERLAPPEDWINDOW, 240, 140, 800, 480,
            null_mut(), null_mut(), hinst, null_mut(),
        );
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, 20, &dark, 4);
        SetTimer(hwnd, 2, 500, null_mut());
        state.lock().unwrap().hwnd = hwnd as usize;

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

pub fn show_preview_window() {
    if let Some(p) = PREVIEW.get() {
        let hwnd = { let mut g = p.lock().unwrap(); g.visible = true; g.hwnd };
        if hwnd != 0 { unsafe { PostMessageW(hwnd as *mut c_void, WM_NEW_FRAME, 1, 0); } }
    }
}

pub fn set_preview_rotation(quarters: u8) {
    if let Some(p) = PREVIEW.get() {
        let hwnd = {
            let mut g = p.lock().unwrap();
            g.rotation_quarters = quarters & 3;
            g.hwnd
        };
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as *mut c_void, WM_NEW_FRAME, 0, 0); }
        }
    }
}

pub fn rotate_preview_90() -> u8 {
    if let Some(p) = PREVIEW.get() {
        let (hwnd, q) = {
            let mut g = p.lock().unwrap();
            g.rotation_quarters = (g.rotation_quarters + 1) & 3;
            (g.hwnd, g.rotation_quarters)
        };
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as *mut c_void, WM_NEW_FRAME, 0, 0); }
        }
        return q;
    }
    0
}

pub fn hide_preview_window() {
    if let Some(p) = PREVIEW.get() {
        let hwnd = {
            let mut g = p.lock().unwrap();
            g.jpeg.clear();
            g.bgra.clear();
            g.bgra_w = 0;
            g.bgra_h = 0;
            g.visible = false;
            g.last_frame_at = None;
            g.hwnd
        };
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as *mut c_void, WM_NEW_FRAME, 2, 0); }
        }
    }
}

pub fn push_preview_bgra(width: u32, height: u32, bgra_bytes: &[u8]) {
    if bgra_bytes.is_empty() || width == 0 || height == 0 {
        hide_preview_window();
        return;
    }
    if let Some(p) = PREVIEW.get() {
        let (hwnd, need_show) = {
            let mut g = p.lock().unwrap();
            g.jpeg.clear();
            g.bgra.resize(bgra_bytes.len(), 0);
            g.bgra.copy_from_slice(bgra_bytes);
            g.bgra_w = width;
            g.bgra_h = height;
            g.last_frame_at = Some(Instant::now());
            let show = !g.visible;
            g.visible = true;
            (g.hwnd, show)
        };
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as *mut c_void, WM_NEW_FRAME, if need_show { 1 } else { 0 }, 0); }
        }
    }
}

pub fn push_preview_jpeg(jpeg_bytes: &[u8]) {
    if jpeg_bytes.is_empty() {
        hide_preview_window();
        return;
    }
    if let Some(p) = PREVIEW.get() {
        let (hwnd, need_show) = {
            let mut g = p.lock().unwrap();
            g.bgra.clear();
            g.jpeg.resize(jpeg_bytes.len(), 0);
            g.jpeg.copy_from_slice(jpeg_bytes);
            g.last_frame_at = Some(Instant::now());
            let show = !g.visible;
            g.visible = true;
            (g.hwnd, show)
        };
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as *mut c_void, WM_NEW_FRAME, if need_show { 1 } else { 0 }, 0); }
        }
    }
}

unsafe fn draw_bgra_to_hdc(hdc: *mut c_void, bgra: &[u8], bw: u32, bh: u32, rot_q: u8, w: i32, h: i32) -> bool {
    let mut bmp: *mut c_void = null_mut();
    // PixelFormat32bppPARGB / 32bppRGB = 0x0026200A (32bppARGB)
    if GdipCreateBitmapFromScan0(bw as i32, bh as i32, (bw * 4) as i32, 0x0026_200A, bgra.as_ptr(), &mut bmp) != 0 || bmp.is_null() {
        return false;
    }
    if rot_q != 0 {
        GdipImageRotateFlip(bmp, (rot_q & 3) as i32);
    }
    let mut gfx: *mut c_void = null_mut();
    if GdipCreateFromHDC(hdc, &mut gfx) == 0 && !gfx.is_null() {
        GdipDrawImageRectI(gfx, bmp, 0, 0, w, h);
        GdipDeleteGraphics(gfx);
    }
    GdipDisposeImage(bmp);
    true
}

unsafe fn draw_jpeg_to_hdc(hdc: *mut c_void, jpeg: &[u8], rot_q: u8, w: i32, h: i32) -> bool {
    let hmem = GlobalAlloc(0x0002, jpeg.len());
    if hmem.is_null() { return false; }
    let dst = GlobalLock(hmem) as *mut u8;
    if dst.is_null() { return false; }
    std::ptr::copy_nonoverlapping(jpeg.as_ptr(), dst, jpeg.len());
    GlobalUnlock(hmem);

    let mut stm: *mut c_void = null_mut();
    if CreateStreamOnHGlobal(hmem, 1, &mut stm) < 0 || stm.is_null() { return false; }

    let mut bmp: *mut c_void = null_mut();
    let ok = GdipCreateBitmapFromStream(stm, &mut bmp) == 0 && !bmp.is_null();
    if ok {
        // RotateNoneFlipNone=0, Rotate90FlipNone=1, Rotate180FlipNone=2, Rotate270FlipNone=3
        if rot_q != 0 {
            GdipImageRotateFlip(bmp, (rot_q & 3) as i32);
        }
        let mut gfx: *mut c_void = null_mut();
        if GdipCreateFromHDC(hdc, &mut gfx) == 0 && !gfx.is_null() {
            GdipDrawImageRectI(gfx, bmp, 0, 0, w, h);
            GdipDeleteGraphics(gfx);
        }
        GdipDisposeImage(bmp);
    }
    let vtbl = *(stm as *const *const *const c_void);
    let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
    (release)(stm);
    ok
}

unsafe extern "system" fn preview_wnd_proc(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_ERASEBKGND => 1,
        WM_NEW_FRAME => {
            if wp == 2 {
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            if wp == 1 {
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
            }
            InvalidateRect(hwnd, null_mut(), 0);
            0
        }
        WM_TIMER => {
            // Auto-hide fallback if stream stopped silently (> 2s without new frame)
            let timed_out = PREVIEW.get().map(|p| {
                let mut g = p.lock().unwrap();
                if g.visible {
                    if let Some(t) = g.last_frame_at {
                        if t.elapsed() > Duration::from_secs(2) {
                            g.jpeg.clear();
                            g.visible = false;
                            g.last_frame_at = None;
                            return true;
                        }
                    }
                }
                false
            }).unwrap_or(false);
            if timed_out {
                ShowWindow(hwnd, SW_HIDE);
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut cr = RECT { left: 0, top: 0, right: 800, bottom: 480 };
            GetClientRect(hwnd, &mut cr);
            let (jpeg_copy, bgra_copy, bw, bh, rot_q) = PREVIEW.get()
                .map(|p| { let g = p.lock().unwrap(); (g.jpeg.clone(), g.bgra.clone(), g.bgra_w, g.bgra_h, g.rotation_quarters) })
                .unwrap_or((Vec::new(), Vec::new(), 0, 0, 0));
            let drawn = if !bgra_copy.is_empty() {
                draw_bgra_to_hdc(hdc, &bgra_copy, bw, bh, rot_q, cr.right, cr.bottom)
            } else if !jpeg_copy.is_empty() {
                draw_jpeg_to_hdc(hdc, &jpeg_copy, rot_q, cr.right, cr.bottom)
            } else {
                false
            };
            if !drawn {
                let br = CreateSolidBrush(0x0018120F);
                FillRect(hdc, &cr, br);
                DeleteObject(br);
                SetBkMode(hdc, 1);
                SetTextColor(hdc, 0x00B8A898);
                let mut tr = RECT { left: 20, top: cr.bottom / 2 - 14, right: cr.right - 20, bottom: cr.bottom / 2 + 24 };
                DrawTextW(hdc, to_wide("正在等待手机摄像头画面推流... (在手机「音视频」页点击开启摄像头)").as_ptr(), -1, &mut tr, 1);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_CLOSE => {
            if let Some(p) = PREVIEW.get() { p.lock().unwrap().visible = false; }
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
