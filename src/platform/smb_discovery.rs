//! Multi-protocol LAN SMB host discovery + public share enumeration.
//!
//! Combines three parallel discovery layers within a single cancellable timeout so SuperCopy
//! finds **Windows 10/11 PCs**, **macOS/Linux Samba**, and **NAS/router SMB shares** reliably:
//! 1. **WS-Discovery** (`239.255.255.250:3702` UDP multicast `Probe` for `pub:Computer`) —
//!    the exact protocol Windows Explorer's Network view uses to discover Windows PCs.
//! 2. **mDNS / DNS-SD** (`_smb._tcp.local.`) — discovers macOS, Linux Avahi/Samba, and NAS boxes.
//! 3. **LAN Neighbor TCP:445 probe** (via Win32 `GetIpNetTable`) — catches SMB hosts on the
//!    local subnet even when UDP multicast is filtered or disabled.
//!
//! Also provides [`enumerate_smb_shares`] via `netapi32.dll` (`NetShareEnum` level 1) to list
//! public disk shares on a selected host while hiding administrative `$` shares.

use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::PCSTR;
use windows::Win32::NetworkManagement::IpHelper::{GetIpNetTable, MIB_IPNETTABLE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

/// Posted to the main window when background SMB discovery completes.
/// `wparam = 0` → Tools menu popup; `wparam = 1` → embedded Remote Sites live list.
pub const WM_SMB_DISCOVERY_DONE: u32 = 0x8000 + 37;

/// One discovered SMB endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmbHost {
    pub name: String,
    pub address: String,
    pub port: u16,
}

/// Browses the LAN for up to `timeout` and returns unique SMB hosts (name/address sorted).
pub fn discover_smb_hosts(timeout: Duration) -> Vec<SmbHost> {
    let never = AtomicBool::new(false);
    discover_smb_hosts_cancellable(timeout, &never)
}

/// Runs WS-Discovery, mDNS (`_smb._tcp.local.`), and ARP neighbor TCP:445 checks in parallel,
/// returning merged, deduplicated SMB hosts.
pub fn discover_smb_hosts_cancellable(timeout: Duration, cancel: &AtomicBool) -> Vec<SmbHost> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let shared_cancel = Arc::new(AtomicBool::new(false));
    let cancel_ws = Arc::clone(&shared_cancel);
    let cancel_mdns = Arc::clone(&shared_cancel);
    let cancel_arp = Arc::clone(&shared_cancel);

    let ws_handle = std::thread::spawn(move || discover_ws_discovery(timeout, &cancel_ws));
    let mdns_handle = std::thread::spawn(move || discover_mdns(timeout, &cancel_mdns));
    let arp_handle = std::thread::spawn(move || discover_neighbor_smb_445(timeout, &cancel_arp));

    // Propagate external cancellation to the worker threads.
    let deadline = Instant::now() + timeout + Duration::from_millis(150);
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            shared_cancel.store(true, Ordering::Relaxed);
            break;
        }
        if ws_handle.is_finished() && mdns_handle.is_finished() && arp_handle.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    shared_cancel.store(true, Ordering::Relaxed);

    let mut hosts: Vec<SmbHost> = Vec::new();
    if let Ok(list) = ws_handle.join() {
        for h in list {
            merge_host(&mut hosts, h);
        }
    }
    if let Ok(list) = mdns_handle.join() {
        for h in list {
            merge_host(&mut hosts, h);
        }
    }
    if let Ok(list) = arp_handle.join() {
        for h in list {
            merge_host(&mut hosts, h);
        }
    }

    hosts.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.address.cmp(&b.address))
    });
    hosts.truncate(32);
    hosts
}

/// Layer 1: WS-Discovery UDP multicast probe (`239.255.255.250:3702`) for Windows PCs.
fn discover_ws_discovery(timeout: Duration, cancel: &AtomicBool) -> Vec<SmbHost> {
    let mut hosts = Vec::new();
    let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) else {
        return hosts;
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = sock.set_multicast_ttl_v4(2);

    let msg_id = format!(
        "urn:uuid:supercopy-{:08x}-{:08x}",
        std::process::id(),
        Instant::now().elapsed().subsec_nanos()
    );
    let probe_computer = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsd="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:pub="http://schemas.microsoft.com/windows/pub/2005/07"><soap:Header><wsa:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</wsa:To><wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</wsa:Action><wsa:MessageID>{msg_id}</wsa:MessageID></soap:Header><soap:Body><wsd:Probe><wsd:Types>pub:Computer</wsd:Types></wsd:Probe></soap:Body></soap:Envelope>"#
    );
    let probe_device = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsd="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:wsdp="http://schemas.xmlsoap.org/ws/2006/02/devprof"><soap:Header><wsa:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</wsa:To><wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</wsa:Action><wsa:MessageID>{msg_id}-d</wsa:MessageID></soap:Header><soap:Body><wsd:Probe><wsd:Types>wsdp:Device</wsd:Types></wsd:Probe></soap:Body></soap:Envelope>"#
    );

    let target = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 3702);
    let _ = sock.send_to(probe_computer.as_bytes(), target);
    let _ = sock.send_to(probe_device.as_bytes(), target);

    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 8192];
    while Instant::now() < deadline && !cancel.load(Ordering::Relaxed) {
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                if let IpAddr::V4(ip) = src.ip() {
                    let xml = String::from_utf8_lossy(&buf[..n]);
                    if let Some(name) = parse_ws_discovery_computer_name(&xml) {
                        merge_host(
                            &mut hosts,
                            SmbHost {
                                name,
                                address: ip.to_string(),
                                port: 445,
                            },
                        );
                    }
                }
            }
            Err(_) => {}
        }
    }
    hosts
}

/// Extracts the Windows computer name from a WS-Discovery `ProbeMatches` XML payload.
pub fn parse_ws_discovery_computer_name(xml: &str) -> Option<String> {
    // Match `<pub:Computer>MANGOAU_DESKTOP/Workgroup:WORKGROUP</pub:Computer>` or `<Computer>...`
    for open_tag in ["<pub:Computer>", "<Computer>"] {
        if let Some(start) = xml.find(open_tag) {
            let after = &xml[start + open_tag.len()..];
            if let Some(end) = after.find('<') {
                let raw = after[..end].trim();
                let host = raw.split('/').next().unwrap_or(raw).trim();
                if !host.is_empty() {
                    return Some(host.to_string());
                }
            }
        }
    }
    // Also handle prefixed namespaces like `<n1:Computer>HOST/Workgroup:...</n1:Computer>`
    if let Some(idx) = xml.find(":Computer>") {
        let after = &xml[idx + ":Computer>".len()..];
        if let Some(end) = after.find('<') {
            let raw = after[..end].trim();
            let host = raw.split('/').next().unwrap_or(raw).trim();
            if !host.is_empty() {
                return Some(host.to_string());
            }
        }
    }
    None
}

/// Layer 2: mDNS / DNS-SD (`_smb._tcp.local.`) for macOS, Linux Samba, and NAS devices.
fn discover_mdns(timeout: Duration, cancel: &AtomicBool) -> Vec<SmbHost> {
    let deadline = Instant::now() + timeout;
    let Ok(daemon) = mdns_sd::ServiceDaemon::new() else {
        return Vec::new();
    };
    let Ok(receiver) = daemon.browse("_smb._tcp.local.") else {
        let _ = daemon.shutdown();
        return Vec::new();
    };
    let mut hosts: Vec<SmbHost> = Vec::new();
    let poll_slice = Duration::from_millis(100);
    while Instant::now() < deadline && !cancel.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let wait = remaining.min(poll_slice);
        match receiver.recv_timeout(wait) {
            Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) => {
                let name = info.get_hostname().trim_end_matches('.').to_string();
                let port = info.get_port();
                for addr in info.get_addresses() {
                    merge_host(
                        &mut hosts,
                        SmbHost {
                            name: name.clone(),
                            address: addr.to_string(),
                            port,
                        },
                    );
                }
            }
            Ok(_) => {}
            Err(err) if format!("{err:?}").contains("Timeout") => {}
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();
    hosts
}

/// Layer 3: Reads the Windows IPv4 ARP/neighbor table (`GetIpNetTable`) and checks TCP:445
/// with a short timeout so active SMB servers (including routers/NAS/Windows PCs on multicast-
/// filtered networks) are discovered reliably.
fn discover_neighbor_smb_445(timeout: Duration, cancel: &AtomicBool) -> Vec<SmbHost> {
    let candidates = collect_arp_ipv4_neighbors();
    if candidates.is_empty() || cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let connect_timeout = timeout.min(Duration::from_millis(350));
    let mut handles = Vec::new();
    for ip in candidates.into_iter().take(24) {
        handles.push(std::thread::spawn(move || {
            let addr = SocketAddr::V4(SocketAddrV4::new(ip, 445));
            if TcpStream::connect_timeout(&addr, connect_timeout).is_ok() {
                Some(SmbHost {
                    name: ip.to_string(),
                    address: ip.to_string(),
                    port: 445,
                })
            } else {
                None
            }
        }));
    }
    let mut hosts = Vec::new();
    for h in handles {
        if let Ok(Some(host)) = h.join() {
            merge_host(&mut hosts, host);
        }
    }
    hosts
}

fn collect_arp_ipv4_neighbors() -> Vec<Ipv4Addr> {
    let mut size: u32 = 0;
    unsafe {
        let _ = GetIpNetTable(None, &mut size, false);
    }
    if size == 0 || size > 4 * 1024 * 1024 {
        return Vec::new();
    }
    let mut buf = vec![0u8; size as usize];
    let rc = unsafe {
        GetIpNetTable(
            Some(buf.as_mut_ptr() as *mut MIB_IPNETTABLE),
            &mut size,
            false,
        )
    };
    if rc != 0 {
        return Vec::new();
    }
    let table = unsafe { &*(buf.as_ptr() as *const MIB_IPNETTABLE) };
    let count = table.dwNumEntries as usize;
    let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), count) };
    let mut out = Vec::new();
    for row in rows {
        // dwType: 3 = dynamic, 4 = static (skip 1 = other, 2 = invalid)
        let rtype = unsafe { row.Anonymous.dwType };
        if rtype != 3 && rtype != 4 {
            continue;
        }
        let ip = Ipv4Addr::from(row.dwAddr.to_ne_bytes());
        let oct = ip.octets();
        // Exclude loopback, multicast, broadcast, link-local, and 0.0.0.0.
        if oct[0] == 0
            || oct[0] == 127
            || oct[0] >= 224
            || (oct[0] == 169 && oct[1] == 254)
            || oct[3] == 255
        {
            continue;
        }
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// Inserts `host` into `hosts`, deduplicating by `(address, port)` and upgrading an IP-only
/// entry when a real hostname (from WS-Discovery or mDNS) is available.
fn merge_host(hosts: &mut Vec<SmbHost>, host: SmbHost) {
    if let Some(existing) = hosts
        .iter_mut()
        .find(|e| e.address == host.address && e.port == host.port)
    {
        if existing.name == existing.address && host.name != host.address && !host.name.is_empty() {
            existing.name = host.name;
        }
        return;
    }
    hosts.push(host);
}

/// Human-readable one-line form used by discovery results.
pub fn format_smb_hosts(hosts: &[SmbHost]) -> String {
    hosts
        .iter()
        .map(|host| format!("{} ({})", host.name, host.address))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns true if a `SHARE_INFO_1` entry is a non-hidden disk share (excludes `IPC$`, `ADMIN$`, `C$`).
pub fn is_public_disk_share(name: &str, share_type: u32) -> bool {
    const STYPE_DISKTREE: u32 = 0;
    const STYPE_TYPE_MASK: u32 = 0x0FFF_FFFF;
    let base_type = share_type & STYPE_TYPE_MASK;
    base_type == STYPE_DISKTREE && !name.is_empty() && !name.ends_with('$')
}

/// Enumerates public SMB disk shares on `host` (hostname or IP) via `netapi32.dll!NetShareEnum`.
/// Returns an empty list if authentication is required or the host is unreachable.
pub fn enumerate_smb_shares(host: &str) -> Vec<String> {
    let trimmed = host.trim().trim_start_matches('\\').trim_end_matches('\\');
    if trimmed.is_empty() {
        return Vec::new();
    }
    #[repr(C)]
    struct ShareInfo1 {
        shi1_netname: *const u16,
        shi1_type: u32,
        shi1_remark: *const u16,
    }
    type NetShareEnumFn = unsafe extern "system" fn(
        servername: *const u16,
        level: u32,
        bufptr: *mut *mut c_void,
        prefmaxlen: u32,
        entriesread: *mut u32,
        totalentries: *mut u32,
        resume_handle: *mut u32,
    ) -> u32;
    type NetApiBufferFreeFn = unsafe extern "system" fn(buffer: *mut c_void) -> u32;

    unsafe {
        let Ok(module) = LoadLibraryA(PCSTR(b"netapi32.dll\0".as_ptr())) else {
            return Vec::new();
        };
        let Some(enum_raw) = GetProcAddress(module, PCSTR(b"NetShareEnum\0".as_ptr())) else {
            return Vec::new();
        };
        let Some(free_raw) = GetProcAddress(module, PCSTR(b"NetApiBufferFree\0".as_ptr())) else {
            return Vec::new();
        };
        let net_share_enum: NetShareEnumFn = std::mem::transmute(enum_raw);
        let net_api_buffer_free: NetApiBufferFreeFn = std::mem::transmute(free_raw);

        let server_w: Vec<u16> = format!(r"\\{trimmed}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut buf: *mut c_void = std::ptr::null_mut();
        let mut entries_read: u32 = 0;
        let mut total_entries: u32 = 0;
        let mut resume_handle: u32 = 0;
        let rc = net_share_enum(
            server_w.as_ptr(),
            1,
            &mut buf,
            u32::MAX, // MAX_PREFERRED_LENGTH
            &mut entries_read,
            &mut total_entries,
            &mut resume_handle,
        );
        if rc != 0 || buf.is_null() {
            if !buf.is_null() {
                let _ = net_api_buffer_free(buf);
            }
            return Vec::new();
        }
        let entries = std::slice::from_raw_parts(buf as *const ShareInfo1, entries_read as usize);
        let mut shares = Vec::new();
        for entry in entries {
            if entry.shi1_netname.is_null() {
                continue;
            }
            let mut len = 0usize;
            while *entry.shi1_netname.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(entry.shi1_netname, len);
            let name = String::from_utf16_lossy(slice);
            if is_public_disk_share(&name, entry.shi1_type) {
                shares.push(name);
            }
        }
        let _ = net_api_buffer_free(buf);
        shares.sort_by_key(|s| s.to_ascii_lowercase());
        shares
    }
}

/// Extracts `\\server\share` from a UNC path like `\\server\share\sub\dir`.
pub fn extract_unc_share_root(unc_path: &str) -> Option<String> {
    let trimmed = unc_path.trim().trim_end_matches('\\');
    let rest = trimmed.strip_prefix("\\\\")?;
    let mut parts = rest.split('\\').filter(|p| !p.is_empty());
    let server = parts.next()?;
    let share = parts.next()?;
    Some(format!("\\\\{server}\\{share}"))
}

/// Authenticates an SMB/UNC share using explicit credentials via `mpr.dll!WNetAddConnection2W`.
///
/// When `username` is empty, returns `Ok(())` immediately so Windows uses the current user's
/// default session credentials.
pub fn connect_smb_share(unc_path: &str, username: &str, password: &str) -> Result<(), String> {
    let user = username.trim();
    if user.is_empty() {
        return Ok(());
    }
    let remote = extract_unc_share_root(unc_path)
        .unwrap_or_else(|| unc_path.trim().trim_end_matches('\\').to_string());
    if !remote.starts_with("\\\\") {
        return Err("Invalid UNC path".to_string());
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct NetResourceW {
        dwScope: u32,
        dwType: u32,
        dwDisplayType: u32,
        dwUsage: u32,
        lpLocalName: *mut u16,
        lpRemoteName: *mut u16,
        lpComment: *mut u16,
        lpProvider: *mut u16,
    }

    type WNetAddConnection2WFn = unsafe extern "system" fn(
        lp_net_resource: *const NetResourceW,
        lp_password: *const u16,
        lp_username: *const u16,
        dw_flags: u32,
    ) -> u32;

    const RESOURCETYPE_DISK: u32 = 1;

    let mut remote_w: Vec<u16> = remote.encode_utf16().chain(std::iter::once(0)).collect();
    let user_w: Vec<u16> = user.encode_utf16().chain(std::iter::once(0)).collect();
    let pass_w: Vec<u16> = password.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let hmod = windows::Win32::System::LibraryLoader::LoadLibraryA(windows::core::s!("mpr.dll"))
            .map_err(|e| format!("LoadLibrary(mpr.dll) failed: {e}"))?;
        let proc = windows::Win32::System::LibraryLoader::GetProcAddress(
            hmod,
            windows::core::s!("WNetAddConnection2W"),
        );
        let Some(p) = proc else {
            return Err("WNetAddConnection2W unavailable".to_string());
        };
        let wnet_add: WNetAddConnection2WFn = std::mem::transmute(p);
        let nr = NetResourceW {
            dwScope: 0,
            dwType: RESOURCETYPE_DISK,
            dwDisplayType: 0,
            dwUsage: 0,
            lpLocalName: std::ptr::null_mut(),
            lpRemoteName: remote_w.as_mut_ptr(),
            lpComment: std::ptr::null_mut(),
            lpProvider: std::ptr::null_mut(),
        };
        let rc = wnet_add(&nr, pass_w.as_ptr(), user_w.as_ptr(), 0);
        // 0 = NO_ERROR, 85 = ERROR_ALREADY_ASSIGNED, 1219 = ERROR_SESSION_CREDENTIAL_CONFLICT
        if rc == 0 || rc == 85 {
            Ok(())
        } else if rc == 1219 {
            Err("Windows already has an active connection to this server with different credentials (error 1219).".to_string())
        } else {
            Err(format!("Windows error code {rc}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_and_upgrades_ip_name_with_hostname() {
        let mut hosts = Vec::new();
        merge_host(
            &mut hosts,
            SmbHost {
                name: "192.168.1.10".to_string(),
                address: "192.168.1.10".to_string(),
                port: 445,
            },
        );
        merge_host(
            &mut hosts,
            SmbHost {
                name: "MANGOAU_DESKTOP".to_string(),
                address: "192.168.1.10".to_string(),
                port: 445,
            },
        );
        assert_eq!(hosts.len(), 1);
        assert_eq!(format_smb_hosts(&hosts), "MANGOAU_DESKTOP (192.168.1.10)");
    }

    #[test]
    fn parses_ws_discovery_computer_name() {
        let xml = r#"<soap:Envelope><pub:Computer>MANGOAU_DESKTOP/Workgroup:WORKGROUP</pub:Computer></soap:Envelope>"#;
        assert_eq!(
            parse_ws_discovery_computer_name(xml),
            Some("MANGOAU_DESKTOP".to_string())
        );
        assert_eq!(parse_ws_discovery_computer_name("<empty/>"), None);
    }

    #[test]
    fn filters_hidden_and_special_shares() {
        assert!(is_public_disk_share("Public", 0));
        assert!(is_public_disk_share("Users", 0));
        assert!(!is_public_disk_share("IPC$", 0x8000_0003));
        assert!(!is_public_disk_share("ADMIN$", 0x8000_0000));
        assert!(!is_public_disk_share("C$", 0));
        assert!(!is_public_disk_share("Printer", 1));
    }

    #[test]
    fn pre_cancelled_discovery_returns_immediately() {
        let cancel = AtomicBool::new(true);
        let start = Instant::now();
        let hosts = discover_smb_hosts_cancellable(Duration::from_secs(5), &cancel);
        assert!(hosts.is_empty());
        assert!(start.elapsed() < Duration::from_millis(250));
    }
}
