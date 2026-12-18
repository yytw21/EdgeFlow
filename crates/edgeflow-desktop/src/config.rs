//! Dynamic path resolution & persistent user configuration (%APPDATA%\EdgeFlow\config.ini).
//! No machine-specific paths, IP addresses or phone models are hardcoded.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct EdgeFlowConfig {
    pub left_serial: String,
    pub right_serial: String,
    pub left_selected: bool,
    pub right_selected: bool,
    pub phone_to_pc_audio: bool,
    pub pc_to_phone_audio: bool,
    /// Ask for the two-sided one-time codes on every connection, not only the first pairing.
    pub always_verify: bool,
    /// Play the pairing code as near-ultrasound (phone fills it in automatically).
    pub acoustic_pairing: bool,
    /// Copying text on either side puts it on the other side's clipboard.
    pub clipboard_sync: bool,
}

impl Default for EdgeFlowConfig {
    fn default() -> Self {
        Self {
            left_serial: String::new(),
            right_serial: String::new(),
            left_selected: true,
            right_selected: false,
            phone_to_pc_audio: true,
            pc_to_phone_audio: false,
            always_verify: false,
            acoustic_pairing: false,
            clipboard_sync: true,
        }
    }
}

impl EdgeFlowConfig {
    pub fn config_path() -> PathBuf {
        let base = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        base.join("EdgeFlow").join("config.ini")
    }

    pub fn load() -> Self {
        let mut cfg = Self::default();
        let path = Self::config_path();
        let Ok(text) = fs::read_to_string(&path) else {
            return cfg;
        };
        let mut map = HashMap::new();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        if let Some(v) = map.get("left_serial") { cfg.left_serial = v.clone(); }
        if let Some(v) = map.get("right_serial") { cfg.right_serial = v.clone(); }
        if let Some(v) = map.get("left_selected") { cfg.left_selected = v == "true"; }
        if let Some(v) = map.get("right_selected") { cfg.right_selected = v == "true"; }
        if let Some(v) = map.get("phone_to_pc_audio") { cfg.phone_to_pc_audio = v == "true"; }
        if let Some(v) = map.get("pc_to_phone_audio") { cfg.pc_to_phone_audio = v == "true"; }
        if let Some(v) = map.get("always_verify") { cfg.always_verify = v == "true"; }
        if let Some(v) = map.get("acoustic_pairing") { cfg.acoustic_pairing = v == "true"; }
        if let Some(v) = map.get("clipboard_sync") { cfg.clipboard_sync = v == "true"; }
        if !cfg.left_selected && !cfg.right_selected {
            cfg.left_selected = true;
        }
        cfg
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "left_serial={}\nright_serial={}\nleft_selected={}\nright_selected={}\nphone_to_pc_audio={}\npc_to_phone_audio={}\nalways_verify={}\nacoustic_pairing={}\nclipboard_sync={}\n",
            self.left_serial,
            self.right_serial,
            self.left_selected,
            self.right_selected,
            self.phone_to_pc_audio,
            self.pc_to_phone_audio,
            self.always_verify,
            self.acoustic_pairing,
            self.clipboard_sync,
        );
        let _ = fs::write(path, body);
    }
}

/// Resolves the EdgeFlow workspace/installation root dynamically from the running executable path.
pub fn app_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        for _ in 0..4 {
            if cur.join("assets").exists() || cur.join("native").exists() || cur.join("android-agent").exists() {
                return cur;
            }
            if let Some(p) = cur.parent() {
                cur = p.to_path_buf();
            } else {
                break;
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn find_adb() -> String {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(sdk) = std::env::var(env_key) {
            candidates.push(PathBuf::from(sdk).join("platform-tools").join("adb.exe"));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("Android").join("Sdk").join("platform-tools").join("adb.exe"));
    }
    candidates.push(app_root().join("platform-tools").join("adb.exe"));

    for p in candidates {
        if p.exists() {
            return p.to_string_lossy().to_string();
        }
    }
    "adb.exe".to_string()
}

pub fn find_daemon_apk() -> PathBuf {
    let root = app_root();
    let candidates = [
        root.join("assets").join("edgeflow-agent.apk"),
        root.join("android-agent").join("app").join("build").join("outputs").join("apk").join("debug").join("app-debug.apk"),
    ];
    candidates.into_iter().find(|p| p.exists()).unwrap_or_else(|| root.join("edgeflow-agent.apk"))
}

pub fn find_vcam_dll() -> PathBuf {
    let root = app_root();
    let candidates = [
        root.join("edgeflow_vcam_x64.dll"),
        root.join("native").join("edgeflow-vcam-dshow").join("build").join("edgeflow_vcam_x64.dll"),
    ];
    candidates.into_iter().find(|p| p.exists()).unwrap_or_else(|| root.join("edgeflow_vcam_x64.dll"))
}

pub fn find_icon_path() -> PathBuf {
    let root = app_root();
    let candidates = [
        root.join("assets").join("edgeflow.ico"),
        root.join("edgeflow.ico"),
    ];
    candidates.into_iter().find(|p| p.exists()).unwrap_or_else(|| root.join("assets").join("edgeflow.ico"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dynamic_paths_resolve() {
        let root = app_root();
        assert!(!root.as_os_str().is_empty());
        assert!(!find_adb().is_empty());
    }
}
