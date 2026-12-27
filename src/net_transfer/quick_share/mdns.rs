//! mDNS discovery and advertisement for Android Quick Share (`_FC9F5ED42C8A._tcp.local.`).
//!
//! Uses SuperCopy's existing `mdns-sd` dependency with pure-Rust Base64URL encoding matching
//! Google Nearby Connections' `P2P_CLUSTER` endpoint-name and `n` TXT record format.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::thread;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::core::remote::ssh::cng::random_bytes;

pub const QUICK_SHARE_MDNS_TYPE: &str = "_FC9F5ED42C8A._tcp.local.";
const PCP_P2P_CLUSTER: u8 = 0x23;
const SERVICE_ID_HASH: [u8; 3] = [0xFC, 0x9F, 0x5E];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickShareDeviceType {
    Unknown = 0,
    Phone = 1,
    Tablet = 2,
    Laptop = 3,
}

impl QuickShareDeviceType {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Phone,
            2 => Self::Tablet,
            3 => Self::Laptop,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSharePeer {
    pub endpoint_id: String,
    pub display_name: String,
    pub device_type: QuickShareDeviceType,
    pub ip: IpAddr,
    pub port: u16,
}

/// Generates a random 4-char uppercase alphanumeric Nearby Connections endpoint ID.
pub fn generate_endpoint_id() -> String {
    const ALPHA: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut raw = [0u8; 4];
    let _ = random_bytes(&mut raw);
    raw.iter()
        .map(|&b| ALPHA[(b as usize) % ALPHA.len()] as char)
        .collect()
}

/// Encodes the mDNS service instance name (`Base64URL([0x23, ep[0..4], 0xFC, 0x9F, 0x5E, 0, 0])`).
pub fn encode_instance_name(endpoint_id: &str) -> String {
    let mut bytes = [0u8; 10];
    bytes[0] = PCP_P2P_CLUSTER;
    let ep = endpoint_id.as_bytes();
    for i in 0..4 {
        bytes[1 + i] = *ep.get(i).unwrap_or(&b'A');
    }
    bytes[5..8].copy_from_slice(&SERVICE_ID_HASH);
    bytes[8] = 0;
    bytes[9] = 0;
    base64url_encode(&bytes)
}

/// Decodes the 4-char `endpoint_id` from a Quick Share mDNS service instance label.
pub fn decode_instance_endpoint_id(instance_label: &str) -> Option<String> {
    let raw = base64url_decode(instance_label)?;
    if raw.len() < 8 {
        return None;
    }
    if raw[5..8] != SERVICE_ID_HASH {
        return None;
    }
    std::str::from_utf8(&raw[1..5]).ok().map(|s| s.to_owned())
}

/// Encodes the `n` TXT record (`endpoint_info`) advertising a visible Laptop device name.
pub fn encode_endpoint_info(device_name: &str, device_type: QuickShareDeviceType) -> Vec<u8> {
    // Byte 0: bits 7..5 = version (0), bit 4 = 0 (visible / name present), bits 3..1 = device_type
    let header = ((device_type as u8) & 0x07) << 1;
    let mut name_bytes = device_name.as_bytes();
    if name_bytes.len() > 64 {
        let mut end = 64;
        while end > 0 && !device_name.is_char_boundary(end) {
            end -= 1;
        }
        name_bytes = &name_bytes[..end];
    }
    let mut out = Vec::with_capacity(18 + name_bytes.len());
    out.push(header);
    // 2-byte random salt + 14-byte random metadata key (matches NearDrop/rquickshare public mode)
    let mut salt_and_key = [0u8; 16];
    if random_bytes(&mut salt_and_key).is_err() || salt_and_key.iter().all(|&b| b == 0) {
        salt_and_key = [
            0x53, 0x43, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66,
            0x77, 0x88,
        ];
    }
    out.extend_from_slice(&salt_and_key);
    out.push(name_bytes.len() as u8);
    out.extend_from_slice(name_bytes);
    out
}

/// Decodes `(device_type, display_name)` from a raw Nearby Share `endpoint_info` byte slice.
/// Accepts both the standard 18+-byte payload with embedded UTF-8 name AND Samsung One UI's
/// 17-byte header-only payload (returning an empty name so callers can fall back to the mDNS host).
pub fn decode_endpoint_info(raw: &[u8]) -> Option<(QuickShareDeviceType, String)> {
    if raw.len() < 17 {
        return None;
    }
    let header = raw[0];
    let device_type = QuickShareDeviceType::from_u8((header >> 1) & 0x07);
    let name_absent = (header & 0x10) != 0 || raw.len() == 17;
    if name_absent {
        return Some((device_type, String::new()));
    }
    let name_len = raw[17] as usize;
    if raw.len() < 18 + name_len {
        return Some((device_type, String::new()));
    }
    let name = String::from_utf8_lossy(&raw[18..18 + name_len])
        .trim()
        .to_owned();
    Some((device_type, name))
}

pub fn encode_txt_n_record(device_name: &str, device_type: QuickShareDeviceType) -> String {
    base64url_encode(&encode_endpoint_info(device_name, device_type))
}

pub fn decode_txt_n_record(txt_n: &str) -> Option<(QuickShareDeviceType, String)> {
    let raw = base64url_decode(txt_n)?;
    decode_endpoint_info(&raw)
}

/// Manages mDNS registration and peer discovery for Quick Share (`_FC9F5ED42C8A._tcp.local.`).
pub struct QuickShareMdns {
    daemon: ServiceDaemon,
    endpoint_id: String,
    device_name: String,
    listen_port: u16,
    registered_fullname: Option<String>,
    advertised_ips: Vec<Ipv4Addr>,
    peers: Arc<Mutex<HashMap<String, QuickSharePeer>>>,
}

impl QuickShareMdns {
    fn build_service_info(
        endpoint_id: &str,
        device_name: &str,
        listen_port: u16,
        advertise_ips: &[Ipv4Addr],
    ) -> Result<ServiceInfo, String> {
        let instance = encode_instance_name(endpoint_id);
        // Use an endpoint-scoped `.local.` hostname so Windows' built-in mDNSResponder
        // (`dnscache`) never collides with our A-records on the machine's OS hostname.
        let host_fqdn = format!("sc-{}.local.", endpoint_id.to_ascii_lowercase());
        let txt_n = encode_txt_n_record(device_name, QuickShareDeviceType::Laptop);
        let props = [("n", txt_n.as_str())];

        let mut clean_ips: Vec<Ipv4Addr> = advertise_ips
            .iter()
            .copied()
            .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local())
            .collect();
        clean_ips.sort();
        clean_ips.dedup();
        let ip_str = clean_ips
            .iter()
            .map(|ip| ip.to_string())
            .collect::<Vec<_>>()
            .join(",");

        let mut info = ServiceInfo::new(
            QUICK_SHARE_MDNS_TYPE,
            &instance,
            &host_fqdn,
            &ip_str,
            listen_port,
            &props[..],
        )
        .map_err(|e| format!("Quick Share mDNS ServiceInfo failed: {e}"))?;
        if clean_ips.is_empty() {
            info = info.enable_addr_auto();
        }
        Ok(info)
    }

    pub fn start(
        endpoint_id: &str,
        device_name: &str,
        listen_port: u16,
        advertise_ips: &[Ipv4Addr],
    ) -> Result<Self, String> {
        let daemon =
            ServiceDaemon::new().map_err(|e| format!("Quick Share mDNS daemon failed: {e}"))?;
        let peers: Arc<Mutex<HashMap<String, QuickSharePeer>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let info = Self::build_service_info(endpoint_id, device_name, listen_port, advertise_ips)?;
        let fullname = info.get_fullname().to_owned();
        daemon
            .register(info)
            .map_err(|e| format!("Quick Share mDNS register failed: {e}"))?;

        let rx = daemon
            .browse(QUICK_SHARE_MDNS_TYPE)
            .map_err(|e| format!("Quick Share mDNS browse failed: {e}"))?;
        let local_ep = endpoint_id.to_owned();
        let peers_bg = Arc::clone(&peers);
        let _ = thread::Builder::new()
            .name("sc-qs-mdns".to_owned())
            .spawn(move || {
                let mut fullname_to_ep: HashMap<String, String> = HashMap::new();
                while let Ok(ev) = rx.recv() {
                    match ev {
                        ServiceEvent::ServiceResolved(info) => {
                            let full = info.get_fullname().to_owned();
                            let inst_label = full.split('.').next().unwrap_or("");
                            let Some(ep_id) = decode_instance_endpoint_id(inst_label) else {
                                continue;
                            };
                            if ep_id == local_ep {
                                continue;
                            }
                            let Some(ip) = info
                                .get_addresses()
                                .iter()
                                .copied()
                                .find(|a| a.is_ipv4() && !a.is_loopback())
                                .or_else(|| info.get_addresses().iter().copied().next())
                            else {
                                continue;
                            };
                            let host_fallback = info
                                .get_hostname()
                                .trim_end_matches('.')
                                .trim_end_matches(".local")
                                .trim()
                                .to_owned();
                            let (device_type, parsed_name) = info
                                .get_properties()
                                .get_property_val_str("n")
                                .and_then(decode_txt_n_record)
                                .unwrap_or((QuickShareDeviceType::Phone, String::new()));
                            let display_name = if !parsed_name.is_empty() {
                                parsed_name
                            } else if !host_fallback.is_empty() {
                                host_fallback
                            } else {
                                format!("Android ({ep_id})")
                            };
                            let peer = QuickSharePeer {
                                endpoint_id: ep_id.clone(),
                                display_name,
                                device_type,
                                ip,
                                port: info.get_port(),
                            };
                            fullname_to_ep.insert(full, ep_id.clone());
                            if let Ok(mut map) = peers_bg.lock() {
                                map.insert(ep_id, peer);
                            }
                        }
                        ServiceEvent::ServiceRemoved(_, full) => {
                            if let Some(ep_id) = fullname_to_ep.remove(&full) {
                                if let Ok(mut map) = peers_bg.lock() {
                                    map.remove(&ep_id);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });

        Ok(Self {
            daemon,
            endpoint_id: endpoint_id.to_owned(),
            device_name: device_name.to_owned(),
            listen_port,
            registered_fullname: Some(fullname),
            advertised_ips: advertise_ips.to_vec(),
            peers,
        })
    }

    /// Re-registers the mDNS service record when the machine's LAN or Hotspot IPv4 addresses change.
    pub fn update_addresses(&mut self, advertise_ips: &[Ipv4Addr]) {
        let mut clean: Vec<Ipv4Addr> = advertise_ips
            .iter()
            .copied()
            .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local())
            .collect();
        clean.sort();
        clean.dedup();
        if clean == self.advertised_ips {
            return;
        }
        if let Ok(info) = Self::build_service_info(
            &self.endpoint_id,
            &self.device_name,
            self.listen_port,
            &clean,
        ) {
            let fullname = info.get_fullname().to_owned();
            if self.daemon.register(info).is_ok() {
                self.registered_fullname = Some(fullname);
                self.advertised_ips = clean;
            }
        }
    }

    pub fn advertised_ips(&self) -> &[Ipv4Addr] {
        &self.advertised_ips
    }

    pub fn snapshot(&self) -> Vec<QuickSharePeer> {
        let mut out: Vec<QuickSharePeer> = self
            .peers
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
        out
    }
}

impl Drop for QuickShareMdns {
    fn drop(&mut self) {
        if let Some(full) = self.registered_fullname.take() {
            let _ = self.daemon.unregister(&full);
        }
        let _ = self.daemon.shutdown();
    }
}

// -----------------------------------------------------------------------------
// Compact Pure-Rust Base64URL (RFC 4648 §5, no padding)
// -----------------------------------------------------------------------------

pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4 + 2) / 3);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16)
            | ((input[i + 1] as u32) << 8)
            | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
    }
    out
}

pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim_end_matches('=');
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6)
            | (vals[i + 3] as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
        i += 4;
    }
    let rem = vals.len() - i;
    if rem == 2 {
        let n = ((vals[i] as u32) << 18) | ((vals[i + 1] as u32) << 12);
        out.push(((n >> 16) & 0xFF) as u8);
    } else if rem == 3 {
        let n = ((vals[i] as u32) << 18)
            | ((vals[i + 1] as u32) << 12)
            | ((vals[i + 2] as u32) << 6);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
    } else if rem == 1 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_share_mdns_instance_and_txt_roundtrip() {
        let inst = encode_instance_name("SC9X");
        assert_eq!(decode_instance_endpoint_id(&inst).as_deref(), Some("SC9X"));

        let txt = encode_txt_n_record("My-Laptop-電腦", QuickShareDeviceType::Laptop);
        let (dtype, name) = decode_txt_n_record(&txt).unwrap();
        assert_eq!(dtype, QuickShareDeviceType::Laptop);
        assert_eq!(name, "My-Laptop-電腦");
    }
}
