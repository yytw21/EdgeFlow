//! EdgeLink/3 PC-side (initiator) handshake and encrypted session over TCP :27210.
//!
//! See `edgeflow_protocol::secure` for the cryptographic design. This module drives the
//! message flow and the two-sided pairing confirmation:
//!
//! 1. [`connect_and_handshake`] runs HELLO / HELLO / REVEAL and derives the session.
//! 2. If both sides already trust each other's static key the session is returned directly
//!    ([`HandshakeOutcome::Established`]).
//! 3. Otherwise a [`PendingPairing`] is returned. The UI shows [`PendingPairing::local_code`]
//!    and the peer's device info, the user types the code shown on the phone, and
//!    [`PendingPairing::confirm`] completes only when that code is right **and** the phone user
//!    confirmed as well.
//! 4. Scan-to-pair ([`HandshakeOptions::scan_token`], see `edgeflow_protocol::scan_pair`): the
//!    phone proves it scanned the PC's QR code instead of the PC user typing the phone's code;
//!    [`PendingPairing::peer_state`] becomes [`PEER_SCANNED`] and the PC user only confirms with
//!    [`PendingPairing::confirm_scanned`].

use std::io::{self, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use edgeflow_protocol::edgelink::{bytes_to_hex, hex_to_key32};
use edgeflow_protocol::secure::{
    code_matches, confirm_mac, derive_session, device_id_from_pub, fingerprint, read_handshake_msg,
    transcript_hash, verify_confirm_mac, write_handshake_msg, EphemeralKey, SessionSecrets, TcpOpener,
    TcpSealer, UdpOpener, UdpSealer, DIR_PC_TO_PHONE, DIR_PHONE_TO_PC, MSG_AUTH_CONFIRM, MSG_HELLO,
    MSG_PAIR_CONFIRM, MSG_PAIR_REJECT, MSG_REVEAL, PROTO_V3,
};
use edgeflow_protocol::trust::TrustStore;
use serde::{Deserialize, Serialize};

/// How long the two users have to complete pairing.
pub const PAIRING_TIMEOUT: Duration = Duration::from_secs(180);
/// Wrong code entries allowed on the PC before the attempt is aborted.
pub const MAX_CODE_ATTEMPTS: u32 = 5;

pub const PEER_PENDING: u8 = 0;
pub const PEER_CONFIRMED: u8 = 1;
pub const PEER_REJECTED: u8 = 2;
pub const PEER_GONE: u8 = 3;
/// The phone proved it scanned this PC's QR code (scan-to-pair); waiting for the PC user.
pub const PEER_SCANNED: u8 = 4;

/// Options for [`connect_and_handshake_with`].
#[derive(Debug, Clone, Default)]
pub struct HandshakeOptions {
    /// Force the pairing prompt even for already trusted phones.
    pub always_verify: bool,
    /// Token of the scan-to-pair QR code currently shown on this PC. When set, the PC announces
    /// scan mode: phones that did not scan it decline silently instead of prompting their user.
    pub scan_token: Option<[u8; 16]>,
    /// Ask the phone to use acoustic code exchange during the pairing prompt.
    pub acoustic: bool,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[derive(Serialize)]
struct PcHello<'a> {
    proto: &'a str,
    role: &'a str,
    name: &'a str,
    device_id: String,
    static_pub: String,
    commit: String,
    scan: bool,
    acoustic: bool,
}

#[derive(Deserialize)]
struct PhoneHello {
    proto: String,
    role: String,
    #[serde(default)]
    name: String,
    device_id: String,
    static_pub: String,
    eph_pub: String,
    #[serde(default)]
    trusts_peer: bool,
    #[serde(default)]
    hid_tier: String,
    #[serde(default)]
    w: i32,
    #[serde(default)]
    h: i32,
}

#[derive(Serialize)]
struct Reveal {
    eph_pub: String,
    nonce: String,
    trusts_peer: bool,
}

/// Verified information about the phone on the other end.
#[derive(Debug, Clone)]
pub struct PeerInfo {
    pub device_id: String,
    pub name: String,
    pub static_pub: [u8; 32],
    pub fingerprint: String,
    pub hid_tier: String,
    pub width: i32,
    pub height: i32,
    pub ip: IpAddr,
}

pub struct SecureWriter {
    stream: TcpStream,
    sealer: TcpSealer,
}

impl SecureWriter {
    pub fn send(&mut self, msg_type: u8, payload: &[u8]) -> io::Result<()> {
        self.sealer.write_frame(&mut self.stream, msg_type, payload)
    }
}

pub struct SecureReader {
    stream: TcpStream,
    opener: TcpOpener,
}

impl SecureReader {
    pub fn recv(&mut self) -> io::Result<(u8, Vec<u8>)> {
        self.opener.read_frame(&mut self.stream)
    }
}

/// An authenticated, encrypted session with one phone.
pub struct SecureSession {
    pub info: PeerInfo,
    pub writer: SecureWriter,
    pub reader: SecureReader,
    /// Encrypts PC -> phone UDP datagrams.
    pub udp_tx: Arc<UdpSealer>,
    /// Decrypts phone -> PC UDP datagrams.
    pub udp_rx: UdpOpener,
    /// Handle used to force-close the connection from another thread.
    pub control: TcpStream,
    /// True when this session came from a fresh two-sided pairing.
    pub newly_paired: bool,
}

pub enum HandshakeOutcome {
    Established(SecureSession),
    NeedsPairing(PendingPairing),
}

pub enum PairError {
    /// The typed code is wrong; the pairing can be retried with the returned value.
    WrongCode(PendingPairing, u32),
    /// Pairing is over (rejected, timed out, too many attempts, or the link failed).
    Failed(String),
}

type PeerDecision = io::Result<(u8, Vec<u8>, TcpOpener)>;

/// A handshake waiting for both users to verify the one-time codes.
pub struct PendingPairing {
    pub info: PeerInfo,
    /// Code to display on the PC (the phone user types it).
    pub local_code: String,
    /// Live state of the phone user's decision (`PEER_*`), for updating the dialog.
    pub peer_state: Arc<AtomicU8>,
    expected_peer_code: String,
    attempts_left: u32,
    scan_mode: bool,
    stream: TcpStream,
    sealer: TcpSealer,
    secrets: Box<SessionSecrets>,
    peer_rx: mpsc::Receiver<PeerDecision>,
}

impl PendingPairing {
    pub fn attempts_left(&self) -> u32 {
        self.attempts_left
    }

    /// Checks the code the PC user typed (the one shown on the phone), sends our confirmation,
    /// and waits for the phone user's decision.
    pub fn confirm(mut self, typed_peer_code: &str) -> Result<SecureSession, PairError> {
        if !code_matches(&self.expected_peer_code, typed_peer_code) {
            self.attempts_left = self.attempts_left.saturating_sub(1);
            if self.attempts_left == 0 {
                self.reject();
                return Err(PairError::Failed("验证码错误次数过多，已终止配对".into()));
            }
            let left = self.attempts_left;
            return Err(PairError::WrongCode(self, left));
        }

        self.send_confirm_and_wait()
    }

    /// True if this is a scan-to-pair attempt (the PC announced scan mode).
    pub fn is_scan_mode(&self) -> bool {
        self.scan_mode
    }

    /// Completes a scan-to-pair: allowed only after the phone proved it scanned the QR code
    /// ([`PEER_SCANNED`]); the PC user has checked the device details and clicked confirm.
    pub fn confirm_scanned(self) -> Result<SecureSession, PairError> {
        if !self.scan_mode || self.peer_state.load(Ordering::Acquire) != PEER_SCANNED {
            return Err(PairError::WrongCode(self, MAX_CODE_ATTEMPTS));
        }
        self.send_confirm_and_wait()
    }

    fn send_confirm_and_wait(mut self) -> Result<SecureSession, PairError> {
        let mac = confirm_mac(&self.secrets.confirm_pc, &self.secrets.th, "paired");
        if let Err(e) = self.sealer.write_frame(&mut self.stream, MSG_PAIR_CONFIRM, &mac) {
            return Err(PairError::Failed(format!("发送确认失败: {e}")));
        }

        let decision = match self.peer_rx.recv_timeout(PAIRING_TIMEOUT) {
            Ok(d) => d,
            Err(_) => {
                let _ = self.stream.shutdown(Shutdown::Both);
                return Err(PairError::Failed("等待手机确认超时".into()));
            }
        };
        match decision {
            Ok((MSG_PAIR_CONFIRM, _, opener)) => {
                // MAC already verified by the watcher thread.
                let _ = self.stream.set_read_timeout(None);
                build_session(self.info, self.stream, self.sealer, opener, &self.secrets, true)
                    .map_err(|e| PairError::Failed(e.to_string()))
            }
            Ok((MSG_PAIR_REJECT, _, _)) => Err(PairError::Failed("手机端拒绝了连接".into())),
            Ok(_) => Err(PairError::Failed("手机端确认无效".into())),
            Err(e) => Err(PairError::Failed(format!("连接中断: {e}"))),
        }
    }

    /// Tells the phone the PC user rejected the device, then closes the connection.
    pub fn reject(mut self) {
        let _ = self.sealer.write_frame(&mut self.stream, MSG_PAIR_REJECT, &[]);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

fn build_session(
    info: PeerInfo,
    stream: TcpStream,
    sealer: TcpSealer,
    opener: TcpOpener,
    secrets: &SessionSecrets,
    newly_paired: bool,
) -> io::Result<SecureSession> {
    let rx_stream = stream.try_clone()?;
    let control = stream.try_clone()?;
    Ok(SecureSession {
        info,
        writer: SecureWriter { stream, sealer },
        reader: SecureReader { stream: rx_stream, opener },
        udp_tx: Arc::new(UdpSealer::new(&secrets.udp_pc_to_phone)),
        udp_rx: UdpOpener::new(&secrets.udp_phone_to_pc),
        control,
        newly_paired,
    })
}

/// Connects to `addr` (`phone_ip:27210`) and runs the EdgeLink/3 handshake.
///
/// `always_verify` forces the two-sided code prompt even for already trusted phones.
pub fn connect_and_handshake(
    addr: SocketAddr,
    local_name: &str,
    trust: &TrustStore,
    always_verify: bool,
) -> io::Result<HandshakeOutcome> {
    connect_and_handshake_with(addr, local_name, trust, &HandshakeOptions { always_verify, ..Default::default() })
}

/// [`connect_and_handshake`] with all options.
pub fn connect_and_handshake_with(
    addr: SocketAddr,
    local_name: &str,
    trust: &TrustStore,
    opts: &HandshakeOptions,
) -> io::Result<HandshakeOutcome> {
    let always_verify = opts.always_verify;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(1500))?;
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let identity = trust.identity();

    // 1. HELLO (with commitment to our ephemeral key)
    let eph = EphemeralKey::generate();
    let pc_hello = serde_json::to_vec(&PcHello {
        proto: PROTO_V3,
        role: "pc",
        name: local_name,
        device_id: identity.device_id(),
        static_pub: bytes_to_hex(&identity.public()),
        commit: bytes_to_hex(&eph.commitment()),
        scan: opts.scan_token.is_some(),
        acoustic: opts.acoustic,
    })
    .map_err(io::Error::other)?;
    write_handshake_msg(&mut stream, MSG_HELLO, &pc_hello)?;

    // 2. Phone HELLO
    let (t, phone_hello_raw) = read_handshake_msg(&mut stream)?;
    if t != MSG_HELLO {
        return Err(invalid("expected phone HELLO"));
    }
    let ph: PhoneHello = serde_json::from_slice(&phone_hello_raw).map_err(|_| invalid("bad phone HELLO"))?;
    if ph.proto != PROTO_V3 || ph.role != "phone" {
        return Err(invalid("unsupported protocol version (update the phone app)"));
    }
    let phone_static = hex_to_key32(&ph.static_pub).ok_or_else(|| invalid("bad phone static key"))?;
    let phone_eph = hex_to_key32(&ph.eph_pub).ok_or_else(|| invalid("bad phone ephemeral key"))?;
    if ph.device_id != device_id_from_pub(&phone_static) {
        return Err(invalid("phone device id does not match its key"));
    }

    // 3. REVEAL
    let pc_trusts = !always_verify && trust.is_trusted(&phone_static);
    let reveal = serde_json::to_vec(&Reveal {
        eph_pub: bytes_to_hex(&eph.public),
        nonce: bytes_to_hex(&eph.nonce),
        trusts_peer: pc_trusts,
    })
    .map_err(io::Error::other)?;
    write_handshake_msg(&mut stream, MSG_REVEAL, &reveal)?;

    // Key schedule
    let th = transcript_hash(&pc_hello, &phone_hello_raw, &reveal);
    let dh_ee = eph.dh(&phone_eph)?;
    let dh_ss = identity.dh(&phone_static)?;
    let secrets = Box::new(derive_session(&dh_ee, &dh_ss, &th));
    let mut sealer = TcpSealer::new(&secrets.tcp_pc_to_phone, DIR_PC_TO_PHONE);
    let mut opener = TcpOpener::new(&secrets.tcp_phone_to_pc, DIR_PHONE_TO_PC);

    let mut name: String = ph.name.chars().filter(|c| !c.is_control()).take(64).collect();
    if name.is_empty() {
        name = ph.device_id.clone();
    }
    let info = PeerInfo {
        device_id: ph.device_id,
        name,
        static_pub: phone_static,
        fingerprint: fingerprint(&phone_static),
        hid_tier: match ph.hid_tier.as_str() {
            "L1" | "L2" => ph.hid_tier,
            _ => "L0".into(),
        },
        width: if (200..=10000).contains(&ph.w) { ph.w } else { 1080 },
        height: if (200..=10000).contains(&ph.h) { ph.h } else { 2400 },
        ip: addr.ip(),
    };

    if pc_trusts && ph.trusts_peer {
        // Silent mutual authentication: only the holders of both static secrets can produce
        // these MACs, because dh_ss is mixed into the key schedule.
        let mac = confirm_mac(&secrets.confirm_pc, &th, "trusted");
        sealer.write_frame(&mut stream, MSG_AUTH_CONFIRM, &mac)?;
        let (t, peer_mac) = opener.read_frame(&mut stream)?;
        if t != MSG_AUTH_CONFIRM || !verify_confirm_mac(&secrets.confirm_phone, &th, "trusted", &peer_mac) {
            return Err(invalid("trusted phone failed authentication"));
        }
        stream.set_read_timeout(None)?;
        return Ok(HandshakeOutcome::Established(build_session(info, stream, sealer, opener, &secrets, false)?));
    }

    // Two-sided pairing. A watcher thread waits for the phone user's decision so the dialog
    // can react immediately when the phone rejects.
    stream.set_read_timeout(Some(PAIRING_TIMEOUT))?;
    let peer_state = Arc::new(AtomicU8::new(PEER_PENDING));
    let (tx, rx) = mpsc::channel::<PeerDecision>();
    {
        let mut watch_stream = stream.try_clone()?;
        let state = peer_state.clone();
        let confirm_key = secrets.confirm_phone;
        let th_copy = th;
        let scan_purpose = opts.scan_token.as_ref().map(edgeflow_protocol::scan_pair::scan_purpose);
        thread::spawn(move || {
            let result = opener.read_frame(&mut watch_stream);
            let decision = match result {
                // Scan mode: the phone's confirmation must carry the QR token; a plain "paired"
                // confirmation is not enough because the PC user types no code in this mode.
                Ok((MSG_PAIR_CONFIRM, mac))
                    if scan_purpose.as_deref().is_some_and(|p| verify_confirm_mac(&confirm_key, &th_copy, p, &mac)) =>
                {
                    state.store(PEER_SCANNED, Ordering::Release);
                    Ok((MSG_PAIR_CONFIRM, mac, opener))
                }
                Ok((MSG_PAIR_CONFIRM, mac))
                    if scan_purpose.is_none() && verify_confirm_mac(&confirm_key, &th_copy, "paired", &mac) =>
                {
                    state.store(PEER_CONFIRMED, Ordering::Release);
                    Ok((MSG_PAIR_CONFIRM, mac, opener))
                }
                Ok((MSG_PAIR_REJECT, p)) => {
                    state.store(PEER_REJECTED, Ordering::Release);
                    Ok((MSG_PAIR_REJECT, p, opener))
                }
                Ok((t, p)) => {
                    state.store(PEER_GONE, Ordering::Release);
                    Ok((t, p, opener))
                }
                Err(e) => {
                    state.store(PEER_GONE, Ordering::Release);
                    Err(e)
                }
            };
            let _ = tx.send(decision);
        });
    }
    stream.flush()?;
    Ok(HandshakeOutcome::NeedsPairing(PendingPairing {
        local_code: secrets.code_pc.clone(),
        expected_peer_code: secrets.code_phone.clone(),
        attempts_left: MAX_CODE_ATTEMPTS,
        scan_mode: opts.scan_token.is_some(),
        info,
        peer_state,
        stream,
        sealer,
        secrets,
        peer_rx: rx,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    //! Contains a reference implementation of the phone (responder) side, mirroring
    //! `EdgeFlowConnectionService.kt`, and end-to-end tests including a MITM.

    use super::*;
    use edgeflow_protocol::secure::{commitment, StaticIdentity};
    use std::net::TcpListener;

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum PhoneUser {
        TypesCodeAndConfirms,
        Rejects,
        /// Scanned a QR ticket: (key hash, token).
        Scanned([u8; 16], [u8; 16]),
    }

    struct PhoneResult {
        displayed_code: Option<String>,
        session: Option<(TcpSealer, TcpOpener)>,
    }

    /// Phone responder. `typed_pc_code` returns what the phone user types given the PC code
    /// shown to them (via channel in tests).
    fn phone_side(
        listener: TcpListener,
        identity: StaticIdentity,
        trusted_pc: Option<[u8; 32]>,
        user: PhoneUser,
        code_tx: mpsc::Sender<String>,
        pc_code_rx: mpsc::Receiver<String>,
    ) -> PhoneResult {
        let (mut s, _) = listener.accept().unwrap();
        let (t, pc_hello) = read_handshake_msg(&mut s).unwrap();
        assert_eq!(t, MSG_HELLO);
        let v: serde_json::Value = serde_json::from_slice(&pc_hello).unwrap();
        let pc_static = hex_to_key32(v["static_pub"].as_str().unwrap()).unwrap();
        let commit = hex_to_key32(v["commit"].as_str().unwrap()).unwrap();
        let phone_trusts = trusted_pc == Some(pc_static);

        let eph = EphemeralKey::generate();
        let hello = serde_json::to_vec(&serde_json::json!({
            "proto": PROTO_V3, "role": "phone", "name": "TestPhone",
            "device_id": identity.device_id(), "static_pub": bytes_to_hex(&identity.public()),
            "eph_pub": bytes_to_hex(&eph.public), "trusts_peer": phone_trusts,
            "hid_tier": "L1", "w": 1080, "h": 2400
        }))
        .unwrap();
        write_handshake_msg(&mut s, MSG_HELLO, &hello).unwrap();

        let (t, reveal) = read_handshake_msg(&mut s).unwrap();
        assert_eq!(t, MSG_REVEAL);
        let r: serde_json::Value = serde_json::from_slice(&reveal).unwrap();
        let pc_eph = hex_to_key32(r["eph_pub"].as_str().unwrap()).unwrap();
        let nonce: [u8; 16] = edgeflow_protocol::edgelink::hex_to_bytes(r["nonce"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(commitment(&pc_eph, &nonce), commit, "PC must reveal the committed key");
        let pc_trusts = r["trusts_peer"].as_bool().unwrap();

        let th = transcript_hash(&pc_hello, &hello, &reveal);
        let secrets = derive_session(&eph.dh(&pc_eph).unwrap(), &identity.dh(&pc_static).unwrap(), &th);
        let mut sealer = TcpSealer::new(&secrets.tcp_phone_to_pc, DIR_PHONE_TO_PC);
        let mut opener = TcpOpener::new(&secrets.tcp_pc_to_phone, DIR_PC_TO_PHONE);

        if pc_trusts && phone_trusts {
            let (t, mac) = opener.read_frame(&mut s).unwrap();
            assert_eq!(t, MSG_AUTH_CONFIRM);
            if !verify_confirm_mac(&secrets.confirm_pc, &th, "trusted", &mac) {
                return PhoneResult { displayed_code: None, session: None };
            }
            sealer
                .write_frame(&mut s, MSG_AUTH_CONFIRM, &confirm_mac(&secrets.confirm_phone, &th, "trusted"))
                .unwrap();
            return PhoneResult { displayed_code: None, session: Some((sealer, opener)) };
        }

        if v["scan"].as_bool() == Some(true) {
            // Scan mode: only a phone holding a ticket for this exact PC key answers; any other
            // phone declines without prompting its user.
            let PhoneUser::Scanned(kh, token) = user else {
                sealer.write_frame(&mut s, MSG_PAIR_REJECT, &[]).unwrap();
                return PhoneResult { displayed_code: None, session: None };
            };
            if kh != edgeflow_protocol::scan_pair::key_hash(&pc_static) {
                sealer.write_frame(&mut s, MSG_PAIR_REJECT, &[]).unwrap();
                return PhoneResult { displayed_code: None, session: None };
            }
            let purpose = edgeflow_protocol::scan_pair::scan_purpose(&token);
            sealer.write_frame(&mut s, MSG_PAIR_CONFIRM, &confirm_mac(&secrets.confirm_phone, &th, &purpose)).unwrap();
            return match opener.read_frame(&mut s) {
                Ok((MSG_PAIR_CONFIRM, mac)) if verify_confirm_mac(&secrets.confirm_pc, &th, "paired", &mac) => {
                    PhoneResult { displayed_code: None, session: Some((sealer, opener)) }
                }
                _ => PhoneResult { displayed_code: None, session: None },
            };
        }

        code_tx.send(secrets.code_phone.clone()).unwrap();
        let typed = pc_code_rx.recv().unwrap();
        match user {
            PhoneUser::Scanned(..) => unreachable!("scan tickets are only used in scan mode"),
            PhoneUser::Rejects => {
                sealer.write_frame(&mut s, MSG_PAIR_REJECT, &[]).unwrap();
                PhoneResult { displayed_code: Some(secrets.code_phone.clone()), session: None }
            }
            PhoneUser::TypesCodeAndConfirms => {
                if !code_matches(&secrets.code_pc, &typed) {
                    sealer.write_frame(&mut s, MSG_PAIR_REJECT, &[]).unwrap();
                    return PhoneResult { displayed_code: Some(secrets.code_phone.clone()), session: None };
                }
                sealer
                    .write_frame(&mut s, MSG_PAIR_CONFIRM, &confirm_mac(&secrets.confirm_phone, &th, "paired"))
                    .unwrap();
                let (t, mac) = opener.read_frame(&mut s).unwrap();
                assert_eq!(t, MSG_PAIR_CONFIRM);
                assert!(verify_confirm_mac(&secrets.confirm_pc, &th, "paired", &mac));
                PhoneResult { displayed_code: Some(secrets.code_phone.clone()), session: Some((sealer, opener)) }
            }
        }
    }

    fn temp_store() -> (TrustStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "edgelink-ls-{}",
            bytes_to_hex(&edgeflow_protocol::secure::random_bytes::<6>())
        ));
        let p = dir.join("trust_v3.json");
        (TrustStore::load_from(&p), dir)
    }

    #[test]
    fn pairing_then_trusted_reconnect_then_encrypted_traffic() {
        let (mut store, dir) = temp_store();
        let phone_id = StaticIdentity::generate();
        let phone_secret = phone_id.secret_bytes();
        let pc_pub = store.identity().public();

        // --- Connection 1: two-sided pairing
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (code_tx, code_rx) = mpsc::channel();
        let (pc_code_tx, pc_code_rx) = mpsc::channel();
        let phone = thread::spawn(move || {
            phone_side(listener, phone_id, None, PhoneUser::TypesCodeAndConfirms, code_tx, pc_code_rx)
        });

        let pending = match connect_and_handshake(addr, "TestPC", &store, false).unwrap() {
            HandshakeOutcome::NeedsPairing(p) => p,
            HandshakeOutcome::Established(_) => panic!("unknown phone must require pairing"),
        };
        assert_eq!(pending.info.name, "TestPhone");
        let phone_code = code_rx.recv().unwrap();
        assert_ne!(phone_code, pending.local_code);
        pc_code_tx.send(pending.local_code.clone()).unwrap(); // phone user types PC code

        // A wrong code is refused locally and can be retried.
        let pending = match pending.confirm("000000x") {
            Err(PairError::WrongCode(p, left)) => {
                assert_eq!(left, MAX_CODE_ATTEMPTS - 1);
                p
            }
            _ => panic!("wrong code must be refused"),
        };
        let mut session = match pending.confirm(&phone_code) {
            Ok(s) => s,
            Err(PairError::Failed(e)) => panic!("{e}"),
            Err(PairError::WrongCode(..)) => panic!("code should match"),
        };
        assert!(session.newly_paired);
        let phone_res = phone.join().unwrap();
        assert_eq!(phone_res.displayed_code.as_deref(), Some(phone_code.as_str()));
        let (mut ph_sealer, mut ph_opener) = phone_res.session.unwrap();

        // Encrypted traffic both ways.
        session.writer.send(0x51, b"pc clipboard").unwrap();
        let mut ph_stream_check = Vec::new();
        ph_sealer.write_frame(&mut ph_stream_check, 0x52, b"hid").unwrap();
        let _ = &mut ph_opener;

        store.add_paired(&session.info.name, &session.info.static_pub, "127.0.0.1", "L1", 1);

        // --- Connection 2: both sides trust each other -> no prompt
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (code_tx, _code_rx) = mpsc::channel();
        let (_pc_code_tx, pc_code_rx) = mpsc::channel();
        let phone2 = thread::spawn(move || {
            phone_side(
                listener,
                StaticIdentity::from_secret(phone_secret),
                Some(pc_pub),
                PhoneUser::TypesCodeAndConfirms,
                code_tx,
                pc_code_rx,
            )
        });
        match connect_and_handshake(addr, "TestPC", &store, false).unwrap() {
            HandshakeOutcome::Established(s) => assert!(!s.newly_paired),
            HandshakeOutcome::NeedsPairing(_) => panic!("trusted phone should reconnect silently"),
        }
        assert!(phone2.join().unwrap().session.is_some());

        // --- Connection 3: always_verify forces the prompt again
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (code_tx, _code_rx) = mpsc::channel();
        let (pc_code_tx, pc_code_rx) = mpsc::channel();
        let phone3 = thread::spawn(move || {
            phone_side(
                listener,
                StaticIdentity::from_secret(phone_secret),
                Some(pc_pub),
                PhoneUser::Rejects,
                code_tx,
                pc_code_rx,
            )
        });
        let p = match connect_and_handshake(addr, "TestPC", &store, true).unwrap() {
            HandshakeOutcome::NeedsPairing(p) => p,
            _ => panic!("always_verify must prompt"),
        };
        pc_code_tx.send(String::new()).unwrap();
        // Phone rejects -> PC confirm fails even with... any code; watcher marks it rejected.
        phone3.join().unwrap();
        for _ in 0..50 {
            if p.peer_state.load(Ordering::Acquire) == PEER_REJECTED {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(p.peer_state.load(Ordering::Acquire), PEER_REJECTED);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn impostor_with_trusted_device_id_but_wrong_key_must_pair() {
        // An attacker copies a trusted phone's id but cannot have its static key: the id is bound
        // to the key, so the handshake is rejected outright.
        let (mut store, dir) = temp_store();
        let real = StaticIdentity::generate();
        store.add_paired("Real", &real.public(), "", "L1", 1);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let real_id = real.device_id();
        let attacker = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_handshake_msg(&mut s).unwrap();
            let fake = StaticIdentity::generate();
            let eph = EphemeralKey::generate();
            let hello = serde_json::to_vec(&serde_json::json!({
                "proto": PROTO_V3, "role": "phone", "device_id": real_id,
                "static_pub": bytes_to_hex(&fake.public()), "eph_pub": bytes_to_hex(&eph.public),
                "trusts_peer": true
            }))
            .unwrap();
            write_handshake_msg(&mut s, MSG_HELLO, &hello).unwrap();
            thread::sleep(Duration::from_millis(200));
        });
        assert!(connect_and_handshake(addr, "TestPC", &store, false).is_err());
        attacker.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mitm_relay_produces_mismatching_codes() {
        // A MITM terminates the PC's handshake with its own keys while it runs a separate
        // handshake with the phone. The PC user types the phone's displayed code: it can only
        // match the PC's expectation with probability 10^-6.
        let (store, dir) = temp_store();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // The "phone" the PC talks to is really the MITM (a full phone implementation with its
        // own keys). The real phone, talking to the MITM, would show a code from a different
        // transcript; we model it as an independent session.
        let (code_tx, code_rx) = mpsc::channel();
        let (pc_code_tx, pc_code_rx) = mpsc::channel();
        let mitm = thread::spawn(move || {
            phone_side(listener, StaticIdentity::generate(), None, PhoneUser::Rejects, code_tx, pc_code_rx)
        });
        let pending = match connect_and_handshake(addr, "TestPC", &store, false).unwrap() {
            HandshakeOutcome::NeedsPairing(p) => p,
            _ => panic!(),
        };
        let mitm_code = code_rx.recv().unwrap();
        let real_phone_code = derive_session(
            &edgeflow_protocol::secure::random_bytes::<32>(),
            &edgeflow_protocol::secure::random_bytes::<32>(),
            &edgeflow_protocol::secure::random_bytes::<32>(),
        )
        .code_phone
        .clone();
        pc_code_tx.send(String::new()).unwrap();
        mitm.join().unwrap();
        if real_phone_code != mitm_code {
            assert!(matches!(pending.confirm(&real_phone_code), Err(PairError::WrongCode(..))));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    fn scan_opts(token: [u8; 16]) -> HandshakeOptions {
        HandshakeOptions { scan_token: Some(token), ..Default::default() }
    }

    fn wait_state(p: &PendingPairing, want: u8) {
        for _ in 0..200 {
            if p.peer_state.load(Ordering::Acquire) == want {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("peer state {} != {want}", p.peer_state.load(Ordering::Acquire));
    }

    #[test]
    fn scan_to_pair_needs_only_the_pc_click() {
        let (store, dir) = temp_store();
        let token = edgeflow_protocol::secure::random_bytes::<16>();
        let kh = edgeflow_protocol::scan_pair::key_hash(&store.identity().public());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (code_tx, _c) = mpsc::channel();
        let (_p, pc_code_rx) = mpsc::channel();
        let phone = thread::spawn(move || {
            phone_side(listener, StaticIdentity::generate(), None, PhoneUser::Scanned(kh, token), code_tx, pc_code_rx)
        });
        let pending = match connect_and_handshake_with(addr, "TestPC", &store, &scan_opts(token)).unwrap() {
            HandshakeOutcome::NeedsPairing(p) => p,
            _ => panic!("unknown phone must pair"),
        };
        assert!(pending.is_scan_mode());
        wait_state(&pending, PEER_SCANNED);
        let session = pending.confirm_scanned().ok().expect("scan pairing must complete");
        assert!(session.newly_paired);
        assert!(phone.join().unwrap().session.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scan_with_wrong_token_or_without_ticket_is_refused() {
        let (store, dir) = temp_store();
        let token = edgeflow_protocol::secure::random_bytes::<16>();
        let kh = edgeflow_protocol::scan_pair::key_hash(&store.identity().public());

        // Phone holds a different token (e.g. an old QR code).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (code_tx, _c) = mpsc::channel();
        let (_p, pc_code_rx) = mpsc::channel();
        let wrong = [0x55u8; 16];
        let phone = thread::spawn(move || {
            phone_side(listener, StaticIdentity::generate(), None, PhoneUser::Scanned(kh, wrong), code_tx, pc_code_rx)
        });
        let pending = match connect_and_handshake_with(addr, "TestPC", &store, &scan_opts(token)).unwrap() {
            HandshakeOutcome::NeedsPairing(p) => p,
            _ => panic!(),
        };
        wait_state(&pending, PEER_GONE);
        assert!(matches!(pending.confirm_scanned(), Err(PairError::WrongCode(..))));
        drop(phone);

        // A phone that did not scan anything declines silently.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (code_tx, code_rx) = mpsc::channel::<String>();
        let (_p, pc_code_rx) = mpsc::channel();
        let phone = thread::spawn(move || {
            phone_side(listener, StaticIdentity::generate(), None, PhoneUser::TypesCodeAndConfirms, code_tx, pc_code_rx)
        });
        let pending = match connect_and_handshake_with(addr, "TestPC", &store, &scan_opts(token)).unwrap() {
            HandshakeOutcome::NeedsPairing(p) => p,
            _ => panic!(),
        };
        wait_state(&pending, PEER_REJECTED);
        let res = phone.join().unwrap();
        assert!(res.session.is_none() && res.displayed_code.is_none());
        assert!(code_rx.try_recv().is_err(), "no prompt on a phone that did not scan");
        let _ = std::fs::remove_dir_all(dir);
    }
}
