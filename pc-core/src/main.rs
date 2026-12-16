mod audio_wasapi;
mod hid_forward;
mod hid_reverse;
mod protocol;
mod transport;
mod video_rx;
mod win32;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audio_wasapi::{spawn_wasapi_mixer, AudioClockRing};
use hid_forward::{init_hook_context, run_hook_loop, ActiveScreen, DeviceConn, HookContext, PhoneDisplay, TopologyStateMachine};
use transport::{spawn_tcp_control_server, spawn_udp_multiplexer};
use win32::{enable_per_monitor_dpi, VirtualScreenRect};

fn connect_daemon(label: &str, addr: &str, target: ActiveScreen) -> Option<(DeviceConn, PhoneDisplay)> {
    let mut stream = TcpStream::connect_timeout(&addr.parse().ok()?, Duration::from_millis(1200)).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));

    // HELLO_REQ (v1)
    let mut req = [0u8; 5];
    req[0] = 0x01;
    req[1..5].copy_from_slice(&1u32.to_be_bytes());
    stream.write_all(&req).ok()?;
    stream.flush().ok()?;

    let mut ack = [0u8; 13];
    stream.read_exact(&mut ack).ok()?;
    if ack[0] != 0x81 {
        return None;
    }
    let width = u32::from_be_bytes([ack[1], ack[2], ack[3], ack[4]]);
    let height = u32::from_be_bytes([ack[5], ack[6], ack[7], ack[8]]);
    let dpi = u16::from_be_bytes([ack[9], ack[10]]);
    let sdk = ack[11];

    // Measure RTT
    let t0 = Instant::now();
    let mut ping = [0u8; 9];
    ping[0] = 0x02;
    let _ = stream.write_all(&ping);
    let _ = stream.flush();
    let mut pong = [0u8; 17];
    let rtt_ms = if stream.read_exact(&mut pong).is_ok() {
        t0.elapsed().as_secs_f64() * 1000.0
    } else {
        0.0
    };

    println!(
        "[{}] Connected @ {} | {}x{} ({}dpi) | API {} | RTT {:.2}ms",
        label, addr, width, height, dpi, sdk, rtt_ms
    );
    Some((
        DeviceConn::from_stream(stream, target),
        PhoneDisplay {
            connected: true,
            width: width as i32,
            height: height as i32,
        },
    ))
}

fn main() {
    enable_per_monitor_dpi();
    let args: Vec<String> = std::env::args().collect();
    let mut left_addr = "127.0.0.1:27183".to_string();
    let mut right_addr = "127.0.0.1:27185".to_string();
    let mut udp_bind = "0.0.0.0:27200".to_string();
    let mut tcp_bind = "0.0.0.0:27201".to_string();
    let mut check_only = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--left" if i + 1 < args.len() => { left_addr = args[i + 1].clone(); i += 2; }
            "--right" if i + 1 < args.len() => { right_addr = args[i + 1].clone(); i += 2; }
            "--udp" if i + 1 < args.len() => { udp_bind = args[i + 1].clone(); i += 2; }
            "--tcp" if i + 1 < args.len() => { tcp_bind = args[i + 1].clone(); i += 2; }
            "--check" => { check_only = true; i += 1; }
            _ => { i += 1; }
        }
    }

    let pc_rect = VirtualScreenRect::query();
    println!("[EdgeFlow 2.0] PC Virtual Screen: ({}, {}) {}x{}", pc_rect.left, pc_rect.top, pc_rect.width, pc_rect.height);

    let left_ring = AudioClockRing::new();
    let right_ring = AudioClockRing::new();
    spawn_wasapi_mixer(left_ring.clone(), right_ring);
    spawn_udp_multiplexer(&udp_bind, left_ring);
    spawn_tcp_control_server(&tcp_bind);

    let mut topology = TopologyStateMachine::new(pc_rect);
    let left_conn = connect_daemon("LEFT", &left_addr, ActiveScreen::LeftPhone).map(|(c, d)| {
        topology.left_phone = d;
        c
    });
    let right_conn = connect_daemon("RIGHT", &right_addr, ActiveScreen::RightPhone).map(|(c, d)| {
        topology.right_phone = d;
        c
    });

    if check_only {
        std::thread::sleep(Duration::from_millis(300));
        println!("[EdgeFlow 2.0] Self-check complete.");
        return;
    }

    let mut hctx = HookContext::new(topology);
    hctx.left_conn = left_conn;
    hctx.right_conn = right_conn;
    let ctx = Arc::new(Mutex::new(hctx));
    init_hook_context(ctx);
    run_hook_loop();
}
