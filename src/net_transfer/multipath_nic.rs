//! Dual-NIC Multi-Path TCP Aggregation (`src/net_transfer/multipath_nic.rs`) — Tier 3 Feature T3-2.
//!
//! Zero external crates, Windows 7 SP1+ compatible (`GetAdaptersAddresses` + WinSock2 `bind()`).
//!
//! When a host has multiple active physical network interfaces simultaneously (e.g. Ethernet/Wi-Fi
//! home broadband + USB 5G phone tether / cellular WWAN), this module enumerates each distinct
//! physical IPv4 interface and binds secondary `SCW2` striped TCP streams across them round-robin
//! so aggregate WAN upload/download throughput scales across both links.
//!
//! Safety guarantees:
//! - Only engages NIC-pinned `bind()` when dialing a **public WAN** remote IPv4 and at least 2
//!   distinct active physical interfaces exist (LAN/loopback targets always use normal OS routing).
//! - If a NIC-bound connect fails or times out (e.g. one NIC has no internet route), transparently
//!   falls back to OS default routing so a transfer never breaks.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::os::windows::io::FromRawSocket;
use std::time::Duration;

use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    bind, closesocket, connect, htons, ioctlsocket, select, setsockopt, socket, WSAGetLastError,
    AF_INET, FD_SET, FIONBIO, IN_ADDR, IPPROTO_TCP, SOCKADDR, SOCKADDR_IN, SOCK_STREAM,
    SOL_SOCKET, SO_ERROR, TIMEVAL, WSAEWOULDBLOCK,
};

use crate::net_transfer::discovery::{is_public_ipv4, is_virtual_adapter_name};

/// IANA interface type for cellular / WWAN / 5G mobile broadband adapters.
const IF_TYPE_WWANPP: u32 = 243;
const IF_TYPE_WWANPP2: u32 = 244;

/// Active physical network adapter eligible for Dual-NIC Multi-Path stream pinning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalNicEndpoint {
    pub friendly_name: String,
    pub description: String,
    pub ipv4: Ipv4Addr,
    pub if_type: u32,
}

impl PhysicalNicEndpoint {
    pub fn is_cellular_or_usb_tether(&self) -> bool {
        if self.if_type == IF_TYPE_WWANPP || self.if_type == IF_TYPE_WWANPP2 {
            return true;
        }
        let desc = self.description.to_ascii_lowercase();
        desc.contains("rndis")
            || desc.contains("remote ndis")
            || desc.contains("apple mobile device")
            || desc.contains("usb")
            || desc.contains("tether")
            || desc.contains("5g")
            || desc.contains("lte")
            || desc.contains("cellular")
    }
}

/// Round-robin mapping of `SCW2` parallel stream indices (`0..stream_count`) to local NIC IPv4s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DualNicStreamPlan {
    pub nics: Vec<PhysicalNicEndpoint>,
}

impl DualNicStreamPlan {
    /// Discovers active physical NICs via `GetAdaptersAddresses`.
    pub fn discover() -> Self {
        Self {
            nics: enumerate_multipath_nics(),
        }
    }

    /// Builds a plan from an explicit list of NICs (for deterministic tests).
    pub fn from_nics(nics: Vec<PhysicalNicEndpoint>) -> Self {
        Self { nics }
    }

    /// Returns `true` when 2 or more distinct physical NICs are active for aggregation.
    pub fn is_multi_nic(&self) -> bool {
        self.nics.len() >= 2
    }

    /// Selects the local NIC IPv4 to bind for `stream_index` when dialing `remote`.
    /// Returns `None` for loopback/private LAN targets or single-NIC machines.
    pub fn local_ip_for_stream(&self, stream_index: usize, remote: SocketAddrV4) -> Option<Ipv4Addr> {
        if self.nics.len() < 2 || !is_public_ipv4(*remote.ip()) {
            return None;
        }
        Some(self.nics[stream_index % self.nics.len()].ipv4)
    }
}

unsafe fn pwstr_to_string(ptr: windows::core::PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.0.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr.0, len))
}

/// Enumerates all active physical IPv4 adapters (Ethernet, Wi-Fi, USB RNDIS tethering, WWAN/5G)
/// via Win32 `GetAdaptersAddresses`, strictly filtering virtual/VPN/loopback/APIPA adapters.
pub fn enumerate_multipath_nics() -> Vec<PhysicalNicEndpoint> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 32_768;
    let mut buffer = vec![0u8; buf_len as usize];

    unsafe {
        let first = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if first == 111 /* ERROR_BUFFER_OVERFLOW */ {
            buffer.resize(buf_len as usize, 0);
            if GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            ) != 0
            {
                return Vec::new();
            }
        } else if first != 0 {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut cursor = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !cursor.is_null() {
            let adapter = &*cursor;
            let if_type = adapter.IfType;
            let allowed_type = if_type == IF_TYPE_ETHERNET_CSMACD
                || if_type == IF_TYPE_IEEE80211
                || if_type == IF_TYPE_WWANPP
                || if_type == IF_TYPE_WWANPP2;
            if adapter.OperStatus == IfOperStatusUp && allowed_type {
                let friendly = pwstr_to_string(adapter.FriendlyName);
                let desc = pwstr_to_string(adapter.Description);
                if !is_virtual_adapter_name(&friendly) && !is_virtual_adapter_name(&desc) {
                    let mut uni = adapter.FirstUnicastAddress;
                    while !uni.is_null() {
                        let sa = (*uni).Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sa_in = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(u32::from_be(sa_in.sin_addr.S_un.S_addr));
                            if !ip.is_loopback()
                                && !ip.is_link_local()
                                && !ip.is_unspecified()
                                && !out.iter().any(|n: &PhysicalNicEndpoint| n.ipv4 == ip)
                            {
                                out.push(PhysicalNicEndpoint {
                                    friendly_name: friendly.clone(),
                                    description: desc.clone(),
                                    ipv4: ip,
                                    if_type,
                                });
                            }
                        }
                        uni = (*uni).Next;
                    }
                }
            }
            cursor = adapter.Next;
        }
        out
    }
}

/// Opens a WinSock2 TCP connection bound explicitly to `local_ip:0` with a clean connect timeout.
///
/// Uses Win7 SP1+ standard `socket()` + `bind()` + non-blocking `connect()` + `select()`, then
/// converts the connected raw socket into a safe Rust [`TcpStream`].
pub fn connect_tcp_bound_to_local_ip(
    local_ip: Ipv4Addr,
    remote: SocketAddrV4,
    timeout: Duration,
) -> Result<TcpStream, String> {
    // Ensure WinSock is initialized (std::net already initializes it on first socket use, or via
    // binding an ephemeral dummy listener/probe; calling TcpStream::connect in the same process
    // already runs WSAStartup, and we ensure it explicitly with a harmless UdpSocket bind).
    let _ = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));

    unsafe {
        let sock = socket(AF_INET.0 as i32, SOCK_STREAM, IPPROTO_TCP.0)
            .map_err(|e| format!("WinSock socket() failed: {e}"))?;

        let local_sa = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0,
            sin_addr: IN_ADDR {
                S_un: windows::Win32::Networking::WinSock::IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(local_ip.octets()),
                },
            },
            sin_zero: [0; 8],
        };
        if bind(
            sock,
            &local_sa as *const SOCKADDR_IN as *const SOCKADDR,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        ) != 0
        {
            let code = WSAGetLastError().0;
            let _ = closesocket(sock);
            return Err(format!("bind({local_ip}:0) failed with WSA error {code}"));
        }

        // Switch to non-blocking mode for bounded connect timeout.
        let mut nonblocking: u32 = 1;
        if ioctlsocket(sock, FIONBIO, &mut nonblocking) != 0 {
            let code = WSAGetLastError().0;
            let _ = closesocket(sock);
            return Err(format!("ioctlsocket(FIONBIO=1) failed: {code}"));
        }

        let remote_sa = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: htons(remote.port()),
            sin_addr: IN_ADDR {
                S_un: windows::Win32::Networking::WinSock::IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(remote.ip().octets()),
                },
            },
            sin_zero: [0; 8],
        };

        let rc = connect(
            sock,
            &remote_sa as *const SOCKADDR_IN as *const SOCKADDR,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        );
        if rc != 0 {
            let err = WSAGetLastError();
            if err != WSAEWOULDBLOCK {
                let _ = closesocket(sock);
                return Err(format!(
                    "connect({local_ip} -> {remote}) failed immediately with WSA {}",
                    err.0
                ));
            }

            let mut write_fds = FD_SET {
                fd_count: 1,
                fd_array: [windows::Win32::Networking::WinSock::SOCKET(0); 64],
            };
            write_fds.fd_array[0] = sock;
            let mut except_fds = write_fds;
            let tv = TIMEVAL {
                tv_sec: timeout.as_secs() as i32,
                tv_usec: timeout.subsec_micros() as i32,
            };
            let sel = select(0, None, Some(&mut write_fds), Some(&mut except_fds), Some(&tv));
            if sel <= 0 {
                let _ = closesocket(sock);
                return Err(format!("connect({local_ip} -> {remote}) timed out"));
            }

            let mut so_err: i32 = 0;
            let mut opt_len: i32 = std::mem::size_of::<i32>() as i32;
            let _ = windows::Win32::Networking::WinSock::getsockopt(
                sock,
                SOL_SOCKET,
                SO_ERROR,
                windows::core::PSTR(&mut so_err as *mut i32 as *mut u8),
                &mut opt_len,
            );
            if so_err != 0 || except_fds.fd_count > 0 {
                let _ = closesocket(sock);
                return Err(format!(
                    "connect({local_ip} -> {remote}) failed with SO_ERROR {so_err}"
                ));
            }
        }

        // Restore blocking mode before handing ownership to std::net::TcpStream.
        let mut blocking: u32 = 0;
        let _ = ioctlsocket(sock, FIONBIO, &mut blocking);
        let _ = setsockopt(
            sock,
            IPPROTO_TCP.0,
            windows::Win32::Networking::WinSock::TCP_NODELAY,
            Some(&1i32.to_ne_bytes()),
        );
        Ok(TcpStream::from_raw_socket(
            sock.0 as std::os::windows::io::RawSocket,
        ))
    }
}

/// Connects one `SCW2` data stream using Dual-NIC round-robin binding when multiple physical NICs
/// are active and `remote` is a public WAN IPv4; automatically falls back to default OS routing.
pub fn connect_tcp_for_stream(
    remote: SocketAddrV4,
    stream_index: usize,
    timeout: Duration,
) -> Result<TcpStream, String> {
    let plan = DualNicStreamPlan::discover();
    if let Some(local_ip) = plan.local_ip_for_stream(stream_index, remote) {
        if let Ok(stream) = connect_tcp_bound_to_local_ip(local_ip, remote, timeout) {
            return Ok(stream);
        }
    }
    TcpStream::connect_timeout(&SocketAddr::V4(remote), timeout)
        .map_err(|e| format!("TCP connect to {remote} failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn dual_nic_plan_round_robins_public_wan_and_skips_lan() {
        let plan = DualNicStreamPlan::from_nics(vec![
            PhysicalNicEndpoint {
                friendly_name: "Ethernet".to_string(),
                description: "Intel I225-V".to_string(),
                ipv4: Ipv4Addr::new(192, 168, 1, 10),
                if_type: IF_TYPE_ETHERNET_CSMACD,
            },
            PhysicalNicEndpoint {
                friendly_name: "USB 5G".to_string(),
                description: "Remote NDIS Compatible Device".to_string(),
                ipv4: Ipv4Addr::new(172, 20, 10, 2),
                if_type: IF_TYPE_ETHERNET_CSMACD,
            },
        ]);
        assert!(plan.is_multi_nic());
        assert!(plan.nics[1].is_cellular_or_usb_tether());

        let public_remote = SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53320);
        assert_eq!(
            plan.local_ip_for_stream(0, public_remote),
            Some(Ipv4Addr::new(192, 168, 1, 10))
        );
        assert_eq!(
            plan.local_ip_for_stream(1, public_remote),
            Some(Ipv4Addr::new(172, 20, 10, 2))
        );
        assert_eq!(
            plan.local_ip_for_stream(2, public_remote),
            Some(Ipv4Addr::new(192, 168, 1, 10))
        );

        let lan_remote = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 55), 53320);
        assert_eq!(plan.local_ip_for_stream(0, lan_remote), None);
    }

    #[test]
    fn connect_tcp_bound_to_local_ip_succeeds_over_loopback() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let addr = match listener.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            _ => unreachable!(),
        };

        let server = std::thread::spawn(move || {
            let (mut s, peer) = listener.accept().expect("accept");
            assert_eq!(peer.ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"PING");
            s.write_all(b"PONG").unwrap();
        });

        let mut client =
            connect_tcp_bound_to_local_ip(Ipv4Addr::LOCALHOST, addr, Duration::from_secs(3))
                .expect("bound connect");
        client.write_all(b"PING").unwrap();
        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).unwrap();
        assert_eq!(&resp, b"PONG");
        server.join().unwrap();
    }
}
