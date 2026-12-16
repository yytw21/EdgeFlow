#![allow(non_snake_case, non_camel_case_types)]

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;

use crate::win32::{to_wide, VirtualScreenRect, DWORD, HRESULT, MSG};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeSide {
    Left,
    Right,
}

#[derive(Debug, Clone)]
pub enum EdgeDropEvent {
    Enter { side: EdgeSide, file_path: String },
    Drop { side: EdgeSide, file_path: String },
    Leave { side: EdgeSide },
}

const WS_POPUP: u32 = 0x8000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const LWA_ALPHA: u32 = 0x0000_0002;
const CF_HDROP: u16 = 15;
const DVASPECT_CONTENT: u32 = 1;
const TYMED_HGLOBAL: u32 = 1;
const DROPEFFECT_COPY: u32 = 1;

#[repr(C)]
struct FORMATETC {
    cfFormat: u16,
    ptd: *mut c_void,
    dwAspect: u32,
    lindex: i32,
    tymed: u32,
}

#[repr(C)]
struct STGMEDIUM {
    tymed: u32,
    hGlobal: *mut c_void,
    pUnkForRelease: *mut c_void,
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

#[link(name = "ole32")]
extern "system" {
    fn OleInitialize(pvReserved: *mut c_void) -> HRESULT;
    fn OleUninitialize();
    fn RegisterDragDrop(hwnd: *mut c_void, pDropTarget: *mut c_void) -> HRESULT;
    fn ReleaseStgMedium(pmedium: *mut STGMEDIUM);
}

#[link(name = "shell32")]
extern "system" {
    fn DragQueryFileW(hDrop: *mut c_void, iFile: u32, lpszFile: *mut u16, cch: u32) -> u32;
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
    fn SetLayeredWindowAttributes(hwnd: *mut c_void, crKey: u32, bAlpha: u8, dwFlags: DWORD) -> i32;
    fn GetMessageW(lpMsg: *mut MSG, hWnd: *mut c_void, min: u32, max: u32) -> i32;
    fn TranslateMessage(lpMsg: *const MSG) -> i32;
    fn DispatchMessageW(lpMsg: *const MSG) -> isize;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
}

#[repr(C)]
struct IDropTargetVtbl {
    query_interface: unsafe extern "system" fn(*mut EdgeDropTarget, *const [u8; 16], *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut EdgeDropTarget) -> u32,
    release: unsafe extern "system" fn(*mut EdgeDropTarget) -> u32,
    drag_enter: unsafe extern "system" fn(*mut EdgeDropTarget, *mut c_void, u32, u64, *mut u32) -> HRESULT,
    drag_over: unsafe extern "system" fn(*mut EdgeDropTarget, u32, u64, *mut u32) -> HRESULT,
    drag_leave: unsafe extern "system" fn(*mut EdgeDropTarget) -> HRESULT,
    drop: unsafe extern "system" fn(*mut EdgeDropTarget, *mut c_void, u32, u64, *mut u32) -> HRESULT,
}

#[repr(C)]
struct EdgeDropTarget {
    vtbl: *const IDropTargetVtbl,
    refs: AtomicU32,
    side: EdgeSide,
    cb: Arc<dyn Fn(EdgeDropEvent) + Send + Sync>,
}

unsafe fn extract_first_hdrop_path(data_obj: *mut c_void) -> Option<String> {
    if data_obj.is_null() { return None; }
    let vtbl = *(data_obj as *const *const *const c_void);
    let get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT =
        std::mem::transmute(*vtbl.add(3));
    let fmt = FORMATETC {
        cfFormat: CF_HDROP,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL,
    };
    let mut stg = STGMEDIUM { tymed: 0, hGlobal: null_mut(), pUnkForRelease: null_mut() };
    if (get_data)(data_obj, &fmt, &mut stg) < 0 || stg.hGlobal.is_null() {
        return None;
    }
    let count = DragQueryFileW(stg.hGlobal, 0xFFFF_FFFF, null_mut(), 0);
    let mut result = None;
    if count > 0 {
        let len = DragQueryFileW(stg.hGlobal, 0, null_mut(), 0);
        if len > 0 {
            let mut buf = vec![0u16; (len + 1) as usize];
            DragQueryFileW(stg.hGlobal, 0, buf.as_mut_ptr(), len + 1);
            result = Some(String::from_utf16_lossy(&buf[..len as usize]));
        }
    }
    ReleaseStgMedium(&mut stg);
    result
}

unsafe extern "system" fn dt_qi(this: *mut EdgeDropTarget, _riid: *const [u8; 16], ppv: *mut *mut c_void) -> HRESULT {
    *ppv = this as *mut c_void;
    dt_addref(this);
    0
}
unsafe extern "system" fn dt_addref(this: *mut EdgeDropTarget) -> u32 {
    (*this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
unsafe extern "system" fn dt_release(this: *mut EdgeDropTarget) -> u32 {
    let r = (*this).refs.fetch_sub(1, Ordering::Release) - 1;
    if r == 0 {
        drop(Box::from_raw(this));
    }
    r
}
unsafe extern "system" fn dt_drag_enter(this: *mut EdgeDropTarget, data_obj: *mut c_void, _ks: u32, _pt: u64, eff: *mut u32) -> HRESULT {
    if let Some(path) = extract_first_hdrop_path(data_obj) {
        *eff = DROPEFFECT_COPY;
        ((*this).cb)(EdgeDropEvent::Enter { side: (*this).side, file_path: path });
    } else {
        *eff = 0;
    }
    0
}
unsafe extern "system" fn dt_drag_over(_this: *mut EdgeDropTarget, _ks: u32, _pt: u64, eff: *mut u32) -> HRESULT {
    *eff = DROPEFFECT_COPY;
    0
}
unsafe extern "system" fn dt_drag_leave(this: *mut EdgeDropTarget) -> HRESULT {
    ((*this).cb)(EdgeDropEvent::Leave { side: (*this).side });
    0
}
unsafe extern "system" fn dt_drop(this: *mut EdgeDropTarget, data_obj: *mut c_void, _ks: u32, _pt: u64, eff: *mut u32) -> HRESULT {
    if let Some(path) = extract_first_hdrop_path(data_obj) {
        *eff = DROPEFFECT_COPY;
        ((*this).cb)(EdgeDropEvent::Drop { side: (*this).side, file_path: path });
    } else {
        *eff = 0;
    }
    0
}

static DT_VTBL: IDropTargetVtbl = IDropTargetVtbl {
    query_interface: dt_qi,
    add_ref: dt_addref,
    release: dt_release,
    drag_enter: dt_drag_enter,
    drag_over: dt_drag_over,
    drag_leave: dt_drag_leave,
    drop: dt_drop,
};

unsafe extern "system" fn strip_wnd_proc(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize {
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Spawns 1px invisible topmost OLE IDropTarget strips on the left & right edges of the virtual desktop.
pub fn spawn_edge_drop_strips(
    pc_rect: VirtualScreenRect,
    on_event: Arc<dyn Fn(EdgeDropEvent) + Send + Sync>,
) {
    thread::spawn(move || unsafe {
        if OleInitialize(null_mut()) < 0 {
            return;
        }
        let hinst = GetModuleHandleW(null_mut());
        let cls = to_wide("EdgeFlow1pxDropStrip");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: strip_wnd_proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: cls.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        for (side, x) in [(EdgeSide::Left, pc_rect.left), (EdgeSide::Right, pc_rect.right() - 1)] {
            let hwnd = CreateWindowExW(
                ex, cls.as_ptr(), to_wide("").as_ptr(), WS_POPUP | WS_VISIBLE,
                x, pc_rect.top, 1, pc_rect.height, null_mut(), null_mut(), hinst, null_mut(),
            );
            if !hwnd.is_null() {
                SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
                let dt = Box::into_raw(Box::new(EdgeDropTarget {
                    vtbl: &DT_VTBL,
                    refs: AtomicU32::new(1),
                    side,
                    cb: on_event.clone(),
                }));
                let _ = RegisterDragDrop(hwnd, dt as *mut c_void);
            }
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        OleUninitialize();
    });
}
