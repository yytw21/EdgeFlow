//! EdgeLink shared definitions: ports, hex helpers, discovery reply parsing and the
//! optional PocketFS locator. Cryptography lives in [`crate::secure`], trusted peers in
//! [`crate::trust`].

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const EDGELINK_DISCOVERY_PORT: u16 = 27204;
pub const EDGEFLOW_CTRL_PORT: u16 = 27210;
pub const EDGEFLOW_UDP_PORT: u16 = 27212;
pub const EDGELINK_DISCOVER_MAGIC: &[u8] = b"EDGELINK_DISCOVER_V3";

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
    let b = hex.as_bytes();
    let mut out = Vec::with_capacity(hex.len() / 2);
    for i in (0..b.len()).step_by(2) {
        out.push((hex_nibble(b[i])? << 4) | hex_nibble(b[i + 1])?);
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
    hex_to_bytes(hex)?.try_into().ok()
}

// ---------------------------------------------------------------------------
// Discovery (unauthenticated hints only: every field is re-verified by the handshake)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DiscoveryReply {
    pub proto: String,
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub pubkey: String,
    #[serde(default = "default_ctrl_port")]
    pub edgeflow_ctrl_port: u16,
    #[serde(default = "default_udp_port")]
    pub edgeflow_udp_port: u16,
    #[serde(default = "default_tier")]
    pub hid_tier: String,
}

fn default_ctrl_port() -> u16 {
    EDGEFLOW_CTRL_PORT
}
fn default_udp_port() -> u16 {
    EDGEFLOW_UDP_PORT
}
fn default_tier() -> String {
    "L0".to_string()
}

impl DiscoveryReply {
    pub fn from_json(json: &str) -> Option<Self> {
        let mut r: Self = serde_json::from_str(json).ok()?;
        if r.proto != crate::secure::PROTO_V3 || r.device_id.is_empty() || r.device_id.len() > 64 {
            return None;
        }
        if r.name.is_empty() {
            r.name = r.device_id.clone();
        }
        r.name.truncate(64);
        Some(r)
    }
}

/// `%APPDATA%\EdgeLink`
pub fn vault_dir() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    base.join("EdgeLink")
}

/// Optional loose-coupled detection of a sibling PocketFS binary without compile-time dependency.
pub fn detect_pocketfs_path(edgeflow_root: &Path) -> Option<PathBuf> {
    if let Ok(raw) = fs::read_to_string(vault_dir().join("pocketfs_bin_path")) {
        let p = PathBuf::from(raw.trim());
        if p.exists() {
            return Some(p);
        }
    }
    let parent = edgeflow_root.parent()?;
    [
        parent.join("PocketFS").join("target").join("release").join("pocketfs-host.exe"),
        parent.join("PocketFS").join("pocketfs-host.exe"),
        parent.join("PocketFS").join("target").join("debug").join("pocketfs-host.exe"),
    ]
    .into_iter()
    .find(|c| c.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_reply_parses_v3_and_rejects_v2() {
        let raw = r#"{"proto":"edgelink/3","device_id":"a1b2c3d4e5f60718","name":"Pixel \"8\"",
                     "edgeflow_ctrl_port":27210,"edgeflow_udp_port":27212,"hid_tier":"L2"}"#;
        let rep = DiscoveryReply::from_json(raw).unwrap();
        assert_eq!(rep.device_id, "a1b2c3d4e5f60718");
        assert_eq!(rep.name, "Pixel \"8\"");
        assert_eq!(rep.hid_tier, "L2");
        assert!(DiscoveryReply::from_json(&raw.replace("edgelink/3", "edgelink/2")).is_none());
        assert!(DiscoveryReply::from_json("not json").is_none());
    }

    #[test]
    fn hex_roundtrip() {
        let k = [7u8; 32];
        assert_eq!(hex_to_key32(&bytes_to_hex(&k)), Some(k));
        assert_eq!(hex_to_key32("zz"), None);
    }
}
