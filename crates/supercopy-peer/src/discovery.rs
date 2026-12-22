//! Cross-platform mDNS (`_supercopy._tcp.local.`) nearby PC discovery for Windows, Linux & macOS.

use crate::identity::{DeviceIdentity, PeerOs};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::thread;

pub const MDNS_SERVICE_TYPE: &str = "_supercopy._tcp.local.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportKind {
    WifiDirect,
    Lan,
    QuickShare,
    LocalSend,
}

impl TransportKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::WifiDirect => "Wi-Fi Direct",
            Self::Lan => "LAN",
            Self::QuickShare => "Quick Share",
            Self::LocalSend => "LocalSend",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub display_name: String,
    pub os: PeerOs,
    pub ip: Option<IpAddr>,
    pub port: u16,
    pub transport: TransportKind,
    /// Optional Windows Wi-Fi Direct DeviceInformation ID when discovered via WFD radio.
    pub wfd_device_id: Option<String>,
    /// Optional protocol-specific metadata (e.g. LocalSend `https:<fingerprint>` or Quick Share endpoint id).
    pub protocol_meta: Option<String>,
    pub remembered: bool,
}

/// Manages mDNS advertisement (when discoverable) and continuous nearby peer browsing.
pub struct DiscoveryService {
    daemon: ServiceDaemon,
    registered_fullname: Option<String>,
    peers: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
}

impl DiscoveryService {
    pub fn start(local: &DeviceIdentity, advertise_port: Option<u16>) -> Result<Self, String> {
        let daemon = ServiceDaemon::new().map_err(|e| format!("mDNS daemon failed: {e}"))?;
        let peers: Arc<Mutex<HashMap<String, DiscoveredPeer>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let mut registered_fullname = None;
        if let Some(port) = advertise_port {
            let instance = format!("{}-{}", sanitize_instance(&local.hostname), &local.device_id[..6]);
            let host_fqdn = format!("{}.local.", sanitize_instance(&local.hostname));
            let props = [
                ("id", local.device_id.as_str()),
                ("name", local.hostname.as_str()),
                ("os", local.os.as_tag()),
                ("ver", "4"),
                ("pin", "1"),
            ];
            let info = ServiceInfo::new(
                MDNS_SERVICE_TYPE,
                &instance,
                &host_fqdn,
                "",
                port,
                &props[..],
            )
            .map_err(|e| format!("mDNS ServiceInfo failed: {e}"))?
            .enable_addr_auto();
            registered_fullname = Some(info.get_fullname().to_owned());
            daemon
                .register(info)
                .map_err(|e| format!("mDNS register failed: {e}"))?;
        }

        let rx = daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|e| format!("mDNS browse failed: {e}"))?;
        let local_id = local.device_id.clone();
        let peers_bg = Arc::clone(&peers);
        let _ = thread::Builder::new()
            .name("sc-mdns-browse".to_owned())
            .spawn(move || {
                let mut fullname_to_id: HashMap<String, String> = HashMap::new();
                while let Ok(ev) = rx.recv() {
                    match ev {
                        ServiceEvent::ServiceResolved(info) => {
                            let props = info.get_properties();
                            let id = props
                                .get_property_val_str("id")
                                .unwrap_or_default()
                                .trim()
                                .to_ascii_lowercase();
                            if id.is_empty() || id == local_id {
                                continue;
                            }
                            let name = props
                                .get_property_val_str("name")
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| info.get_fullname())
                                .to_owned();
                            let os = props
                                .get_property_val_str("os")
                                .map(PeerOs::from_tag)
                                .unwrap_or(PeerOs::Unknown);
                            let ip = info
                                .get_addresses()
                                .iter()
                                .copied()
                                .find(|a| a.is_ipv4() && !a.is_loopback())
                                .or_else(|| info.get_addresses().iter().copied().next());
                            let peer = DiscoveredPeer {
                                device_id: id.clone(),
                                display_name: name,
                                os,
                                ip,
                                port: info.get_port(),
                                transport: TransportKind::Lan,
                                wfd_device_id: None,
                                protocol_meta: None,
                                remembered: false,
                            };
                            fullname_to_id.insert(info.get_fullname().to_owned(), id.clone());
                            if let Ok(mut map) = peers_bg.lock() {
                                map.insert(id, peer);
                            }
                        }
                        ServiceEvent::ServiceRemoved(_, fullname) => {
                            if let Some(id) = fullname_to_id.remove(&fullname) {
                                if let Ok(mut map) = peers_bg.lock() {
                                    map.remove(&id);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });

        Ok(Self {
            daemon,
            registered_fullname,
            peers,
        })
    }

    pub fn snapshot(&self, is_remembered: impl Fn(&str) -> bool) -> Vec<DiscoveredPeer> {
        let mut list: Vec<DiscoveredPeer> = self
            .peers
            .lock()
            .map(|m| {
                m.values()
                    .cloned()
                    .map(|mut p| {
                        p.remembered = is_remembered(&p.device_id);
                        p
                    })
                    .collect()
            })
            .unwrap_or_default();
        list.sort_by(|a, b| {
            b.remembered
                .cmp(&a.remembered)
                .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
        });
        list
    }
}

impl Drop for DiscoveryService {
    fn drop(&mut self) {
        if let Some(full) = self.registered_fullname.take() {
            let _ = self.daemon.unregister(&full);
        }
        let _ = self.daemon.shutdown();
    }
}

fn sanitize_instance(s: &str) -> String {
    let clean: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    if clean.is_empty() {
        "SuperCopy".to_owned()
    } else {
        clean
    }
}
