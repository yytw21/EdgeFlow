#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use edgeflow_protocol::{FLAG_EOF, FLAG_KEYFRAME, UdpHeader};

pub const VCAM_SHM_NAME: &str = "Local\\EdgeFlowVCamFrame";
pub const VCAM_EVENT_NAME: &str = "Local\\EdgeFlowVCamEvent";
pub const VCAM_MAGIC: u32 = 0xEF20_CA31;
pub const MAX_WIDTH: usize = 1920;
pub const MAX_HEIGHT: usize = 1080;
pub const MAX_FRAME_BYTES: usize = MAX_WIDTH * MAX_HEIGHT * 2;
pub const SHM_HEADER_SIZE: usize = 64;
pub const SHM_TOTAL_SIZE: usize = SHM_HEADER_SIZE + MAX_FRAME_BYTES * 2;

const PAGE_READWRITE: u32 = 0x04;
const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;
const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

#[repr(C)]
#[derive(Copy, Clone)]
struct GUID {
    Data1: u32,
    Data2: u16,
    Data3: u16,
    Data4: [u8; 8],
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingW(h: *mut c_void, sa: *mut c_void, fl: u32, hi: u32, lo: u32, name: *const u16) -> *mut c_void;
    fn MapViewOfFile(h: *mut c_void, acc: u32, hi: u32, lo: u32, len: usize) -> *mut c_void;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn CreateEventW(sa: *mut c_void, manual: i32, init: i32, name: *const u16) -> *mut c_void;
    fn SetEvent(h: *mut c_void) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv: *mut c_void, coinit: u32) -> i32;
    fn CoCreateInstance(clsid: *const GUID, outer: *mut c_void, clsctx: u32, iid: *const GUID, ppv: *mut *mut c_void) -> i32;
}

#[link(name = "mfplat")]
extern "system" {
    fn MFStartup(version: u32, flags: u32) -> i32;
    fn MFCreateMediaType(pp: *mut *mut c_void) -> i32;
    fn MFCreateSample(pp: *mut *mut c_void) -> i32;
    fn MFCreateMemoryBuffer(max_len: u32, pp: *mut *mut c_void) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[repr(C)]
pub struct VCamSharedHeader {
    pub magic: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub active_slot: AtomicU32,
    pub frame_seq: AtomicU64,
    pub pts_us: AtomicU64,
    pub _pad: [u8; 24],
}

pub struct VCamShmWriter {
    _mapping: *mut c_void,
    event: *mut c_void,
    base: *mut u8,
}

unsafe impl Send for VCamShmWriter {}

impl VCamShmWriter {
    pub fn create() -> Option<Self> {
        unsafe {
            let name_w = to_wide(VCAM_SHM_NAME);
            let mapping = CreateFileMappingW(INVALID_HANDLE_VALUE, null_mut(), PAGE_READWRITE, 0, SHM_TOTAL_SIZE as u32, name_w.as_ptr());
            if mapping.is_null() { return None; }
            let base = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, SHM_TOTAL_SIZE) as *mut u8;
            if base.is_null() { CloseHandle(mapping); return None; }
            let evt_w = to_wide(VCAM_EVENT_NAME);
            let event = CreateEventW(null_mut(), 0, 0, evt_w.as_ptr());
            let hdr = &mut *(base as *mut VCamSharedHeader);
            hdr.magic = VCAM_MAGIC;
            hdr.width = 1280;
            hdr.height = 720;
            hdr.stride = 1280 * 2;
            hdr.active_slot.store(0, Ordering::Release);
            hdr.frame_seq.store(0, Ordering::Release);
            hdr.pts_us.store(0, Ordering::Release);
            Some(Self { _mapping: mapping, event, base })
        }
    }

    pub fn write_yuy2_frame(&mut self, width: u32, height: u32, pts_us: u64, yuy2: &[u8]) {
        let frame_bytes = (width as usize) * (height as usize) * 2;
        if frame_bytes > MAX_FRAME_BYTES || yuy2.len() < frame_bytes { return; }
        unsafe {
            let hdr = &mut *(self.base as *mut VCamSharedHeader);
            let next_slot = if hdr.active_slot.load(Ordering::Acquire) == 0 { 1 } else { 0 };
            let dst = self.base.add(SHM_HEADER_SIZE + (next_slot as usize) * MAX_FRAME_BYTES);
            std::ptr::copy_nonoverlapping(yuy2.as_ptr(), dst, frame_bytes);
            hdr.width = width;
            hdr.height = height;
            hdr.stride = width * 2;
            hdr.pts_us.store(pts_us, Ordering::Release);
            hdr.active_slot.store(next_slot, Ordering::Release);
            hdr.frame_seq.fetch_add(1, Ordering::AcqRel);
            if !self.event.is_null() { SetEvent(self.event); }
        }
    }
}

pub fn nv12_to_yuy2(nv12: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    let y_size = width * height;
    if nv12.len() < y_size + y_size / 2 { return; }
    out.resize(y_size * 2, 0);
    let y_plane = &nv12[..y_size];
    let uv_plane = &nv12[y_size..];
    for row in 0..height {
        let y_row = &y_plane[row * width..(row + 1) * width];
        let uv_row = &uv_plane[(row / 2) * width..((row / 2) + 1) * width];
        let dst_row = &mut out[row * width * 2..(row + 1) * width * 2];
        for col in (0..width).step_by(2) {
            let di = col * 2;
            dst_row[di] = y_row[col];
            dst_row[di + 1] = uv_row[col];
            dst_row[di + 2] = y_row[col + 1];
            dst_row[di + 3] = uv_row[col + 1];
        }
    }
}

/// Fast integer BT.601 NV12 -> BGRA32 (top-down) for Win32 StretchDIBits live preview window.
pub fn nv12_to_bgra(nv12: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    let y_size = width * height;
    if nv12.len() < y_size + y_size / 2 { return; }
    out.resize(y_size * 4, 255);
    let y_plane = &nv12[..y_size];
    let uv_plane = &nv12[y_size..];
    for row in 0..height {
        let y_row = &y_plane[row * width..(row + 1) * width];
        let uv_row = &uv_plane[(row / 2) * width..((row / 2) + 1) * width];
        let dst_row = &mut out[row * width * 4..(row + 1) * width * 4];
        for col in 0..width {
            let y = (y_row[col] as i32 - 16).max(0);
            let uv_idx = col & !1;
            let u = uv_row[uv_idx] as i32 - 128;
            let v = uv_row[uv_idx + 1] as i32 - 128;
            let c = 298 * y;
            let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u8;
            let di = col * 4;
            dst_row[di] = b;
            dst_row[di + 1] = g;
            dst_row[di + 2] = r;
            dst_row[di + 3] = 255;
        }
    }
}

pub struct NaluReassembler {
    buf: Vec<u8>,
    last_seq: Option<u32>,
    in_frame: bool,
    frame_is_idr: bool,
    pub dropped_frames: u64,
    pub complete_frames: u64,
}

impl NaluReassembler {
    pub fn new() -> Self {
        Self { buf: Vec::with_capacity(256 * 1024), last_seq: None, in_frame: false, frame_is_idr: false, dropped_frames: 0, complete_frames: 0 }
    }

    pub fn push_packet(&mut self, hdr: &UdpHeader, payload: &[u8]) -> (Option<(Vec<u8>, u64, bool)>, bool) {
        let mut need_pli = false;
        if let Some(prev) = self.last_seq {
            if hdr.seq_num != prev.wrapping_add(1) && self.in_frame {
                self.dropped_frames += 1;
                self.buf.clear();
                self.in_frame = false;
                need_pli = true;
            }
        }
        self.last_seq = Some(hdr.seq_num);
        if !self.in_frame {
            self.in_frame = true;
            self.frame_is_idr = (hdr.flags & FLAG_KEYFRAME) != 0;
            self.buf.clear();
        }
        self.buf.extend_from_slice(payload);
        if (hdr.flags & FLAG_EOF) != 0 {
            self.in_frame = false;
            self.complete_frames += 1;
            let frame = std::mem::take(&mut self.buf);
            return (Some((frame, hdr.pts_us, self.frame_is_idr)), need_pli);
        }
        (None, need_pli)
    }
}

const CLSID_CMS_H264_DECODER_MFT: GUID = GUID { Data1: 0x62CE_7E72, Data2: 0x4C71, Data3: 0x4D20, Data4: [0xB1, 0x5D, 0x45, 0x28, 0x31, 0xA8, 0x7D, 0x9D] };
const IID_IMF_TRANSFORM: GUID = GUID { Data1: 0xBF94_C121, Data2: 0x5B05, Data3: 0x4E6F, Data4: [0x80, 0x00, 0xBA, 0x59, 0x89, 0x61, 0x41, 0x4D] };
const MF_MT_MAJOR_TYPE: GUID = GUID { Data1: 0x48EB_A18E, Data2: 0xF8C9, Data3: 0x4687, Data4: [0xBF, 0x11, 0x0A, 0x74, 0xC9, 0xF9, 0x6A, 0x8F] };
const MF_MT_SUBTYPE: GUID = GUID { Data1: 0xF7E3_4C9A, Data2: 0x42E8, Data3: 0x4714, Data4: [0xB7, 0x4B, 0xCB, 0x29, 0xD7, 0x2C, 0x35, 0xE5] };
const MF_MEDIA_TYPE_VIDEO: GUID = GUID { Data1: 0x7364_6976, Data2: 0x0000, Data3: 0x0010, Data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71] };
const MF_VIDEO_FORMAT_H264: GUID = GUID { Data1: 0x3436_3248, Data2: 0x0000, Data3: 0x0010, Data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71] };
const MF_VIDEO_FORMAT_NV12: GUID = GUID { Data1: 0x3231_564E, Data2: 0x0000, Data3: 0x0010, Data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71] };

pub struct MfH264Decoder {
    mft: *mut c_void,
    pub width: u32,
    pub height: u32,
}

unsafe impl Send for MfH264Decoder {}

impl MfH264Decoder {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        unsafe {
            let _ = CoInitializeEx(null_mut(), 0);
            if MFStartup(0x0002_0070, 0) < 0 { return None; }
            let mut mft: *mut c_void = null_mut();
            if CoCreateInstance(&CLSID_CMS_H264_DECODER_MFT, null_mut(), 0x17, &IID_IMF_TRANSFORM, &mut mft) < 0 || mft.is_null() {
                return None;
            }
            let vtbl = *(mft as *const *const *const c_void);
            let set_in: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32 = std::mem::transmute(*vtbl.add(11));
            let set_out: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32 = std::mem::transmute(*vtbl.add(12));

            for (is_in, sub) in [(true, &MF_VIDEO_FORMAT_H264), (false, &MF_VIDEO_FORMAT_NV12)] {
                let mut mt: *mut c_void = null_mut();
                if MFCreateMediaType(&mut mt) >= 0 && !mt.is_null() {
                    let mt_v = *(mt as *const *const *const c_void);
                    let set_guid: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID) -> i32 = std::mem::transmute(*mt_v.add(24));
                    (set_guid)(mt, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
                    (set_guid)(mt, &MF_MT_SUBTYPE, sub);
                    if is_in { let _ = (set_in)(mft, 0, mt, 0); } else { let _ = (set_out)(mft, 0, mt, 0); }
                }
            }
            Some(Self { mft, width, height })
        }
    }

    pub fn decode_annex_b(&mut self, nalu: &[u8], out_nv12: &mut Vec<u8>) -> bool {
        if self.mft.is_null() || nalu.is_empty() { return false; }
        unsafe {
            let mut buf: *mut c_void = null_mut();
            if MFCreateMemoryBuffer(nalu.len() as u32, &mut buf) < 0 || buf.is_null() { return false; }
            let bv = *(buf as *const *const *const c_void);
            let lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32 = std::mem::transmute(*bv.add(3));
            let unlock: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(*bv.add(4));
            let set_len: unsafe extern "system" fn(*mut c_void, u32) -> i32 = std::mem::transmute(*bv.add(6));
            let mut ptr: *mut u8 = null_mut();
            if (lock)(buf, &mut ptr, null_mut(), null_mut()) >= 0 && !ptr.is_null() {
                std::ptr::copy_nonoverlapping(nalu.as_ptr(), ptr, nalu.len());
                (unlock)(buf);
                (set_len)(buf, nalu.len() as u32);
            }
            let mut samp: *mut c_void = null_mut();
            if MFCreateSample(&mut samp) < 0 || samp.is_null() { return false; }
            let sv = *(samp as *const *const *const c_void);
            let add_b: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32 = std::mem::transmute(*sv.add(42));
            (add_b)(samp, buf);

            let mv = *(self.mft as *const *const *const c_void);
            let proc_in: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32 = std::mem::transmute(*mv.add(24));
            if (proc_in)(self.mft, 0, samp, 0) < 0 { return false; }

            #[repr(C)]
            struct ODB { id: u32, samp: *mut c_void, st: u32, ev: *mut c_void }
            let nv12_sz = (self.width as usize) * (self.height as usize) * 3 / 2;
            let mut obuf: *mut c_void = null_mut();
            let mut osamp: *mut c_void = null_mut();
            if MFCreateMemoryBuffer(nv12_sz as u32, &mut obuf) < 0 || MFCreateSample(&mut osamp) < 0 { return false; }
            let osv = *(osamp as *const *const *const c_void);
            let oadd: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32 = std::mem::transmute(*osv.add(42));
            (oadd)(osamp, obuf);
            let mut odb = ODB { id: 0, samp: osamp, st: 0, ev: null_mut() };
            let mut st: u32 = 0;
            let proc_out: unsafe extern "system" fn(*mut c_void, u32, u32, *mut ODB, *mut u32) -> i32 = std::mem::transmute(*mv.add(25));
            let mut hr = (proc_out)(self.mft, 0, 1, &mut odb, &mut st);
            // MF_E_TRANSFORM_STREAM_CHANGE (0xC00D6D72): re-select NV12 output type and retry ProcessOutput!
            if hr == -1072861838i32 {
                let get_avail_out: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 = std::mem::transmute(*mv.add(10));
                let set_out: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32 = std::mem::transmute(*mv.add(12));
                let mut avail_mt: *mut c_void = null_mut();
                if (get_avail_out)(self.mft, 0, 0, &mut avail_mt) >= 0 && !avail_mt.is_null() {
                    let _ = (set_out)(self.mft, 0, avail_mt, 0);
                }
                hr = (proc_out)(self.mft, 0, 1, &mut odb, &mut st);
            }
            if hr < 0 { return false; }

            let obv = *(obuf as *const *const *const c_void);
            let olock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32 = std::mem::transmute(*obv.add(3));
            let ounlock: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(*obv.add(4));
            let mut optr: *mut u8 = null_mut();
            let mut clen: u32 = 0;
            if (olock)(obuf, &mut optr, null_mut(), &mut clen) >= 0 && !optr.is_null() {
                let n = (clen as usize).min(nv12_sz);
                out_nv12.resize(n, 0);
                std::ptr::copy_nonoverlapping(optr, out_nv12.as_mut_ptr(), n);
                (ounlock)(obuf);
                return n >= nv12_sz;
            }
            false
        }
    }
}
