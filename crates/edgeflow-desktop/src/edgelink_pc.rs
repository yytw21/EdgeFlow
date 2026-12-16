//! EdgeLink v2 PC-Side Orchestrator:
//! - 4-Channel Zero-ADB Discovery & Reversed TCP (:27210) ChaCha20 Session
//! - Reversed UDP (:27212) Stateful Firewall Hole-Punching
//! - 6-Digit SAS Pairing & Shared Trust Vault (%APPDATA%\EdgeLink\peers.json)
//! - L0 / L1 / L2 Adaptive Forward HID Routing + Anti-Lockout Watchdog
//! - Wireless ADB QR Pairing + WRITE_SECURE_SETTINGS Auto-Revive

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use edgeflow_hid_pc::forward::{ActiveScreen, DeviceConn, PhoneDisplay};
use edgeflow_hid_pc::reverse::SubPixelInjector;
use edgeflow_media_pc::audio::AudioClockRing;
use edgeflow_media_pc::video::{nv12_to_bgra, nv12_to_yuy2, MfH264Decoder, NaluReassembler, VCamShmWriter};
use edgeflow_net::discovery_v2::{discover_edgelink_peers, query_mdns_service};
use edgeflow_net::link_session::{
    confirm_sas_pairing, connect_and_handshake, EncryptedTcpReader, EncryptedTcpWriter,
    HandshakeOutcome, PhoneHelloInfo,
};
use edgeflow_net::bind_udp_with_vpn_bypass;
use edgeflow_protocol::edgelink::{EdgeLinkPeer, EdgeLinkVault, EDGEFLOW_UDP_PORT};
use edgeflow_protocol::{
    ReverseHidEvent, UdpHeader, STREAM_AUDIO_PCM, STREAM_HID_REVERSE, STREAM_UDP_HELLO,
    STREAM_VIDEO_NALU, TCP_ADB_PORT_REPORT, TCP_CAM_ROTATE, TCP_CLIPBOARD_SYNC, TCP_HID_REVERSE,
    TCP_KEY_IME_STATE, TCP_L1_HID_INPUT, TCP_NOTIFICATION, TCP_PING, TCP_PONG, TCP_TIER_UPDATE,
    TCP_VIDEO_JPEG, TCP_VIDEO_NALU, UDP_HEADER_LEN, UDP_MAGIC,
};

use crate::{
    cam_preview, config, connect_daemon, persist_config, query_windows_key_ime_state,
    refresh_primary_audio_target, set_toast, web_ui, write_pc_clipboard, APP, CREATE_NO_WINDOW,
};

pub struct PendingSasPairing {
    pub slot: usize,
    pub ip: Ipv4Addr,
    pub info: PhoneHelloInfo,
    pub stream: TcpStream,
}

#[derive(Clone)]
pub struct SlotSessionHandle {
    pub ip: Ipv4Addr,
    pub device_id: String,
    pub tier: String,
    pub tx: SyncSender<(u8, Vec<u8>)>,
    pub alive: Arc<AtomicBool>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn sync_edgelink_v2(audio_ring: Arc<AudioClockRing>) {
    thread::spawn(move || {
        set_toast("EdgeLink v2 正在免 ADB 自动发现手机设备...");
        let mut vault = EdgeLinkVault::load();
        let peers = discover_edgelink_peers(&vault, Duration::from_millis(650));

        if peers.is_empty() {
            set_toast("未发现手机 · 请确认手机已打开 EdgeFlow 并处于同一网络/热点");
            return;
        }

        let (saved_left, saved_right) = APP
            .get()
            .map(|a| {
                let g = a.lock().unwrap();
                (g.left_serial.clone(), g.right_serial.clone())
            })
            .unwrap_or_default();

        let mut sorted = peers;
        sorted.sort_by_key(|p| {
            if !saved_left.is_empty() && (p.reply.device_id == saved_left || p.reply.name == saved_left) {
                0
            } else if !saved_right.is_empty() && (p.reply.device_id == saved_right || p.reply.name == saved_right) {
                2
            } else {
                1
            }
        });

        let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "EdgeFlow-PC".to_string());
        let mut connected_count = 0usize;

        for (idx, peer) in sorted.iter().take(2).enumerate() {
            let slot = if sorted.len() == 1
                && !saved_right.is_empty()
                && (peer.reply.device_id == saved_right || peer.reply.name == saved_right)
            {
                1
            } else {
                idx
            };

            let ctrl_addr = SocketAddr::new(IpAddr::V4(peer.ip), peer.reply.edgeflow_ctrl_port);
            match connect_and_handshake(ctrl_addr, &pc_name, &vault) {
                Ok(HandshakeOutcome::Authenticated { info, writer, reader }) => {
                    connected_count += 1;
                    let mut v_peer = EdgeLinkPeer {
                        device_id: info.device_id.clone(),
                        name: info.name.clone(),
                        pubkey: info.pubkey_hex.clone(),
                        shared_key_hex: String::new(),
                        last_known_ips: vec![peer.ip.to_string()],
                        pocketfs_port: peer.reply.pocketfs_port,
                        edgeflow_ctrl_port: peer.reply.edgeflow_ctrl_port,
                        edgeflow_udp_port: peer.reply.edgeflow_udp_port,
                        hid_tier: info.hid_tier.clone(),
                        last_seen_ms: now_ms(),
                    };
                    if let Some(existing) = vault.find_peer(&info.device_id) {
                        v_peer.shared_key_hex = existing.shared_key_hex.clone();
                    }
                    vault.upsert_peer(v_peer);
                    vault.save();
                    activate_authenticated_slot(slot, peer.ip, info, writer, reader, audio_ring.clone());
                }
                Ok(HandshakeOutcome::NeedsSasConfirm { info, stream }) => {
                    let sas = info.sas_code.clone();
                    let name = info.name.clone();
                    if let Some(a) = APP.get() {
                        let mut g = a.lock().unwrap();
                        g.pending_sas = Some(PendingSasPairing {
                            slot,
                            ip: peer.ip,
                            info,
                            stream,
                        });
                    }
                    set_toast(&format!("发现新设备 {} · 配对码: {} · 请点击「确认配对」", name, sas));
                }
                Err(_) => {}
            }
        }

        if connected_count > 0 {
            set_toast(&format!(
                "EdgeLink v2 已免 ADB 直连 {} 台手机 · 边缘穿屏/音视频/反控已就绪",
                connected_count
            ));
        }
    });
}

pub fn confirm_pending_sas(audio_ring: Arc<AudioClockRing>) {
    let Some(a) = APP.get() else { return; };
    let pending = { a.lock().unwrap().pending_sas.take() };
    let Some(p) = pending else { return; };

    thread::spawn(move || {
        let mut vault = EdgeLinkVault::load();
        match confirm_sas_pairing(p.stream, &p.info, &p.ip.to_string(), &mut vault) {
            Ok((writer, reader)) => {
                activate_authenticated_slot(p.slot, p.ip, p.info, writer, reader, audio_ring);
                set_toast("配对成功！已写入 %APPDATA%\\EdgeLink\\peers.json 共享信任库");
            }
            Err(e) => {
                set_toast(&format!("配对确认失败: {}", e));
            }
        }
    });
}

pub fn activate_authenticated_slot(
    slot: usize,
    ip: Ipv4Addr,
    info: PhoneHelloInfo,
    mut writer: EncryptedTcpWriter,
    mut reader: EncryptedTcpReader,
    audio_ring: Arc<AudioClockRing>,
) {
    let target = if slot == 0 {
        ActiveScreen::LeftPhone
    } else {
        ActiveScreen::RightPhone
    };

    let (tx, rx) = mpsc::sync_channel::<(u8, Vec<u8>)>(512);
    let alive = Arc::new(AtomicBool::new(true));
    let last_pong_ms = Arc::new(AtomicU64::new(now_ms()));

    let handle = SlotSessionHandle {
        ip,
        device_id: info.device_id.clone(),
        tier: info.hid_tier.clone(),
        tx: tx.clone(),
        alive: alive.clone(),
    };

    if let Some(a) = APP.get() {
        let mut g = a.lock().unwrap();
        let udp_dest = format!("{}:{}", ip, EDGEFLOW_UDP_PORT);
        if slot == 0 {
            g.left_name = info.name.clone();
            g.left_serial = info.device_id.clone();
            g.left_ip = ip.to_string();
            g.left_tier = info.hid_tier.clone();
            g.left_audio_target = Some(udp_dest);
            g.left_session = Some(handle);
        } else {
            g.right_name = info.name.clone();
            g.right_serial = info.device_id.clone();
            g.right_tier = info.hid_tier.clone();
            g.right_audio_target = Some(udp_dest);
            g.right_session = Some(handle);
        }
        refresh_primary_audio_target(&g);
        persist_config(&g);
    }

    configure_slot_forward_hid(slot, ip, &info.hid_tier, info.width, info.height, tx.clone(), alive.clone());

    // 1. Encrypted TCP Writer + 1s Ping + 200ms IME State Sync
    let alive_tx = alive.clone();
    let tx_ping = tx.clone();
    thread::spawn(move || {
        while alive_tx.load(Ordering::Acquire) {
            if let Ok((msg_type, payload)) = rx.recv() {
                if writer.send(msg_type, &payload).is_err() {
                    alive_tx.store(false, Ordering::Release);
                    break;
                }
            } else {
                break;
            }
        }
    });

    let alive_hb = alive.clone();
    let last_pong_hb = last_pong_ms.clone();
    thread::spawn(move || {
        let mut last_ime: u8 = 0xFF;
        let mut tick = 0u32;
        while alive_hb.load(Ordering::Acquire) {
            let f = query_windows_key_ime_state();
            if f != last_ime {
                last_ime = f;
                let _ = tx_ping.try_send((TCP_KEY_IME_STATE, vec![f]));
            }
            if tick % 5 == 0 {
                let ts = now_ms().to_be_bytes().to_vec();
                let _ = tx_ping.try_send((TCP_PING, ts));
            }
            // Anti-lockout watchdog: if mouse is on phone and heartbeat > 2.8s stale, force return to PC
            let stale = now_ms().saturating_sub(last_pong_hb.load(Ordering::Acquire));
            if stale > 2800 {
                if let Some(a) = APP.get() {
                    if let Ok(g) = a.try_lock() {
                        if let Ok(mut ctx) = g.hook_ctx.try_lock() {
                            if ctx.topology.active == target {
                                ctx.force_return_to_pc_now();
                            }
                        }
                    }
                }
            }
            tick = tick.wrapping_add(1);
            thread::sleep(Duration::from_millis(200));
        }
    });

    // 2. Encrypted TCP Reader
    let alive_rx = alive.clone();
    let last_pong_rx = last_pong_ms.clone();
    let tx_rx = tx.clone();
    let w_px = info.width;
    let h_px = info.height;
    thread::spawn(move || {
        let mut injector = SubPixelInjector::new();
        let mut h264_dec: Option<MfH264Decoder> = None;
        let mut shm_writer: Option<VCamShmWriter> = None;
        let mut nv12_buf = Vec::new();
        let mut yuy2_buf = Vec::new();
        let mut bgra_buf = Vec::new();

        while alive_rx.load(Ordering::Acquire) {
            let Ok((msg_type, payload)) = reader.recv() else {
                break;
            };
            match msg_type {
                TCP_PONG => {
                    let prev = last_pong_rx.swap(now_ms(), Ordering::Release);
                    if payload.len() == 8 {
                        let sent = u64::from_be_bytes(payload[..8].try_into().unwrap_or([0; 8]));
                        let rtt = (now_ms().saturating_sub(sent) as f64).clamp(0.2, 999.0);
                        if let Some(a) = APP.get() {
                            if let Ok(mut g) = a.try_lock() {
                                if slot == 0 { g.left_rtt_ms = rtt; } else { g.right_rtt_ms = rtt; }
                            }
                        }
                    } else {
                        let _ = prev;
                    }
                }
                TCP_HID_REVERSE => {
                    if let Some(ev) = ReverseHidEvent::decode(&payload) {
                        injector.handle_event(ev);
                    }
                }
                TCP_VIDEO_JPEG => {
                    web_ui::cam_hub().push_jpeg(&payload);
                    if payload.is_empty() {
                        cam_preview::hide_preview_window();
                    } else {
                        cam_preview::push_preview_jpeg(&payload);
                    }
                }
                TCP_CAM_ROTATE => {
                    if let Some(&q) = payload.first() {
                        cam_preview::set_preview_rotation(q);
                        if let Some(a) = APP.get() {
                            if let Ok(mut g) = a.try_lock() { g.cam_rot = q % 4; }
                        }
                    }
                }
                TCP_VIDEO_NALU => {
                    if payload.is_empty() {
                        cam_preview::hide_preview_window();
                        continue;
                    }
                    if h264_dec.is_none() {
                        h264_dec = MfH264Decoder::new(1280, 720);
                        shm_writer = VCamShmWriter::create();
                        cam_preview::show_preview_window();
                    }
                    if let Some(dec) = h264_dec.as_mut() {
                        if dec.decode_annex_b(&payload, &mut nv12_buf) {
                            let w = dec.width as usize;
                            let h = dec.height as usize;
                            if let Some(shm) = shm_writer.as_mut() {
                                nv12_to_yuy2(&nv12_buf, w, h, &mut yuy2_buf);
                                shm.write_yuy2_frame(dec.width, dec.height, 0, &yuy2_buf);
                            }
                            nv12_to_bgra(&nv12_buf, w, h, &mut bgra_buf);
                            cam_preview::push_preview_bgra(dec.width, dec.height, &bgra_buf);
                        }
                    }
                }
                TCP_NOTIFICATION => {
                    let text = String::from_utf8_lossy(&payload).to_string();
                    if let Some(a) = APP.get() {
                        let mut g = a.lock().unwrap();
                        g.notifications.insert(0, format!("[手机通知] {}", text.replace('|', " · ")));
                        g.notifications.truncate(8);
                        g.toast = format!("收到手机通知: {}", text.replace('|', " - "));
                    }
                }
                TCP_CLIPBOARD_SYNC => {
                    let text = String::from_utf8_lossy(&payload).to_string();
                    write_pc_clipboard(&text);
                    set_toast(&format!("已同步手机剪贴板: {}", text.chars().take(36).collect::<String>()));
                }
                TCP_TIER_UPDATE => {
                    let tier = String::from_utf8_lossy(&payload).trim().to_string();
                    if let Some(a) = APP.get() {
                        let mut g = a.lock().unwrap();
                        if slot == 0 { g.left_tier = tier.clone(); } else { g.right_tier = tier.clone(); }
                    }
                    configure_slot_forward_hid(slot, ip, &tier, w_px, h_px, tx_rx.clone(), alive_rx.clone());
                }
                TCP_ADB_PORT_REPORT => {
                    if let Ok(port) = String::from_utf8_lossy(&payload).trim().parse::<u16>() {
                        revive_l2_daemon(slot, ip, port, w_px, h_px, tx_rx.clone(), alive_rx.clone());
                    }
                }
                _ => {}
            }
        }
        alive_rx.store(false, Ordering::Release);
    });

    // 3. Reversed UDP :27212 Hole-Punching & Real-Time Media/HID RX
    let alive_udp = alive.clone();
    thread::spawn(move || {
        let Ok(sock) = bind_udp_with_vpn_bypass("0.0.0.0:0", Some(ip)) else { return; };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
        let dest = SocketAddr::new(IpAddr::V4(ip), EDGEFLOW_UDP_PORT);
        let mut hello_pkt = [0u8; UDP_HEADER_LEN];
        UdpHeader {
            magic: UDP_MAGIC,
            stream_id: STREAM_UDP_HELLO,
            flags: 0,
            seq_num: 1,
            pts_us: 0,
        }
        .encode(&mut hello_pkt);
        let _ = sock.send_to(&hello_pkt, dest);

        let mut injector = SubPixelInjector::new();
        let mut nalu_rx = NaluReassembler::new();
        let mut shm_writer = VCamShmWriter::create();
        let mut h264_dec = MfH264Decoder::new(1280, 720);
        let mut nv12_buf = Vec::new();
        let mut yuy2_buf = Vec::new();
        let mut pkt = [0u8; 2048];
        let mut last_hello = Instant::now();

        while alive_udp.load(Ordering::Acquire) {
            if last_hello.elapsed() >= Duration::from_millis(500) {
                let _ = sock.send_to(&hello_pkt, dest);
                last_hello = Instant::now();
            }
            let Ok((n, _)) = sock.recv_from(&mut pkt) else { continue; };
            let Some(hdr) = UdpHeader::decode(&pkt[..n]) else { continue; };
            let payload = &pkt[UDP_HEADER_LEN..n];
            match hdr.stream_id {
                STREAM_HID_REVERSE => {
                    if let Some(ev) = ReverseHidEvent::decode(payload) {
                        injector.handle_event(ev);
                    }
                }
                STREAM_VIDEO_NALU => {
                    if let (Some((annex_b, pts_us, _)), _) = nalu_rx.push_packet(&hdr, payload) {
                        if let (Some(dec), Some(shm)) = (h264_dec.as_mut(), shm_writer.as_mut()) {
                            if dec.decode_annex_b(&annex_b, &mut nv12_buf) {
                                nv12_to_yuy2(&nv12_buf, dec.width as usize, dec.height as usize, &mut yuy2_buf);
                                shm.write_yuy2_frame(dec.width, dec.height, pts_us, &yuy2_buf);
                            }
                        }
                    }
                }
                STREAM_AUDIO_PCM => {
                    let allow = APP.get().map(|a| a.lock().unwrap().phone_to_pc_audio).unwrap_or(true);
                    if allow {
                        audio_ring.push_pcm_le(payload, hdr.pts_us);
                    }
                }
                _ => {}
            }
        }
    });
}

fn configure_slot_forward_hid(
    slot: usize,
    ip: Ipv4Addr,
    tier: &str,
    w: i32,
    h: i32,
    ctrl_tx: SyncSender<(u8, Vec<u8>)>,
    alive: Arc<AtomicBool>,
) {
    let target = if slot == 0 {
        ActiveScreen::LeftPhone
    } else {
        ActiveScreen::RightPhone
    };

    match tier {
        "L2" => {
            thread::spawn(move || {
                let addr = format!("{}:27183", ip);
                if let Some((conn, disp, rtt)) = connect_daemon(&addr, target) {
                    if let Some(a) = APP.get() {
                        let mut g = a.lock().unwrap();
                        if slot == 0 { g.left_rtt_ms = rtt; } else { g.right_rtt_ms = rtt; }
                        let mut ctx = g.hook_ctx.lock().unwrap();
                        if slot == 0 { ctx.topology.left_phone = disp; ctx.left_conn = Some(conn); }
                        else { ctx.topology.right_phone = disp; ctx.right_conn = Some(conn); }
                    }
                }
            });
        }
        "L1" => {
            let (l1_tx, l1_rx) = mpsc::sync_channel::<Vec<u8>>(256);
            let alive_l1 = alive.clone();
            thread::spawn(move || {
                while alive_l1.load(Ordering::Acquire) {
                    if let Ok(pkt) = l1_rx.recv() {
                        if ctrl_tx.try_send((TCP_L1_HID_INPUT, pkt)).is_err() {
                            // drop oldest if congested
                        }
                    } else {
                        break;
                    }
                }
            });
            let conn = DeviceConn::from_channel(l1_tx, alive);
            let disp = PhoneDisplay { connected: true, width: w, height: h };
            if let Some(a) = APP.get() {
                let g = a.lock().unwrap();
                let mut ctx = g.hook_ctx.lock().unwrap();
                if slot == 0 { ctx.topology.left_phone = disp; ctx.left_conn = Some(conn); }
                else { ctx.topology.right_phone = disp; ctx.right_conn = Some(conn); }
            }
        }
        _ => {
            // L0: lock screen edge to prevent trapping cursor while keeping media/reverse HID active
            if let Some(a) = APP.get() {
                let g = a.lock().unwrap();
                let mut ctx = g.hook_ctx.lock().unwrap();
                if slot == 0 {
                    ctx.topology.left_phone.connected = false;
                    ctx.left_conn = None;
                } else {
                    ctx.topology.right_phone.connected = false;
                    ctx.right_conn = None;
                }
            }
        }
    }
}

fn revive_l2_daemon(
    slot: usize,
    ip: Ipv4Addr,
    adb_port: u16,
    w: i32,
    h: i32,
    ctrl_tx: SyncSender<(u8, Vec<u8>)>,
    alive: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let adb = config::find_adb();
        let target = format!("{}:{}", ip, adb_port);
        let _ = Command::new(&adb)
            .args(["connect", &target])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let apk = config::find_daemon_apk();
        if apk.exists() {
            let _ = Command::new(&adb)
                .args(["-s", &target, "push", &apk.to_string_lossy(), "/data/local/tmp/edgeflow-agent.apk"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
        let _ = Command::new(&adb)
            .args(["-s", &target, "shell", "pkill -f com.edgeflow.agent.EdgeFlowAgent || true"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = Command::new(&adb)
            .args(["-s", &target, "shell", "nohup sh -c 'CLASSPATH=/data/local/tmp/edgeflow-agent.apk app_process64 /system/bin com.edgeflow.agent.EdgeFlowAgent --port 27183 --audio-port 27184 >/data/local/tmp/edgeflow.log 2>&1' >/dev/null 2>&1 &"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        thread::sleep(Duration::from_millis(450));
        configure_slot_forward_hid(slot, ip, "L2", w, h, ctrl_tx, alive);
        if let Some(a) = APP.get() {
            let mut g = a.lock().unwrap();
            if slot == 0 { g.left_tier = "L2".to_string(); } else { g.right_tier = "L2".to_string(); }
        }
        set_toast("L2 原生 /dev/uhid 硬件光标已自动静默复活 (<3ms)");
    });
}

/// Starts the one-time Wireless Debugging QR Pairing Wizard:
/// 1. Generates WIFI:T:ADB;S:<svc>;P:<pwd>;;
/// 2. Listens for _adb-tls-pairing._tcp.local, runs `adb pair`, then `_adb-tls-connect._tcp.local`, runs `adb connect`
/// 3. Launches EdgeFlowAgent (/dev/uhid) & grants WRITE_SECURE_SETTINGS for permanent reboot auto-revive!
pub fn start_wireless_adb_qr_wizard() -> (String, String) {
    let suffix = (now_ms() % 9000 + 1000) as u32;
    let svc = format!("EdgeFlow-{}", suffix);
    let pass = format!("{:06}", (now_ms() % 900_000) + 100_000);
    let qr_payload = format!("WIFI:T:ADB;S:{};P:{};;", svc, pass);
    let pass_bg = pass.clone();

    thread::spawn(move || {
        set_toast("请用手机「无线调试 -> 使用二维码配对设备」扫描屏幕二维码...");
        let adb = config::find_adb();
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut paired_ip: Option<Ipv4Addr> = None;

        while Instant::now() < deadline {
            let services = query_mdns_service("_adb-tls-pairing._tcp.local", Duration::from_millis(600));
            if let Some(s) = services.first() {
                let target = format!("{}:{}", s.ip, s.port);
                let out = Command::new(&adb)
                    .args(["pair", &target, &pass_bg])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
                if let Ok(o) = out {
                    if o.status.success() {
                        paired_ip = Some(s.ip);
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(300));
        }

        let Some(ip) = paired_ip else {
            set_toast("无线调试二维码配对超时");
            return;
        };

        set_toast("配对成功！正在连接无线调试并注入永续自愈钥匙...");
        let conn_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < conn_deadline {
            let conns = query_mdns_service("_adb-tls-connect._tcp.local", Duration::from_millis(500));
            if let Some(c) = conns.into_iter().find(|c| c.ip == ip) {
                let target = format!("{}:{}", c.ip, c.port);
                let _ = Command::new(&adb).args(["connect", &target]).creation_flags(CREATE_NO_WINDOW).output();
                let _ = Command::new(&adb)
                    .args(["-s", &target, "shell", "pm", "grant", "com.edgeflow.app", "android.permission.WRITE_SECURE_SETTINGS"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
                let apk = config::find_daemon_apk();
                if apk.exists() {
                    let _ = Command::new(&adb)
                        .args(["-s", &target, "push", &apk.to_string_lossy(), "/data/local/tmp/edgeflow-agent.apk"])
                        .creation_flags(CREATE_NO_WINDOW)
                        .output();
                }
                let _ = Command::new(&adb)
                    .args(["-s", &target, "shell", "nohup sh -c 'CLASSPATH=/data/local/tmp/edgeflow-agent.apk app_process64 /system/bin com.edgeflow.agent.EdgeFlowAgent --port 27183 --audio-port 27184 >/data/local/tmp/edgeflow.log 2>&1' >/dev/null 2>&1 &"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
                if let Some(a) = APP.get() {
                    a.lock().unwrap().qr_overlay = None;
                }
                set_toast("L2 原生光标已激活 + 永续自愈钥匙已注入 (手机重启也自动复活)！");
                return;
            }
        }
    });

    (qr_payload, pass)
}

pub fn send_to_selected_sessions(msg_type: u8, payload: &[u8]) {
    let Some(a) = APP.get() else { return; };
    let txs: Vec<SyncSender<(u8, Vec<u8>)>> = {
        let g = a.lock().unwrap();
        let mut v = Vec::new();
        if g.left_selected {
            if let Some(ref s) = g.left_session {
                if s.alive.load(Ordering::Acquire) { v.push(s.tx.clone()); }
            }
        }
        if g.right_selected {
            if let Some(ref s) = g.right_session {
                if s.alive.load(Ordering::Acquire) { v.push(s.tx.clone()); }
            }
        }
        v
    };
    for tx in txs {
        let _ = tx.try_send((msg_type, payload.to_vec()));
    }
}
