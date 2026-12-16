use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::sync::Arc;
use std::thread;

use crate::audio_wasapi::AudioClockRing;
use crate::hid_reverse::SubPixelInjector;
use crate::protocol::{
    ReverseHidEvent, UdpHeader, STREAM_AUDIO_PCM, STREAM_HID_REVERSE, STREAM_VIDEO_NALU,
    UDP_HEADER_LEN,
};
use crate::video_rx::{nv12_to_yuy2, MfH264Decoder, NaluReassembler, VCamShmWriter};

pub fn spawn_udp_multiplexer(
    bind_addr: &str,
    left_audio: Arc<AudioClockRing>,
) {
    let addr = bind_addr.to_string();
    thread::spawn(move || {
        let sock = match UdpSocket::bind(&addr) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[Transport] UDP bind {} failed: {}", addr, e);
                return;
            }
        };
        println!("[Transport] UDP multiplexer listening on {}", addr);

        let mut injector = SubPixelInjector::new();
        let mut nalu_rx = NaluReassembler::new();
        let mut shm_writer = VCamShmWriter::create();
        let mut h264_dec = MfH264Decoder::new(1280, 720);
        let mut nv12_buf = Vec::new();
        let mut yuy2_buf = Vec::new();
        let mut pkt = [0u8; 2048];

        loop {
            let Ok((n, _peer)) = sock.recv_from(&mut pkt) else {
                continue;
            };
            let Some(hdr) = UdpHeader::decode(&pkt[..n]) else {
                continue;
            };
            let payload = &pkt[UDP_HEADER_LEN..n];

            match hdr.stream_id {
                STREAM_HID_REVERSE => {
                    if let Some(ev) = ReverseHidEvent::decode(payload) {
                        injector.handle_event(ev);
                    }
                }
                STREAM_VIDEO_NALU => {
                    let (maybe_frame, _need_pli) = nalu_rx.push_packet(&hdr, payload);
                    if let Some((annex_b, pts_us, _idr)) = maybe_frame {
                        if let (Some(dec), Some(shm)) = (h264_dec.as_mut(), shm_writer.as_mut()) {
                            if dec.decode_annex_b(&annex_b, &mut nv12_buf) {
                                nv12_to_yuy2(&nv12_buf, dec.width as usize, dec.height as usize, &mut yuy2_buf);
                                shm.write_yuy2_frame(dec.width, dec.height, pts_us, &yuy2_buf);
                            }
                        }
                    }
                }
                STREAM_AUDIO_PCM => {
                    left_audio.push_pcm_le(payload, hdr.pts_us);
                }
                _ => {}
            }
        }
    });
}

pub fn spawn_tcp_control_server(bind_addr: &str) {
    let addr = bind_addr.to_string();
    thread::spawn(move || {
        let listener = match TcpListener::bind(&addr) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[Transport] TCP control bind {} failed: {}", addr, e);
                return;
            }
        };
        println!("[Transport] TCP control plane listening on {}", addr);
        for stream in listener.incoming().flatten() {
            let _ = stream.set_nodelay(true);
            thread::spawn(move || {
                let mut s = stream;
                let mut len_buf = [0u8; 2];
                while s.read_exact(&mut len_buf).is_ok() {
                    let len = u16::from_be_bytes(len_buf) as usize;
                    if len == 0 || len > 16384 {
                        break;
                    }
                    let mut msg = vec![0u8; len];
                    if s.read_exact(&mut msg).is_err() {
                        break;
                    }
                    let text = String::from_utf8_lossy(&msg);
                    if text.contains("\"PING\"") {
                        let ack = br#"{"type":"PONG"}"#;
                        let _ = s.write_all(&(ack.len() as u16).to_be_bytes());
                        let _ = s.write_all(ack);
                    }
                }
            });
        }
    });
}
