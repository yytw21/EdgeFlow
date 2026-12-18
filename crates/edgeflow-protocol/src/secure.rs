//! EdgeLink/3 authenticated secure channel.
//!
//! Handshake (PC is the TCP initiator, phone the responder):
//!
//! ```text
//! PC    -> Phone : HELLO   { static_pub, commit = SHA256(eph_pub_pc || nonce_pc) }
//! Phone -> PC    : HELLO   { static_pub, eph_pub_phone, trusts_peer }
//! PC    -> Phone : REVEAL  { eph_pub_pc, nonce_pc, trusts_peer }
//! ```
//!
//! The PC commits to its ephemeral key before seeing the phone's, so neither side (nor a
//! man-in-the-middle) can grind ephemeral keys to force a chosen verification code.
//!
//! Both sides then compute
//! `TH  = SHA256(transcript of the three raw handshake messages)` and
//! `PRK = HKDF-Extract(salt = TH, ikm = X25519(eph,eph) || X25519(static,static))`,
//! from which every key and both 6-digit one-time codes are expanded.
//!
//! * **Pairing mode** (either side does not yet trust the other's static key): each screen shows
//!   its own code; the user types the *other* screen's code. A MITM ends up with two different
//!   transcripts, so the typed codes do not match (success chance 10^-6 per side).
//! * **Trusted mode** (both sides already trust each other's static key): no prompt; the
//!   key-confirmation MAC proves possession of the static secret via the static-static DH.
//!
//! All traffic after the handshake is AES-256-GCM with per-direction keys, strictly increasing
//! counters (replay/reorder rejected) and no plaintext fallback.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

use crate::{UdpHeader, FLAG_ENCRYPTED, UDP_HEADER_LEN, UDP_MAGIC};

pub const PROTO_V3: &str = "edgelink/3";
pub const TAG_LEN: usize = 16;
/// Largest handshake message accepted before authentication.
pub const MAX_HANDSHAKE_MSG: usize = 16 * 1024;
/// Largest encrypted TCP frame (file chunks are 64 KiB, JPEG frames well below this).
pub const MAX_SECURE_FRAME: usize = 4 * 1024 * 1024;

// Handshake / session message types (TCP)
pub const MSG_HELLO: u8 = 0x01;
pub const MSG_PAIR_CONFIRM: u8 = 0x02;
pub const MSG_AUTH_CONFIRM: u8 = 0x03;
pub const MSG_REVEAL: u8 = 0x05;
pub const MSG_PAIR_REJECT: u8 = 0x06;

/// Direction tags used inside AEAD nonces (keys are per-direction too; this is defence in depth).
pub const DIR_PC_TO_PHONE: u32 = 1;
pub const DIR_PHONE_TO_PC: u32 = 2;

type HmacSha256 = Hmac<Sha256>;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

// ---------------------------------------------------------------------------
// Randomness, hashing, identities
// ---------------------------------------------------------------------------

/// Fills a buffer from the OS CSPRNG (BCryptGenRandom on Windows).
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random number generator unavailable");
    b
}

/// Uniform random number in `0..bound` (rejection sampling, no modulo bias).
pub fn random_below(bound: u32) -> u32 {
    let zone = u32::MAX - (u32::MAX % bound);
    loop {
        let v = u32::from_le_bytes(random_bytes::<4>());
        if v < zone {
            return v % bound;
        }
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Stable device id derived from a static public key (first 8 bytes of SHA-256, hex).
pub fn device_id_from_pub(pubkey: &[u8; 32]) -> String {
    crate::edgelink::bytes_to_hex(&sha256(pubkey)[..8])
}

/// Human-readable key fingerprint shown in pairing dialogs, e.g. `3FA2-91C0-7B1E`.
pub fn fingerprint(pubkey: &[u8; 32]) -> String {
    let h = sha256(pubkey);
    let hex = crate::edgelink::bytes_to_hex(&h[..6]).to_uppercase();
    format!("{}-{}-{}", &hex[0..4], &hex[4..8], &hex[8..12])
}

/// Long-term X25519 identity key.
pub struct StaticIdentity {
    secret: StaticSecret,
    public: [u8; 32],
}

impl StaticIdentity {
    pub fn generate() -> Self {
        Self::from_secret(random_bytes::<32>())
    }

    pub fn from_secret(mut bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        bytes.zeroize();
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    pub fn secret_bytes(&self) -> [u8; 32] {
        self.secret.to_bytes()
    }

    pub fn device_id(&self) -> String {
        device_id_from_pub(&self.public)
    }

    /// X25519 with the peer's static key; rejects low-order points (all-zero output).
    pub fn dh(&self, peer: &[u8; 32]) -> io::Result<[u8; 32]> {
        let shared = self.secret.diffie_hellman(&PublicKey::from(*peer));
        if !shared.was_contributory() {
            return Err(invalid("peer static key is a low-order point"));
        }
        Ok(shared.to_bytes())
    }
}

/// One-shot ephemeral key with its commitment nonce.
pub struct EphemeralKey {
    secret: StaticSecret,
    pub public: [u8; 32],
    pub nonce: [u8; 16],
}

impl EphemeralKey {
    pub fn generate() -> Self {
        let secret = StaticSecret::from(random_bytes::<32>());
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public, nonce: random_bytes::<16>() }
    }

    pub fn commitment(&self) -> [u8; 32] {
        commitment(&self.public, &self.nonce)
    }

    pub fn dh(&self, peer: &[u8; 32]) -> io::Result<[u8; 32]> {
        let shared = self.secret.diffie_hellman(&PublicKey::from(*peer));
        if !shared.was_contributory() {
            return Err(invalid("peer ephemeral key is a low-order point"));
        }
        Ok(shared.to_bytes())
    }
}

pub fn commitment(eph_pub: &[u8; 32], nonce: &[u8; 16]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"EdgeLink/3 commit");
    h.update(eph_pub);
    h.update(nonce);
    h.finalize().into()
}

// ---------------------------------------------------------------------------
// Transcript & key schedule
// ---------------------------------------------------------------------------

/// Hash of the three raw handshake messages, each length-prefixed.
pub fn transcript_hash(pc_hello: &[u8], phone_hello: &[u8], reveal: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"EdgeLink/3 transcript");
    for part in [pc_hello, phone_hello, reveal] {
        h.update((part.len() as u32).to_be_bytes());
        h.update(part);
    }
    h.finalize().into()
}

/// Everything derived from one handshake. Zeroed on drop.
pub struct SessionSecrets {
    pub th: [u8; 32],
    pub tcp_pc_to_phone: [u8; 32],
    pub tcp_phone_to_pc: [u8; 32],
    pub udp_pc_to_phone: [u8; 32],
    pub udp_phone_to_pc: [u8; 32],
    pub confirm_pc: [u8; 32],
    pub confirm_phone: [u8; 32],
    /// One-time code displayed on the PC screen (typed into the phone).
    pub code_pc: String,
    /// One-time code displayed on the phone screen (typed into the PC).
    pub code_phone: String,
}

impl Drop for SessionSecrets {
    fn drop(&mut self) {
        self.tcp_pc_to_phone.zeroize();
        self.tcp_phone_to_pc.zeroize();
        self.udp_pc_to_phone.zeroize();
        self.udp_phone_to_pc.zeroize();
        self.confirm_pc.zeroize();
        self.confirm_phone.zeroize();
    }
}

fn six_digits(bytes: &[u8; 8]) -> String {
    // 2^64 / 10^6 leaves a negligible (< 2^-44) bias.
    format!("{:06}", u64::from_be_bytes(*bytes) % 1_000_000)
}

pub fn derive_session(dh_ee: &[u8; 32], dh_ss: &[u8; 32], th: &[u8; 32]) -> SessionSecrets {
    let mut ikm = [0u8; 64];
    ikm[..32].copy_from_slice(dh_ee);
    ikm[32..].copy_from_slice(dh_ss);
    let hk = Hkdf::<Sha256>::new(Some(th), &ikm);
    ikm.zeroize();

    let k32 = |label: &str| {
        let mut out = [0u8; 32];
        hk.expand(label.as_bytes(), &mut out).expect("32 bytes is a valid HKDF length");
        out
    };
    let k8 = |label: &str| {
        let mut out = [0u8; 8];
        hk.expand(label.as_bytes(), &mut out).expect("8 bytes is a valid HKDF length");
        out
    };

    SessionSecrets {
        th: *th,
        tcp_pc_to_phone: k32("edgelink3 tcp pc->phone"),
        tcp_phone_to_pc: k32("edgelink3 tcp phone->pc"),
        udp_pc_to_phone: k32("edgelink3 udp pc->phone"),
        udp_phone_to_pc: k32("edgelink3 udp phone->pc"),
        confirm_pc: k32("edgelink3 confirm pc"),
        confirm_phone: k32("edgelink3 confirm phone"),
        code_pc: six_digits(&k8("edgelink3 code pc")),
        code_phone: six_digits(&k8("edgelink3 code phone")),
    }
}

/// Key-confirmation MAC. `purpose` is `"paired"` or `"trusted"`.
pub fn confirm_mac(key: &[u8; 32], th: &[u8; 32], purpose: &str) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(th);
    mac.update(purpose.as_bytes());
    mac.finalize().into_bytes().into()
}

pub fn verify_confirm_mac(key: &[u8; 32], th: &[u8; 32], purpose: &str, tag: &[u8]) -> bool {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(th);
    mac.update(purpose.as_bytes());
    mac.verify_slice(tag).is_ok()
}

/// Constant-time comparison of a typed code with the expected one (ignores spaces).
pub fn code_matches(expected: &str, typed: &str) -> bool {
    let typed: Vec<u8> = typed.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let expected = expected.as_bytes();
    if typed.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in typed.iter().zip(expected) {
        diff |= a ^ b;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Plain (pre-auth) handshake framing: [len:4][type:1][payload]
// ---------------------------------------------------------------------------

pub fn write_handshake_msg<W: Write>(w: &mut W, msg_type: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() + 1 > MAX_HANDSHAKE_MSG {
        return Err(invalid("handshake message too large"));
    }
    w.write_all(&((payload.len() + 1) as u32).to_be_bytes())?;
    w.write_all(&[msg_type])?;
    w.write_all(payload)?;
    w.flush()
}

pub fn read_handshake_msg<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_HANDSHAKE_MSG {
        return Err(invalid("bad handshake message length"));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    let t = buf[0];
    buf.remove(0);
    Ok((t, buf))
}

// ---------------------------------------------------------------------------
// AEAD TCP framing: [len:4][ctr:8][AES-256-GCM(type || payload) || tag]
// nonce = dir(4) || ctr(8); AAD = len || ctr
// ---------------------------------------------------------------------------

fn gcm(key: &[u8; 32]) -> Aes256Gcm {
    Aes256Gcm::new_from_slice(key).expect("AES-256 key is 32 bytes")
}

fn tcp_nonce(dir: u32, ctr: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(&dir.to_be_bytes());
    n[4..].copy_from_slice(&ctr.to_be_bytes());
    n
}

pub struct TcpSealer {
    cipher: Aes256Gcm,
    dir: u32,
    next_ctr: u64,
}

impl TcpSealer {
    pub fn new(key: &[u8; 32], dir: u32) -> Self {
        Self { cipher: gcm(key), dir, next_ctr: 0 }
    }

    pub fn seal_frame(&mut self, msg_type: u8, payload: &[u8]) -> io::Result<Vec<u8>> {
        let ctr = self.next_ctr;
        self.next_ctr = ctr.checked_add(1).ok_or_else(|| invalid("TCP counter exhausted"))?;
        let ct_len = 1 + payload.len() + TAG_LEN;
        let body_len = 8 + ct_len;
        if body_len > MAX_SECURE_FRAME {
            return Err(invalid("secure frame too large"));
        }
        let mut aad = [0u8; 12];
        aad[..4].copy_from_slice(&(body_len as u32).to_be_bytes());
        aad[4..].copy_from_slice(&ctr.to_be_bytes());

        let mut plain = Vec::with_capacity(1 + payload.len());
        plain.push(msg_type);
        plain.extend_from_slice(payload);
        let ct = self
            .cipher
            .encrypt(Nonce::from_slice(&tcp_nonce(self.dir, ctr)), Payload { msg: &plain, aad: &aad })
            .map_err(|_| invalid("encryption failed"))?;
        plain.zeroize();

        let mut out = Vec::with_capacity(4 + body_len);
        out.extend_from_slice(&aad);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn write_frame<W: Write>(&mut self, w: &mut W, msg_type: u8, payload: &[u8]) -> io::Result<()> {
        let frame = self.seal_frame(msg_type, payload)?;
        w.write_all(&frame)?;
        w.flush()
    }
}

pub struct TcpOpener {
    cipher: Aes256Gcm,
    dir: u32,
    next_ctr: u64,
}

impl TcpOpener {
    pub fn new(key: &[u8; 32], dir: u32) -> Self {
        Self { cipher: gcm(key), dir, next_ctr: 0 }
    }

    /// Reads and authenticates one frame. Any tampering, replay, reordering or plaintext
    /// injection yields an error; callers must then drop the connection.
    pub fn read_frame<R: Read>(&mut self, r: &mut R) -> io::Result<(u8, Vec<u8>)> {
        let mut hdr = [0u8; 12];
        r.read_exact(&mut hdr)?;
        let body_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        if body_len < 8 + 1 + TAG_LEN || body_len > MAX_SECURE_FRAME {
            return Err(invalid("bad secure frame length"));
        }
        let ctr = u64::from_be_bytes(hdr[4..12].try_into().unwrap_or([0; 8]));
        if ctr != self.next_ctr {
            return Err(invalid("unexpected frame counter (replay or reorder)"));
        }
        let mut ct = vec![0u8; body_len - 8];
        r.read_exact(&mut ct)?;
        let mut plain = self
            .cipher
            .decrypt(Nonce::from_slice(&tcp_nonce(self.dir, ctr)), Payload { msg: &ct, aad: &hdr })
            .map_err(|_| invalid("frame authentication failed"))?;
        self.next_ctr += 1;
        let t = plain[0];
        let payload = plain[1..].to_vec();
        plain.zeroize();
        Ok((t, payload))
    }
}

// ---------------------------------------------------------------------------
// AEAD UDP: header(16, FLAG_ENCRYPTED set, used as AAD) || GCM(payload) || tag
// nonce = "EFU" || stream_id || 0000 || seq(4)
// ---------------------------------------------------------------------------

fn udp_nonce(stream_id: u8, seq: u32) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[0] = b'E';
    n[1] = b'F';
    n[2] = b'U';
    n[3] = stream_id;
    n[8..].copy_from_slice(&seq.to_be_bytes());
    n
}

/// Thread-safe UDP encryptor; owns a monotonically increasing sequence per stream id.
pub struct UdpSealer {
    cipher: Aes256Gcm,
    seqs: [AtomicU32; 16],
}

impl UdpSealer {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { cipher: gcm(key), seqs: Default::default() }
    }

    pub fn seal(&self, stream_id: u8, flags: u8, pts_us: u64, payload: &[u8]) -> Option<Vec<u8>> {
        let slot = self.seqs.get(stream_id as usize & 0x0F)?;
        let seq = slot.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if seq == u32::MAX {
            return None; // would wrap: session must be re-established
        }
        let hdr = UdpHeader { magic: UDP_MAGIC, stream_id, flags: flags | FLAG_ENCRYPTED, seq_num: seq, pts_us };
        let mut hb = [0u8; UDP_HEADER_LEN];
        hdr.encode(&mut hb);
        let ct = self
            .cipher
            .encrypt(Nonce::from_slice(&udp_nonce(stream_id, seq)), Payload { msg: payload, aad: &hb })
            .ok()?;
        let mut out = Vec::with_capacity(UDP_HEADER_LEN + ct.len());
        out.extend_from_slice(&hb);
        out.extend_from_slice(&ct);
        Some(out)
    }
}

/// 64-entry sliding replay window (RFC 4303 style).
#[derive(Default, Clone, Copy)]
struct ReplayWindow {
    max: u32,
    bitmap: u64,
}

impl ReplayWindow {
    fn check(&self, seq: u32) -> bool {
        if seq == 0 {
            return false;
        }
        if seq > self.max {
            return true;
        }
        let back = self.max - seq;
        back < 64 && (self.bitmap >> back) & 1 == 0
    }

    fn commit(&mut self, seq: u32) {
        if seq > self.max {
            let shift = seq - self.max;
            self.bitmap = if shift >= 64 { 1 } else { (self.bitmap << shift) | 1 };
            self.max = seq;
        } else {
            self.bitmap |= 1 << (self.max - seq);
        }
    }
}

pub struct UdpOpener {
    cipher: Aes256Gcm,
    windows: [ReplayWindow; 16],
}

impl UdpOpener {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { cipher: gcm(key), windows: [ReplayWindow::default(); 16] }
    }

    /// Returns the header and plaintext, or `None` for anything unauthenticated or replayed.
    pub fn open(&mut self, pkt: &[u8]) -> Option<(UdpHeader, Vec<u8>)> {
        if pkt.len() < UDP_HEADER_LEN + TAG_LEN {
            return None;
        }
        let hdr = UdpHeader::decode(pkt)?;
        if hdr.flags & FLAG_ENCRYPTED == 0 {
            return None;
        }
        let w = self.windows.get_mut(hdr.stream_id as usize & 0x0F)?;
        if hdr.stream_id > 0x0F || !w.check(hdr.seq_num) {
            return None;
        }
        let plain = self
            .cipher
            .decrypt(
                Nonce::from_slice(&udp_nonce(hdr.stream_id, hdr.seq_num)),
                Payload { msg: &pkt[UDP_HEADER_LEN..], aad: &pkt[..UDP_HEADER_LEN] },
            )
            .ok()?;
        w.commit(hdr.seq_num);
        Some((hdr, plain))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edgelink::{bytes_to_hex, hex_to_key32};

    #[test]
    fn x25519_rfc7748_vector() {
        let a = StaticIdentity::from_secret(
            hex_to_key32("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").unwrap(),
        );
        let b = StaticIdentity::from_secret(
            hex_to_key32("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb").unwrap(),
        );
        assert_eq!(
            bytes_to_hex(&a.public()),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        let s = a.dh(&b.public()).unwrap();
        assert_eq!(s, b.dh(&a.public()).unwrap());
        assert_eq!(bytes_to_hex(&s), "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
    }

    #[test]
    fn low_order_point_rejected() {
        let a = StaticIdentity::generate();
        assert!(a.dh(&[0u8; 32]).is_err());
    }

    /// Cross-language vector: the Kotlin test (EdgeLinkCryptoTest) asserts the same values.
    #[test]
    fn key_schedule_cross_language_vector() {
        let dh_ee = [0x11u8; 32];
        let dh_ss = [0x22u8; 32];
        let th = transcript_hash(b"pc-hello", b"phone-hello", b"reveal");
        if std::env::var("EDGEFLOW_PRINT_VECTORS").is_ok() {
            let s = derive_session(&dh_ee, &dh_ss, &th);
            let mut sealer = TcpSealer::new(&s.tcp_pc_to_phone, DIR_PC_TO_PHONE);
            println!("TH={}", bytes_to_hex(&th));
            println!("TCP={}", bytes_to_hex(&s.tcp_pc_to_phone));
            println!("CODEPC={}", s.code_pc);
            println!("CODEPH={}", s.code_phone);
            println!("CONFIRM={}", bytes_to_hex(&confirm_mac(&s.confirm_pc, &th, "paired")));
            println!("COMMIT={}", bytes_to_hex(&commitment(&[0x33u8; 32], &[0x44u8; 16])));
            println!("FRAME={}", bytes_to_hex(&sealer.seal_frame(0x51, b"hello").unwrap()));
            return;
        }
        assert_eq!(bytes_to_hex(&th), TH_VECTOR);
        let s = derive_session(&dh_ee, &dh_ss, &th);
        assert_eq!(bytes_to_hex(&s.tcp_pc_to_phone), TCP_PC2PH_VECTOR);
        assert_eq!(s.code_pc, CODE_PC_VECTOR);
        assert_eq!(s.code_phone, CODE_PHONE_VECTOR);
        assert_eq!(bytes_to_hex(&confirm_mac(&s.confirm_pc, &th, "paired")), CONFIRM_VECTOR);
        let c = commitment(&[0x33u8; 32], &[0x44u8; 16]);
        assert_eq!(bytes_to_hex(&c), COMMIT_VECTOR);
        let mut sealer = TcpSealer::new(&s.tcp_pc_to_phone, DIR_PC_TO_PHONE);
        let frame = sealer.seal_frame(0x51, b"hello").unwrap();
        assert_eq!(bytes_to_hex(&frame), FRAME_VECTOR);
    }

    // Generated with EDGEFLOW_PRINT_VECTORS=1; mirrored in the Android unit test.
    const TH_VECTOR: &str = "ba9b96acd24ad925006546040866715b71e09754a87e7be56a35f76c0ac7f370";
    const TCP_PC2PH_VECTOR: &str = "f0d64e70c713d07d34847d84772ae3344247d094b1a28757c316d1a31795016d";
    const CODE_PC_VECTOR: &str = "363071";
    const CODE_PHONE_VECTOR: &str = "152574";
    const CONFIRM_VECTOR: &str = "39b3271b41cfdfee28e0d038bda2db33782e9684739c7866a91b2bfbea2c073b";
    const COMMIT_VECTOR: &str = "fccdc340fd473435b808ba1d84c810eda0517df4f26fbeb80eb3cf27fe48364e";
    const FRAME_VECTOR: &str = "0000001e0000000000000000d2a010e1c66ad120e3de372a596ecc11100b0d0b7e36";

    #[test]
    fn mitm_gets_different_codes() {
        // Same DH outputs but a different transcript (as a MITM would produce) => different codes.
        let a = derive_session(&[1; 32], &[2; 32], &transcript_hash(b"a", b"b", b"c"));
        let b = derive_session(&[1; 32], &[2; 32], &transcript_hash(b"a", b"b", b"x"));
        assert_ne!((a.code_pc.clone(), a.code_phone.clone()), (b.code_pc.clone(), b.code_phone.clone()));
        assert!(code_matches(&a.code_pc, &format!(" {} ", a.code_pc)));
        assert!(!code_matches(&a.code_pc, "12345"));
    }

    #[test]
    fn tcp_frames_roundtrip_and_reject_tamper_replay_plaintext() {
        let key = random_bytes::<32>();
        let mut s = TcpSealer::new(&key, DIR_PC_TO_PHONE);
        let mut wire = Vec::new();
        s.write_frame(&mut wire, 0x51, b"one").unwrap();
        s.write_frame(&mut wire, 0x52, b"two").unwrap();

        let mut o = TcpOpener::new(&key, DIR_PC_TO_PHONE);
        let mut cur = io::Cursor::new(wire.clone());
        assert_eq!(o.read_frame(&mut cur).unwrap(), (0x51, b"one".to_vec()));
        assert_eq!(o.read_frame(&mut cur).unwrap(), (0x52, b"two".to_vec()));

        // Replay of the first frame is rejected.
        let mut o2 = TcpOpener::new(&key, DIR_PC_TO_PHONE);
        let first_len = 12 + 1 + 3 + TAG_LEN;
        let mut replay = wire[..first_len].to_vec();
        replay.extend_from_slice(&wire[..first_len]);
        let mut cur = io::Cursor::new(replay);
        o2.read_frame(&mut cur).unwrap();
        assert!(o2.read_frame(&mut cur).is_err());

        // A flipped ciphertext bit is rejected.
        let mut tampered = wire.clone();
        tampered[14] ^= 1;
        assert!(TcpOpener::new(&key, DIR_PC_TO_PHONE).read_frame(&mut io::Cursor::new(tampered)).is_err());

        // A plaintext frame is rejected (no downgrade).
        let mut plain = Vec::new();
        crate::write_tcp_frame(&mut plain, 0x52, &[0x06, 0x00, 0x5B, 1]).unwrap();
        assert!(TcpOpener::new(&key, DIR_PC_TO_PHONE).read_frame(&mut io::Cursor::new(plain)).is_err());

        // Wrong direction key/nonce is rejected.
        assert!(TcpOpener::new(&key, DIR_PHONE_TO_PC).read_frame(&mut io::Cursor::new(wire)).is_err());
    }

    #[test]
    fn udp_roundtrip_replay_and_forgery() {
        let key = random_bytes::<32>();
        let tx = UdpSealer::new(&key);
        let mut rx = UdpOpener::new(&key);
        let p1 = tx.seal(crate::STREAM_HID_REVERSE, 0, 42, b"move").unwrap();
        let p2 = tx.seal(crate::STREAM_HID_REVERSE, 0, 43, b"click").unwrap();
        // Out of order delivery inside the window is fine, duplicates are not.
        assert_eq!(rx.open(&p2).unwrap().1, b"click");
        assert_eq!(rx.open(&p1).unwrap().1, b"move");
        assert!(rx.open(&p1).is_none());
        // Unencrypted legacy packet is ignored.
        let mut legacy = [0u8; 32];
        UdpHeader { magic: UDP_MAGIC, stream_id: crate::STREAM_HID_REVERSE, flags: 0, seq_num: 9, pts_us: 0 }
            .encode((&mut legacy[..16]).try_into().unwrap());
        assert!(rx.open(&legacy).is_none());
        // Wrong key is ignored.
        let other = UdpSealer::new(&random_bytes::<32>());
        assert!(rx.open(&other.seal(crate::STREAM_HID_REVERSE, 0, 0, b"x").unwrap()).is_none());
    }

    #[test]
    fn random_codes_are_uniformish() {
        for _ in 0..1000 {
            assert!(random_below(1_000_000) < 1_000_000);
        }
    }
}
