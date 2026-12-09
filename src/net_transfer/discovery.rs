//! Resilient LAN Discovery & Dynamic Port Allocation (`src/net_transfer/discovery.rs`).
//!
//! Implements:
//! - Dynamic TCP port binding starting at `53318` with automatic increment (`53318..=53350`) on `AddrInUse`.
//! - Strict Virtual Adapter filtering via Win32 `GetAdaptersAddresses`, excluding loopback, disconnected,
//!   APIPA link-local, and virtual adapters (VMware, VirtualBox, Hyper-V, WSL, VPN, TAP/TUN, vEthernet).
//! - UDP Multicast discovery on `224.0.0.167:53318` with `SO_REUSEADDR`.
//! - Manual `IP:Port` endpoint parser for restricted/AP-isolated networks.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, UdpSocket};
use std::time::Duration;
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetAdaptersAddresses, GetIpForwardTable2, GAA_FLAG_SKIP_ANYCAST,
    GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
    IP_ADAPTER_ADDRESSES_LH, MIB_IPFORWARD_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    bind, closesocket, htons, inet_addr, setsockopt, socket, WSAGetLastError, AF_INET, IN_ADDR,
    IPPROTO_IP, IPPROTO_UDP, IP_ADD_MEMBERSHIP, IP_MREQ, IP_MULTICAST_IF, IP_MULTICAST_LOOP,
    IP_MULTICAST_TTL, SOCKADDR, SOCKADDR_IN, SOCKET, SOCK_DGRAM, SOL_SOCKET, SO_BROADCAST,
    SO_REUSEADDR,
};

/// Default TCP & UDP discovery port (`53318`).
pub const DEFAULT_LAN_PORT: u16 = 53318;
/// Highest fallback TCP port (`53350`).
pub const MAX_LAN_PORT: u16 = 53350;
/// Multicast group address (`224.0.0.167`) used for LAN peer announcements.
pub const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);

/// Discovered LAN peer running SuperCopy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub instance_id: String,
    pub hostname: String,
    pub ip: Ipv4Addr,
    pub tcp_port: u16,
    pub last_seen_ms: u64,
    /// Advertised transport mode (`"tcp"`, `"udp"`, `"auto"`, or `""` for legacy peers).
    pub transport_mode: String,
}

/// Active physical IPv4 interface with its subnet prefix length and directed broadcast address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalIpv4Interface {
    pub ip: Ipv4Addr,
    pub prefix_len: u8,
    pub broadcast: Ipv4Addr,
}

/// Computes the IPv4 directed subnet broadcast address for `ip` and `prefix_len`.
pub fn compute_subnet_broadcast(ip: Ipv4Addr, prefix_len: u8) -> Ipv4Addr {
    if prefix_len == 0 {
        return Ipv4Addr::BROADCAST;
    }
    if prefix_len >= 32 {
        return ip;
    }
    let ip_u32 = u32::from(ip);
    let mask = !0u32 << (32 - prefix_len);
    Ipv4Addr::from(ip_u32 | !mask)
}

/// Attempts to bind a TCP listener starting at `start_port` (`53318`) up to `max_port` (`53350`).
pub fn bind_dynamic_tcp_listener_range(
    start_port: u16,
    max_port: u16,
) -> Result<(TcpListener, u16), String> {
    bind_dynamic_tcp_listener_range_excluding(start_port, max_port, None)
}

/// Like [`bind_dynamic_tcp_listener_range`], but never binds `exclude` (the reserved share-code
/// port), so the LAN listener cannot steal the port the fixed WAN share session needs.
pub fn bind_dynamic_tcp_listener_range_excluding(
    start_port: u16,
    max_port: u16,
    exclude: Option<u16>,
) -> Result<(TcpListener, u16), String> {
    let mut last_err = String::new();
    for port in start_port..=max_port {
        if Some(port) == exclude {
            continue;
        }
        let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
        match TcpListener::bind(addr) {
            Ok(listener) => return Ok((listener, port)),
            Err(e) => {
                last_err = format!("port {port}: {e}");
            }
        }
    }
    Err(format!(
        "Unable to bind TCP listener in range {start_port}..={max_port} ({last_err})"
    ))
}

/// Binds the P2P TCP listener on the first available port in `53318..=53350`.
pub fn bind_dynamic_tcp_listener() -> Result<(TcpListener, u16), String> {
    bind_dynamic_tcp_listener_range(DEFAULT_LAN_PORT, MAX_LAN_PORT)
}

/// Binds a UDP socket on the first available port in `start_port..=max_port`.
///
/// WAN share-code sessions use this range because the Windows Defender Firewall rules SuperCopy
/// installs cover `53318-53350` (see `net_transfer::firewall::add_port_range_rules`); a port
/// outside that range is silently blocked for inbound traffic.
pub fn bind_dynamic_udp_listener_range(
    start_port: u16,
    max_port: u16,
) -> Result<(UdpSocket, u16), String> {
    let mut last_err = String::new();
    for port in start_port..=max_port {
        match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)) {
            Ok(socket) => return Ok((socket, port)),
            Err(e) => {
                last_err = format!("port {port}: {e}");
            }
        }
    }
    Err(format!(
        "Unable to bind UDP socket in range {start_port}..={max_port} ({last_err})"
    ))
}

/// Returns `true` if the adapter friendly name or description matches known virtual/tunnel/VPN adapters.
pub fn is_virtual_adapter_name(name_or_desc: &str) -> bool {
    let lower = name_or_desc.to_ascii_lowercase();
    const VIRTUAL_KEYWORDS: &[&str] = &[
        "vmware",
        "virtualbox",
        "vbox",
        "hyper-v",
        "vethernet",
        "wsl",
        "loopback",
        "tap-",
        "tap-windows",
        "tun",
        "tailscale",
        "zerotier",
        "wireguard",
        "hamachi",
        "radmin",
        "npcap",
        "bluetooth",
        "docker",
        "teredo",
        "isatap",
        "vpn",
        "pseudo",
        "miniport",
        "fortinet",
        "cisco anyconnect",
        "pangp",
    ];
    VIRTUAL_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

unsafe fn pwstr_to_string(ptr: windows::core::PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.0.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr.0, len);
    String::from_utf16_lossy(slice)
}

/// Enumerates active physical Wi-Fi and Ethernet IPv4 interfaces with subnet broadcast addresses
/// via Win32 `GetAdaptersAddresses`, strictly excluding loopback, disconnected, link-local, and
/// virtual adapters.
pub fn enumerate_physical_ipv4_interfaces() -> Vec<PhysicalIpv4Interface> {
    enumerate_ipv4_interfaces_with_mode(false)
}

/// Enumerates active IPv4 interfaces for LAN discovery.
///
/// `include_virtual` also returns VMware/VirtualBox/Hyper-V/vEthernet/WSL/VPN adapters. A VM guest
/// whose only NIC is a virtual adapter would otherwise have no address at all (the UI then showed
/// `127.0.0.1`/no NIC and peers could never be discovered), so callers fall back to this mode when
/// the strict list is empty.
pub fn enumerate_ipv4_interfaces_with_mode(include_virtual: bool) -> Vec<PhysicalIpv4Interface> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 32_768;
    let mut buffer = vec![0u8; buf_len as usize];

    unsafe {
        let first_try = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if first_try == 111 {
            // ERROR_BUFFER_OVERFLOW
            buffer.resize(buf_len as usize, 0);
            let second_try = GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            );
            if second_try != 0 {
                return Vec::new();
            }
        } else if first_try != 0 {
            return Vec::new();
        }

        let mut results: Vec<PhysicalIpv4Interface> = Vec::new();
        let mut curr = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !curr.is_null() {
            let adapter = &*curr;
            let if_type = adapter.IfType;
            let is_physical_media =
                if_type == IF_TYPE_ETHERNET_CSMACD || if_type == IF_TYPE_IEEE80211;
            let is_up = adapter.OperStatus == IfOperStatusUp;
            let friendly = pwstr_to_string(adapter.FriendlyName);
            let desc = pwstr_to_string(adapter.Description);
            let allowed = if include_virtual {
                // Any up adapter with a usable unicast IPv4 address (VM bridged/NAT, VPN, …).
                is_up
            } else {
                is_physical_media
                    && is_up
                    && !is_virtual_adapter_name(&friendly)
                    && !is_virtual_adapter_name(&desc)
            };

            if allowed {
                let mut unicast = adapter.FirstUnicastAddress;
                while !unicast.is_null() {
                    let ua = &*unicast;
                    let sa = ua.Address.lpSockaddr;
                    if !sa.is_null() && (*sa).sa_family == AF_INET {
                        let sin = &*(sa as *const SOCKADDR_IN);
                        let octets = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                        let ip = Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]);
                        if !ip.is_loopback()
                            && !ip.is_unspecified()
                            && !ip.is_link_local()
                            && !ip.is_multicast()
                            && !results.iter().any(|r| r.ip == ip)
                        {
                            let prefix_len = if ua.OnLinkPrefixLength == 0 || ua.OnLinkPrefixLength > 32 {
                                24
                            } else {
                                ua.OnLinkPrefixLength
                            };
                            results.push(PhysicalIpv4Interface {
                                ip,
                                prefix_len,
                                broadcast: compute_subnet_broadcast(ip, prefix_len),
                            });
                        }
                    }
                    unicast = ua.Next;
                }
            }
            curr = adapter.Next;
        }
        results
    }
}

/// Address list for [`enumerate_ipv4_interfaces_with_mode`].
pub fn enumerate_ipv4_addresses_with_mode(include_virtual: bool) -> Vec<Ipv4Addr> {
    enumerate_ipv4_interfaces_with_mode(include_virtual)
        .into_iter()
        .map(|iface| iface.ip)
        .collect()
}

/// Enumerates physical active Wi-Fi and Ethernet IPv4 addresses via Win32 `GetAdaptersAddresses`,
/// strictly excluding loopback, disconnected, link-local, and virtual adapters.
pub fn enumerate_physical_ipv4_addresses() -> Vec<Ipv4Addr> {
    enumerate_physical_ipv4_interfaces()
        .into_iter()
        .map(|iface| iface.ip)
        .collect()
}

/// Enumerates **all** active unicast IPv4 addresses on this machine (physical, virtual/VPN,
/// loopback) for strict self-machine filtering in LAN discovery so secondary SuperCopy instances
/// on the same computer never appear as remote LAN devices.
pub fn enumerate_all_local_ipv4_addresses() -> Vec<Ipv4Addr> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 32_768;
    let mut buffer = vec![0u8; buf_len as usize];
    let mut results = vec![Ipv4Addr::LOCALHOST];

    unsafe {
        let first_try = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if first_try == 111 {
            buffer.resize(buf_len as usize, 0);
            if GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            ) != 0
            {
                return results;
            }
        } else if first_try != 0 {
            return results;
        }

        let mut curr = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !curr.is_null() {
            let adapter = &*curr;
            if adapter.OperStatus == IfOperStatusUp {
                let mut unicast = adapter.FirstUnicastAddress;
                while !unicast.is_null() {
                    let ua = &*unicast;
                    let sa = ua.Address.lpSockaddr;
                    if !sa.is_null() && (*sa).sa_family == AF_INET {
                        let sin = &*(sa as *const SOCKADDR_IN);
                        let octets = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                        let ip = Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]);
                        if !ip.is_unspecified() && !ip.is_multicast() && !results.contains(&ip) {
                            results.push(ip);
                        }
                    }
                    unicast = ua.Next;
                }
            }
            curr = adapter.Next;
        }
    }
    results
}

/// Deduplicated LAN peer table that:
/// 1. Filters out every beacon belonging to this machine (matching `self_instance_id`, loopback,
///    or any local interface IPv4 — preventing multiple SuperCopy windows on the same PC from
///    discovering each other).
/// 2. Collapses multiple SuperCopy instances running on the same remote host (`Ipv4Addr`) into a
///    single visible device entry, deterministically preferring the lowest active `tcp_port`
///    (e.g. `53318`) with automatic failover if that primary instance closes and expires.
#[derive(Debug, Default)]
pub struct PeerTable {
    by_host: HashMap<Ipv4Addr, HashMap<u16, DiscoveredPeer>>,
    last_snapshot: Vec<DiscoveredPeer>,
}

impl PeerTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or refreshes a discovered beacon if it is not from this local machine.
    /// Returns `Some(updated_list)` when the visible deduplicated peer list changed.
    pub fn record_beacon(
        &mut self,
        peer: DiscoveredPeer,
        packet_src_ip: Option<Ipv4Addr>,
        self_instance_id: &str,
        local_ips: &[Ipv4Addr],
    ) -> Option<Vec<DiscoveredPeer>> {
        if peer.instance_id == self_instance_id || peer.ip.is_loopback() {
            return None;
        }
        if local_ips.contains(&peer.ip) {
            return None;
        }
        if let Some(src_ip) = packet_src_ip {
            if src_ip.is_loopback() || local_ips.contains(&src_ip) {
                return None;
            }
        }
        self.by_host
            .entry(peer.ip)
            .or_default()
            .insert(peer.tcp_port, peer);
        self.snapshot_if_changed()
    }

    /// Removes any endpoints not seen within `ttl_ms` (and purges any hosts matching `local_ips`
    /// if the machine's IP changed). Returns `Some(updated_list)` if the visible list changed.
    pub fn prune(
        &mut self,
        now_ms: u64,
        ttl_ms: u64,
        local_ips: &[Ipv4Addr],
    ) -> Option<Vec<DiscoveredPeer>> {
        self.by_host.retain(|ip, ports| {
            if ip.is_loopback() || local_ips.contains(ip) {
                return false;
            }
            ports.retain(|_, p| now_ms.saturating_sub(p.last_seen_ms) <= ttl_ms);
            !ports.is_empty()
        });
        self.snapshot_if_changed()
    }

    /// Projects the deduplicated peer list: at most one entry per `Ipv4Addr` (lowest active port),
    /// sorted by `(hostname, ip)`.
    pub fn deduplicated(&self) -> Vec<DiscoveredPeer> {
        let mut list: Vec<DiscoveredPeer> = self
            .by_host
            .values()
            .filter_map(|ports| {
                ports
                    .iter()
                    .min_by_key(|(port, _)| **port)
                    .map(|(_, peer)| peer.clone())
            })
            .collect();
        list.sort_by(|a, b| a.hostname.cmp(&b.hostname).then_with(|| a.ip.cmp(&b.ip)));
        list
    }

    fn snapshot_if_changed(&mut self) -> Option<Vec<DiscoveredPeer>> {
        let next = self.deduplicated();
        let changed = next.len() != self.last_snapshot.len()
            || next.iter().zip(self.last_snapshot.iter()).any(|(a, b)| {
                a.ip != b.ip
                    || a.tcp_port != b.tcp_port
                    || a.hostname != b.hostname
                    || a.transport_mode != b.transport_mode
            });
        if changed {
            self.last_snapshot = next.clone();
            Some(next)
        } else {
            None
        }
    }
}

/// Classifies an IPv4 address for Serverless Share Code endpoint prioritization:
/// - Tier 1 (priority 1): Virtual VPN meshes (`26.0.0.0/8` Radmin, `25.0.0.0/8` Hamachi,
///   `100.64.0.0/10` Tailscale / ZeroTier CGNAT).
/// - Tier 2 (priority 2): Physical LAN RFC1918 (`192.168.0.0/16`, `10.0.0.0/8`, `172.16.0.0/12`),
///   strictly excluding virtual bridge subnets (`192.168.56.0/24` VirtualBox, `172.17.0.0/16` Docker).
/// - Returns `None` for loopback, link-local, multicast, unspecified, or excluded bridge subnets.
pub fn classify_share_code_ipv4(ip: Ipv4Addr) -> Option<u8> {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
        return None;
    }
    let [a, b, c, _d] = ip.octets();
    // Exclude known local virtual bridge subnets (VirtualBox Host-Only, Docker default bridge)
    if (a == 192 && b == 168 && c == 56) || (a == 172 && b == 17) {
        return None;
    }
    // Tier 1: VPN / Virtual Mesh (Radmin 26/8, Hamachi 25/8, Tailscale/ZeroTier CGNAT 100.64/10)
    if a == 26 || a == 25 || (a == 100 && (64..=127).contains(&b)) {
        return Some(1);
    }
    // Tier 2: Physical LAN RFC1918
    if (a == 192 && b == 168) || a == 10 || (a == 172 && (16..=31).contains(&b)) {
        return Some(2);
    }
    None
}

/// Returns `true` when `ip` is a carrier-grade NAT address (`100.64.0.0/10`, RFC 6598).
pub fn is_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _c, _d] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

/// Returns `true` only for a globally routable IPv4 address.
///
/// Loopback, link-local, multicast, unspecified, RFC1918 private blocks (including the
/// `172.17.0.0/16` Docker bridge) and CGNAT are all treated as *not* public, so a WAN share code
/// never pretends a private endpoint can be reached from the internet.
pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
        return false;
    }
    if ip.is_broadcast() || ip.is_documentation() {
        return false;
    }
    if is_cgnat_ipv4(ip) {
        return false;
    }
    let [a, b, _c, _d] = ip.octets();
    !((a == 10)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && _c == 0)
        || (a == 169 && b == 254)
        || a >= 224)
}

/// Pure sorting/filtering helper that takes candidate IPv4 addresses plus an optional public IP hook,
/// returning up to 3 prioritized unique IPv4 endpoints (`VPN > Physical LAN > Public IP`).
pub fn prioritize_share_code_ipv4s(
    candidates: &[Ipv4Addr],
    public_ip: Option<Ipv4Addr>,
) -> Vec<Ipv4Addr> {
    let mut tier1 = Vec::new();
    let mut tier2 = Vec::new();
    for &ip in candidates {
        match classify_share_code_ipv4(ip) {
            Some(1) if !tier1.contains(&ip) => tier1.push(ip),
            Some(2) if !tier2.contains(&ip) => tier2.push(ip),
            _ => {}
        }
    }
    let mut out = Vec::with_capacity(3);
    for ip in tier1.into_iter().chain(tier2.into_iter()) {
        if out.len() >= 3 {
            break;
        }
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    if out.len() < 3 {
        if let Some(pub_ip) = public_ip {
            if !pub_ip.is_loopback()
                && !pub_ip.is_unspecified()
                && !pub_ip.is_link_local()
                && !pub_ip.is_multicast()
                && !out.contains(&pub_ip)
            {
                out.push(pub_ip);
            }
        }
    }
    out
}

/// Scans all active UP IPv4 interfaces on Windows via `GetAdaptersAddresses` and returns the
/// top 1..=3 prioritized Share Code endpoints:
/// 1. Virtual Network / VPN (`26.0.0.0/8` Radmin, `25.0.0.0/8` Hamachi, `100.64.0.0/10` Tailscale/ZeroTier)
/// 2. Physical LAN (`192.168.0.0/16`, `10.0.0.0/8`, `172.16.0.0/12`, excluding `192.168.56.0/24` & `172.17.0.0/16`)
/// 3. Optional public IP provided via `public_ip_hook`.
pub fn scan_share_code_ipv4_endpoints(public_ip_hook: Option<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 32_768;
    let mut buffer = vec![0u8; buf_len as usize];
    let mut raw_ips = Vec::new();

    unsafe {
        let first_try = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if first_try == 111 {
            buffer.resize(buf_len as usize, 0);
            if GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            ) != 0
            {
                return prioritize_share_code_ipv4s(&[], public_ip_hook);
            }
        } else if first_try != 0 {
            return prioritize_share_code_ipv4s(&[], public_ip_hook);
        }

        let mut curr = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !curr.is_null() {
            let adapter = &*curr;
            if adapter.OperStatus == IfOperStatusUp {
                let friendly = pwstr_to_string(adapter.FriendlyName).to_ascii_lowercase();
                let desc = pwstr_to_string(adapter.Description).to_ascii_lowercase();
                let is_local_hypervisor_bridge = friendly.contains("virtualbox")
                    || desc.contains("virtualbox")
                    || friendly.contains("vmware")
                    || desc.contains("vmware")
                    || friendly.contains("docker")
                    || desc.contains("docker")
                    || friendly.contains("vethernet (wsl")
                    || desc.contains("hyper-v virtual ethernet");
                if !is_local_hypervisor_bridge {
                    let mut unicast = adapter.FirstUnicastAddress;
                    while !unicast.is_null() {
                        let ua = &*unicast;
                        let sa = ua.Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let octets = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                            raw_ips.push(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]));
                        }
                        unicast = ua.Next;
                    }
                }
            }
            curr = adapter.Next;
        }
    }

    for ip in enumerate_overlay_ipv4_addresses() {
        if !raw_ips.contains(&ip) {
            raw_ips.push(ip);
        }
    }
    prioritize_share_code_ipv4s(&raw_ips, public_ip_hook)
}

/// Enumerates overlay/VPN mesh IPv4 addresses (`100.64.0.0/10` Tailscale/ZeroTier, `26/8` Radmin,
/// `25/8` Hamachi) across **every** adapter, ignoring `IfType`, `OperStatus` and adapter names.
///
/// The physical-adapter scan deliberately drops virtual adapters, and Tailscale's WinTun adapter
/// can report a type/status that makes it invisible to that scan. The address range is the
/// authoritative signal that a Tailnet peer can reach us, so this second pass keeps it even while
/// Hyper-V/WSL/VMware bridges stay excluded (their addresses are not overlay ranges).
pub fn enumerate_overlay_ipv4_addresses() -> Vec<Ipv4Addr> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 32_768;
    let mut buffer = vec![0u8; buf_len as usize];
    let mut out: Vec<Ipv4Addr> = Vec::new();

    unsafe {
        let mut rc = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if rc == 111 {
            buffer.resize(buf_len as usize, 0);
            rc = GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            );
        }
        if rc != 0 {
            return out;
        }

        let mut curr = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !curr.is_null() {
            let adapter = &*curr;
            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let ua = &*unicast;
                let sa = ua.Address.lpSockaddr;
                if !sa.is_null() && (*sa).sa_family == AF_INET {
                    let sin = &*(sa as *const SOCKADDR_IN);
                    let octets = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                    let ip = Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]);
                    if classify_share_code_ipv4(ip) == Some(1) && !out.contains(&ip) {
                        out.push(ip);
                    }
                }
                unicast = ua.Next;
            }
            curr = adapter.Next;
        }
    }
    out
}

/// Parses a manual `IP` or `IP:Port` string into a [`SocketAddrV4`].
pub fn parse_manual_peer_endpoint(input: &str, default_port: u16) -> Result<SocketAddrV4, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("請輸入對端 IP:Port 位址".to_string());
    }
    if let Some((ip_part, port_part)) = trimmed.split_once(':') {
        let ip: Ipv4Addr = ip_part
            .trim()
            .parse()
            .map_err(|_| format!("無效的 IPv4 位址: {}", ip_part.trim()))?;
        let port: u16 = port_part
            .trim()
            .parse()
            .map_err(|_| format!("無效的連接埠: {}", port_part.trim()))?;
        if port == 0 {
            return Err("連接埠不可為 0".to_string());
        }
        Ok(SocketAddrV4::new(ip, port))
    } else {
        let ip: Ipv4Addr = trimmed
            .parse()
            .map_err(|_| format!("無效的 IPv4 位址: {trimmed}"))?;
        Ok(SocketAddrV4::new(ip, default_port))
    }
}

/// Encodes a UDP discovery beacon packet (`SC_DISCOVER|1|instance_id|hostname|ip|port`).
pub fn encode_discovery_beacon(
    instance_id: &str,
    hostname: &str,
    ip: Ipv4Addr,
    tcp_port: u16,
) -> String {
    encode_discovery_beacon_with_mode(instance_id, hostname, ip, tcp_port, "")
}

/// Encodes a UDP discovery beacon packet with an optional transport mode field
/// (`SC_DISCOVER|1|instance_id|hostname|ip|port|mode`). Backward-compatible with 6-field decoders.
pub fn encode_discovery_beacon_with_mode(
    instance_id: &str,
    hostname: &str,
    ip: Ipv4Addr,
    tcp_port: u16,
    transport_mode: &str,
) -> String {
    let clean_host = hostname.replace('|', "_");
    let clean_mode = transport_mode.trim().replace('|', "_");
    if clean_mode.is_empty() {
        format!("SC_DISCOVER|1|{instance_id}|{clean_host}|{ip}|{tcp_port}")
    } else {
        format!("SC_DISCOVER|1|{instance_id}|{clean_host}|{ip}|{tcp_port}|{clean_mode}")
    }
}

/// Decodes a UDP discovery beacon packet (both legacy 6-field and 7-field mode-aware formats).
pub fn decode_discovery_beacon(
    payload: &str,
    sender_addr: SocketAddr,
    now_ms: u64,
) -> Option<DiscoveredPeer> {
    let parts: Vec<&str> = payload.trim().split('|').collect();
    if !(parts.len() == 6 || parts.len() == 7) || parts[0] != "SC_DISCOVER" || parts[1] != "1" {
        return None;
    }
    let instance_id = parts[2].trim().to_string();
    let hostname = parts[3].trim().to_string();
    let advertised_ip: Ipv4Addr = parts[4].trim().parse().ok().or_else(|| match sender_addr {
        SocketAddr::V4(v4) => Some(*v4.ip()),
        _ => None,
    })?;
    let tcp_port: u16 = parts[5].trim().parse().ok()?;
    if tcp_port == 0 {
        return None;
    }
    let transport_mode = parts
        .get(6)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    Some(DiscoveredPeer {
        instance_id,
        hostname,
        ip: advertised_ip,
        tcp_port,
        last_seen_ms: now_ms,
        transport_mode,
    })
}

/// Joins `MULTICAST_GROUP` (`224.0.0.167`) on every provided physical IPv4 interface (plus
/// `INADDR_ANY` fallback) so multi-homed Windows machines with Tailscale/VPN/virtual adapters
/// still receive LAN multicast beacons on Ethernet/Wi-Fi.
pub fn join_multicast_on_interfaces(udp: &UdpSocket, ips: &[Ipv4Addr]) {
    use std::os::windows::io::AsRawSocket;
    unsafe {
        let raw = SOCKET(udp.as_raw_socket() as usize);
        let group_c = b"224.0.0.167\0";
        let group_addr = inet_addr(windows::core::PCSTR::from_raw(group_c.as_ptr()));
        for ip in ips {
            let mut mreq = IP_MREQ::default();
            mreq.imr_multiaddr.S_un.S_addr = group_addr;
            mreq.imr_interface.S_un.S_addr = u32::from_ne_bytes(ip.octets());
            let mreq_bytes = std::slice::from_raw_parts(
                &mreq as *const IP_MREQ as *const u8,
                std::mem::size_of::<IP_MREQ>(),
            );
            let _ = setsockopt(raw, IPPROTO_IP.0, IP_ADD_MEMBERSHIP, Some(mreq_bytes));
        }
        let mut any_mreq = IP_MREQ::default();
        any_mreq.imr_multiaddr.S_un.S_addr = group_addr;
        any_mreq.imr_interface.S_un.S_addr = 0;
        let any_bytes = std::slice::from_raw_parts(
            &any_mreq as *const IP_MREQ as *const u8,
            std::mem::size_of::<IP_MREQ>(),
        );
        let _ = setsockopt(raw, IPPROTO_IP.0, IP_ADD_MEMBERSHIP, Some(any_bytes));
    }
}

/// Sends a LAN discovery beacon on `iface` via:
/// 1. Interface-pinned IPv4 multicast (`IP_MULTICAST_IF` -> `224.0.0.167:53318`),
/// 2. Subnet directed broadcast (`<iface.broadcast>:53318`), and
/// 3. Limited broadcast (`255.255.255.255:53318`) so multicast-filtering Wi-Fi APs still work.
pub fn send_discovery_beacon_on_interface(
    udp: &UdpSocket,
    iface: &PhysicalIpv4Interface,
    payload: &[u8],
) {
    use std::os::windows::io::AsRawSocket;
    unsafe {
        let raw = SOCKET(udp.as_raw_socket() as usize);
        let mut iface_addr = IN_ADDR::default();
        iface_addr.S_un.S_addr = u32::from_ne_bytes(iface.ip.octets());
        let addr_bytes = std::slice::from_raw_parts(
            &iface_addr as *const IN_ADDR as *const u8,
            std::mem::size_of::<IN_ADDR>(),
        );
        let _ = setsockopt(raw, IPPROTO_IP.0, IP_MULTICAST_IF, Some(addr_bytes));
    }
    let mcast_dest = SocketAddrV4::new(MULTICAST_GROUP, DEFAULT_LAN_PORT);
    let _ = udp.send_to(payload, mcast_dest);

    if iface.broadcast != iface.ip && iface.broadcast != Ipv4Addr::BROADCAST {
        let subnet_dest = SocketAddrV4::new(iface.broadcast, DEFAULT_LAN_PORT);
        let _ = udp.send_to(payload, subnet_dest);
    }
    let limited_dest = SocketAddrV4::new(Ipv4Addr::BROADCAST, DEFAULT_LAN_PORT);
    let _ = udp.send_to(payload, limited_dest);
}

/// Creates a short-timeout UDP multicast/broadcast listener on `0.0.0.0:53318` with `SO_REUSEADDR`
/// and joins `224.0.0.167` on all active physical IPv4 interfaces.
pub fn create_discovery_udp_socket() -> Result<UdpSocket, String> {
    use std::os::windows::io::FromRawSocket;
    unsafe {
        let raw = socket(AF_INET.0 as i32, SOCK_DGRAM, IPPROTO_UDP.0)
            .map_err(|e| format!("socket(UDP) failed: {e}"))?;
        let reuse: i32 = 1;
        let reuse_bytes =
            std::slice::from_raw_parts(&reuse as *const i32 as *const u8, std::mem::size_of::<i32>());
        let _ = setsockopt(raw, SOL_SOCKET, SO_REUSEADDR, Some(reuse_bytes));
        let _ = setsockopt(raw, SOL_SOCKET, SO_BROADCAST, Some(reuse_bytes));

        let ttl: i32 = 2;
        let ttl_bytes =
            std::slice::from_raw_parts(&ttl as *const i32 as *const u8, std::mem::size_of::<i32>());
        let _ = setsockopt(raw, IPPROTO_IP.0, IP_MULTICAST_TTL, Some(ttl_bytes));

        let loop_off: i32 = 0;
        let loop_bytes = std::slice::from_raw_parts(
            &loop_off as *const i32 as *const u8,
            std::mem::size_of::<i32>(),
        );
        let _ = setsockopt(raw, IPPROTO_IP.0, IP_MULTICAST_LOOP, Some(loop_bytes));

        let sin = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: htons(DEFAULT_LAN_PORT),
            ..Default::default()
        };

        if bind(
            raw,
            &sin as *const SOCKADDR_IN as *const SOCKADDR,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        ) != 0
        {
            let err = WSAGetLastError().0;
            let _ = closesocket(raw);
            return Err(format!("bind(UDP {}) failed: {}", DEFAULT_LAN_PORT, err));
        }

        let udp = UdpSocket::from_raw_socket(raw.0 as std::os::windows::io::RawSocket);
        let physical_ips = enumerate_physical_ipv4_addresses();
        join_multicast_on_interfaces(&udp, &physical_ips);
        let _ = udp.set_read_timeout(Some(Duration::from_millis(250)));
        Ok(udp)
    }
}

/// Discovers the host's public WAN IPv4 address using native RFC 5389 UDP STUN
/// (`stun.l.google.com:19302` / `stun.cloudflare.com:3478`) with a plain HTTP fallback
/// (`api.ipify.org:80`), requiring zero external crates.
pub fn discover_public_wan_ipv4() -> Option<Ipv4Addr> {
    if let Some(ip) = query_stun_public_ipv4("stun.l.google.com:19302")
        .or_else(|| query_stun_public_ipv4("stun.cloudflare.com:3478"))
    {
        return Some(ip);
    }
    query_http_public_ipv4()
}

/// Builds the RFC 5389 STUN Binding Request (20 bytes: type `0x0001`, length 0, magic
/// `0x2112A442`, 12-byte transaction id).
pub fn build_stun_binding_request() -> [u8; 20] {
    let mut request = [0u8; 20];
    request[0] = 0x00;
    request[1] = 0x01;
    request[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
    request[8..20].copy_from_slice(b"SC_WAN_STUN!");
    request
}

/// Parses a STUN Binding Success Response into the NAT-mapped IPv4 endpoint
/// (`XOR-MAPPED-ADDRESS` / `MAPPED-ADDRESS`). A port of 0 is rejected; the address is returned
/// even when it is CGNAT/private so callers can diagnose the path.
pub fn parse_stun_mapped_endpoint(response: &[u8]) -> Option<SocketAddrV4> {
    if response.len() < 20 || response[0] != 0x01 || response[1] != 0x01 {
        return None;
    }
    let n = response.len();
    let mut pos = 20usize;
    while pos + 4 <= n {
        let attr_type = u16::from_be_bytes([response[pos], response[pos + 1]]);
        let attr_len = u16::from_be_bytes([response[pos + 2], response[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > n {
            break;
        }
        if (attr_type == 0x0020 || attr_type == 0x0001)
            && attr_len >= 8
            && response[pos] == 0
            && response[pos + 1] == 0x01
        {
            let magic = [0x21u8, 0x12, 0xA4, 0x42];
            let (port, octets) = if attr_type == 0x0020 {
                let port = u16::from_be_bytes([response[pos + 2], response[pos + 3]]) ^ 0x2112;
                (
                    port,
                    [
                        response[pos + 4] ^ magic[0],
                        response[pos + 5] ^ magic[1],
                        response[pos + 6] ^ magic[2],
                        response[pos + 7] ^ magic[3],
                    ],
                )
            } else {
                (
                    u16::from_be_bytes([response[pos + 2], response[pos + 3]]),
                    [
                        response[pos + 4],
                        response[pos + 5],
                        response[pos + 6],
                        response[pos + 7],
                    ],
                )
            };
            let ip = Ipv4Addr::from(octets);
            if port != 0 && !ip.is_unspecified() {
                return Some(SocketAddrV4::new(ip, port));
            }
        }
        // Attributes are 4-byte padded.
        pos += (attr_len + 3) & !3;
    }
    None
}

fn query_stun_public_ipv4(server: &str) -> Option<Ipv4Addr> {
    use std::net::ToSocketAddrs;
    use std::time::Duration;
    let addr = server.to_socket_addrs().ok()?.find(|a| a.is_ipv4())?;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = sock.set_write_timeout(Some(Duration::from_millis(800)));

    sock.send_to(&build_stun_binding_request(), addr).ok()?;

    let mut resp = [0u8; 512];
    let (n, _) = sock.recv_from(&mut resp).ok()?;
    let endpoint = parse_stun_mapped_endpoint(&resp[..n])?;
    let ip = *endpoint.ip();
    if is_public_ipv4(ip) {
        Some(ip)
    } else {
        None
    }
}

fn query_http_public_ipv4() -> Option<Ipv4Addr> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;
    let addr = "api.ipify.org:80".to_socket_addrs().ok()?.find(|a| a.is_ipv4())?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1000)));
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: api.ipify.org\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let body = text.split("\r\n\r\n").nth(1)?.trim();
    let ip: Ipv4Addr = body.parse().ok()?;
    if !ip.is_private() && !ip.is_loopback() && !ip.is_unspecified() {
        Some(ip)
    } else {
        None
    }
}


/// Which mechanism supplied the WAN endpoint for a share-code session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappingMethod {
    NatPmp,
    Pcp,
    Upnp,
    Stun,
    Tunnel,
}

impl MappingMethod {
    /// Stable technical label shown in the share dialog.
    pub fn label(self) -> &'static str {
        match self {
            Self::NatPmp => "NAT-PMP",
            Self::Pcp => "PCP",
            Self::Upnp => "UPnP",
            Self::Stun => "STUN",
            Self::Tunnel => "TUNNEL",
        }
    }
}

/// Chooses the local IPv4 that lives on the gateway's subnet (the default-route heuristic).
///
/// A multi-homed host (dock Ethernet + Wi-Fi + VPN) must advertise/map the interface that carries
/// the default route; matching the gateway's /24 is the cheapest reliable proxy.
pub fn choose_local_ip(gateway: Ipv4Addr, candidates: &[Ipv4Addr]) -> Ipv4Addr {
    let g = gateway.octets();
    candidates
        .iter()
        .copied()
        .find(|ip| {
            let o = ip.octets();
            o[0] == g[0] && o[1] == g[1] && o[2] == g[2]
        })
        .or_else(|| candidates.first().copied())
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

/// Returns the IPv4 default gateway (the NAT-PMP/PCP server address).
pub fn default_gateway_ipv4() -> Option<Ipv4Addr> {
    use windows::Win32::Foundation::NO_ERROR;

    unsafe {
        let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        if GetIpForwardTable2(AF_INET, &mut table) != NO_ERROR || table.is_null() {
            return None;
        }
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let mut best: Option<(u32, Ipv4Addr)> = None;
        for row in rows {
            let prefix = &row.DestinationPrefix;
            if prefix.PrefixLength != 0 || prefix.Prefix.si_family != AF_INET {
                continue;
            }
            if row.NextHop.si_family != AF_INET {
                continue;
            }
            let octets = row.NextHop.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes();
            let gateway = Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]);
            if gateway.is_unspecified() || gateway.is_loopback() {
                continue;
            }
            if best.map(|(metric, _)| row.Metric < metric).unwrap_or(true) {
                best = Some((row.Metric, gateway));
            }
        }
        FreeMibTable(table as *const core::ffi::c_void);
        best.map(|(_, gateway)| gateway)
    }
}

/// Diagnosis of the public/WAN path for a share-code session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NatReport {
    /// STUN/HTTP-discovered public IPv4.
    pub public_ip: Option<Ipv4Addr>,
    /// The WAN IP the router itself reports (UPnP `GetExternalIPAddress`, NAT-PMP/PCP).
    pub gateway_external_ip: Option<Ipv4Addr>,
    /// Local IPv4 that carries the gateway subnet (the mapping target).
    pub lan_ip: Option<Ipv4Addr>,
    /// A gateway protocol accepted a mapping for this session's port.
    pub mapped: bool,
    /// The mapping was confirmed to point at this host.
    pub mapping_verified: bool,
    /// Which protocol opened the port.
    pub method: Option<MappingMethod>,
    /// External port actually mapped (may differ from the internal port).
    pub external_port: Option<u16>,
    /// Why mapping failed (no gateway, all protocols disabled, port owned by another device).
    pub mapping_error: Option<String>,
    /// The router's WAN is itself behind another NAT (CGNAT / double NAT): direct WAN is impossible.
    pub cgnat: bool,
}

/// Detects CGNAT / double NAT by comparing the STUN public IP with the router's own WAN IP.
pub fn detect_cgnat(
    public_ip: Option<Ipv4Addr>,
    gateway_external_ip: Option<Ipv4Addr>,
) -> bool {
    let Some(external) = gateway_external_ip else {
        return false;
    };
    if !is_public_ipv4(external) {
        return true;
    }
    match public_ip {
        Some(public) => public != external,
        None => false,
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_adapter_filter_catches_hypervisors_and_vpns() {
        assert!(is_virtual_adapter_name("VMware Virtual Ethernet Adapter for VMnet8"));
        assert!(is_virtual_adapter_name("VirtualBox Host-Only Ethernet Adapter"));
        assert!(is_virtual_adapter_name("vEthernet (WSL (Hyper-V firewall))"));
        assert!(is_virtual_adapter_name("Tailscale Tunnel"));
        assert!(is_virtual_adapter_name("ZeroTier One Virtual Port"));
        assert!(is_virtual_adapter_name("TAP-Windows Adapter V9"));
        assert!(!is_virtual_adapter_name("Intel(R) Wi-Fi 6E AX211 160MHz"));
        assert!(!is_virtual_adapter_name("Realtek PCIe 2.5GbE Family Controller"));
    }

    /// The VM fallback must be a superset of the strict scan and must never expose loopback.
    #[test]
    fn virtual_aware_enumeration_is_a_superset_and_never_loopback() {
        let strict = enumerate_physical_ipv4_addresses();
        let all = enumerate_ipv4_addresses_with_mode(true);
        for ip in &strict {
            assert!(
                all.contains(ip),
                "virtual-aware scan must include strict physical address {ip}"
            );
        }
        for ip in &all {
            assert!(!ip.is_loopback(), "LAN candidates must never include loopback");
            assert!(!ip.is_link_local(), "APIPA addresses are not usable LAN peers");
        }
    }

    #[test]
    fn dynamic_tcp_port_increments_when_in_use() {
        let occupied = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 53340));
        if let Ok(_held) = occupied {
            let (listener, bound_port) =
                bind_dynamic_tcp_listener_range(53340, 53345).expect("fallback port");
            assert!(bound_port > 53340 && bound_port <= 53345);
            drop(listener);
        }
    }

    #[test]
    fn manual_ip_port_parser_handles_both_forms() {
        let ep1 = parse_manual_peer_endpoint("192.168.1.88:53319", 53318).expect("ip:port");
        assert_eq!(*ep1.ip(), Ipv4Addr::new(192, 168, 1, 88));
        assert_eq!(ep1.port(), 53319);

        let ep2 = parse_manual_peer_endpoint("10.0.0.12", 53318).expect("ip only");
        assert_eq!(*ep2.ip(), Ipv4Addr::new(10, 0, 0, 12));
        assert_eq!(ep2.port(), 53318);

        assert!(parse_manual_peer_endpoint("invalid_host", 53318).is_err());
        assert!(parse_manual_peer_endpoint("192.168.1.1:0", 53318).is_err());
    }

    #[test]
    fn discovery_beacon_roundtrip() {
        let b = encode_discovery_beacon("inst-123", "OFFICE-PC", Ipv4Addr::new(192, 168, 1, 20), 53318);
        let peer = decode_discovery_beacon(
            &b,
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 53318)),
            1000,
        )
        .expect("decode legacy beacon");
        assert_eq!(peer.instance_id, "inst-123");
        assert_eq!(peer.hostname, "OFFICE-PC");
        assert_eq!(peer.ip, Ipv4Addr::new(192, 168, 1, 20));
        assert_eq!(peer.tcp_port, 53318);
        assert_eq!(peer.transport_mode, "");

        let b_mode = encode_discovery_beacon_with_mode(
            "inst-124",
            "STUDIO-PC",
            Ipv4Addr::new(192, 168, 5, 10),
            53318,
            "udp",
        );
        let peer_mode = decode_discovery_beacon(
            &b_mode,
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 5, 10), 53318)),
            2000,
        )
        .expect("decode mode beacon");
        assert_eq!(peer_mode.transport_mode, "udp");
        assert_eq!(peer_mode.hostname, "STUDIO-PC");
    }

    #[test]
    fn subnet_broadcast_calculation_handles_common_prefixes() {
        assert_eq!(
            compute_subnet_broadcast(Ipv4Addr::new(192, 168, 5, 10), 24),
            Ipv4Addr::new(192, 168, 5, 255)
        );
        assert_eq!(
            compute_subnet_broadcast(Ipv4Addr::new(10, 0, 12, 34), 16),
            Ipv4Addr::new(10, 0, 255, 255)
        );
        assert_eq!(
            compute_subnet_broadcast(Ipv4Addr::new(192, 168, 5, 10), 32),
            Ipv4Addr::new(192, 168, 5, 10)
        );
    }

    #[test]
    fn dynamic_udp_port_stays_inside_the_firewall_range() {
        if let Ok((socket, bound_port)) = bind_dynamic_udp_listener_range(53344, 53349) {
            assert!(
                (53344..=53349).contains(&bound_port),
                "UDP port {bound_port} escaped the authorized firewall range"
            );
            drop(socket);
        }
    }

    #[test]
    fn lan_listener_skips_the_reserved_share_code_port() {
        let reserved = {
            let listener = TcpListener::bind("0.0.0.0:0").expect("ephemeral bind");
            listener.local_addr().expect("local addr").port()
        };
        assert!(
            bind_dynamic_tcp_listener_range_excluding(reserved, reserved, Some(reserved)).is_err(),
            "the LAN listener must never bind the reserved share-code port"
        );
        // The same single-port range is bindable when nothing is excluded.
        if let Ok((listener, port)) = bind_dynamic_tcp_listener_range_excluding(reserved, reserved, None) {
            assert_eq!(port, reserved);
            drop(listener);
        }
    }

    #[test]
    fn public_ip_classification_is_conservative() {
        for private in [
            Ipv4Addr::new(10, 1, 2, 3),
            Ipv4Addr::new(172, 16, 0, 9),
            Ipv4Addr::new(172, 17, 0, 2),
            Ipv4Addr::new(192, 168, 5, 10),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 127, 255, 254),
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 10, 1),
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::new(0, 0, 0, 0),
            Ipv4Addr::new(192, 0, 2, 10),
            Ipv4Addr::new(198, 51, 100, 10),
            Ipv4Addr::new(203, 0, 113, 10),
        ] {
            assert!(!is_public_ipv4(private), "{private} must not count as public");
        }
        for public in [
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(1, 1, 1, 1),
            Ipv4Addr::new(111, 243, 70, 12),
            Ipv4Addr::new(203, 211, 5, 7),
        ] {
            assert!(is_public_ipv4(public), "{public} must count as public");
        }
        assert!(is_cgnat_ipv4(Ipv4Addr::new(100, 100, 0, 1)));
        assert!(!is_cgnat_ipv4(Ipv4Addr::new(192, 168, 1, 1)));
    }

    #[test]
    fn cgnat_detection_compares_router_wan_with_stun_public_ip() {
        let public = Some(Ipv4Addr::new(203, 211, 5, 7));
        // Router reports the same public address -> single NAT.
        assert!(!detect_cgnat(public, public));
        // Router sits behind another NAT with a private/CGNAT WAN address -> CGNAT.
        assert!(detect_cgnat(public, Some(Ipv4Addr::new(100, 100, 1, 1))));
        assert!(detect_cgnat(public, Some(Ipv4Addr::new(192, 168, 1, 1))));
        // Two different public addresses -> double NAT through a second public hop.
        assert!(detect_cgnat(public, Some(Ipv4Addr::new(198, 51, 100, 2))));
        // Unknown router WAN -> cannot claim CGNAT.
        assert!(!detect_cgnat(public, None));
    }

    #[test]
    fn local_ip_prefers_the_gateway_subnet() {
        let candidates = [
            Ipv4Addr::new(10, 20, 30, 40),
            Ipv4Addr::new(192, 168, 5, 10),
        ];
        assert_eq!(
            choose_local_ip(Ipv4Addr::new(192, 168, 5, 1), &candidates),
            Ipv4Addr::new(192, 168, 5, 10)
        );
        assert_eq!(
            choose_local_ip(Ipv4Addr::new(172, 16, 0, 1), &candidates),
            Ipv4Addr::new(10, 20, 30, 40)
        );
        assert_eq!(
            choose_local_ip(Ipv4Addr::new(172, 16, 0, 1), &[]),
            Ipv4Addr::LOCALHOST
        );
    }

    #[test]
    fn default_gateway_lookup_never_panics() {
        // The value depends on the host; the call must simply be safe.
        let _ = default_gateway_ipv4();
    }

    #[test]
    fn stun_mapped_endpoint_parses_xor_and_plain_attributes() {
        let mut response = [0u8; 32];
        response[0] = 0x01;
        response[1] = 0x01;
        response[3] = 12;
        response[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
        response[8..20].copy_from_slice(b"SC_WAN_STUN!");
        response[20] = 0x00;
        response[21] = 0x20;
        response[22] = 0x00;
        response[23] = 0x08;
        response[24] = 0x00;
        response[25] = 0x01;
        response[26..28].copy_from_slice(&(53319u16 ^ 0x2112).to_be_bytes());
        response[28] = 203 ^ 0x21;
        response[29] = 211 ^ 0x12;
        response[30] = 5 ^ 0xA4;
        response[31] = 7 ^ 0x42;
        assert_eq!(
            parse_stun_mapped_endpoint(&response),
            Some(SocketAddrV4::new(Ipv4Addr::new(203, 211, 5, 7), 53319))
        );

        let mut plain = response;
        plain[21] = 0x01;
        plain[26..28].copy_from_slice(&53319u16.to_be_bytes());
        plain[28..32].copy_from_slice(&[203, 211, 5, 7]);
        assert_eq!(
            parse_stun_mapped_endpoint(&plain),
            Some(SocketAddrV4::new(Ipv4Addr::new(203, 211, 5, 7), 53319))
        );

        assert_eq!(parse_stun_mapped_endpoint(&response[..19]), None);
        let mut wrong_type = response;
        wrong_type[1] = 0x02;
        assert_eq!(parse_stun_mapped_endpoint(&wrong_type), None);
        assert_eq!(build_stun_binding_request()[1], 0x01);
    }

    #[test]
    fn peer_table_filters_self_instances_and_deduplicates_remote_hosts() {
        let mut table = PeerTable::new();
        let local_ips = [Ipv4Addr::new(192, 168, 5, 10), Ipv4Addr::LOCALHOST];
        let self_id = "sc-100-53318";

        // Another SuperCopy instance on THIS SAME PC (different pid & port 53320) must be ignored.
        let self_second_instance = DiscoveredPeer {
            instance_id: "sc-200-53320".to_owned(),
            hostname: "LAPTOP-MANGO".to_owned(),
            ip: Ipv4Addr::new(192, 168, 5, 10),
            tcp_port: 53320,
            last_seen_ms: 1_000,
            transport_mode: "tcp".to_owned(),
        };
        assert!(table
            .record_beacon(
                self_second_instance,
                Some(Ipv4Addr::new(192, 168, 5, 10)),
                self_id,
                &local_ips
            )
            .is_none());
        assert!(table.deduplicated().is_empty());

        // Remote PC running TWO instances (ports 53321 and 53318) collapses to ONE row preferring 53318.
        let remote_second = DiscoveredPeer {
            instance_id: "sc-301-53321".to_owned(),
            hostname: "MANGOAU_DESKTOP".to_owned(),
            ip: Ipv4Addr::new(192, 168, 5, 5),
            tcp_port: 53321,
            last_seen_ms: 1_000,
            transport_mode: "udp".to_owned(),
        };
        let list = table
            .record_beacon(remote_second, Some(Ipv4Addr::new(192, 168, 5, 5)), self_id, &local_ips)
            .expect("first remote host emits update");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].tcp_port, 53321);

        let remote_primary = DiscoveredPeer {
            instance_id: "sc-300-53318".to_owned(),
            hostname: "MANGOAU_DESKTOP".to_owned(),
            ip: Ipv4Addr::new(192, 168, 5, 5),
            tcp_port: 53318,
            last_seen_ms: 2_000,
            transport_mode: "udp".to_owned(),
        };
        let list = table
            .record_beacon(remote_primary, Some(Ipv4Addr::new(192, 168, 5, 5)), self_id, &local_ips)
            .expect("lower primary port replaces secondary");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].tcp_port, 53318);

        // Refreshing the secondary instance keeps the single entry pinned to primary 53318.
        let remote_second_refresh = DiscoveredPeer {
            instance_id: "sc-301-53321".to_owned(),
            hostname: "MANGOAU_DESKTOP".to_owned(),
            ip: Ipv4Addr::new(192, 168, 5, 5),
            tcp_port: 53321,
            last_seen_ms: 16_000,
            transport_mode: "udp".to_owned(),
        };
        assert!(table
            .record_beacon(
                remote_second_refresh,
                Some(Ipv4Addr::new(192, 168, 5, 5)),
                self_id,
                &local_ips
            )
            .is_none());
        assert_eq!(table.deduplicated().len(), 1);
        assert_eq!(table.deduplicated()[0].tcp_port, 53318);

        // Once the primary instance (last seen at 2_000) expires (> 15_000 ms), 53321 promotes automatically.
        let list = table
            .prune(18_000, 15_000, &local_ips)
            .expect("failover to 53321 emits update");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].tcp_port, 53321);
    }
}
