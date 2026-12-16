mod audio_rx;
mod hooks;
mod protocol;
mod topology;
mod win32;

use std::collections::VecDeque;
use std::io::Read;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use audio_rx::{spawn_audio_receiver, spawn_wasapi_mixer, SharedRing};
use hooks::{init_hook_context, run_hook_loop, DeviceConn, HookContext};
use protocol::{read_hello_ack, write_audio_ctrl, write_hello_req, write_ping, MSG_PONG};
use topology::{PhoneDisplay, TopologyStateMachine};
use win32::VirtualScreenRect;

struct Config {
    left_addr: String,
    right_addr: String,
    left_audio_addr: String,
    right_audio_addr: String,
    enable_audio: bool,
    latency_test_only: bool,
}

fn parse_args() -> Config {
    let mut cfg = Config {
        left_addr: "127.0.0.1:27183".to_string(),
        right_addr: "127.0.0.1:27185".to_string(),
        left_audio_addr: "127.0.0.1:27184".to_string(),
        right_audio_addr: "127.0.0.1:27186".to_string(),
        enable_audio: true,
        latency_test_only: false,
    };
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--left" if i + 1 < args.len() => {
                cfg.left_addr = args[i + 1].clone();
                i += 2;
            }
            "--right" if i + 1 < args.len() => {
                cfg.right_addr = args[i + 1].clone();
                i += 2;
            }
            "--left-audio" if i + 1 < args.len() => {
                cfg.left_audio_addr = args[i + 1].clone();
                i += 2;
            }
            "--right-audio" if i + 1 < args.len() => {
                cfg.right_audio_addr = args[i + 1].clone();
                i += 2;
            }
            "--no-audio" => {
                cfg.enable_audio = false;
                i += 1;
            }
            "--test-latency" => {
                cfg.latency_test_only = true;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    cfg
}

fn connect_phone(label: &str, addr: &str, enable_audio: bool) -> Option<(DeviceConn, PhoneDisplay)> {
    match TcpStream::connect_timeout(
        &addr.parse().ok()?,
        Duration::from_millis(1500),
    ) {
        Ok(mut stream) => {
            let _ = stream.set_nodelay(true);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(2000)));
            if write_hello_req(&mut stream).is_err() {
                return None;
            }
            let ack = match read_hello_ack(&mut stream) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("[{}] Handshake failed: {}", label, e);
                    return None;
                }
            };
            let _ = write_audio_ctrl(&mut stream, enable_audio);
            println!(
                "[{}] Connected @ {} | {}x{} ({}dpi) | Android API {} | AudioCap: {}",
                label,
                addr,
                ack.width,
                ack.height,
                ack.dpi,
                ack.sdk_int,
                if ack.audio_ok { "READY" } else { "UNAVAILABLE" }
            );
            let disp = PhoneDisplay {
                connected: true,
                width: ack.width as i32,
                height: ack.height as i32,
            };
            Some((DeviceConn { stream, seq: 0 }, disp))
        }
        Err(e) => {
            eprintln!("[{}] Not connected ({}): {}", label, addr, e);
            None
        }
    }
}

fn measure_rtt_and_inject(label: &str, stream: &mut TcpStream, samples: usize) {
    let mut rtts = Vec::with_capacity(samples);
    let mut inject_avg_ns: u64 = 0;
    for _ in 0..samples {
        let t0 = Instant::now();
        let ts_ns = t0.elapsed().as_nanos() as u64;
        if write_ping(stream, ts_ns).is_err() {
            break;
        }
        let mut pong = [0u8; 17];
        if stream.read_exact(&mut pong).is_err() {
            break;
        }
        if pong[0] == MSG_PONG {
            let rtt_us = t0.elapsed().as_micros() as f64;
            inject_avg_ns = u64::from_be_bytes([
                pong[9], pong[10], pong[11], pong[12], pong[13], pong[14], pong[15], pong[16],
            ]);
            rtts.push(rtt_us / 1000.0);
        }
    }
    if !rtts.is_empty() {
        let sum: f64 = rtts.iter().sum();
        let min = rtts.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = rtts.iter().cloned().fold(0.0, f64::max);
        println!(
            "[Latency:{}] {} pings | RTT avg={:.2}ms min={:.2}ms max={:.2}ms | Android inject avg={:.3}ms",
            label,
            rtts.len(),
            sum / rtts.len() as f64,
            min,
            max,
            inject_avg_ns as f64 / 1_000_000.0
        );
    }
}

fn main() {
    let cfg = parse_args();
    let pc_rect = VirtualScreenRect::query();
    println!(
        "[EdgeFlow] PC Virtual Screen: ({}, {}) {}x{}",
        pc_rect.left, pc_rect.top, pc_rect.width, pc_rect.height
    );

    let mut topology = TopologyStateMachine::new(pc_rect);

    let left = connect_phone("LEFT:OPPO", &cfg.left_addr, cfg.enable_audio);
    let right = connect_phone("RIGHT:Xiaomi", &cfg.right_addr, cfg.enable_audio);

    let mut left_conn = left.map(|(mut c, d)| {
        topology.left_phone = d;
        measure_rtt_and_inject("LEFT:OPPO", &mut c.stream, 10);
        c
    });
    let mut right_conn = right.map(|(mut c, d)| {
        topology.right_phone = d;
        measure_rtt_and_inject("RIGHT:Xiaomi", &mut c.stream, 10);
        c
    });

    if cfg.latency_test_only {
        // Warmup + 30-event steady-state mouse hover & key injection test on both devices
        for (label, conn_opt, audio_addr) in [
            ("LEFT:OPPO", &mut left_conn, &cfg.left_audio_addr),
            ("RIGHT:Xiaomi", &mut right_conn, &cfg.right_audio_addr),
        ] {
            if let Some(ref mut c) = conn_opt {
                for seq in 1..=30u32 {
                    let _ = protocol::write_mouse_event(
                        &mut c.stream,
                        protocol::MOUSE_ACTION_HOVER_MOVE,
                        (500 + seq * 2) as u16, 1200, 0, 0, 0, 0, 0, seq,
                    );
                    if seq == 15 {
                        // Benign Shift down/up key injection test
                        let _ = protocol::write_key_event(&mut c.stream, 0, 59, 42, 1, 0);
                        let _ = protocol::write_key_event(&mut c.stream, 1, 59, 42, 0, 0);
                    }
                    let _ = std::io::Write::flush(&mut c.stream);
                    thread::sleep(Duration::from_millis(2));
                }
                measure_rtt_and_inject(&format!("{}(steady-30x)", label), &mut c.stream, 10);

                // Verify audio stream header & first PCM frame
                if let Ok(mut astream) = TcpStream::connect(audio_addr) {
                    let _ = astream.set_read_timeout(Some(Duration::from_millis(1500)));
                    let mut hdr = [0u8; 10];
                    if astream.read_exact(&mut hdr).is_ok() {
                        let sr = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
                        let ch = u16::from_be_bytes([hdr[4], hdr[5]]);
                        let bits = u16::from_be_bytes([hdr[6], hdr[7]]);
                        let mut flen = [0u8; 2];
                        let frame_ok = astream.read_exact(&mut flen).is_ok();
                        println!(
                            "[AudioVerify:{}] {}Hz {}ch {}bit | first_frame_rx={}",
                            label, sr, ch, bits, frame_ok
                        );
                    }
                }
            }
        }
        println!("[EdgeFlow] Latency & injection verification complete.");
        return;
    }

    if cfg.enable_audio {
        let left_ring: SharedRing = Arc::new(Mutex::new(VecDeque::with_capacity(8192)));
        let right_ring: SharedRing = Arc::new(Mutex::new(VecDeque::with_capacity(8192)));
        spawn_wasapi_mixer(left_ring.clone(), right_ring.clone());
        if topology.left_phone.connected {
            spawn_audio_receiver("OPPO", cfg.left_audio_addr.clone(), left_ring);
        }
        if topology.right_phone.connected {
            spawn_audio_receiver("Xiaomi", cfg.right_audio_addr.clone(), right_ring);
        }
    }

    let ctx = Arc::new(Mutex::new(HookContext {
        topology,
        left_conn,
        right_conn,
        last_pc_x: 0,
        last_pc_y: 0,
        has_last_pc: false,
        button_state: 0,
        mod_shift: false,
        mod_ctrl: false,
        mod_alt: false,
        mod_meta: false,
    }));
    init_hook_context(ctx);
    run_hook_loop();
}
