//! EdgeLink v2 4-Channel Zero-ADB Discovery:
//! 1. Physical NIC enumeration via GetAdaptersAddresses + IP_UNICAST_IF broadcast (:27204)
//! 2. Pure-Rust mDNS (_edgelink._tcp.local., _adb-tls-pairing._tcp.local., _adb-tls-connect._tcp.local.)
//! 3. 0ms concurrent unicast probe of peers.json last_known_ips
//! 4. USB RNDIS tethering gateway & Windows Mobile Hotspot (192.168.137.x) detection

use std::collections::HashMap;
use std::ffi::c_void;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::time::{Duration, Instant};

use edgeflow_protocol::edgelink::{
    DiscoveryReply, EdgeLinkVault, EDGELINK_DISCOVERY_PORT, EDGELINK_DISCOVER_MAGIC,
};

use crate::bind_socket_unicast_if;

const AF_INET: u32 = 2;
const GAA_FLAG_INCLUDE_PREFIX: u32 = 0x0010;
const GAA_FLAG_INCLUDE_GATEWAYS: u32 = 0x0080;
const ERROR_BUFFER_OVERFLOW: u32 = 111;

#[repr(C)]
struct SocketAddress {
    lp_sockaddr: *const u8,
    i_sockaddr_length: i32,
}

#[repr(C)]
struct IpAdapterUnicastAddress {
    length: u32,
    flags: u32,
    next: *const IpAdapterUnicastAddress,
    address: SocketAddress,
    prefix_origin: u32,
    suffix_origin: u32,
    dad_state: u32,
    valid_lifetime: u32,
    preferred_lifetime: u32,
    lease_lifetime: u32,
    on_link_prefix_length: u8,
}

#[repr(C)]
struct IpAdapterGatewayAddress {
    length: u32,
    reserved: u32,
    next: *const IpAdapterGatewayAddress,
    address: SocketAddress,
}

#[repr(C)]
struct IpAdapterAddresses {
    length: u32,
    if_index: u32,
    next: *const IpAdapterAddresses,
    adapter_name: *const i8,
    first_unicast_address: *const IpAdapterUnicastAddress,
    first_anycast_address: *const c_void,
    first_multicast_address: *const c_void,
    first_dns_server_address: *const c_void,
    dns_suffix: *const u16,
    description: *const u16,
    friendly_name: *const u16,
    physical_address: [u8; 8],
    physical_address_length: u32,
    flags: u32,
    mtu: u32,
    if_type: u32,
    oper_status: u32,
    ipv6_if_index: u32,
    zone_indices: [u32; 16],
    first_prefix: *const c_void,
    transmit_link_speed: u64,
    receive_link_speed: u64,
    first_wins_server_address: *const c_void,
    first_gateway_address: *const IpAdapterGatewayAddress,
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetAdaptersAddresses(
        family: u32,
        flags: u32,
        reserved: *mut c_void,
        adapter_addresses: *mut u8,
        size_pointer: *mut u32,
    ) -> u32;
}

#[derive(Debug, Clone)]
pub struct NicInterface {
    pub if_index: u32,
    pub ip: Ipv4Addr,
    pub prefix_len: u8,
    pub broadcast: Ipv4Addr,
    pub gateway: Option<Ipv4Addr>,
    pub friendly_name: String,
    pub is_usb_rndis: bool,
    pub is_hotspot: bool,
}

#[derive(Debug, Clone)]
pub struct DiscoveredPeer {
    pub ip: Ipv4Addr,
    pub reply: DiscoveryReply,
}

#[derive(Debug, Clone)]
pub struct AdbMdnsService {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub instance: String,
    pub is_pairing: bool,
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 && len < 512 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

unsafe fn sockaddr_to_ipv4(sa: &SocketAddress) -> Option<Ipv4Addr> {
    if sa.lp_sockaddr.is_null() || sa.i_sockaddr_length < 8 {
        return None;
    }
    let family = u16::from_ne_bytes([*sa.lp_sockaddr, *sa.lp_sockaddr.add(1)]);
    if family != 2 {
        return None;
    }
    Some(Ipv4Addr::new(
        *sa.lp_sockaddr.add(4),
        *sa.lp_sockaddr.add(5),
        *sa.lp_sockaddr.add(6),
        *sa.lp_sockaddr.add(7),
    ))
}

/// Enumerates all active non-VPN physical/hotspot/USB-tethering IPv4 interfaces on Windows.
pub fn enumerate_physical_nics() -> Vec<NicInterface> {
    let mut size: u32 = 32 * 1024;
    let mut buf = vec![0u8; size as usize];
    let flags = GAA_FLAG_INCLUDE_PREFIX | GAA_FLAG_INCLUDE_GATEWAYS;
    let mut rc = unsafe {
        GetAdaptersAddresses(AF_INET, flags, std::ptr::null_mut(), buf.as_mut_ptr(), &mut size)
    };
    if rc == ERROR_BUFFER_OVERFLOW {
        buf.resize(size as usize, 0);
        rc = unsafe {
            GetAdaptersAddresses(AF_INET, flags, std::ptr::null_mut(), buf.as_mut_ptr(), &mut size)
        };
    }
    if rc != 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut cur = buf.as_ptr() as *const IpAdapterAddresses;
    while !cur.is_null() {
        let a = unsafe { &*cur };
        // OperStatus == 1 (IfOperStatusUp), IfType != 24 (loopback), IfType != 131 (tunnel/VPN)
        if a.oper_status == 1 && a.if_type != 24 && a.if_type != 131 {
            let friendly = unsafe { wide_ptr_to_string(a.friendly_name) };
            let desc = unsafe { wide_ptr_to_string(a.description) };
            let combined_lower = format!("{} {}", friendly, desc).to_ascii_lowercase();
            let is_vpn = combined_lower.contains("clash")
                || combined_lower.contains("wintun")
                || combined_lower.contains("wireguard")
                || combined_lower.contains("openvpn")
                || combined_lower.contains("tailscale")
                || combined_lower.contains("zerotier")
                || combined_lower.contains("hyper-v")
                || combined_lower.contains("wsl");

            if !is_vpn {
                let is_usb_rndis = combined_lower.contains("rndis")
                    || combined_lower.contains("remote ndis")
                    || combined_lower.contains("usb");

                let mut gw = None;
                let mut gp = a.first_gateway_address;
                while !gp.is_null() {
                    let g = unsafe { &*gp };
                    if let Some(ip) = unsafe { sockaddr_to_ipv4(&g.address) } {
                        if !ip.is_unspecified() {
                            gw = Some(ip);
                            break;
                        }
                    }
                    gp = g.next;
                }

                let mut up = a.first_unicast_address;
                while !up.is_null() {
                    let u = unsafe { &*up };
                    if let Some(ip) = unsafe { sockaddr_to_ipv4(&u.address) } {
                        if !ip.is_loopback() && !ip.is_link_local() {
                            let prefix = u.on_link_prefix_length.min(32);
                            let mask: u32 = if prefix == 0 {
                                0
                            } else {
                                !0u32 << (32 - prefix)
                            };
                            let ip_u32 = u32::from(ip);
                            let bcast = Ipv4Addr::from(ip_u32 | !mask);
                            let is_hotspot = ip.octets()[0] == 192
                                && ip.octets()[1] == 168
                                && ip.octets()[2] == 137;
                            out.push(NicInterface {
                                if_index: a.if_index,
                                ip,
                                prefix_len: prefix,
                                broadcast: bcast,
                                gateway: gw,
                                friendly_name: friendly.clone(),
                                is_usb_rndis,
                                is_hotspot,
                            });
                        }
                    }
                    up = u.next;
                }
            }
        }
        cur = a.next;
    }
    out
}

/// Runs a fast 4-channel EdgeLink v2 discovery sweep (~550ms window) and returns all responding peers.
pub fn discover_edgelink_peers(vault: &EdgeLinkVault, timeout: Duration) -> Vec<DiscoveredPeer> {
    let nics = enumerate_physical_nics();
    let mut sockets: Vec<UdpSocket> = Vec::new();

    for nic in &nics {
        if let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(nic.ip, 0)) {
            let _ = sock.set_broadcast(true);
            let _ = sock.set_nonblocking(true);
            bind_socket_unicast_if(sock.as_raw_socket() as usize, nic.if_index);

            // Channel 1: Subnet broadcast + global broadcast
            let _ = sock.send_to(
                EDGELINK_DISCOVER_MAGIC,
                SocketAddrV4::new(nic.broadcast, EDGELINK_DISCOVERY_PORT),
            );
            let _ = sock.send_to(
                EDGELINK_DISCOVER_MAGIC,
                SocketAddrV4::new(Ipv4Addr::BROADCAST, EDGELINK_DISCOVERY_PORT),
            );

            // Channel 4: USB RNDIS gateway probe
            if nic.is_usb_rndis {
                if let Some(gw) = nic.gateway {
                    let _ = sock.send_to(
                        EDGELINK_DISCOVER_MAGIC,
                        SocketAddrV4::new(gw, EDGELINK_DISCOVERY_PORT),
                    );
                }
            }
            sockets.push(sock);
        }
    }

    // Channel 3: 0ms concurrent unicast probe of peers.json last_known_ips
    if let Ok(uni_sock) = UdpSocket::bind("0.0.0.0:0") {
        let _ = uni_sock.set_nonblocking(true);
        for peer in &vault.peers {
            for ip_str in &peer.last_known_ips {
                if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                    let _ = uni_sock.send_to(
                        EDGELINK_DISCOVER_MAGIC,
                        SocketAddrV4::new(ip, EDGELINK_DISCOVERY_PORT),
                    );
                }
            }
        }
        sockets.push(uni_sock);
    }

    let mut found: HashMap<String, DiscoveredPeer> = HashMap::new();
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        let mut any_rx = false;
        for sock in &sockets {
            while let Ok((n, from)) = sock.recv_from(&mut buf) {
                any_rx = true;
                if let SocketAddr::V4(v4) = from {
                    if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                        if let Some(reply) = DiscoveryReply::from_json(text) {
                            found.insert(
                                reply.device_id.clone(),
                                DiscoveredPeer {
                                    ip: *v4.ip(),
                                    reply,
                                },
                            );
                        }
                    }
                }
            }
        }
        if !any_rx {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    found.into_values().collect()
}

/// Sends a single mDNS PTR query for `service_type` (e.g. `_edgelink._tcp.local`) and collects
/// any responding IPv4 A + SRV records within `timeout`.
pub fn query_mdns_service(service_type: &str, timeout: Duration) -> Vec<AdbMdnsService> {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    let _ = sock.set_nonblocking(true);
    let pkt = build_mdns_ptr_query(service_type);
    let _ = sock.send_to(&pkt, "224.0.0.251:5353");

    let mut results = Vec::new();
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + timeout;
    let is_pairing = service_type.contains("_adb-tls-pairing");

    while Instant::now() < deadline {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if let SocketAddr::V4(v4) = from {
                if let Some((inst, port)) = parse_mdns_srv_port(&buf[..n]) {
                    results.push(AdbMdnsService {
                        ip: *v4.ip(),
                        port,
                        instance: inst,
                        is_pairing,
                    });
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    results
}

fn build_mdns_ptr_query(name: &str) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(64);
    // Transaction ID=0, Flags=0, QDCOUNT=1, ANCOUNT=0, NSCOUNT=0, ARCOUNT=0
    pkt.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.trim_end_matches('.').split('.') {
        let b = label.as_bytes();
        pkt.push(b.len() as u8);
        pkt.extend_from_slice(b);
    }
    pkt.push(0);
    // QTYPE = PTR (12), QCLASS = IN (1)
    pkt.extend_from_slice(&[0, 12, 0, 1]);
    pkt
}

fn parse_mdns_srv_port(pkt: &[u8]) -> Option<(String, u16)> {
    if pkt.len() < 12 {
        return None;
    }
    let qd = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let an = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let ns = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
    let ar = u16::from_be_bytes([pkt[10], pkt[11]]) as usize;

    let mut off = 12usize;
    for _ in 0..qd {
        off = skip_dns_name(pkt, off)?;
        off = off.checked_add(4)?;
    }
    for _ in 0..(an + ns + ar) {
        let (name, next_off) = read_dns_name(pkt, off)?;
        off = next_off;
        if off + 10 > pkt.len() {
            break;
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rdlen = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        if off + rdlen > pkt.len() {
            break;
        }
        // SRV record (type 33): [priority:2][weight:2][port:2][target...]
        if rtype == 33 && rdlen >= 6 {
            let port = u16::from_be_bytes([pkt[off + 4], pkt[off + 5]]);
            return Some((name, port));
        }
        off += rdlen;
    }
    None
}

fn skip_dns_name(pkt: &[u8], mut off: usize) -> Option<usize> {
    while off < pkt.len() {
        let len = pkt[off];
        if len == 0 {
            return Some(off + 1);
        }
        if (len & 0xC0) == 0xC0 {
            return Some(off + 2);
        }
        off += 1 + (len as usize);
    }
    None
}

fn read_dns_name(pkt: &[u8], mut off: usize) -> Option<(String, usize)> {
    let mut parts = Vec::new();
    let mut end_off = None;
    let mut hops = 0;
    while off < pkt.len() && hops < 16 {
        hops += 1;
        let len = pkt[off];
        if len == 0 {
            if end_off.is_none() {
                end_off = Some(off + 1);
            }
            return Some((parts.join("."), end_off.unwrap()));
        }
        if (len & 0xC0) == 0xC0 {
            if off + 1 >= pkt.len() {
                return None;
            }
            if end_off.is_none() {
                end_off = Some(off + 2);
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (pkt[off + 1] as usize);
            off = ptr;
            continue;
        }
        off += 1;
        if off + (len as usize) > pkt.len() {
            return None;
        }
        parts.push(String::from_utf8_lossy(&pkt[off..off + (len as usize)]).to_string());
        off += len as usize;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_enumerate_nics_and_mdns_query_build() {
        let nics = enumerate_physical_nics();
        assert!(!nics.is_empty());
        let q = build_mdns_ptr_query("_edgelink._tcp.local");
        assert!(q.len() > 20);
        // Header QDCOUNT = 1
        assert_eq!(q[5], 1);
    }
}
