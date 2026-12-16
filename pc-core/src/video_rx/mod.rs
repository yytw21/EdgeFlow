#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::protocol::{FLAG_EOF, FLAG_KEYFRAME, UdpHeader};
use crate::win32::*;

pub const VCAM_SHM_NAME: &str = "Local\\EdgeFlowVCamShm";
pub const VCAM_EVENT_NAME: &str = "Local\\EdgeFlowVCamEvent";
pub const VCAM_MAGIC: u32 = 0xEF20_CA31;
pub const MAX_WIDTH: usize = 1920;
pub const MAX_HEIGHT: usize = 1080;
pub const MAX_FRAME_BYTES: usize = MAX_WIDTH * MAX_HEIGHT * 2; // YUY2
pub const SHM_HEADER_SIZE: usize = 64;
pub const SHM_TOTAL_SIZE: usize = SHM_HEADER_SIZE + MAX_FRAME_BYTES * 2;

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
    _mapping: HANDLE,
    event: HANDLE,
    base: *mut u8,
}

unsafe impl Send for VCamShmWriter {}

impl VCamShmWriter {
    pub fn create() -> Option<Self> {
        unsafe {
            let name_w = to_wide(VCAM_SHM_NAME);
            let mapping = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null_mut(),
                PAGE_READWRITE,
                0,
                SHM_TOTAL_SIZE as DWORD,
                name_w.as_ptr(),
            );
            if mapping.is_null() {
                eprintln!("[VideoRX] CreateFileMappingW failed: {}", GetLastError());
                return None;
            }
            let base = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, SHM_TOTAL_SIZE) as *mut u8;
            if base.is_null() {
                CloseHandle(mapping);
                return None;
            }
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

            println!("[VideoRX] Shared memory {} ready ({} MB, 2-frame zero-backlog)", VCAM_SHM_NAME, SHM_TOTAL_SIZE / (1024 * 1024));
            Some(Self {
                _mapping: mapping,
                event,
                base,
            })
        }
    }

    pub fn write_yuy2_frame(&mut self, width: u32, height: u32, pts_us: u64, yuy2: &[u8]) {
        let frame_bytes = (width as usize) * (height as usize) * 2;
        if frame_bytes > MAX_FRAME_BYTES || yuy2.len() < frame_bytes {
            return;
        }
        unsafe {
            let hdr = &mut *(self.base as *mut VCamSharedHeader);
            let cur = hdr.active_slot.load(Ordering::Acquire);
            let next_slot = if cur == 0 { 1 } else { 0 };
            let dst = self.base.add(SHM_HEADER_SIZE + (next_slot as usize) * MAX_FRAME_BYTES);
            std::ptr::copy_nonoverlapping(yuy2.as_ptr(), dst, frame_bytes);
            hdr.width = width;
            hdr.height = height;
            hdr.stride = width * 2;
            hdr.pts_us.store(pts_us, Ordering::Release);
            hdr.active_slot.store(next_slot, Ordering::Release);
            hdr.frame_seq.fetch_add(1, Ordering::AcqRel);
            if !self.event.is_null() {
                SetEvent(self.event);
            }
        }
    }
}

/// Converts NV12 (Y plane + interleaved UV plane) to packed YUY2 (Y0 U Y1 V)
pub fn nv12_to_yuy2(nv12: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    let y_size = width * height;
    if nv12.len() < y_size + y_size / 2 {
        return;
    }
    out.resize(y_size * 2, 0);
    let y_plane = &nv12[..y_size];
    let uv_plane = &nv12[y_size..];

    for row in 0..height {
        let y_row = &y_plane[row * width..(row + 1) * width];
        let uv_row = &uv_plane[(row / 2) * width..((row / 2) + 1) * width];
        let dst_row = &mut out[row * width * 2..(row + 1) * width * 2];
        for col in (0..width).step_by(2) {
            let y0 = y_row[col];
            let y1 = y_row[col + 1];
            let u = uv_row[col];
            let v = uv_row[col + 1];
            let di = col * 2;
            dst_row[di] = y0;
            dst_row[di + 1] = u;
            dst_row[di + 2] = y1;
            dst_row[di + 3] = v;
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
        Self {
            buf: Vec::with_capacity(256 * 1024),
            last_seq: None,
            in_frame: false,
            frame_is_idr: false,
            dropped_frames: 0,
            complete_frames: 0,
        }
    }

    /// Returns `(complete_annex_b_frame, pts_us, is_idr, need_pli)`
    pub fn push_packet(&mut self, hdr: &UdpHeader, payload: &[u8]) -> (Option<(Vec<u8>, u64, bool)>, bool) {
        let mut need_pli = false;
        if let Some(prev) = self.last_seq {
            if hdr.seq_num != prev.wrapping_add(1) {
                if self.in_frame {
                    self.dropped_frames += 1;
                    self.buf.clear();
                    self.in_frame = false;
                    need_pli = true;
                }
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

// Media Foundation H.264 MFT Decoder bindings
const CLSID_CMS_H264_DECODER_MFT: GUID = GUID {
    Data1: 0x62CE_7E72,
    Data2: 0x4C71,
    Data3: 0x4D20,
    Data4: [0xB1, 0x5D, 0x45, 0x28, 0x31, 0xA8, 0x7D, 0x9D],
};
const IID_IMF_TRANSFORM: GUID = GUID {
    Data1: 0xBF94_C121,
    Data2: 0x5B05,
    Data3: 0x4E6F,
    Data4: [0x80, 0x00, 0xBA, 0x59, 0x89, 0x61, 0x41, 0x4D],
};
const MF_VERSION: u32 = 0x0002_0070;
const MF_MT_MAJOR_TYPE: GUID = GUID {
    Data1: 0x48EB_A18E, Data2: 0xF8C9, Data3: 0x4687, Data4: [0xBF, 0x11, 0x0A, 0x74, 0xC9, 0xF9, 0x6A, 0x8F],
};
const MF_MT_SUBTYPE: GUID = GUID {
    Data1: 0xF7E3_4C9A, Data2: 0x42E8, Data3: 0x4714, Data4: [0xB7, 0x4B, 0xCB, 0x29, 0xD7, 0x2C, 0x35, 0xE5],
};
const MF_MEDIA_TYPE_VIDEO: GUID = GUID {
    Data1: 0x7364_6976, Data2: 0x0000, Data3: 0x0010, Data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};
const MF_VIDEO_FORMAT_H264: GUID = GUID {
    Data1: 0x3436_3248, Data2: 0x0000, Data3: 0x0010, Data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};
const MF_VIDEO_FORMAT_NV12: GUID = GUID {
    Data1: 0x3231_564E, Data2: 0x0000, Data3: 0x0010, Data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};

#[link(name = "mfplat")]
extern "system" {
    fn MFStartup(version: u32, dwFlags: DWORD) -> HRESULT;
    fn MFCreateMediaType(ppMFType: *mut *mut c_void) -> HRESULT;
    fn MFCreateSample(ppIMFSample: *mut *mut c_void) -> HRESULT;
    fn MFCreateMemoryBuffer(cbMaxLength: DWORD, ppBuffer: *mut *mut c_void) -> HRESULT;
}

pub struct MfH264Decoder {
    mft: *mut c_void,
    pub width: u32,
    pub height: u32,
}

unsafe impl Send for MfH264Decoder {}

impl MfH264Decoder {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        unsafe {
            let _ = CoInitializeEx(null_mut(), COINIT_MULTITHREADED);
            if MFStartup(MF_VERSION, 0) < 0 {
                return None;
            }
            let mut mft: *mut c_void = null_mut();
            let hr = CoCreateInstance(
                &CLSID_CMS_H264_DECODER_MFT,
                null_mut(),
                CLSCTX_ALL,
                &IID_IMF_TRANSFORM,
                &mut mft,
            );
            if hr < 0 || mft.is_null() {
                eprintln!("[VideoRX] CoCreateInstance(H264 MFT) failed: 0x{:08x}", hr);
                return None;
            }

            // Configure input media type (H264) & output media type (NV12)
            let vtbl = *(mft as *const *const *const c_void);
            let set_input_type: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HRESULT =
                std::mem::transmute(*vtbl.add(11));
            let set_output_type: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HRESULT =
                std::mem::transmute(*vtbl.add(12));

            let mut in_type: *mut c_void = null_mut();
            if MFCreateMediaType(&mut in_type) >= 0 && !in_type.is_null() {
                let mt_vtbl = *(in_type as *const *const *const c_void);
                let set_guid: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID) -> HRESULT =
                    std::mem::transmute(*mt_vtbl.add(24));
                (set_guid)(in_type, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
                (set_guid)(in_type, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_H264);
                let _ = (set_input_type)(mft, 0, in_type, 0);
            }

            let mut out_type: *mut c_void = null_mut();
            if MFCreateMediaType(&mut out_type) >= 0 && !out_type.is_null() {
                let mt_vtbl = *(out_type as *const *const *const c_void);
                let set_guid: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID) -> HRESULT =
                    std::mem::transmute(*mt_vtbl.add(24));
                (set_guid)(out_type, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
                (set_guid)(out_type, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_NV12);
                let _ = (set_output_type)(mft, 0, out_type, 0);
            }

            println!("[VideoRX] Media Foundation H.264 MFT initialized ({}x{})", width, height);
            Some(Self { mft, width, height })
        }
    }

    pub fn decode_annex_b(&mut self, nalu: &[u8], out_nv12: &mut Vec<u8>) -> bool {
        if self.mft.is_null() || nalu.is_empty() {
            return false;
        }
        unsafe {
            let mut buf: *mut c_void = null_mut();
            if MFCreateMemoryBuffer(nalu.len() as DWORD, &mut buf) < 0 || buf.is_null() {
                return false;
            }
            let buf_vtbl = *(buf as *const *const *const c_void);
            let lock_fn: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut DWORD, *mut DWORD) -> HRESULT =
                std::mem::transmute(*buf_vtbl.add(3));
            let unlock_fn: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                std::mem::transmute(*buf_vtbl.add(4));
            let set_cur_len: unsafe extern "system" fn(*mut c_void, DWORD) -> HRESULT =
                std::mem::transmute(*buf_vtbl.add(6));

            let mut ptr: *mut u8 = null_mut();
            if (lock_fn)(buf, &mut ptr, null_mut(), null_mut()) >= 0 && !ptr.is_null() {
                std::ptr::copy_nonoverlapping(nalu.as_ptr(), ptr, nalu.len());
                (unlock_fn)(buf);
                (set_cur_len)(buf, nalu.len() as DWORD);
            }

            let mut sample: *mut c_void = null_mut();
            if MFCreateSample(&mut sample) < 0 || sample.is_null() {
                return false;
            }
            let samp_vtbl = *(sample as *const *const *const c_void);
            let add_buf: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(*samp_vtbl.add(42));
            (add_buf)(sample, buf);

            let mft_vtbl = *(self.mft as *const *const *const c_void);
            let process_input: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HRESULT =
                std::mem::transmute(*mft_vtbl.add(24));
            if (process_input)(self.mft, 0, sample, 0) < 0 {
                return false;
            }

            #[repr(C)]
            struct MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: DWORD,
                pSample: *mut c_void,
                dwStatus: DWORD,
                pEvents: *mut c_void,
            }

            let nv12_size = (self.width as usize) * (self.height as usize) * 3 / 2;
            let mut out_buf: *mut c_void = null_mut();
            if MFCreateMemoryBuffer(nv12_size as DWORD, &mut out_buf) < 0 || out_buf.is_null() {
                return false;
            }
            let mut out_sample: *mut c_void = null_mut();
            if MFCreateSample(&mut out_sample) < 0 || out_sample.is_null() {
                return false;
            }
            let out_samp_vtbl = *(out_sample as *const *const *const c_void);
            let out_add_buf: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(*out_samp_vtbl.add(42));
            (out_add_buf)(out_sample, out_buf);

            let mut odb = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: out_sample,
                dwStatus: 0,
                pEvents: null_mut(),
            };
            let mut status: DWORD = 0;
            let process_output: unsafe extern "system" fn(*mut c_void, u32, u32, *mut MFT_OUTPUT_DATA_BUFFER, *mut DWORD) -> HRESULT =
                std::mem::transmute(*mft_vtbl.add(25));
            let hr = (process_output)(self.mft, 0, 1, &mut odb, &mut status);
            if hr < 0 {
                return false;
            }

            let ob_vtbl = *(out_buf as *const *const *const c_void);
            let ob_lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut DWORD, *mut DWORD) -> HRESULT =
                std::mem::transmute(*ob_vtbl.add(3));
            let ob_unlock: unsafe extern "system" fn(*mut c_void) -> HRESULT =
                std::mem::transmute(*ob_vtbl.add(4));
            let mut out_ptr: *mut u8 = null_mut();
            let mut cur_len: DWORD = 0;
            if (ob_lock)(out_buf, &mut out_ptr, null_mut(), &mut cur_len) >= 0 && !out_ptr.is_null() {
                let copy_len = (cur_len as usize).min(nv12_size);
                out_nv12.resize(copy_len, 0);
                std::ptr::copy_nonoverlapping(out_ptr, out_nv12.as_mut_ptr(), copy_len);
                (ob_unlock)(out_buf);
                return copy_len >= nv12_size;
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{STREAM_VIDEO_NALU, UDP_MAGIC};

    #[test]
    fn test_nalu_reassembly_and_nv12_to_yuy2() {
        let mut r = NaluReassembler::new();
        let h1 = UdpHeader { magic: UDP_MAGIC, stream_id: STREAM_VIDEO_NALU, flags: FLAG_KEYFRAME, seq_num: 1, pts_us: 1000 };
        let h2 = UdpHeader { magic: UDP_MAGIC, stream_id: STREAM_VIDEO_NALU, flags: FLAG_EOF, seq_num: 2, pts_us: 1000 };
        assert!(r.push_packet(&h1, &[0, 0, 0, 1, 0x65]).0.is_none());
        let (frame, pli) = r.push_packet(&h2, &[1, 2, 3]);
        assert!(!pli);
        let (bytes, pts, idr) = frame.unwrap();
        assert_eq!(bytes, vec![0, 0, 0, 1, 0x65, 1, 2, 3]);
        assert_eq!(pts, 1000);
        assert!(idr);

        let nv12 = vec![16u8; 4 * 2 + 4]; // 4x2 NV12
        let mut yuy2 = Vec::new();
        nv12_to_yuy2(&nv12, 4, 2, &mut yuy2);
        assert_eq!(yuy2.len(), 4 * 2 * 2);
    }
}
