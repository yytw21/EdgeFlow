//! Anti-aliased GDI+ vector rendering primitives for the native EdgeFlow Windows .exe UI.
//! Supports gradients, translucent alpha fills/glows, crisp vector lines, and smooth rounded cards.

#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;
use std::ptr::null_mut;

#[repr(C)]
struct GdiplusStartupInput {
    GdiplusVersion: u32,
    DebugEventCallback: *mut c_void,
    SuppressBackgroundThread: i32,
    SuppressExternalCodecs: i32,
}

#[repr(C)]
struct GpRectF {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

#[link(name = "gdiplus")]
extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const GdiplusStartupInput, output: *mut c_void) -> i32;
    fn GdipCreateFromHDC(hdc: *mut c_void, graphics: *mut *mut c_void) -> i32;
    fn GdipDeleteGraphics(graphics: *mut c_void) -> i32;
    fn GdipSetSmoothingMode(graphics: *mut c_void, mode: i32) -> i32;
    fn GdipCreateSolidFill(color: u32, brush: *mut *mut c_void) -> i32;
    fn GdipCreateLineBrushFromRect(
        rect: *const GpRectF,
        color1: u32,
        color2: u32,
        mode: i32,
        wrap_mode: i32,
        line_gradient: *mut *mut c_void,
    ) -> i32;
    fn GdipDeleteBrush(brush: *mut c_void) -> i32;
    fn GdipCreatePen1(color: u32, width: f32, unit: i32, pen: *mut *mut c_void) -> i32;
    fn GdipDeletePen(pen: *mut c_void) -> i32;
    fn GdipCreatePath(fill_mode: i32, path: *mut *mut c_void) -> i32;
    fn GdipDeletePath(path: *mut c_void) -> i32;
    fn GdipAddPathArc(path: *mut c_void, x: f32, y: f32, w: f32, h: f32, start_angle: f32, sweep_angle: f32) -> i32;
    fn GdipClosePathFigure(path: *mut c_void) -> i32;
    fn GdipFillPath(graphics: *mut c_void, brush: *mut c_void, path: *mut c_void) -> i32;
    fn GdipDrawPath(graphics: *mut c_void, pen: *mut c_void, path: *mut c_void) -> i32;
    fn GdipFillEllipse(graphics: *mut c_void, brush: *mut c_void, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipFillRectangle(graphics: *mut c_void, brush: *mut c_void, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipDrawLine(graphics: *mut c_void, pen: *mut c_void, x1: f32, y1: f32, x2: f32, y2: f32) -> i32;
}

pub fn init_gdiplus() {
    unsafe {
        let mut token: usize = 0;
        let si = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: null_mut(),
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        GdiplusStartup(&mut token, &si, null_mut());
    }
}

/// Converts Win32 RGB (0x00BBGGRR) to GDI+ ARGB (0xAARRGGBB).
#[inline]
pub const fn rgb_to_argb(rgb_bgr: u32, alpha: u8) -> u32 {
    let r = rgb_bgr & 0xFF;
    let g = (rgb_bgr >> 8) & 0xFF;
    let b = (rgb_bgr >> 16) & 0xFF;
    ((alpha as u32) << 24) | (r << 16) | (g << 8) | b
}

unsafe fn build_round_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> *mut c_void {
    let d = (radius * 2.0).min(w).min(h).max(2.0);
    let mut path: *mut c_void = null_mut();
    if GdipCreatePath(0, &mut path) == 0 && !path.is_null() {
        GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(path);
    }
    path
}

pub unsafe fn draw_aa_round_box(
    hdc: *mut c_void,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    fill_bgr: u32,
    border_bgr: u32,
    border_width: i32,
) {
    draw_aa_grad_round_box(
        hdc,
        left,
        top,
        right,
        bottom,
        radius,
        fill_bgr,
        fill_bgr,
        255,
        border_bgr,
        255,
        border_width as f32,
    );
}

pub unsafe fn draw_aa_grad_round_box(
    hdc: *mut c_void,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    top_bgr: u32,
    bot_bgr: u32,
    fill_alpha: u8,
    border_bgr: u32,
    border_alpha: u8,
    border_width: f32,
) {
    let mut gfx: *mut c_void = null_mut();
    if GdipCreateFromHDC(hdc, &mut gfx) != 0 || gfx.is_null() {
        return;
    }
    GdipSetSmoothingMode(gfx, 4); // SmoothingModeAntiAlias

    let w = (right - left).max(2) as f32;
    let h = (bottom - top).max(2) as f32;
    let x = left as f32;
    let y = top as f32;

    let path = build_round_path(x, y, w, h, radius as f32);
    if !path.is_null() {
        let mut brush: *mut c_void = null_mut();
        if top_bgr == bot_bgr {
            let _ = GdipCreateSolidFill(rgb_to_argb(top_bgr, fill_alpha), &mut brush);
        } else {
            let r = GpRectF { x, y, width: w, height: h };
            // mode 1 = LinearGradientModeVertical, wrap_mode 3 = WrapModeTileFlipXY
            let _ = GdipCreateLineBrushFromRect(
                &r,
                rgb_to_argb(top_bgr, fill_alpha),
                rgb_to_argb(bot_bgr, fill_alpha),
                1,
                3,
                &mut brush,
            );
        }
        if !brush.is_null() {
            GdipFillPath(gfx, brush, path);
            GdipDeleteBrush(brush);
        }
        if border_width > 0.0 && border_alpha > 0 {
            let mut pen: *mut c_void = null_mut();
            if GdipCreatePen1(rgb_to_argb(border_bgr, border_alpha), border_width, 2, &mut pen) == 0 && !pen.is_null() {
                GdipDrawPath(gfx, pen, path);
                GdipDeletePen(pen);
            }
        }
        GdipDeletePath(path);
    }
    GdipDeleteGraphics(gfx);
}

pub unsafe fn draw_aa_grad_rect(
    hdc: *mut c_void,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    top_bgr: u32,
    bot_bgr: u32,
    alpha: u8,
) {
    let mut gfx: *mut c_void = null_mut();
    if GdipCreateFromHDC(hdc, &mut gfx) != 0 || gfx.is_null() {
        return;
    }
    let w = (right - left).max(1) as f32;
    let h = (bottom - top).max(1) as f32;
    let r = GpRectF { x: left as f32, y: top as f32, width: w, height: h };
    let mut brush: *mut c_void = null_mut();
    if GdipCreateLineBrushFromRect(
        &r,
        rgb_to_argb(top_bgr, alpha),
        rgb_to_argb(bot_bgr, alpha),
        1,
        3,
        &mut brush,
    ) == 0 && !brush.is_null()
    {
        GdipFillRectangle(gfx, brush, r.x, r.y, r.width, r.height);
        GdipDeleteBrush(brush);
    }
    GdipDeleteGraphics(gfx);
}

pub unsafe fn draw_aa_alpha_rect(
    hdc: *mut c_void,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    bgr: u32,
    alpha: u8,
) {
    let mut gfx: *mut c_void = null_mut();
    if GdipCreateFromHDC(hdc, &mut gfx) != 0 || gfx.is_null() {
        return;
    }
    let mut brush: *mut c_void = null_mut();
    if GdipCreateSolidFill(rgb_to_argb(bgr, alpha), &mut brush) == 0 && !brush.is_null() {
        GdipFillRectangle(
            gfx,
            brush,
            left as f32,
            top as f32,
            (right - left).max(1) as f32,
            (bottom - top).max(1) as f32,
        );
        GdipDeleteBrush(brush);
    }
    GdipDeleteGraphics(gfx);
}

pub unsafe fn draw_aa_dot(hdc: *mut c_void, cx: i32, cy: i32, rad: i32, color_bgr: u32) {
    draw_aa_dot_alpha(hdc, cx, cy, rad, color_bgr, 255);
}

pub unsafe fn draw_aa_dot_alpha(hdc: *mut c_void, cx: i32, cy: i32, rad: i32, color_bgr: u32, alpha: u8) {
    let mut gfx: *mut c_void = null_mut();
    if GdipCreateFromHDC(hdc, &mut gfx) != 0 || gfx.is_null() {
        return;
    }
    GdipSetSmoothingMode(gfx, 4);
    let mut brush: *mut c_void = null_mut();
    if GdipCreateSolidFill(rgb_to_argb(color_bgr, alpha), &mut brush) == 0 && !brush.is_null() {
        let d = (rad.max(1) * 2) as f32;
        GdipFillEllipse(gfx, brush, (cx - rad) as f32, (cy - rad) as f32, d, d);
        GdipDeleteBrush(brush);
    }
    GdipDeleteGraphics(gfx);
}

pub unsafe fn draw_aa_line(
    hdc: *mut c_void,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    color_bgr: u32,
    alpha: u8,
    width: f32,
) {
    let mut gfx: *mut c_void = null_mut();
    if GdipCreateFromHDC(hdc, &mut gfx) != 0 || gfx.is_null() {
        return;
    }
    GdipSetSmoothingMode(gfx, 4);
    let mut pen: *mut c_void = null_mut();
    if GdipCreatePen1(rgb_to_argb(color_bgr, alpha), width, 2, &mut pen) == 0 && !pen.is_null() {
        GdipDrawLine(gfx, pen, x1 as f32, y1 as f32, x2 as f32, y2 as f32);
        GdipDeletePen(pen);
    }
    GdipDeleteGraphics(gfx);
}
