//! EdgeLink v2 Unified Zero-ADB Discovery, Shared Trust Vault (%APPDATA%\EdgeLink\peers.json),
//! X25519 Key Exchange, 6-Digit SAS Pairing, and ChaCha20 Encrypted Framing.

use std::fs;
use std::io::{Read, Result, Write};
use std::path::{Path, PathBuf};

use crate::crypto::chacha20_xor;

pub const EDGELINK_DISCOVERY_PORT: u16 = 27204;
pub const EDGEFLOW_CTRL_PORT: u16 = 27210;
pub const EDGEFLOW_UDP_PORT: u16 = 27212;
pub const EDGELINK_DISCOVER_MAGIC: &[u8] = b"EDGELINK_DISCOVER_V2";

// ---------------------------------------------------------------------------
// Hex utilities
// ---------------------------------------------------------------------------

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

pub fn hex_to_bytes(hex: &str) -> Option<Vec<u8>> {
    let hex = hex.trim();
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let b = hex.as_bytes();
    for i in (0..b.len()).step_by(2) {
        let hi = hex_nibble(b[i])?;
        let lo = hex_nibble(b[i + 1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

#[inline]
fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub fn hex_to_key32(hex: &str) -> Option<[u8; 32]> {
    let v = hex_to_bytes(hex)?;
    if v.len() != 32 {
        return None;
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(&v);
    Some(k)
}

// ---------------------------------------------------------------------------
// Pure-Rust RFC 7748 X25519 (Curve25519 Montgomery Ladder)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Fe([i64; 16]);

impl Fe {
    const ZERO: Self = Self([0; 16]);
    const ONE: Self = Self([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

    fn from_bytes(s: &[u8; 32]) -> Self {
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = (s[2 * i] as i64) + ((s[2 * i + 1] as i64) << 8);
        }
        o[15] &= 0x7FFF;
        Self(o)
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut t = self.0;
        let mut c: i64;
        for _ in 0..2 {
            for i in 0..15 {
                c = t[i] >> 16;
                t[i + 1] += c;
                t[i] -= c << 16;
            }
            c = t[15] >> 15;
            t[0] += 19 * c;
            t[15] -= c << 15;
        }
        // Final canonical reduction mod 2^255 - 19
        let mut m = [0i64; 16];
        let mut borrow = 0i64;
        for i in 0..16 {
            let sub = if i == 0 {
                0xFFED
            } else if i == 15 {
                0x7FFF
            } else {
                0xFFFF
            };
            let diff = t[i] - sub - borrow;
            if diff < 0 {
                m[i] = diff + 65536;
                borrow = 1;
            } else {
                m[i] = diff;
                borrow = 0;
            }
        }
        let use_m = 1 - borrow; // 1 if t >= p, else 0
        let mut out = [0u8; 32];
        for i in 0..16 {
            let v = if use_m != 0 { m[i] } else { t[i] };
            out[2 * i] = (v & 0xFF) as u8;
            out[2 * i + 1] = ((v >> 8) & 0xFF) as u8;
        }
        out
    }

    fn add(self, o: Self) -> Self {
        let mut r = [0i64; 16];
        for i in 0..16 {
            r[i] = self.0[i] + o.0[i];
        }
        Self(r)
    }

    fn sub(self, o: Self) -> Self {
        let mut r = [0i64; 16];
        for i in 0..16 {
            r[i] = self.0[i] - o.0[i];
        }
        Self(r)
    }

    fn mul(self, o: Self) -> Self {
        let mut prod = [0i128; 31];
        for i in 0..16 {
            for j in 0..16 {
                prod[i + j] += (self.0[i] as i128) * (o.0[j] as i128);
            }
        }
        for i in 0..15 {
            prod[i] += 38 * prod[i + 16];
        }
        let mut r = [0i64; 16];
        for i in 0..16 {
            r[i] = prod[i] as i64;
        }
        Self::carry(r)
    }

    fn carry(mut t: [i64; 16]) -> Self {
        for _ in 0..2 {
            for i in 0..16 {
                let c = t[i] >> 16;
                t[i] -= c << 16;
                if i < 15 {
                    t[i + 1] += c;
                } else {
                    t[0] += 38 * c;
                }
            }
        }
        Self(t)
    }

    fn sq(self) -> Self {
        self.mul(self)
    }

    fn inv(self) -> Self {
        let mut c = self;
        for a in (0..=253).rev() {
            c = c.sq();
            if a != 2 && a != 4 {
                c = c.mul(self);
            }
        }
        c
    }

    fn cswap(a: &mut Self, b: &mut Self, swap: i64) {
        let mask = -swap;
        for i in 0..16 {
            let x = mask & (a.0[i] ^ b.0[i]);
            a.0[i] ^= x;
            b.0[i] ^= x;
        }
    }
}

pub fn x25519(scalar: &[u8; 32], u_coord: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;

    let x_1 = Fe::from_bytes(u_coord);
    let mut x_2 = Fe::ONE;
    let mut z_2 = Fe::ZERO;
    let mut x_3 = x_1;
    let mut z_3 = Fe::ONE;
    let mut swap = 0i64;
    let a24 = Fe([
        0xDB41, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ]); // 121665

    for t in (0..=254).rev() {
        let k_t = ((k[t >> 3] >> (t & 7)) & 1) as i64;
        swap ^= k_t;
        Fe::cswap(&mut x_2, &mut x_3, swap);
        Fe::cswap(&mut z_2, &mut z_3, swap);
        swap = k_t;

        let a = x_2.add(z_2);
        let aa = a.sq();
        let b = x_2.sub(z_2);
        let bb = b.sq();
        let e = aa.sub(bb);
        let c = x_3.add(z_3);
        let d = x_3.sub(z_3);
        let da = d.mul(a);
        let cb = c.mul(b);
        x_3 = da.add(cb).sq();
        z_3 = x_1.mul(da.sub(cb).sq());
        x_2 = aa.mul(bb);
        z_2 = e.mul(aa.add(a24.mul(e)));
    }
    Fe::cswap(&mut x_2, &mut x_3, swap);
    Fe::cswap(&mut z_2, &mut z_3, swap);
    x_2.mul(z_2.inv()).to_bytes()
}

pub fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519(secret, &base)
}

/// Derives a 256-bit ChaCha20 session key and a 6-digit SAS verification code
/// from the X25519 shared secret and both public keys (sorted lexicographically so both sides match).
pub fn derive_session_and_sas(
    shared_secret: &[u8; 32],
    pub_a: &[u8; 32],
    pub_b: &[u8; 32],
) -> ([u8; 32], String) {
    let (lo, hi) = if pub_a <= pub_b { (pub_a, pub_b) } else { (pub_b, pub_a) };
    let mut material = [0u8; 64];
    for i in 0..32 {
        material[i] = lo[i] ^ shared_secret[i];
        material[32 + i] = hi[i] ^ shared_secret[i];
    }
    let mut key_buf = material;
    chacha20_xor(shared_secret, b"EdgeLinkV2Ky", 1, &mut key_buf);
    let mut session_key = [0u8; 32];
    session_key.copy_from_slice(&key_buf[..32]);

    let mut sas_buf = [0u8; 16];
    sas_buf[..8].copy_from_slice(&lo[..8]);
    sas_buf[8..16].copy_from_slice(&hi[..8]);
    chacha20_xor(&session_key, b"EdgeLinkSAS6", 1, &mut sas_buf);
    let num = u32::from_be_bytes([sas_buf[0], sas_buf[1], sas_buf[2], sas_buf[3]]) % 1_000_000;
    (session_key, format!("{:06}", num))
}

// ---------------------------------------------------------------------------
// ChaCha20 Encrypted TCP Framing
// ---------------------------------------------------------------------------

#[inline]
pub fn make_nonce(direction_tag: u32, counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0..4].copy_from_slice(&direction_tag.to_be_bytes());
    nonce[4..12].copy_from_slice(&counter.to_be_bytes());
    nonce
}

pub fn write_encrypted_tcp_frame<W: Write>(
    w: &mut W,
    key: &[u8; 32],
    direction_tag: u32,
    counter: u64,
    msg_type: u8,
    payload: &[u8],
) -> Result<()> {
    let mut plain = Vec::with_capacity(1 + payload.len());
    plain.push(msg_type);
    plain.extend_from_slice(payload);
    let nonce = make_nonce(direction_tag, counter);
    chacha20_xor(key, &nonce, 1, &mut plain);

    // Wire format: [total_len:4B][0xFF marker:1B][counter:8B][ciphertext]
    let total_len = (1 + 8 + plain.len()) as u32;
    w.write_all(&total_len.to_be_bytes())?;
    w.write_all(&[0xFFu8])?;
    w.write_all(&counter.to_be_bytes())?;
    w.write_all(&plain)?;
    Ok(())
}

pub fn read_encrypted_tcp_frame<R: Read>(
    r: &mut R,
    key: &[u8; 32],
    direction_tag: u32,
) -> Result<(u8, Vec<u8>)> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let total_len = u32::from_be_bytes(len_buf) as usize;
    if total_len < 10 || total_len > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid encrypted TCP frame length",
        ));
    }
    let mut marker = [0u8; 1];
    r.read_exact(&mut marker)?;
    if marker[0] != 0xFF {
        // Fallback: unencrypted frame compatibility if marker is a direct msg_type
        let mut payload = vec![0u8; total_len - 1];
        if !payload.is_empty() {
            r.read_exact(&mut payload)?;
        }
        return Ok((marker[0], payload));
    }
    let mut ctr_buf = [0u8; 8];
    r.read_exact(&mut ctr_buf)?;
    let counter = u64::from_be_bytes(ctr_buf);
    let mut cipher = vec![0u8; total_len - 9];
    r.read_exact(&mut cipher)?;
    let nonce = make_nonce(direction_tag, counter);
    chacha20_xor(key, &nonce, 1, &mut cipher);
    let msg_type = cipher[0];
    let payload = cipher[1..].to_vec();
    Ok((msg_type, payload))
}

// ---------------------------------------------------------------------------
// EdgeLink v2 Discovery JSON & Shared Trust Vault (%APPDATA%\EdgeLink\peers.json)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryReply {
    pub proto: String,
    pub device_id: String,
    pub name: String,
    pub pubkey: String,
    pub pocketfs_port: u16,
    pub edgeflow_ctrl_port: u16,
    pub edgeflow_udp_port: u16,
    pub hid_tier: String,
}

impl DiscoveryReply {
    pub fn from_json(json: &str) -> Option<Self> {
        let proto = extract_json_str(json, "proto")?;
        if proto != "edgelink/2" {
            return None;
        }
        let device_id = extract_json_str(json, "device_id")?;
        let name = extract_json_str(json, "name").unwrap_or_else(|| device_id.clone());
        let pubkey = extract_json_str(json, "pubkey").unwrap_or_default();
        let pocketfs_port = extract_json_u64(json, "pocketfs_port").unwrap_or(19600) as u16;
        let edgeflow_ctrl_port = extract_json_u64(json, "edgeflow_ctrl_port").unwrap_or(27210) as u16;
        let edgeflow_udp_port = extract_json_u64(json, "edgeflow_udp_port").unwrap_or(27212) as u16;
        let hid_tier = extract_json_str(json, "hid_tier").unwrap_or_else(|| "L0".to_string());
        Some(Self {
            proto,
            device_id,
            name,
            pubkey,
            pocketfs_port,
            edgeflow_ctrl_port,
            edgeflow_udp_port,
            hid_tier,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeLinkPeer {
    pub device_id: String,
    pub name: String,
    pub pubkey: String,
    pub shared_key_hex: String,
    pub last_known_ips: Vec<String>,
    pub pocketfs_port: u16,
    pub edgeflow_ctrl_port: u16,
    pub edgeflow_udp_port: u16,
    pub hid_tier: String,
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct EdgeLinkVault {
    pub local_secret_hex: String,
    pub local_pubkey_hex: String,
    pub peers: Vec<EdgeLinkPeer>,
}

impl EdgeLinkVault {
    pub fn vault_dir() -> PathBuf {
        let base = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        base.join("EdgeLink")
    }

    pub fn peers_path() -> PathBuf {
        Self::vault_dir().join("peers.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::peers_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::generate_with_keys();
        };
        let mut vault = Self::from_json(&text).unwrap_or_default();
        if hex_to_key32(&vault.local_secret_hex).is_none() {
            let fresh = Self::generate_with_keys();
            vault.local_secret_hex = fresh.local_secret_hex;
            vault.local_pubkey_hex = fresh.local_pubkey_hex;
        }
        vault
    }

    pub fn generate_with_keys() -> Self {
        let mut sec = [0u8; 32];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0x1234_5678_9ABC_DEF0);
        let pid = std::process::id() as u128;
        let mut seed = [0u8; 32];
        seed[..16].copy_from_slice(&nanos.to_le_bytes());
        seed[16..32].copy_from_slice(&(nanos ^ (pid << 32) ^ 0x9E37_79B9_7F4A_7C15).to_le_bytes());
        chacha20_xor(&seed, b"EdgeLinkKeyG", 1, &mut sec);
        let pubk = x25519_public(&sec);
        Self {
            local_secret_hex: bytes_to_hex(&sec),
            local_pubkey_hex: bytes_to_hex(&pubk),
            peers: Vec::new(),
        }
    }

    pub fn save(&self) {
        self.save_to(&Self::peers_path());
    }

    pub fn save_to(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, self.to_json());
    }

    pub fn find_peer(&self, device_id: &str) -> Option<&EdgeLinkPeer> {
        self.peers.iter().find(|p| p.device_id == device_id)
    }

    pub fn upsert_peer(&mut self, peer: EdgeLinkPeer) {
        if let Some(existing) = self.peers.iter_mut().find(|p| p.device_id == peer.device_id) {
            existing.name = peer.name;
            if !peer.pubkey.is_empty() {
                existing.pubkey = peer.pubkey;
            }
            if !peer.shared_key_hex.is_empty() {
                existing.shared_key_hex = peer.shared_key_hex;
            }
            for ip in peer.last_known_ips {
                if !ip.is_empty() && !existing.last_known_ips.contains(&ip) {
                    existing.last_known_ips.insert(0, ip);
                }
            }
            existing.last_known_ips.truncate(6);
            existing.pocketfs_port = peer.pocketfs_port;
            existing.edgeflow_ctrl_port = peer.edgeflow_ctrl_port;
            existing.edgeflow_udp_port = peer.edgeflow_udp_port;
            existing.hid_tier = peer.hid_tier;
            existing.last_seen_ms = peer.last_seen_ms;
        } else {
            self.peers.push(peer);
        }
    }

    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n");
        out.push_str(&format!(
            "  \"local_secret_hex\": \"{}\",\n",
            json_escape(&self.local_secret_hex)
        ));
        out.push_str(&format!(
            "  \"local_pubkey_hex\": \"{}\",\n",
            json_escape(&self.local_pubkey_hex)
        ));
        out.push_str("  \"peers\": [\n");
        for (idx, p) in self.peers.iter().enumerate() {
            let ips: Vec<String> = p
                .last_known_ips
                .iter()
                .map(|ip| format!("\"{}\"", json_escape(ip)))
                .collect();
            out.push_str("    {\n");
            out.push_str(&format!("      \"device_id\": \"{}\",\n", json_escape(&p.device_id)));
            out.push_str(&format!("      \"name\": \"{}\",\n", json_escape(&p.name)));
            out.push_str(&format!("      \"pubkey\": \"{}\",\n", json_escape(&p.pubkey)));
            out.push_str(&format!(
                "      \"shared_key_hex\": \"{}\",\n",
                json_escape(&p.shared_key_hex)
            ));
            out.push_str(&format!("      \"last_known_ips\": [{}],\n", ips.join(", ")));
            out.push_str(&format!("      \"pocketfs_port\": {},\n", p.pocketfs_port));
            out.push_str(&format!("      \"edgeflow_ctrl_port\": {},\n", p.edgeflow_ctrl_port));
            out.push_str(&format!("      \"edgeflow_udp_port\": {},\n", p.edgeflow_udp_port));
            out.push_str(&format!("      \"hid_tier\": \"{}\",\n", json_escape(&p.hid_tier)));
            out.push_str(&format!("      \"last_seen_ms\": {}\n", p.last_seen_ms));
            out.push_str(if idx + 1 < self.peers.len() { "    },\n" } else { "    }\n" });
        }
        out.push_str("  ]\n}\n");
        out
    }

    pub fn from_json(json: &str) -> Option<Self> {
        let local_secret_hex = extract_json_str(json, "local_secret_hex").unwrap_or_default();
        let local_pubkey_hex = extract_json_str(json, "local_pubkey_hex").unwrap_or_default();
        let mut peers = Vec::new();
        if let Some(arr) = extract_json_array_slice(json, "peers") {
            for obj in split_json_objects(arr) {
                let Some(device_id) = extract_json_str(obj, "device_id") else {
                    continue;
                };
                peers.push(EdgeLinkPeer {
                    device_id,
                    name: extract_json_str(obj, "name").unwrap_or_default(),
                    pubkey: extract_json_str(obj, "pubkey").unwrap_or_default(),
                    shared_key_hex: extract_json_str(obj, "shared_key_hex").unwrap_or_default(),
                    last_known_ips: extract_json_str_array(obj, "last_known_ips"),
                    pocketfs_port: extract_json_u64(obj, "pocketfs_port").unwrap_or(19600) as u16,
                    edgeflow_ctrl_port: extract_json_u64(obj, "edgeflow_ctrl_port").unwrap_or(27210) as u16,
                    edgeflow_udp_port: extract_json_u64(obj, "edgeflow_udp_port").unwrap_or(27212) as u16,
                    hid_tier: extract_json_str(obj, "hid_tier").unwrap_or_else(|| "L0".to_string()),
                    last_seen_ms: extract_json_u64(obj, "last_seen_ms").unwrap_or(0),
                });
            }
        }
        Some(Self {
            local_secret_hex,
            local_pubkey_hex,
            peers,
        })
    }
}

/// Optional loose-coupled detection of sibling PocketFS binary without compile-time dependency.
pub fn detect_pocketfs_path(edgeflow_root: &Path) -> Option<PathBuf> {
    let hint_file = EdgeLinkVault::vault_dir().join("pocketfs_bin_path");
    if let Ok(raw) = fs::read_to_string(&hint_file) {
        let p = PathBuf::from(raw.trim());
        if p.exists() {
            return Some(p);
        }
    }
    if let Some(parent) = edgeflow_root.parent() {
        let candidates = [
            parent.join("PocketFS").join("target").join("release").join("pocketfs-host.exe"),
            parent.join("PocketFS").join("pocketfs-host.exe"),
            parent.join("PocketFS").join("target").join("debug").join("pocketfs-host.exe"),
        ];
        for c in candidates {
            if c.exists() {
                return Some(c);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON helpers
// ---------------------------------------------------------------------------

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

pub fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\"", key);
    let idx = json.find(&pat)?;
    let rest = &json[idx + pat.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let bytes = after_colon.as_bytes();
    let mut out = String::new();
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                other => out.push(other as char),
            }
            i += 2;
        } else if bytes[i] == b'"' {
            return Some(out);
        } else {
            let ch = after_colon[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

pub fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{}\"", key);
    let idx = json.find(&pat)?;
    let rest = &json[idx + pat.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let num_str: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    num_str.parse::<u64>().ok()
}

fn extract_json_array_slice<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{}\"", key);
    let idx = json.find(&pat)?;
    let rest = &json[idx + pat.len()..];
    let bracket = rest.find('[')?;
    let start = bracket + 1;
    let mut depth = 1i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in rest[start..].char_indices() {
        if esc {
            esc = false;
            continue;
        }
        if ch == '\\' && in_str {
            esc = true;
            continue;
        }
        if ch == '"' {
            in_str = !in_str;
            continue;
        }
        if !in_str {
            if ch == '[' {
                depth += 1;
            } else if ch == ']' {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[start..start + i]);
                }
            }
        }
    }
    None
}

fn extract_json_str_array(json: &str, key: &str) -> Vec<String> {
    let Some(slice) = extract_json_array_slice(json, key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = slice;
    while let Some(q1) = cur.find('"') {
        let rest = &cur[q1 + 1..];
        if let Some(q2) = rest.find('"') {
            out.push(rest[..q2].to_string());
            cur = &rest[q2 + 1..];
        } else {
            break;
        }
    }
    out
}

fn split_json_objects<'a>(arr: &'a str) -> Vec<&'a str> {
    let mut objs = Vec::new();
    let mut depth = 0i32;
    let mut start = None;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in arr.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        if ch == '\\' && in_str {
            esc = true;
            continue;
        }
        if ch == '"' {
            in_str = !in_str;
            continue;
        }
        if !in_str {
            if ch == '{' {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            } else if ch == '}' {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        objs.push(&arr[s..=i]);
                    }
                }
            }
        }
    }
    objs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_x25519_rfc7748_vector_and_sas() {
        // RFC 7748 Section 6.1 test vector
        let alice_priv = hex_to_key32("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").unwrap();
        let alice_pub = x25519_public(&alice_priv);
        assert_eq!(
            bytes_to_hex(&alice_pub),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );

        let bob_priv = hex_to_key32("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb").unwrap();
        let bob_pub = x25519_public(&bob_priv);
        assert_eq!(
            bytes_to_hex(&bob_pub),
            "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"
        );

        let shared_a = x25519(&alice_priv, &bob_pub);
        let shared_b = x25519(&bob_priv, &alice_pub);
        assert_eq!(shared_a, shared_b);
        assert_eq!(
            bytes_to_hex(&shared_a),
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"
        );

        let (ka, sas_a) = derive_session_and_sas(&shared_a, &alice_pub, &bob_pub);
        let (kb, sas_b) = derive_session_and_sas(&shared_b, &bob_pub, &alice_pub);
        assert_eq!(ka, kb);
        assert_eq!(sas_a, sas_b);
        assert_eq!(sas_a.len(), 6);
    }

    #[test]
    fn test_discovery_json_and_vault_roundtrip() {
        let raw = r#"{
          "proto": "edgelink/2",
          "device_id": "a1b2c3d4e5f60718",
          "name": "25019PNF3C",
          "pubkey": "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
          "pocketfs_port": 19600,
          "edgeflow_ctrl_port": 27210,
          "edgeflow_udp_port": 27212,
          "hid_tier": "L2"
        }"#;
        let rep = DiscoveryReply::from_json(raw).unwrap();
        assert_eq!(rep.device_id, "a1b2c3d4e5f60718");
        assert_eq!(rep.name, "25019PNF3C");
        assert_eq!(rep.edgeflow_ctrl_port, 27210);
        assert_eq!(rep.edgeflow_udp_port, 27212);
        assert_eq!(rep.hid_tier, "L2");

        let mut vault = EdgeLinkVault::generate_with_keys();
        vault.upsert_peer(EdgeLinkPeer {
            device_id: rep.device_id.clone(),
            name: rep.name.clone(),
            pubkey: rep.pubkey.clone(),
            shared_key_hex: "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742".into(),
            last_known_ips: vec!["192.168.137.247".into()],
            pocketfs_port: 19600,
            edgeflow_ctrl_port: 27210,
            edgeflow_udp_port: 27212,
            hid_tier: "L2".into(),
            last_seen_ms: 1700000000000,
        });
        let json = vault.to_json();
        let parsed = EdgeLinkVault::from_json(&json).unwrap();
        assert_eq!(parsed.peers.len(), 1);
        assert_eq!(parsed.peers[0], vault.peers[0]);
    }

    #[test]
    fn test_encrypted_tcp_frame_roundtrip() {
        let key = [0x42u8; 32];
        let mut wire = Vec::new();
        write_encrypted_tcp_frame(&mut wire, &key, 1, 7, 0x51, b"Hello EdgeLink").unwrap();
        let mut cursor = std::io::Cursor::new(wire);
        let (msg_type, payload) = read_encrypted_tcp_frame(&mut cursor, &key, 1).unwrap();
        assert_eq!(msg_type, 0x51);
        assert_eq!(payload, b"Hello EdgeLink");
    }
}
