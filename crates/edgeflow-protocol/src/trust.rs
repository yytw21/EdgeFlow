//! Trust store for EdgeLink/3: the PC's long-term identity plus the static public keys of
//! phones the user has paired with (by typing both one-time codes).
//!
//! File: `%APPDATA%\EdgeLink\trust_v3.json`. Only public keys of peers are stored (no shared
//! session keys); the local secret key is wrapped with Windows DPAPI (current-user scope), so
//! copying the file to another account or machine does not leak the identity.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::edgelink::{bytes_to_hex, hex_to_bytes, hex_to_key32, vault_dir};
use crate::secure::{device_id_from_pub, fingerprint, StaticIdentity};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub device_id: String,
    pub name: String,
    /// Hex X25519 static public key, verified during pairing.
    pub static_pub: String,
    #[serde(default)]
    pub last_known_ips: Vec<String>,
    #[serde(default)]
    pub hid_tier: String,
    #[serde(default)]
    pub paired_at_ms: u64,
    #[serde(default)]
    pub last_seen_ms: u64,
}

impl TrustedPeer {
    pub fn static_pub_bytes(&self) -> Option<[u8; 32]> {
        hex_to_key32(&self.static_pub)
    }
}

#[derive(Serialize, Deserialize, Default)]
struct TrustFile {
    version: u32,
    /// DPAPI blob (hex) on Windows; raw hex elsewhere (tests only).
    local_secret_protected: String,
    #[serde(default)]
    peers: Vec<TrustedPeer>,
}

pub struct TrustStore {
    path: PathBuf,
    identity: StaticIdentity,
    pub peers: Vec<TrustedPeer>,
}

impl TrustStore {
    pub fn default_path() -> PathBuf {
        vault_dir().join("trust_v3.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    /// Loads the store, generating (and persisting) a fresh identity if none can be recovered.
    pub fn load_from(path: &Path) -> Self {
        let parsed = fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<TrustFile>(&t).ok())
            .filter(|f| f.version == 3);
        if let Some(f) = parsed {
            if let Some(identity) = unprotect_secret(&f.local_secret_protected) {
                return Self { path: path.to_path_buf(), identity, peers: f.peers };
            }
        }
        let store = Self { path: path.to_path_buf(), identity: StaticIdentity::generate(), peers: Vec::new() };
        let _ = store.save();
        store
    }

    pub fn identity(&self) -> &StaticIdentity {
        &self.identity
    }

    pub fn device_id(&self) -> String {
        self.identity.device_id()
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.identity.public())
    }

    pub fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = TrustFile {
            version: 3,
            local_secret_protected: protect_secret(&self.identity)?,
            peers: self.peers.clone(),
        };
        let json = serde_json::to_string_pretty(&file).map_err(io::Error::other)?;
        // Write-then-rename so a crash never leaves a truncated store.
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)
    }

    pub fn is_trusted(&self, static_pub: &[u8; 32]) -> bool {
        let hex = bytes_to_hex(static_pub);
        self.peers.iter().any(|p| p.static_pub == hex)
    }

    pub fn find_by_device_id(&self, device_id: &str) -> Option<&TrustedPeer> {
        self.peers.iter().find(|p| p.device_id == device_id)
    }

    /// Records a peer after a successful pairing. The device id is always derived from the key,
    /// so a peer cannot claim another device's id.
    pub fn add_paired(&mut self, name: &str, static_pub: &[u8; 32], ip: &str, hid_tier: &str, now_ms: u64) {
        let hex = bytes_to_hex(static_pub);
        let device_id = device_id_from_pub(static_pub);
        self.peers.retain(|p| p.device_id != device_id && p.static_pub != hex);
        self.peers.push(TrustedPeer {
            device_id,
            name: name.chars().take(64).collect(),
            static_pub: hex,
            last_known_ips: if ip.is_empty() { vec![] } else { vec![ip.to_string()] },
            hid_tier: hid_tier.to_string(),
            paired_at_ms: now_ms,
            last_seen_ms: now_ms,
        });
    }

    pub fn touch(&mut self, static_pub: &[u8; 32], ip: &str, hid_tier: &str, now_ms: u64) {
        let hex = bytes_to_hex(static_pub);
        if let Some(p) = self.peers.iter_mut().find(|p| p.static_pub == hex) {
            if !ip.is_empty() {
                p.last_known_ips.retain(|x| x != ip);
                p.last_known_ips.insert(0, ip.to_string());
                p.last_known_ips.truncate(6);
            }
            p.hid_tier = hid_tier.to_string();
            p.last_seen_ms = now_ms;
        }
    }

    pub fn forget(&mut self, device_id: &str) -> bool {
        let before = self.peers.len();
        self.peers.retain(|p| p.device_id != device_id);
        before != self.peers.len()
    }

    pub fn known_ips(&self) -> Vec<std::net::Ipv4Addr> {
        self.peers
            .iter()
            .flat_map(|p| p.last_known_ips.iter())
            .filter_map(|s| s.parse().ok())
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Secret wrapping
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            descr: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            descr: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    const ENTROPY: &[u8] = b"EdgeLink/3 identity";

    fn call(input: &[u8], protect: bool) -> Option<Vec<u8>> {
        let inp = DataBlob { cb_data: input.len() as u32, pb_data: input.as_ptr() as *mut u8 };
        let ent = DataBlob { cb_data: ENTROPY.len() as u32, pb_data: ENTROPY.as_ptr() as *mut u8 };
        let mut out = DataBlob { cb_data: 0, pb_data: null_mut() };
        // SAFETY: all pointers reference live buffers for the duration of the call; the output
        // buffer is allocated by the OS and released with LocalFree below.
        let ok = unsafe {
            if protect {
                CryptProtectData(&inp, null_mut(), &ent, null_mut(), null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&inp, null_mut(), &ent, null_mut(), null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            }
        };
        if ok == 0 || out.pb_data.is_null() {
            return None;
        }
        let v = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() };
        unsafe {
            std::ptr::write_bytes(out.pb_data, 0, out.cb_data as usize);
            LocalFree(out.pb_data as *mut c_void);
        }
        Some(v)
    }

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        call(data, true)
    }

    pub fn unprotect(blob: &[u8]) -> Option<Vec<u8>> {
        call(blob, false)
    }
}

fn protect_secret(identity: &StaticIdentity) -> io::Result<String> {
    let mut secret = identity.secret_bytes();
    #[cfg(windows)]
    let blob = dpapi::protect(&secret).ok_or_else(|| io::Error::other("DPAPI protect failed"));
    #[cfg(not(windows))]
    let blob: io::Result<Vec<u8>> = Ok(secret.to_vec());
    secret.zeroize();
    Ok(bytes_to_hex(&blob?))
}

fn unprotect_secret(hex: &str) -> Option<StaticIdentity> {
    let blob = hex_to_bytes(hex)?;
    #[cfg(windows)]
    let mut raw = dpapi::unprotect(&blob)?;
    #[cfg(not(windows))]
    let mut raw = blob;
    let key: [u8; 32] = raw.as_slice().try_into().ok()?;
    raw.zeroize();
    Some(StaticIdentity::from_secret(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_roundtrip_keeps_identity_and_peers() {
        let dir = std::env::temp_dir().join(format!("edgelink-test-{}", bytes_to_hex(&crate::secure::random_bytes::<6>())));
        let path = dir.join("trust_v3.json");
        let mut s = TrustStore::load_from(&path);
        let phone = StaticIdentity::generate();
        s.add_paired("Phone", &phone.public(), "192.168.1.20", "L1", 1);
        s.save().unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&bytes_to_hex(&s.identity().secret_bytes())), "secret must not be stored in clear");

        let s2 = TrustStore::load_from(&path);
        assert_eq!(s2.identity().public(), s.identity().public());
        assert!(s2.is_trusted(&phone.public()));
        assert_eq!(s2.peers[0].device_id, phone.device_id());
        let _ = fs::remove_dir_all(dir);
    }
}
