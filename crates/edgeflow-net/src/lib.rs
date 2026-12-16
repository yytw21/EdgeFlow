#![allow(non_snake_case, non_camel_case_types)]

pub mod discovery_v2;
pub mod link_session;

use std::fs::File;
use std::io::{Read, Result, Write};
use std::net::{Ipv4Addr, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;

use edgeflow_protocol::{
    write_tcp_frame, TCP_CAM_CTRL, TCP_CLIPBOARD_SYNC, TCP_DRAG_FILE_ABORT, TCP_DRAG_FILE_CHUNK,
    TCP_DRAG_FILE_COMMIT_DROP, TCP_DRAG_FILE_START, TCP_NOTIFICATION, TCP_PLI_REQ,
};

const IPPROTO_IP: i32 = 0;
const IP_UNICAST_IF: i32 = 31;

#[link(name = "ws2_32")]
extern "system" {
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetBestInterface(dwDestAddr: u32, pdwBestIfIndex: *mut u32) -> u32;
}

/// Resolves the best Windows IPv4 interface index for reaching `dest_ip`.
pub fn resolve_interface_index(dest_ip: Ipv4Addr) -> Option<u32> {
    let dest_u32 = u32::from_ne_bytes(dest_ip.octets());
    let mut if_index: u32 = 0;
    let res = unsafe { GetBestInterface(dest_u32, &mut if_index) };
    if res == 0 && if_index != 0 {
        Some(if_index)
    } else {
        None
    }
}

/// Binds a Windows socket to a physical interface index via `IP_UNICAST_IF`
/// so traffic bypasses global VPN / TUN virtual NIC routing hijacks.
pub fn bind_socket_unicast_if(raw_sock: usize, if_index: u32) -> bool {
    let if_be = if_index.to_be_bytes();
    let rc = unsafe {
        setsockopt(
            raw_sock,
            IPPROTO_IP,
            IP_UNICAST_IF,
            if_be.as_ptr(),
            4,
        )
    };
    rc == 0
}

pub fn bind_udp_with_vpn_bypass(bind_addr: &str, peer_hint: Option<Ipv4Addr>) -> Result<UdpSocket> {
    let sock = UdpSocket::bind(bind_addr)?;
    if let Some(ip) = peer_hint {
        if let Some(if_idx) = resolve_interface_index(ip) {
            let _ = bind_socket_unicast_if(sock.as_raw_socket() as usize, if_idx);
        }
    }
    Ok(sock)
}

pub fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    }
}

static NEXT_FILE_ID: AtomicU32 = AtomicU32::new(1);

pub struct ActiveDragTransfer {
    pub file_id: u32,
    pub aborted: Arc<AtomicBool>,
    pub done: Arc<AtomicBool>,
}

/// Starts background high-speed 64KB chunked pre-upload of a file as soon as DragEnter hits the screen edge.
pub fn start_drag_file_preupload(
    ctrl_addr: String,
    file_path: String,
) -> Option<ActiveDragTransfer> {
    let path = Path::new(&file_path);
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file_size = meta.len();
    let file_name = path.file_name()?.to_string_lossy().to_string();
    let mime = guess_mime(path).to_string();
    let file_id = NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed);
    let aborted = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));

    let ab_bg = aborted.clone();
    let dn_bg = done.clone();
    thread::spawn(move || {
        let Ok(mut stream) = TcpStream::connect(&ctrl_addr) else {
            return;
        };
        let _ = stream.set_nodelay(true);

        // DRAG_FILE_START payload: [file_id:4][size:8][name_len:2][name][mime_len:2][mime]
        let mut start_buf = Vec::with_capacity(16 + file_name.len() + mime.len());
        start_buf.extend_from_slice(&file_id.to_be_bytes());
        start_buf.extend_from_slice(&file_size.to_be_bytes());
        start_buf.extend_from_slice(&(file_name.len() as u16).to_be_bytes());
        start_buf.extend_from_slice(file_name.as_bytes());
        start_buf.extend_from_slice(&(mime.len() as u16).to_be_bytes());
        start_buf.extend_from_slice(mime.as_bytes());
        if write_tcp_frame(&mut stream, TCP_DRAG_FILE_START, &start_buf).is_err() {
            return;
        }

        let Ok(mut f) = File::open(&file_path) else {
            return;
        };
        let mut chunk = vec![0u8; 64 * 1024];
        let mut offset: u64 = 0;
        loop {
            if ab_bg.load(Ordering::Acquire) {
                let _ = write_tcp_frame(&mut stream, TCP_DRAG_FILE_ABORT, &file_id.to_be_bytes());
                let _ = stream.flush();
                return;
            }
            let Ok(n) = f.read(&mut chunk) else {
                break;
            };
            if n == 0 {
                break;
            }
            let mut payload = Vec::with_capacity(12 + n);
            payload.extend_from_slice(&file_id.to_be_bytes());
            payload.extend_from_slice(&offset.to_be_bytes());
            payload.extend_from_slice(&chunk[..n]);
            if write_tcp_frame(&mut stream, TCP_DRAG_FILE_CHUNK, &payload).is_err() {
                return;
            }
            offset += n as u64;
        }
        let _ = stream.flush();
        dn_bg.store(true, Ordering::Release);
    });

    Some(ActiveDragTransfer {
        file_id,
        aborted,
        done,
    })
}

pub fn send_drag_commit_drop(ctrl_addr: &str, file_id: u32, drop_x: u16, drop_y: u16) -> Result<()> {
    let mut stream = TcpStream::connect(ctrl_addr)?;
    let _ = stream.set_nodelay(true);
    let mut payload = [0u8; 8];
    payload[0..4].copy_from_slice(&file_id.to_be_bytes());
    payload[4..6].copy_from_slice(&drop_x.to_be_bytes());
    payload[6..8].copy_from_slice(&drop_y.to_be_bytes());
    write_tcp_frame(&mut stream, TCP_DRAG_FILE_COMMIT_DROP, &payload)?;
    stream.flush()
}

pub fn send_cam_ctrl_json(ctrl_addr: &str, json: &str) -> Result<()> {
    let mut stream = TcpStream::connect(ctrl_addr)?;
    let _ = stream.set_nodelay(true);
    write_tcp_frame(&mut stream, TCP_CAM_CTRL, json.as_bytes())?;
    stream.flush()
}

pub fn send_pli_request(ctrl_addr: &str) -> Result<()> {
    let mut stream = TcpStream::connect(ctrl_addr)?;
    let _ = stream.set_nodelay(true);
    write_tcp_frame(&mut stream, TCP_PLI_REQ, &[])?;
    stream.flush()
}

pub fn send_notification_to_phone(ctrl_addr: &str, title: &str, body: &str) -> Result<()> {
    let mut stream = TcpStream::connect(ctrl_addr)?;
    let _ = stream.set_nodelay(true);
    let msg = format!("{}|{}", title, body);
    write_tcp_frame(&mut stream, TCP_NOTIFICATION, msg.as_bytes())?;
    stream.flush()
}

pub fn send_clipboard_to_phone(ctrl_addr: &str, text: &str) -> Result<()> {
    let mut stream = TcpStream::connect(ctrl_addr)?;
    let _ = stream.set_nodelay(true);
    write_tcp_frame(&mut stream, TCP_CLIPBOARD_SYNC, text.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unicast_if_resolution_and_mime() {
        // Loopback or LAN IP interface resolution should work on Windows
        let idx = resolve_interface_index(Ipv4Addr::new(192, 168, 137, 57));
        assert!(idx.is_some());
        assert_eq!(guess_mime(Path::new("clip.MP4")), "video/mp4");
        assert_eq!(guess_mime(Path::new("photo.png")), "image/png");
    }
}
