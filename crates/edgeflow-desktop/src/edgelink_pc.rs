//! EdgeLink/3 PC-side orchestrator:
//! - discovery + authenticated handshake with each phone (TCP :27210)
//! - two-sided one-time-code pairing dialog for phones that are not yet trusted
//! - per-slot session: encrypted TCP control channel + AES-GCM UDP media/HID plane
//! - background auto-reconnect for trusted phones, anti-lockout watchdog
//! - L0 / L1 / L2 forward-HID routing; L2 daemon reached only through an ADB forward (loopback)

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpStream, UdpSocket};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use edgeflow_hid_pc::forward::{ActiveScreen, DeviceConn, HookContext, PhoneDisplay};
use edgeflow_hid_pc::reverse::SubPixelInjector;
use edgeflow_media_pc::audio::{AudioClockRing, AudioSink};
use edgeflow_media_pc::video::{nv12_to_bgra, nv12_to_yuy2, MfH264Decoder, VCamShmWriter};
use edgeflow_net::bind_udp_with_vpn_bypass;
use edgeflow_net::discovery_v2::{discover_edgelink_peers, query_mdns_service};
use edgeflow_net::link_session::{
    connect_and_handshake_with, HandshakeOptions, HandshakeOutcome, SecureSession, PEER_PENDING, PEER_SCANNED,
};
use edgeflow_net::metrics::{mono_us, ClockSync, LatencyStats, LatencySummary};
use edgeflow_protocol::edgelink::EDGEFLOW_UDP_PORT;
use edgeflow_protocol::secure::{random_below, UdpSealer};
use edgeflow_protocol::trust::TrustStore;
use edgeflow_protocol::{
    ReverseHidEvent, STREAM_AUDIO_PCM, STREAM_HID_REVERSE, STREAM_UDP_HELLO, TCP_ADB_PORT_REPORT,
    TCP_CAM_ROTATE, TCP_CLIPBOARD_SYNC, TCP_HID_REVERSE, TCP_HID_REVERSE_TS, TCP_KEY_IME_STATE, TCP_L1_HID_INPUT,
    TCP_NOTIFICATION, TCP_PING, TCP_PONG, TCP_TIER_UPDATE, TCP_VIDEO_JPEG, TCP_VIDEO_NALU,
};

use crate::{
    cam_preview, config, connect_daemon, pair_dialog, persist_config, query_windows_key_ime_state,
    refresh_primary_audio_target, set_toast, web_ui, write_pc_clipboard, APP, CREATE_NO_WINDOW,
};

/// Heartbeat silence after which the cursor is forced back to the PC.
const WATCHDOG_STALE_MS: u64 = 2800;
/// Background reconnect period for trusted phones.
const RECONNECT_PERIOD: Duration = Duration::from_secs(4);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Per-slot clock sync and "phone sends input -> PC finished injecting it" latency.
#[derive(Default)]
pub struct SlotMetrics {
    pub clock: ClockSync,
    pub hid: LatencyStats,
}

pub fn metrics(slot: usize) -> &'static Mutex<SlotMetrics> {
    static METRICS: OnceLock<[Mutex<SlotMetrics>; 2]> = OnceLock::new();
    &METRICS.get_or_init(Default::default)[slot.min(1)]
}

fn record_hid_latency(slot: usize, phone_pts_us: u64) {
    let done = mono_us();
    let mut m = lock(metrics(slot));
    let SlotMetrics { clock, hid } = &mut *m;
    hid.record_event(clock, phone_pts_us, done);
}

/// Latency summary plus the clock-sync error bound (µs) for one slot.
pub fn latency_summary(slot: usize) -> (LatencySummary, Option<i64>) {
    let m = lock(metrics(slot));
    (m.hid.summary(), m.clock.error_bound_us())
}

pub fn reset_latency() {
    for slot in 0..2 {
        lock(metrics(slot)).hid.clear();
    }
}

/// Writes the current latency windows to `%APPDATA%\EdgeLink\latency_<unix>.csv`.
pub fn export_latency_csv() -> std::io::Result<std::path::PathBuf> {
    let dir = edgeflow_protocol::edgelink::vault_dir();
    std::fs::create_dir_all(&dir)?;
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let path = dir.join(format!("latency_{secs}.csv"));
    let mut out = String::from("slot,index,latency_us,sync_error_bound_us\n");
    for slot in 0..2 {
        let m = lock(metrics(slot));
        let bound = m.clock.error_bound_us().map(|b| b.to_string()).unwrap_or_default();
        for (i, us) in m.hid.samples().enumerate() {
            out.push_str(&format!("{},{},{},{}\n", if slot == 0 { "left" } else { "right" }, i, us, bound));
        }
    }
    std::fs::write(&path, out)?;
    Ok(path)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn trust() -> &'static Mutex<TrustStore> {
    static TRUST: OnceLock<Mutex<TrustStore>> = OnceLock::new();
    TRUST.get_or_init(|| Mutex::new(TrustStore::load()))
}

/// Device ids that currently have a handshake or pairing dialog in flight.
fn in_flight() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Live session with one phone, stored in `AppState::{left,right}_session`.
#[derive(Clone)]
pub struct SlotSessionHandle {
    pub ip: Ipv4Addr,
    pub device_id: String,
    pub tx: SyncSender<(u8, Vec<u8>)>,
    pub alive: Arc<AtomicBool>,
    /// Which side (0 = left, 1 = right) this session currently occupies. Worker threads read it on
    /// every use, so swapping the sides in the UI re-routes RTT, latency stats, tier updates and
    /// teardown without restarting the session.
    pub slot: Arc<AtomicUsize>,
    control: Arc<TcpStream>,
    udp_sock: Arc<UdpSocket>,
    udp_tx: Arc<UdpSealer>,
}

impl SlotSessionHandle {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Tears the session down; every worker thread notices and exits.
    pub fn close(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.control.shutdown(Shutdown::Both);
    }

    /// Encrypted PC -> phone UDP audio sink (IMA-ADPCM packets from the loopback capturer).
    pub fn audio_sink(&self) -> AudioSink {
        let sock = self.udp_sock.clone();
        let sealer = self.udp_tx.clone();
        let alive = self.alive.clone();
        let dest = SocketAddr::new(IpAddr::V4(self.ip), EDGEFLOW_UDP_PORT);
        Arc::new(move |pkt: &[u8], pts_us: u64| {
            if !alive.load(Ordering::Acquire) {
                return false;
            }
            match sealer.seal(STREAM_AUDIO_PCM, 0, pts_us, pkt) {
                Some(datagram) => sock.send_to(&datagram, dest).is_ok(),
                None => false,
            }
        })
    }

    /// Queues a control message; blocks (with back-pressure) for bulk transfers.
    pub fn send_blocking(&self, msg_type: u8, payload: Vec<u8>) -> bool {
        self.is_alive() && self.tx.send((msg_type, payload)).is_ok()
    }
}

/// Discovers phones and connects to them.
///
/// `interactive = true` (user clicked 「同步设备」 or app start) also handshakes with unknown
/// phones and opens the pairing dialog; background reconnects only touch trusted phones.
pub fn connect_peers(audio_ring: Arc<AudioClockRing>, interactive: bool) {
    thread::spawn(move || connect_peers_blocking(audio_ring, if interactive { Mode::Interactive } else { Mode::Background }));
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Trusted phones only, no toasts.
    Background,
    /// User asked: unknown phones get the pairing dialog.
    Interactive,
    /// A scan-to-pair QR code is on screen: unknown phones are asked whether they scanned it;
    /// those that did not decline silently and are skipped until the code changes.
    ScanPoll,
}

// ---------------------------------------------------------------------------------------------
// Scan-to-pair (see `edgeflow_protocol::scan_pair`)
// ---------------------------------------------------------------------------------------------

/// How long a scan-to-pair QR code stays valid.
const SCAN_TTL: Duration = Duration::from_secs(300);

struct ActiveScan {
    token: [u8; 16],
    expires: Instant,
    /// Phones that answered "I did not scan this code".
    declined: HashSet<String>,
}

fn scan_state() -> &'static Mutex<Option<ActiveScan>> {
    static S: OnceLock<Mutex<Option<ActiveScan>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

fn active_scan_token() -> Option<[u8; 16]> {
    let mut g = lock(scan_state());
    if g.as_ref().is_some_and(|a| Instant::now() >= a.expires) {
        *g = None;
    }
    g.as_ref().map(|a| a.token)
}

/// What the QR code shown on the PC contains, plus a line for the user.
pub struct ScanQr {
    pub payload: String,
    pub hint: String,
}

/// Starts scan-to-pair: makes a fresh single-use token, reads (and if needed starts) the Windows
/// mobile hotspot, and keeps looking for the phone that scans the code until it pairs, the code
/// expires, or [`cancel_scan_pairing`] is called.
pub fn start_scan_pairing(audio_ring: Arc<AudioClockRing>) -> ScanQr {
    let token = edgeflow_protocol::secure::random_bytes::<16>();
    let key_hash = edgeflow_protocol::scan_pair::key_hash(&lock(trust()).identity().public());
    let hotspot = windows_hotspot();
    let mut ticket = edgeflow_protocol::scan_pair::ScanTicket {
        key_hash,
        token,
        ssid: hotspot.as_ref().map(|h| h.0.clone()),
        passphrase: hotspot.as_ref().map(|h| h.1.clone()),
    };
    let mut hint = match &hotspot {
        Some((ssid, _)) => format!("打开手机 EdgeFlow →「扫码连接电脑」。手机会自动连接热点「{ssid}」并完成配对，5 分钟内有效。"),
        None => "打开手机 EdgeFlow →「扫码连接电脑」，5 分钟内有效。手机需和电脑在同一网络（未检测到可用的电脑热点）。".into(),
    };
    // The built-in QR encoder holds 106 bytes; very long hotspot names/passwords do not fit.
    if ticket.encode().len() > 106 {
        ticket.ssid = None;
        ticket.passphrase = None;
        hint = "热点名称或密码过长无法放入二维码，请先让手机连上电脑热点，再用 EdgeFlow 扫码。".into();
    }
    *lock(scan_state()) = Some(ActiveScan { token, expires: Instant::now() + SCAN_TTL, declined: HashSet::new() });

    thread::spawn(move || {
        while active_scan_token() == Some(token) {
            connect_peers_blocking(audio_ring.clone(), Mode::ScanPoll);
            thread::sleep(Duration::from_millis(1500));
        }
        // Expired (not withdrawn or used): take the dead code off the screen.
        if lock(scan_state()).is_none() {
            if let Some(a) = APP.get() {
                let mut g = lock(a);
                if g.qr_overlay.as_ref().is_some_and(|(_, p)| p.starts_with(edgeflow_protocol::scan_pair::PREFIX)) {
                    g.qr_overlay = None;
                    g.qr_hint.clear();
                    drop(g);
                    set_toast("扫码连接二维码已过期，如需连接请重新生成");
                }
            }
        }
    });
    ScanQr { payload: ticket.encode(), hint }
}

/// Withdraws the QR code currently on screen (it can no longer be used).
pub fn cancel_scan_pairing() {
    *lock(scan_state()) = None;
}

fn scan_finished(token: [u8; 16]) {
    let mut g = lock(scan_state());
    if g.as_ref().is_some_and(|a| a.token == token) {
        *g = None;
    }
    drop(g);
    if let Some(a) = APP.get() {
        lock(a).qr_overlay = None;
    }
}

/// SSID and passphrase of the Windows mobile hotspot, starting it if it is off. None if the PC
/// has no hotspot capability (e.g. no Wi-Fi adapter or no shareable connection).
fn windows_hotspot() -> Option<(String, String)> {
    const PS: &str = r#"[Console]::OutputEncoding=[Text.Encoding]::UTF8
$cp=[Windows.Networking.Connectivity.NetworkInformation,Windows.Networking.Connectivity,ContentType=WindowsRuntime]::GetInternetConnectionProfile()
if(-not $cp){exit 1}
$tm=[Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager,Windows.Networking.NetworkOperators,ContentType=WindowsRuntime]::CreateFromConnectionProfile($cp)
$c=$tm.GetCurrentAccessPointConfiguration()
if($tm.TetheringOperationalState -ne 'On'){$null=$tm.StartTetheringAsync()}
Write-Output $c.Ssid
Write-Output $c.Passphrase"#;
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", PS])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let ssid = lines.next()?.to_string();
    let pass = lines.next()?.to_string();
    (ssid.len() <= 32 && (8..=63).contains(&pass.len())).then_some((ssid, pass))
}

fn connect_peers_blocking(audio_ring: Arc<AudioClockRing>, mode: Mode) {
    let interactive = mode == Mode::Interactive;
    let (always_verify, acoustic) =
        APP.get().map(|a| { let g = lock(a); (g.always_verify, g.acoustic_pairing) }).unwrap_or((false, false));
    // With "always verify" every connection needs the users, so silent reconnects would only
    // flash pairing prompts on the phones.
    if mode == Mode::Background && always_verify {
        return;
    }
    if interactive {
        set_toast("正在发现局域网内的 EdgeFlow 手机...");
    }
    let known_ips = lock(trust()).known_ips();
    let peers = discover_edgelink_peers(&known_ips, Duration::from_millis(650));
    if peers.is_empty() {
        if interactive {
            set_toast("未发现手机 · 请确认手机已打开 EdgeFlow 并处于同一网络/热点；OPPO/vivo/小米等系统需在手机「应用信息 → 耗电管理」中允许 EdgeFlow 后台运行");
        }
        return;
    }
    let scan_token = active_scan_token();
    let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "EdgeFlow-PC".to_string());

    for peer in peers {
        let device_id = peer.reply.device_id.clone();
        let trusted = lock(trust()).find_by_device_id(&device_id).is_some();
        if mode == Mode::Background && !trusted {
            continue;
        }
        if mode == Mode::ScanPoll && !trusted {
            let declined = lock(scan_state()).as_ref().is_some_and(|a| a.declined.contains(&device_id));
            if declined {
                continue;
            }
        }
        if slot_of_live_device(&device_id).is_some() {
            continue;
        }
        if !lock(in_flight()).insert(device_id.clone()) {
            continue;
        }
        let ring = audio_ring.clone();
        let pc_name = pc_name.clone();
        let opts = HandshakeOptions { always_verify, scan_token, acoustic };
        thread::spawn(move || {
            let addr = SocketAddr::new(IpAddr::V4(peer.ip), peer.reply.edgeflow_ctrl_port);
            let result = {
                let store = lock(trust());
                // The store lock is held only for the handshake's key operations, not the
                // pairing dialog below.
                connect_and_handshake_with(addr, &pc_name, &store, &opts)
            };
            match result {
                Ok(HandshakeOutcome::Established(session)) => {
                    lock(in_flight()).remove(&device_id);
                    on_session_ready(session, ring);
                }
                Ok(HandshakeOutcome::NeedsPairing(pending)) => {
                    if mode == Mode::Background {
                        pending.reject();
                        lock(in_flight()).remove(&device_id);
                        return;
                    }
                    if pending.is_scan_mode() {
                        // Only the phone that scanned the code proves it; the others say no
                        // without bothering their users. Do not prompt the PC user for them.
                        let deadline = Instant::now() + Duration::from_secs(4);
                        while pending.peer_state.load(Ordering::Acquire) == PEER_PENDING && Instant::now() < deadline {
                            thread::sleep(Duration::from_millis(30));
                        }
                        if pending.peer_state.load(Ordering::Acquire) != PEER_SCANNED {
                            if let Some(a) = lock(scan_state()).as_mut() {
                                a.declined.insert(device_id.clone());
                            }
                            pending.reject();
                            lock(in_flight()).remove(&device_id);
                            return;
                        }
                        set_toast(&format!("「{}」已扫码 · 请在弹窗中确认设备", pending.info.name));
                    } else {
                        set_toast(&format!(
                            "设备「{}」请求连接 · 请在弹窗与手机上互相输入验证码",
                            pending.info.name
                        ));
                    }
                    let id = device_id.clone();
                    let scanned_token = if pending.is_scan_mode() { scan_token } else { None };
                    pair_dialog::show(
                        pending,
                        Box::new(move |res| {
                            lock(in_flight()).remove(&id);
                            match res {
                                Ok(session) => {
                                    if let Some(t) = scanned_token {
                                        scan_finished(t);
                                    }
                                    on_session_ready(session, ring)
                                }
                                Err(msg) => set_toast(&format!("配对未完成：{msg}")),
                            }
                        }),
                    );
                }
                Err(e) => {
                    lock(in_flight()).remove(&device_id);
                    if interactive {
                        set_toast(&format!("连接 {} 失败：{}", peer.reply.name, e));
                    }
                }
            }
        });
    }
}

/// Keeps trusted phones connected: re-runs discovery whenever a remembered slot is empty.
pub fn spawn_reconnect_supervisor(audio_ring: Arc<AudioClockRing>) {
    thread::spawn(move || loop {
        thread::sleep(RECONNECT_PERIOD);
        let Some(a) = APP.get() else { continue };
        let need = {
            let g = lock(a);
            let left_missing = !g.left_serial.is_empty() && !g.left_session.as_ref().is_some_and(|s| s.is_alive());
            let right_missing = !g.right_serial.is_empty() && !g.right_session.as_ref().is_some_and(|s| s.is_alive());
            left_missing || right_missing
        };
        if need && lock(in_flight()).is_empty() && !lock(trust()).peers.is_empty() {
            connect_peers(audio_ring.clone(), false);
        }
    });
}

fn slot_of_live_device(device_id: &str) -> Option<usize> {
    let a = APP.get()?;
    let g = lock(a);
    if g.left_session.as_ref().is_some_and(|s| s.is_alive() && s.device_id == device_id) {
        return Some(0);
    }
    if g.right_session.as_ref().is_some_and(|s| s.is_alive() && s.device_id == device_id) {
        return Some(1);
    }
    None
}

/// Remembered slot for this device, else the first free slot.
fn pick_slot(device_id: &str) -> Option<usize> {
    let a = APP.get()?;
    let g = lock(a);
    let free = |s: &Option<SlotSessionHandle>| !s.as_ref().is_some_and(|h| h.is_alive());
    if g.left_serial == device_id && free(&g.left_session) {
        return Some(0);
    }
    if g.right_serial == device_id && free(&g.right_session) {
        return Some(1);
    }
    let left_reserved = !g.left_serial.is_empty() && g.left_serial != device_id;
    let right_reserved = !g.right_serial.is_empty() && g.right_serial != device_id;
    if free(&g.left_session) && !left_reserved {
        return Some(0);
    }
    if free(&g.right_session) && !right_reserved {
        return Some(1);
    }
    if free(&g.left_session) {
        return Some(0);
    }
    if free(&g.right_session) {
        return Some(1);
    }
    None
}

fn on_session_ready(session: SecureSession, audio_ring: Arc<AudioClockRing>) {
    let IpAddr::V4(ip) = session.info.ip else { return };
    {
        let mut store = lock(trust());
        if session.newly_paired {
            store.add_paired(&session.info.name, &session.info.static_pub, &ip.to_string(), &session.info.hid_tier, now_ms());
        } else {
            store.touch(&session.info.static_pub, &ip.to_string(), &session.info.hid_tier, now_ms());
        }
        if let Err(e) = store.save() {
            set_toast(&format!("无法保存信任列表：{e}"));
        }
    }
    let Some(slot) = pick_slot(&session.info.device_id) else {
        set_toast(&format!("左右两个位置都已占用，未接入「{}」", session.info.name));
        let _ = session.control.shutdown(Shutdown::Both);
        return;
    };
    let name = session.info.name.clone();
    let newly = session.newly_paired;
    activate_session(slot, ip, session, audio_ring);
    set_toast(&if newly {
        format!("✔ 已与「{name}」完成双端验证并建立加密连接")
    } else {
        format!("已自动连接受信任设备「{name}」(AES-256-GCM 加密)")
    });
}

fn activate_session(slot: usize, ip: Ipv4Addr, session: SecureSession, audio_ring: Arc<AudioClockRing>) {
    let SecureSession { info, mut writer, mut reader, udp_tx, mut udp_rx, control, .. } = session;
    let slot_cell = Arc::new(AtomicUsize::new(slot));
    let cur = {
        let c = slot_cell.clone();
        move || c.load(Ordering::Acquire)
    };

    let Ok(udp_sock) = bind_udp_with_vpn_bypass("0.0.0.0:0", Some(ip)) else {
        set_toast("无法创建 UDP 媒体通道");
        let _ = control.shutdown(Shutdown::Both);
        return;
    };
    let _ = udp_sock.set_read_timeout(Some(Duration::from_millis(200)));
    let udp_sock = Arc::new(udp_sock);

    // New session: the phone may have rebooted (new clock epoch).
    lock(metrics(slot)).clock = ClockSync::default();
    let (tx, rx) = mpsc::sync_channel::<(u8, Vec<u8>)>(512);
    let alive = Arc::new(AtomicBool::new(true));
    let last_pong_ms = Arc::new(AtomicU64::new(now_ms()));
    let handle = SlotSessionHandle {
        ip,
        device_id: info.device_id.clone(),
        tx: tx.clone(),
        alive: alive.clone(),
        slot: slot_cell.clone(),
        control: Arc::new(control),
        udp_sock: udp_sock.clone(),
        udp_tx: udp_tx.clone(),
    };

    let Some(a) = APP.get() else { return };
    let (hook_ctx, phone_to_pc_audio) = {
        let mut g = lock(a);
        let previous = if slot == 0 { g.left_session.take() } else { g.right_session.take() };
        if let Some(old) = previous {
            old.close();
        }
        if slot == 0 {
            g.left_name = info.name.clone();
            g.left_serial = info.device_id.clone();
            g.left_ip = ip.to_string();
            g.left_tier = info.hid_tier.clone();
            g.left_session = Some(handle.clone());
        } else {
            g.right_name = info.name.clone();
            g.right_serial = info.device_id.clone();
            g.right_ip = ip.to_string();
            g.right_tier = info.hid_tier.clone();
            g.right_session = Some(handle.clone());
        }
        refresh_primary_audio_target(&g);
        persist_config(&g);
        (g.hook_ctx.clone(), g.phone_to_pc_audio.clone())
    };

    configure_slot_forward_hid(slot, ip, &info.hid_tier, info.width, info.height, tx.clone(), alive.clone());

    // 0. Teardown: once the session dies, clear everything that still says "connected" for this
    //    slot (edge topology, forward-HID connection, session handle) unless a newer session has
    //    already taken the slot over.
    {
        let alive = alive.clone();
        let cur = cur.clone();
        let hook_ctx = hook_ctx.clone();
        let name = info.name.clone();
        thread::spawn(move || {
            while alive.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(250));
            }
            let Some(a) = APP.get() else { return };
            let still_ours = {
                let mut g = lock(a);
                let g = &mut *g;
                let mut ours = false;
                for slot_ref in [&mut g.left_session, &mut g.right_session] {
                    if slot_ref.as_ref().is_some_and(|s| Arc::ptr_eq(&s.alive, &alive)) {
                        *slot_ref = None;
                        ours = true;
                    }
                }
                if ours {
                    refresh_primary_audio_target(g);
                }
                ours
            };
            if still_ours {
                release_cursor_if_on(&hook_ctx, target_of(cur()));
                set_slot_conn(cur(), PhoneDisplay::default(), None);
                set_toast(&format!("{name} 已断开，等待自动重连"));
            }
        });
    }

    // 1. Writer: exits as soon as the session dies (no thread leak on disconnect).
    {
        let alive = alive.clone();
        let handle = handle.clone();
        thread::spawn(move || {
            while alive.load(Ordering::Acquire) {
                match rx.recv_timeout(Duration::from_millis(500)) {
                    Ok((t, p)) => {
                        if writer.send(t, &p).is_err() {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            handle.close();
        });
    }

    // 2. Heartbeat + IME state sync + anti-lockout watchdog. Locks only the hook context
    //    (never the big app lock), so it cannot be starved by UI work.
    {
        let alive = alive.clone();
        let cur = cur.clone();
        let tx = tx.clone();
        let last_pong = last_pong_ms.clone();
        let hook_ctx = hook_ctx.clone();
        let handle = handle.clone();
        thread::spawn(move || {
            let mut last_ime: u8 = 0xFF;
            let mut tick = 0u32;
            while alive.load(Ordering::Acquire) {
                let f = query_windows_key_ime_state();
                if f != last_ime {
                    last_ime = f;
                    let _ = tx.try_send((TCP_KEY_IME_STATE, vec![f]));
                }
                if tick % 5 == 0 {
                    let _ = tx.try_send((TCP_PING, mono_us().to_be_bytes().to_vec()));
                }
                let stale = now_ms().saturating_sub(last_pong.load(Ordering::Acquire));
                if stale > WATCHDOG_STALE_MS {
                    release_cursor_if_on(&hook_ctx, target_of(cur()));
                }
                if stale > WATCHDOG_STALE_MS * 3 {
                    handle.close(); // dead peer: let the supervisor reconnect
                    break;
                }
                tick = tick.wrapping_add(1);
                thread::sleep(Duration::from_millis(200));
            }
            release_cursor_if_on(&hook_ctx, target_of(cur()));
        });
    }

    // 3. Encrypted TCP reader
    {
        let alive = alive.clone();
        let cur = cur.clone();
        let last_pong = last_pong_ms.clone();
        let tx = tx.clone();
        let handle = handle.clone();
        let (w_px, h_px) = (info.width, info.height);
        thread::spawn(move || {
            let mut injector = SubPixelInjector::new();
            let mut h264_dec: Option<MfH264Decoder> = None;
            let mut shm_writer: Option<VCamShmWriter> = None;
            let (mut nv12, mut yuy2, mut bgra) = (Vec::new(), Vec::new(), Vec::new());

            while alive.load(Ordering::Acquire) {
                let Ok((msg_type, payload)) = reader.recv() else { break };
                match msg_type {
                    TCP_PONG => {
                        last_pong.store(now_ms(), Ordering::Release);
                        let t4 = mono_us();
                        let be = |i: usize| payload.get(i..i + 8).and_then(|b| b.try_into().ok()).map(u64::from_be_bytes);
                        if let Some(t1) = be(0) {
                            // New phones answer t1 || t2 || t3 (their receive/send times) for clock sync.
                            let mut rtt_us = t4.saturating_sub(t1) as i64;
                            if let (Some(t2), Some(t3)) = (be(8), be(16)) {
                                let mut m = lock(metrics(cur()));
                                m.clock.add(t1, t2, t3, t4);
                                rtt_us = m.clock.last_rtt_us().unwrap_or(rtt_us);
                            }
                            let rtt = (rtt_us as f64 / 1000.0).clamp(0.01, 999.0);
                            if let Some(a) = APP.get() {
                                if let Ok(mut g) = a.try_lock() {
                                    if cur() == 0 { g.left_rtt_ms = rtt } else { g.right_rtt_ms = rtt }
                                }
                            }
                        }
                    }
                    TCP_PING => {
                        let _ = tx.try_send((TCP_PONG, payload));
                    }
                    TCP_HID_REVERSE => {
                        if let Some(ev) = ReverseHidEvent::decode(&payload) {
                            injector.handle_event(ev);
                        }
                    }
                    TCP_HID_REVERSE_TS if payload.len() > 8 => {
                        if let Some(ev) = ReverseHidEvent::decode(&payload[8..]) {
                            injector.handle_event(ev);
                            let pts = u64::from_be_bytes(payload[..8].try_into().unwrap_or_default());
                            record_hid_latency(cur(), pts);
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
                                lock(a).cam_rot = q % 4;
                            }
                        }
                    }
                    TCP_VIDEO_NALU => {
                        if payload.is_empty() {
                            cam_preview::hide_preview_window();
                            continue;
                        }
                        if h264_dec.is_none() {
                            // Initial size is a hint only; the decoder adopts the stream's real
                            // resolution from the SPS.
                            h264_dec = MfH264Decoder::new(1280, 720);
                            shm_writer = VCamShmWriter::create();
                            cam_preview::show_preview_window();
                        }
                        if let Some(dec) = h264_dec.as_mut() {
                            if dec.decode_annex_b(&payload, &mut nv12) {
                                let (w, h) = (dec.width as usize, dec.height as usize);
                                if let Some(shm) = shm_writer.as_mut() {
                                    nv12_to_yuy2(&nv12, w, h, &mut yuy2);
                                    shm.write_yuy2_frame(dec.width, dec.height, 0, &yuy2);
                                }
                                nv12_to_bgra(&nv12, w, h, &mut bgra);
                                cam_preview::push_preview_bgra(dec.width, dec.height, &bgra);
                            }
                        }
                    }
                    TCP_NOTIFICATION => {
                        let text: String = String::from_utf8_lossy(&payload).chars().take(512).collect();
                        if let Some(a) = APP.get() {
                            let mut g = lock(a);
                            g.notifications.insert(0, format!("[手机通知] {}", text.replace('|', " · ")));
                            g.notifications.truncate(8);
                            g.toast = format!("收到手机通知: {}", text.replace('|', " - "));
                        }
                    }
                    TCP_CLIPBOARD_SYNC => {
                        let text = String::from_utf8_lossy(&payload).to_string();
                        if !text.is_empty() {
                            write_pc_clipboard(&text);
                            set_toast(&format!("已同步手机剪贴板：{}", text.chars().filter(|c| !c.is_control()).take(30).collect::<String>()));
                        }
                    }
                    TCP_TIER_UPDATE => {
                        let tier = String::from_utf8_lossy(&payload).trim().to_string();
                        if matches!(tier.as_str(), "L0" | "L1" | "L2") {
                            if let Some(a) = APP.get() {
                                let mut g = lock(a);
                                if cur() == 0 { g.left_tier = tier.clone() } else { g.right_tier = tier.clone() }
                            }
                            configure_slot_forward_hid(cur(), ip, &tier, w_px, h_px, tx.clone(), alive.clone());
                        }
                    }
                    TCP_ADB_PORT_REPORT => {
                        if let Ok(port) = String::from_utf8_lossy(&payload).trim().parse::<u16>() {
                            revive_l2_daemon(cur(), ip, port, w_px, h_px, tx.clone(), alive.clone());
                        }
                    }
                    _ => {}
                }
            }
            handle.close();
        });
    }

    // 4. Encrypted UDP: hole-punch heartbeat + phone -> PC HID / audio. Datagrams that are not
    //    from this phone or fail authentication are dropped.
    {
        let alive = alive.clone();
        let cur = cur.clone();
        thread::spawn(move || {
            let dest = SocketAddr::new(IpAddr::V4(ip), EDGEFLOW_UDP_PORT);
            let mut injector = SubPixelInjector::new();
            let mut pkt = [0u8; 2048];
            let mut last_hello: Option<Instant> = None;
            while alive.load(Ordering::Acquire) {
                if last_hello.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
                    if let Some(hello) = udp_tx.seal(STREAM_UDP_HELLO, 0, 0, &[]) {
                        let _ = udp_sock.send_to(&hello, dest);
                    }
                    last_hello = Some(Instant::now());
                }
                let Ok((n, from)) = udp_sock.recv_from(&mut pkt) else { continue };
                if from.ip() != IpAddr::V4(ip) {
                    continue;
                }
                let Some((hdr, payload)) = udp_rx.open(&pkt[..n]) else { continue };
                match hdr.stream_id {
                    STREAM_HID_REVERSE => {
                        if let Some(ev) = ReverseHidEvent::decode(&payload) {
                            injector.handle_event(ev);
                            record_hid_latency(cur(), hdr.pts_us);
                        }
                    }
                    STREAM_AUDIO_PCM => {
                        if phone_to_pc_audio.load(Ordering::Acquire) {
                            audio_ring.push_pcm_le(&payload, hdr.pts_us);
                        }
                    }
                    _ => {}
                }
            }
        });
    }
}

fn release_cursor_if_on(hook_ctx: &Arc<Mutex<HookContext>>, target: ActiveScreen) {
    let mut ctx = lock(hook_ctx);
    if ctx.topology.active == target {
        ctx.force_return_to_pc_now();
    }
}

fn target_of(slot: usize) -> ActiveScreen {
    if slot == 0 { ActiveScreen::LeftPhone } else { ActiveScreen::RightPhone }
}

/// Swaps per-side latency statistics and clock sync (called with the UI's left/right swap).
pub fn swap_metrics() {
    let (a, b) = (metrics(0), metrics(1));
    let mut ga = lock(a);
    let mut gb = lock(b);
    std::mem::swap(&mut *ga, &mut *gb);
}

fn set_slot_conn(slot: usize, disp: PhoneDisplay, conn: Option<DeviceConn>) {
    if let Some(a) = APP.get() {
        let g = lock(a);
        let mut ctx = lock(&g.hook_ctx);
        if slot == 0 {
            ctx.topology.left_phone = disp;
            ctx.left_conn = conn;
        } else {
            ctx.topology.right_phone = disp;
            ctx.right_conn = conn;
        }
    }
}

fn configure_l1(slot: usize, w: i32, h: i32, ctrl_tx: SyncSender<(u8, Vec<u8>)>, alive: Arc<AtomicBool>) {
    let (l1_tx, l1_rx) = mpsc::sync_channel::<Vec<u8>>(256);
    let alive_l1 = alive.clone();
    thread::spawn(move || {
        while alive_l1.load(Ordering::Acquire) {
            match l1_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(pkt) => {
                    let _ = ctrl_tx.try_send((TCP_L1_HID_INPUT, pkt)); // drop when congested
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    set_slot_conn(slot, PhoneDisplay { connected: true, width: w, height: h }, Some(DeviceConn::from_channel(l1_tx, alive)));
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
    let target = if slot == 0 { ActiveScreen::LeftPhone } else { ActiveScreen::RightPhone };
    match tier {
        "L2" => {
            thread::spawn(move || {
                // The daemon listens on the phone's loopback only; reach it through an
                // authenticated ADB forward. Fall back to L1 over the encrypted session.
                let daemon = adb_forward_daemon(ip).and_then(|port| connect_daemon(&format!("127.0.0.1:{port}"), target));
                match daemon {
                    Some((conn, disp, rtt)) => {
                        if let Some(a) = APP.get() {
                            let mut g = lock(a);
                            if slot == 0 { g.left_rtt_ms = rtt } else { g.right_rtt_ms = rtt }
                        }
                        set_slot_conn(slot, disp, Some(conn));
                    }
                    None => configure_l1(slot, w, h, ctrl_tx, alive),
                }
            });
        }
        "L1" => configure_l1(slot, w, h, ctrl_tx, alive),
        _ => {
            // L0: keep the edge closed so the cursor can never be trapped; media/reverse HID stay up.
            set_slot_conn(slot, PhoneDisplay { connected: false, width: w, height: h }, None);
        }
    }
}

fn adb(args: &[&str]) -> Option<String> {
    let out = Command::new(config::find_adb()).args(args).creation_flags(CREATE_NO_WINDOW).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// Finds the ADB serial for `ip` and creates `tcp:<free> -> tcp:27183`; returns the local port.
fn adb_forward_daemon(ip: Ipv4Addr) -> Option<u16> {
    let devices = adb(&["devices"])?;
    let prefix = format!("{ip}:");
    let serial = devices
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            Some((parts.next()?, parts.next()?))
        })
        .find(|(s, state)| s.starts_with(&prefix) && *state == "device")
        .map(|(s, _)| s.to_string())?;
    adb(&["-s", &serial, "forward", "tcp:0", "tcp:27183"])?.trim().parse().ok()
}

const DAEMON_START: &str = "nohup sh -c 'CLASSPATH=/data/local/tmp/edgeflow-agent.apk app_process64 /system/bin com.edgeflow.agent.EdgeFlowAgent --port 27183 --audio-port 27184 >/data/local/tmp/edgeflow.log 2>&1' >/dev/null 2>&1 &";

fn push_and_start_daemon(target: &str) {
    let apk = config::find_daemon_apk();
    if apk.exists() {
        let _ = adb(&["-s", target, "push", &apk.to_string_lossy(), "/data/local/tmp/edgeflow-agent.apk"]);
    }
    let _ = adb(&["-s", target, "shell", "pkill -f com.edgeflow.agent.EdgeFlowAgent || true"]);
    let _ = adb(&["-s", target, "shell", DAEMON_START]);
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
        let target = format!("{ip}:{adb_port}");
        // `adb connect` only succeeds for a PC this phone already authorised for wireless debugging.
        if adb(&["connect", &target]).is_none_or(|o| !o.contains("connected")) {
            return;
        }
        push_and_start_daemon(&target);
        thread::sleep(Duration::from_millis(450));
        configure_slot_forward_hid(slot, ip, "L2", w, h, ctrl_tx, alive);
        if let Some(a) = APP.get() {
            let mut g = lock(a);
            if slot == 0 { g.left_tier = "L2".into() } else { g.right_tier = "L2".into() }
        }
        set_toast("L2 原生光标守护进程已恢复 (经 ADB 加密通道)");
    });
}

/// Starts the one-time Wireless Debugging QR pairing wizard. The pairing password comes from
/// the OS CSPRNG.
pub fn start_wireless_adb_qr_wizard() -> (String, String) {
    let svc = format!("EdgeFlow-{:04}", random_below(10_000));
    let pass = format!("{:06}", random_below(1_000_000));
    let qr_payload = format!("WIFI:T:ADB;S:{svc};P:{pass};;");
    let pass_bg = pass.clone();
    let svc_bg = svc.clone();

    thread::spawn(move || {
        set_toast("请用手机「无线调试 -> 使用二维码配对设备」扫描屏幕二维码...");
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut paired_ip: Option<Ipv4Addr> = None;
        while Instant::now() < deadline && paired_ip.is_none() {
            // Only answer the pairing service advertised under our random service name.
            for s in query_mdns_service("_adb-tls-pairing._tcp.local", Duration::from_millis(600)) {
                if !s.instance.contains(&svc_bg) {
                    continue;
                }
                if adb(&["pair", &format!("{}:{}", s.ip, s.port), &pass_bg]).is_some() {
                    paired_ip = Some(s.ip);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(300));
        }
        let Some(ip) = paired_ip else {
            set_toast("无线调试二维码配对超时");
            return;
        };

        set_toast("配对成功！正在连接无线调试并启动 L2 守护进程...");
        let conn_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < conn_deadline {
            let conns = query_mdns_service("_adb-tls-connect._tcp.local", Duration::from_millis(500));
            if let Some(c) = conns.into_iter().find(|c| c.ip == ip) {
                let target = format!("{}:{}", c.ip, c.port);
                let _ = adb(&["connect", &target]);
                let _ = adb(&["-s", &target, "shell", "pm", "grant", "com.edgeflow.app", "android.permission.WRITE_SECURE_SETTINGS"]);
                push_and_start_daemon(&target);
                if let Some(a) = APP.get() {
                    lock(a).qr_overlay = None;
                }
                set_toast("L2 原生光标已激活 (守护进程仅监听手机本机回环地址)");
                return;
            }
        }
        set_toast("未找到无线调试连接端口，请确认手机仍处于无线调试界面");
    });

    (qr_payload, pass)
}

/// Sends a control message to every selected, connected phone.
pub fn send_to_selected_sessions(msg_type: u8, payload: &[u8]) -> usize {
    let Some(a) = APP.get() else { return 0 };
    let targets: Vec<SlotSessionHandle> = {
        let g = lock(a);
        let mut v = Vec::new();
        if g.left_selected {
            v.extend(g.left_session.clone().filter(|s| s.is_alive()));
        }
        if g.right_selected {
            v.extend(g.right_session.clone().filter(|s| s.is_alive()));
        }
        v
    };
    let n = targets.len();
    for s in targets {
        let _ = s.tx.try_send((msg_type, payload.to_vec()));
    }
    n
}

/// Queues a frame for every connected phone, selected or not. Returns how many got it.
pub fn send_to_all_sessions(msg_type: u8, payload: &[u8]) -> usize {
    let Some(a) = APP.get() else { return 0 };
    let targets: Vec<SlotSessionHandle> = {
        let g = lock(a);
        [g.left_session.clone(), g.right_session.clone()].into_iter().flatten().filter(|s| s.is_alive()).collect()
    };
    for s in &targets {
        let _ = s.tx.try_send((msg_type, payload.to_vec()));
    }
    targets.len()
}

/// Session for the phone on the given side, if connected.
pub fn session_for_slot(slot: usize) -> Option<SlotSessionHandle> {
    let a = APP.get()?;
    let g = lock(a);
    let s = if slot == 0 { &g.left_session } else { &g.right_session };
    s.clone().filter(|s| s.is_alive())
}

/// Removes a phone from the trust list and drops its live session.
pub fn forget_device(device_id: &str) -> bool {
    let removed = {
        let mut store = lock(trust());
        let r = store.forget(device_id);
        let _ = store.save();
        r
    };
    if let Some(a) = APP.get() {
        let mut g = lock(a);
        for s in [g.left_session.as_ref(), g.right_session.as_ref()].into_iter().flatten() {
            if s.device_id == device_id {
                s.close();
            }
        }
        if g.left_serial == device_id {
            g.left_serial.clear();
        }
        if g.right_serial == device_id {
            g.right_serial.clear();
        }
        persist_config(&g);
    }
    removed
}

pub fn local_fingerprint() -> String {
    lock(trust()).fingerprint()
}
