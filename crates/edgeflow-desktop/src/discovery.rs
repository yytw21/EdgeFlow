//! Zero-config LAN/Hotspot UDP Auto-Discovery Beacon (UDP :27204).
//! Broadcasts PC host identity & ports every 2 seconds so Android phones automatically
//! discover the PC without manually entering an IP address.

use std::net::UdpSocket;
use std::thread;
use std::time::Duration;

pub const DISCOVERY_PORT: u16 = 27204;

pub fn spawn_lan_discovery_beacon() {
    thread::spawn(|| {
        let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "EdgeFlow-PC".to_string());
        let beacon = format!("EDGEFLOW_HOST|{}|27203|27200", pc_name);
        let payload = beacon.as_bytes();

        let sockets: Vec<UdpSocket> = ["192.168.137.1:0", "0.0.0.0:0"]
            .iter()
            .filter_map(|addr| {
                let s = UdpSocket::bind(addr).ok()?;
                let _ = s.set_broadcast(true);
                Some(s)
            })
            .collect();

        if sockets.is_empty() {
            return;
        }

        let targets = [
            format!("255.255.255.255:{}", DISCOVERY_PORT),
            format!("192.168.137.255:{}", DISCOVERY_PORT),
        ];

        loop {
            for s in &sockets {
                for t in &targets {
                    let _ = s.send_to(payload, t);
                }
            }
            thread::sleep(Duration::from_secs(2));
        }
    });
}
