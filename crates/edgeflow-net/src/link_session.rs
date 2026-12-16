//! EdgeLink v2 Reversed TCP (:27210) ChaCha20 Encrypted Session & Handshake.

use std::io::{Result, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use edgeflow_protocol::edgelink::{
    bytes_to_hex, derive_session_and_sas, extract_json_str, extract_json_u64, hex_to_key32,
    json_escape, read_encrypted_tcp_frame, write_encrypted_tcp_frame, x25519, EdgeLinkPeer,
    EdgeLinkVault,
};
use edgeflow_protocol::{
    read_tcp_frame, write_tcp_frame, TCP_AUTH_CHALLENGE, TCP_AUTH_HELLO, TCP_AUTH_OK,
    TCP_AUTH_SAS_CONFIRM,
};

pub const DIR_PC_TO_PHONE: u32 = 1;
pub const DIR_PHONE_TO_PC: u32 = 2;

#[derive(Debug, Clone)]
pub struct PhoneHelloInfo {
    pub device_id: String,
    pub name: String,
    pub pubkey_hex: String,
    pub hid_tier: String,
    pub width: i32,
    pub height: i32,
    pub nonce: String,
    pub sas_code: String,
    pub session_key: [u8; 32],
    pub already_trusted: bool,
}

pub struct EncryptedTcpWriter {
    stream: TcpStream,
    key: [u8; 32],
    counter: AtomicU64,
}

impl EncryptedTcpWriter {
    pub fn new(stream: TcpStream, key: [u8; 32]) -> Self {
        Self {
            stream,
            key,
            counter: AtomicU64::new(1),
        }
    }

    pub fn send(&mut self, msg_type: u8, payload: &[u8]) -> Result<()> {
        let ctr = self.counter.fetch_add(1, Ordering::Relaxed);
        write_encrypted_tcp_frame(&mut self.stream, &self.key, DIR_PC_TO_PHONE, ctr, msg_type, payload)?;
        self.stream.flush()
    }
}

pub struct EncryptedTcpReader {
    stream: TcpStream,
    key: [u8; 32],
}

impl EncryptedTcpReader {
    pub fn new(stream: TcpStream, key: [u8; 32]) -> Self {
        Self { stream, key }
    }

    pub fn recv(&mut self) -> Result<(u8, Vec<u8>)> {
        read_encrypted_tcp_frame(&mut self.stream, &self.key, DIR_PHONE_TO_PC)
    }
}

pub enum HandshakeOutcome {
    Authenticated {
        info: PhoneHelloInfo,
        writer: EncryptedTcpWriter,
        reader: EncryptedTcpReader,
    },
    NeedsSasConfirm {
        info: PhoneHelloInfo,
        stream: TcpStream,
    },
}

/// Connects to `addr` (`phone_ip:27210`) and performs EdgeLink v2 X25519 + ChaCha20 handshake.
pub fn connect_and_handshake(
    addr: SocketAddr,
    pc_name: &str,
    vault: &EdgeLinkVault,
) -> Result<HandshakeOutcome> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(1200))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2500)));

    let pc_nonce = format!(
        "{:016x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1)
    );
    let hello_json = format!(
        "{{\"pc_id\":\"{}\",\"pubkey\":\"{}\",\"nonce\":\"{}\"}}",
        json_escape(pc_name),
        vault.local_pubkey_hex,
        pc_nonce
    );
    write_tcp_frame(&mut stream, TCP_AUTH_HELLO, hello_json.as_bytes())?;
    stream.flush()?;

    let (msg_type, payload) = read_tcp_frame(&mut stream)?;
    if msg_type != TCP_AUTH_HELLO {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Expected TCP_AUTH_HELLO from phone",
        ));
    }
    let reply_str = String::from_utf8_lossy(&payload);
    let device_id = extract_json_str(&reply_str, "device_id")
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "Missing device_id"))?;
    let name = extract_json_str(&reply_str, "name").unwrap_or_else(|| device_id.clone());
    let phone_pub_hex = extract_json_str(&reply_str, "pubkey").unwrap_or_default();
    let hid_tier = extract_json_str(&reply_str, "hid_tier").unwrap_or_else(|| "L0".to_string());
    let width = extract_json_u64(&reply_str, "w").unwrap_or(1080) as i32;
    let height = extract_json_u64(&reply_str, "h").unwrap_or(2400) as i32;
    let phone_nonce = extract_json_str(&reply_str, "nonce").unwrap_or_default();

    let pc_sec = hex_to_key32(&vault.local_secret_hex).unwrap_or([1u8; 32]);
    let pc_pub = hex_to_key32(&vault.local_pubkey_hex).unwrap_or([0u8; 32]);
    let phone_pub = hex_to_key32(&phone_pub_hex).unwrap_or([9u8; 32]);
    let shared = x25519(&pc_sec, &phone_pub);
    let (derived_key, sas_code) = derive_session_and_sas(&shared, &pc_pub, &phone_pub);

    let trusted_key = vault
        .find_peer(&device_id)
        .and_then(|p| hex_to_key32(&p.shared_key_hex));

    if let Some(key) = trusted_key {
        // Attempt silent trusted challenge-response (zero SAS prompt)
        let chal_json = format!("{{\"nonce\":\"{}\"}}", json_escape(&phone_nonce));
        write_encrypted_tcp_frame(
            &mut stream,
            &key,
            DIR_PC_TO_PHONE,
            0,
            TCP_AUTH_CHALLENGE,
            chal_json.as_bytes(),
        )?;
        stream.flush()?;

        if let Ok((ack_type, _)) = read_encrypted_tcp_frame(&mut stream, &key, DIR_PHONE_TO_PC) {
            if ack_type == TCP_AUTH_OK {
                let _ = stream.set_read_timeout(None);
                let rx_stream = stream.try_clone()?;
                let info = PhoneHelloInfo {
                    device_id,
                    name,
                    pubkey_hex: phone_pub_hex,
                    hid_tier,
                    width,
                    height,
                    nonce: phone_nonce,
                    sas_code,
                    session_key: key,
                    already_trusted: true,
                };
                return Ok(HandshakeOutcome::Authenticated {
                    info,
                    writer: EncryptedTcpWriter::new(stream, key),
                    reader: EncryptedTcpReader::new(rx_stream, key),
                });
            }
        }
    }

    let info = PhoneHelloInfo {
        device_id,
        name,
        pubkey_hex: phone_pub_hex,
        hid_tier,
        width,
        height,
        nonce: phone_nonce,
        sas_code,
        session_key: derived_key,
        already_trusted: false,
    };
    Ok(HandshakeOutcome::NeedsSasConfirm { info, stream })
}

/// Completes 6-digit SAS pairing on a pending stream and persists the peer to `vault`.
pub fn confirm_sas_pairing(
    mut stream: TcpStream,
    info: &PhoneHelloInfo,
    ip_str: &str,
    vault: &mut EdgeLinkVault,
) -> Result<(EncryptedTcpWriter, EncryptedTcpReader)> {
    let confirm_json = format!(
        "{{\"nonce\":\"{}\",\"sas\":\"{}\"}}",
        json_escape(&info.nonce),
        info.sas_code
    );
    write_encrypted_tcp_frame(
        &mut stream,
        &info.session_key,
        DIR_PC_TO_PHONE,
        0,
        TCP_AUTH_SAS_CONFIRM,
        confirm_json.as_bytes(),
    )?;
    stream.flush()?;

    let (ack_type, _) = read_encrypted_tcp_frame(&mut stream, &info.session_key, DIR_PHONE_TO_PC)?;
    if ack_type != TCP_AUTH_OK {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Phone rejected SAS pairing",
        ));
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    vault.upsert_peer(EdgeLinkPeer {
        device_id: info.device_id.clone(),
        name: info.name.clone(),
        pubkey: info.pubkey_hex.clone(),
        shared_key_hex: bytes_to_hex(&info.session_key),
        last_known_ips: vec![ip_str.to_string()],
        pocketfs_port: 19600,
        edgeflow_ctrl_port: 27210,
        edgeflow_udp_port: 27212,
        hid_tier: info.hid_tier.clone(),
        last_seen_ms: now_ms,
    });
    vault.save();

    let _ = stream.set_read_timeout(None);
    let rx_stream = stream.try_clone()?;
    Ok((
        EncryptedTcpWriter::new(stream, info.session_key),
        EncryptedTcpReader::new(rx_stream, info.session_key),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use edgeflow_protocol::edgelink::x25519_public;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn test_sas_pairing_and_trusted_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let phone_sec = [0x33u8; 32];
        let phone_pub = x25519_public(&phone_sec);
        let phone_pub_hex = bytes_to_hex(&phone_pub);

        let srv = thread::spawn(move || {
            // Connection 1: SAS pairing
            let (mut s1, _) = listener.accept().unwrap();
            let (t1, p1) = read_tcp_frame(&mut s1).unwrap();
            assert_eq!(t1, TCP_AUTH_HELLO);
            let s1_str = String::from_utf8_lossy(&p1);
            let pc_pub_hex = extract_json_str(&s1_str, "pubkey").unwrap();
            let pc_pub = hex_to_key32(&pc_pub_hex).unwrap();
            let shared = x25519(&phone_sec, &pc_pub);
            let (key, sas) = derive_session_and_sas(&shared, &pc_pub, &phone_pub);

            let hello = format!(
                "{{\"device_id\":\"deadbeef00112233\",\"name\":\"TestPhone\",\"pubkey\":\"{}\",\"hid_tier\":\"L1\",\"w\":1080,\"h\":2400,\"nonce\":\"n1\"}}",
                phone_pub_hex
            );
            write_tcp_frame(&mut s1, TCP_AUTH_HELLO, hello.as_bytes()).unwrap();
            s1.flush().unwrap();

            let (ct, cp) = read_encrypted_tcp_frame(&mut s1, &key, DIR_PC_TO_PHONE).unwrap();
            assert_eq!(ct, TCP_AUTH_SAS_CONFIRM);
            assert!(String::from_utf8_lossy(&cp).contains(&sas));
            write_encrypted_tcp_frame(&mut s1, &key, DIR_PHONE_TO_PC, 0, TCP_AUTH_OK, b"{}").unwrap();
            s1.flush().unwrap();

            // Connection 2: Trusted silent reconnect
            let (mut s2, _) = listener.accept().unwrap();
            let _ = read_tcp_frame(&mut s2).unwrap();
            write_tcp_frame(&mut s2, TCP_AUTH_HELLO, hello.as_bytes()).unwrap();
            s2.flush().unwrap();
            let (ct2, _) = read_encrypted_tcp_frame(&mut s2, &key, DIR_PC_TO_PHONE).unwrap();
            assert_eq!(ct2, TCP_AUTH_CHALLENGE);
            write_encrypted_tcp_frame(&mut s2, &key, DIR_PHONE_TO_PC, 0, TCP_AUTH_OK, b"{}").unwrap();
            s2.flush().unwrap();
        });

        let mut vault = EdgeLinkVault::generate_with_keys();
        let tmp_path = std::env::temp_dir().join("edgeflow_test_peers.json");
        let _ = std::fs::remove_file(&tmp_path);

        // First connect -> NeedsSasConfirm
        match connect_and_handshake(addr, "TestPC", &vault).unwrap() {
            HandshakeOutcome::NeedsSasConfirm { info, stream } => {
                assert_eq!(info.device_id, "deadbeef00112233");
                let _ = confirm_sas_pairing(stream, &info, "127.0.0.1", &mut vault).unwrap();
                vault.save_to(&tmp_path);
            }
            _ => panic!("Expected SAS confirm on first pair"),
        }

        // Second connect -> Auto Authenticated
        let vault2 = EdgeLinkVault::load_from(&tmp_path);
        match connect_and_handshake(addr, "TestPC", &vault2).unwrap() {
            HandshakeOutcome::Authenticated { info, .. } => {
                assert!(info.already_trusted);
                assert_eq!(info.hid_tier, "L1");
            }
            _ => panic!("Expected silent trusted auth on second connect"),
        }
        let _ = std::fs::remove_file(&tmp_path);
        srv.join().unwrap();
    }
}
