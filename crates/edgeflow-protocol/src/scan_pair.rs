//! Scan-to-pair: one QR code on the PC gets a phone onto the network and paired.
//!
//! The PC shows a [`ScanTicket`] as a QR code:
//!
//! ```text
//! EFP1;K:<pc key hash>;T:<token>;S:<hotspot ssid>;P:<hotspot passphrase>;;
//! ```
//!
//! `K` and `T` are unpadded base64url of 16 bytes each; `S`/`P` are optional and escaped like the
//! `WIFI:` QR format (`\` before `\ ; , : "`).
//!
//! Security, on top of the normal EdgeLink/3 handshake (see `secure`):
//! - **Phone -> PC**: `K` = first 16 bytes of SHA-256(PC static public key). The phone only uses
//!   the ticket for a PC whose static key matches, and `dh_ss` in the key schedule means only the
//!   holder of that key can complete the handshake. A relay (MITM) cannot.
//! - **PC -> phone**: the phone proves it read the PC screen by sending
//!   `PAIR_CONFIRM = HMAC(confirm_phone, TH || "scan:" || hex(token))`. The token never travels
//!   over the network, and `TH` / `confirm_phone` differ on each leg of a relay, so nobody without
//!   the screen contents can produce it for this connection.
//! - The PC user still has to click 「确认设备」 after checking the device details.
//!
//! A token is random, single-use and short-lived (the PC drops it after one pairing or on expiry).

use crate::secure::sha256;

pub const PREFIX: &str = "EFP1;";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanTicket {
    pub key_hash: [u8; 16],
    pub token: [u8; 16],
    pub ssid: Option<String>,
    pub passphrase: Option<String>,
}

/// First 16 bytes of SHA-256 of a PC static public key.
pub fn key_hash(static_pub: &[u8; 32]) -> [u8; 16] {
    let h = sha256(static_pub);
    let mut out = [0u8; 16];
    out.copy_from_slice(&h[..16]);
    out
}

/// Purpose string for the phone's PAIR_CONFIRM MAC in scan mode.
pub fn scan_purpose(token: &[u8; 16]) -> String {
    let mut s = String::from("scan:");
    for b in token {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

impl ScanTicket {
    pub fn encode(&self) -> String {
        let mut s = format!("{PREFIX}K:{};T:{};", b64url(&self.key_hash), b64url(&self.token));
        if let Some(ssid) = &self.ssid {
            s.push_str(&format!("S:{};", escape(ssid)));
            if let Some(p) = &self.passphrase {
                s.push_str(&format!("P:{};", escape(p)));
            }
        }
        s.push(';');
        s
    }

    pub fn parse(text: &str) -> Option<Self> {
        let body = text.trim().strip_prefix(PREFIX)?;
        let (mut key_hash, mut token, mut ssid, mut passphrase) = (None, None, None, None);
        for field in split_unescaped(body) {
            if field.is_empty() {
                continue;
            }
            let (k, v) = field.split_once(':')?;
            match k {
                "K" => key_hash = Some(from_b64url16(v)?),
                "T" => token = Some(from_b64url16(v)?),
                "S" => ssid = Some(unescape(v)).filter(|s| !s.is_empty() && s.len() <= 32),
                "P" => passphrase = Some(unescape(v)).filter(|s| s.len() <= 63),
                _ => {} // forward compatible
            }
        }
        Some(Self { key_hash: key_hash?, token: token?, ssid, passphrase })
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            if let Some(n) = it.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits on `;` that is not escaped; keeps escapes in the pieces.
fn split_unescaped(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                cur.push(c);
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            ';' => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64url(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn from_b64url16(s: &str) -> Option<[u8; 16]> {
    if s.len() != 22 {
        return None;
    }
    let mut bits = 0u32;
    let mut nbits = 0;
    let mut out = Vec::with_capacity(16);
    for c in s.bytes() {
        let v = B64.iter().position(|&b| b == c)? as u32;
        bits = (bits << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((bits >> nbits) as u8);
            bits &= (1 << nbits) - 1;
        }
    }
    // 22 chars = 132 bits: the 4 spare bits must be zero (canonical encoding).
    if bits != 0 {
        return None;
    }
    out.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_with_and_without_hotspot() {
        let t = ScanTicket {
            key_hash: [7u8; 16],
            token: *b"0123456789abcdef",
            ssid: Some("DESKTOP-A;B 1234".into()),
            passphrase: Some("p\\a:ss,\"x".into()),
        };
        let s = t.encode();
        assert!(s.starts_with("EFP1;K:"));
        assert_eq!(ScanTicket::parse(&s), Some(t.clone()));
        let bare = ScanTicket { ssid: None, passphrase: None, ..t };
        assert_eq!(ScanTicket::parse(&bare.encode()), Some(bare));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(ScanTicket::parse("WIFI:T:WPA;S:x;P:y;;"), None);
        assert_eq!(ScanTicket::parse("EFP1;K:abc;T:def;;"), None);
        assert_eq!(ScanTicket::parse("EFP1;T:MDEyMzQ1Njc4OWFiY2RlZg;;"), None); // no K
    }

    /// Shared vector with the Kotlin implementation (ScanTicketTest).
    #[test]
    fn known_vector() {
        let t = ScanTicket {
            key_hash: core::array::from_fn(|i| i as u8),
            token: core::array::from_fn(|i| 0xF0 | i as u8),
            ssid: Some("EdgeFlow;5G".into()),
            passphrase: Some("a:b".into()),
        };
        assert_eq!(t.encode(), "EFP1;K:AAECAwQFBgcICQoLDA0ODw;T:8PHy8_T19vf4-fr7_P3-_w;S:EdgeFlow\\;5G;P:a\\:b;;");
        assert_eq!(scan_purpose(&t.token), "scan:f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff");
        assert_eq!(&key_hash(&[0u8; 32])[..4], &[0x66, 0x68, 0x7a, 0xad]);
    }
}
