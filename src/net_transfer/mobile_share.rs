//! Unified Mobile Share Coordinator (`Android Quick Share` + `LocalSend v2` + `Trusted Devices`
//! + `Quick Save` policy) for SuperCopy's LAN & Mobile Hotspot workspaces.

use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use supercopy_peer::{DiscoveredPeer, PeerOs, TransportKind};

use crate::net_transfer::localsend::{
    self, LocalSendEvent, LocalSendIncomingOffer, LocalSendPeer, LocalSendServer,
};
use crate::net_transfer::quick_share::{
    self, QuickShareBleWake, QuickShareDeviceType, QuickShareEvent, QuickShareIncomingOffer,
    QuickShareServer,
};

/// Unified incoming transfer offer from Android Quick Share or LocalSend v2.
#[derive(Debug, Clone)]
pub struct IncomingMobileOffer {
    pub protocol_tag: String, // "quick_share" | "localsend"
    pub protocol_label: String, // "Quick Share" | "LocalSend"
    pub sender_id: String,
    pub sender_name: String,
    pub auth_pin: Option<String>,
    pub file_count: usize,
    pub sample_names: Vec<String>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct IncomingMobileDecision {
    pub accepted: bool,
    pub remember_device: bool,
}

pub type MobileApprovalFn =
    Arc<dyn Fn(&IncomingMobileOffer) -> IncomingMobileDecision + Send + Sync>;

#[derive(Debug, Clone)]
pub enum MobileShareUiEvent {
    Progress {
        protocol_label: String,
        peer_name: String,
        file_name: String,
        bytes_done: u64,
        bytes_total: u64,
    },
    Completed {
        protocol_label: String,
        peer_name: String,
        saved_paths: Vec<PathBuf>,
        total_bytes: u64,
    },
    Rejected {
        protocol_label: String,
        peer_name: String,
    },
    TextReceived {
        peer_name: String,
        text: String,
    },
    Error(String),
}

pub type MobileShareEventFn = Arc<dyn Fn(MobileShareUiEvent) + Send + Sync>;

/// Persistent trust store for remembered mobile devices (`%APPDATA%\SuperCopy\mobile_trusted.json`).
#[derive(Debug, Default)]
pub struct MobileTrustedStore {
    path: PathBuf,
    entries: HashMap<String, String>, // "<protocol>:<sender_id>" -> display_name
}

impl MobileTrustedStore {
    pub fn load_default() -> Self {
        let path = crate::platform::portable::resolve_data_dir().join("mobile_trusted.json");
        Self::load_from(path)
    }

    pub fn load_from(path: PathBuf) -> Self {
        let mut entries = HashMap::new();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(crate::net_transfer::localsend::protocol::JsonVal::Obj(map)) =
                crate::net_transfer::localsend::protocol::parse_json(&raw)
            {
                for (k, v) in map {
                    if let Some(name) = v.as_str() {
                        entries.insert(k, name.to_owned());
                    }
                }
            }
        }
        Self { path, entries }
    }

    fn key(protocol_tag: &str, sender_id: &str) -> String {
        format!(
            "{}:{}",
            protocol_tag.trim().to_ascii_lowercase(),
            sender_id.trim().to_ascii_lowercase()
        )
    }

    pub fn is_trusted(&self, protocol_tag: &str, sender_id: &str) -> bool {
        if sender_id.trim().is_empty() {
            return false;
        }
        self.entries.contains_key(&Self::key(protocol_tag, sender_id))
    }

    pub fn trust(&mut self, protocol_tag: &str, sender_id: &str, display_name: &str) {
        if sender_id.trim().is_empty() {
            return;
        }
        self.entries
            .insert(Self::key(protocol_tag, sender_id), display_name.to_owned());
        self.save();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.save();
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    pub fn default_count() -> usize {
        Self::load_default().count()
    }

    pub fn clear_default() -> usize {
        let mut store = Self::load_default();
        let n = store.count();
        store.clear();
        n
    }

    fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let pairs: Vec<String> = self
            .entries
            .iter()
            .map(|(k, v)| {
                format!(
                    "\"{}\":\"{}\"",
                    crate::net_transfer::localsend::protocol::escape_json(k),
                    crate::net_transfer::localsend::protocol::escape_json(v)
                )
            })
            .collect();
        let json = format!("{{{}}}", pairs.join(","));
        let _ = fs::write(&self.path, json);
    }
}

/// Active unified Mobile Share controller running Quick Share + LocalSend v2 in parallel.
pub struct MobileShareController {
    quick_share: Option<QuickShareServer>,
    localsend: Option<LocalSendServer>,
    ble_wake: Option<QuickShareBleWake>,
    quick_save: Arc<AtomicBool>,
    trusted: Arc<Mutex<MobileTrustedStore>>,
    device_name: String,
    startup_notes: Vec<String>,
}

impl MobileShareController {
    pub fn start(
        device_name: String,
        receive_dir: PathBuf,
        localsend_port: u16,
        quick_save_initial: bool,
        extra_ips: &[Ipv4Addr],
        approve_ui: MobileApprovalFn,
        on_event: MobileShareEventFn,
    ) -> Result<Self, String> {
        let quick_save = Arc::new(AtomicBool::new(quick_save_initial));
        let trusted = Arc::new(Mutex::new(MobileTrustedStore::load_default()));
        let mut startup_notes = Vec::new();

        // Quick Share approval & event bridges
        let qs_save = Arc::clone(&quick_save);
        let qs_trust = Arc::clone(&trusted);
        let qs_ui = Arc::clone(&approve_ui);
        let qs_approve: quick_share::QuickShareApprovalFn = Arc::new(move |offer: &QuickShareIncomingOffer| {
            if qs_save.load(Ordering::Acquire) {
                return true;
            }
            if qs_trust
                .lock()
                .map(|t| t.is_trusted("quick_share", &offer.sender_id))
                .unwrap_or(false)
            {
                return true;
            }
            let unified = IncomingMobileOffer {
                protocol_tag: "quick_share".to_owned(),
                protocol_label: "Quick Share".to_owned(),
                sender_id: offer.sender_id.clone(),
                sender_name: offer.sender_name.clone(),
                auth_pin: Some(offer.auth_pin.clone()),
                file_count: offer.files.len(),
                sample_names: offer.files.iter().take(5).map(|f| f.name.clone()).collect(),
                total_bytes: offer.total_bytes,
            };
            let decision = qs_ui(&unified);
            if decision.accepted && decision.remember_device {
                if let Ok(mut t) = qs_trust.lock() {
                    t.trust("quick_share", &offer.sender_id, &offer.sender_name);
                }
            }
            decision.accepted
        });

        let qs_ev_cb = Arc::clone(&on_event);
        let qs_event: quick_share::QuickShareEventFn = Arc::new(move |ev| match ev {
            QuickShareEvent::IncomingProgress {
                sender_name,
                file_name,
                bytes_done,
                bytes_total,
            } => qs_ev_cb(MobileShareUiEvent::Progress {
                protocol_label: "Quick Share".to_owned(),
                peer_name: sender_name,
                file_name,
                bytes_done,
                bytes_total,
            }),
            QuickShareEvent::IncomingCompleted {
                sender_name,
                saved_paths,
                total_bytes,
            } => qs_ev_cb(MobileShareUiEvent::Completed {
                protocol_label: "Quick Share".to_owned(),
                peer_name: sender_name,
                saved_paths,
                total_bytes,
            }),
            QuickShareEvent::IncomingRejected { sender_name } => {
                qs_ev_cb(MobileShareUiEvent::Rejected {
                    protocol_label: "Quick Share".to_owned(),
                    peer_name: sender_name,
                })
            }
            QuickShareEvent::IncomingText { sender_name, text } => {
                qs_ev_cb(MobileShareUiEvent::TextReceived {
                    peer_name: sender_name,
                    text,
                })
            }
            QuickShareEvent::Error(e) => qs_ev_cb(MobileShareUiEvent::Error(format!("Quick Share: {e}"))),
        });

        let quick_share = match QuickShareServer::start(
            device_name.clone(),
            receive_dir.clone(),
            Ipv4Addr::UNSPECIFIED,
            extra_ips,
            true,
            qs_approve,
            qs_event,
        ) {
            Ok(srv) => Some(srv),
            Err(e) => {
                startup_notes.push(format!("Quick Share: {e}"));
                None
            }
        };

        // LocalSend v2 approval & event bridges
        let ls_save = Arc::clone(&quick_save);
        let ls_trust = Arc::clone(&trusted);
        let ls_ui = Arc::clone(&approve_ui);
        let ls_approve: localsend::LocalSendApprovalFn = Arc::new(move |offer: &LocalSendIncomingOffer| {
            if ls_save.load(Ordering::Acquire) {
                return true;
            }
            if ls_trust
                .lock()
                .map(|t| t.is_trusted("localsend", &offer.sender_fingerprint))
                .unwrap_or(false)
            {
                return true;
            }
            let unified = IncomingMobileOffer {
                protocol_tag: "localsend".to_owned(),
                protocol_label: "LocalSend".to_owned(),
                sender_id: offer.sender_fingerprint.clone(),
                sender_name: offer.sender_alias.clone(),
                auth_pin: None,
                file_count: offer.files.len(),
                sample_names: offer
                    .files
                    .iter()
                    .take(5)
                    .map(|f| f.file_name.clone())
                    .collect(),
                total_bytes: offer.total_bytes,
            };
            let decision = ls_ui(&unified);
            if decision.accepted && decision.remember_device {
                if let Ok(mut t) = ls_trust.lock() {
                    t.trust("localsend", &offer.sender_fingerprint, &offer.sender_alias);
                }
            }
            decision.accepted
        });

        let ls_ev_cb = Arc::clone(&on_event);
        let ls_event: localsend::LocalSendEventFn = Arc::new(move |ev| match ev {
            LocalSendEvent::IncomingProgress {
                sender_alias,
                file_name,
                bytes_done,
                bytes_total,
            } => ls_ev_cb(MobileShareUiEvent::Progress {
                protocol_label: "LocalSend".to_owned(),
                peer_name: sender_alias,
                file_name,
                bytes_done,
                bytes_total,
            }),
            LocalSendEvent::IncomingCompleted {
                sender_alias,
                saved_paths,
                total_bytes,
            } => ls_ev_cb(MobileShareUiEvent::Completed {
                protocol_label: "LocalSend".to_owned(),
                peer_name: sender_alias,
                saved_paths,
                total_bytes,
            }),
            LocalSendEvent::IncomingRejected { sender_alias } => {
                ls_ev_cb(MobileShareUiEvent::Rejected {
                    protocol_label: "LocalSend".to_owned(),
                    peer_name: sender_alias,
                })
            }
            LocalSendEvent::Error(e) => {
                ls_ev_cb(MobileShareUiEvent::Error(format!("LocalSend: {e}")))
            }
        });

        let localsend = match LocalSendServer::start(
            device_name.clone(),
            receive_dir,
            Ipv4Addr::UNSPECIFIED,
            localsend_port,
            true,
            true,
            ls_approve,
            ls_event,
        ) {
            Ok(srv) => Some(srv),
            Err(e) => {
                startup_notes.push(format!("LocalSend: {e}"));
                None
            }
        };

        if quick_share.is_none() && localsend.is_none() {
            return Err(startup_notes.join("; "));
        }

        // Optional Win10+ BLE 0xFE2C Fast Initiation wake beacon (never fails startup if unavailable).
        let ble_wake = QuickShareBleWake::start().ok();

        Ok(Self {
            quick_share,
            localsend,
            ble_wake,
            quick_save,
            trusted,
            device_name,
            startup_notes,
        })
    }

    pub fn set_quick_save(&self, enabled: bool) {
        self.quick_save.store(enabled, Ordering::Release);
    }

    pub fn quick_save_enabled(&self) -> bool {
        self.quick_save.load(Ordering::Acquire)
    }

    pub fn localsend_port(&self) -> Option<u16> {
        self.localsend.as_ref().map(|s| s.listen_addr.port())
    }

    pub fn quick_share_port(&self) -> Option<u16> {
        self.quick_share.as_ref().map(|s| s.listen_addr.port())
    }

    pub fn ble_active(&self) -> bool {
        self.ble_wake.is_some()
    }

    pub fn startup_notes(&self) -> &[String] {
        &self.startup_notes
    }

    pub fn announce_now(&self) {
        if let Some(ls) = &self.localsend {
            ls.announce_now();
        }
    }

    pub fn localsend_device_info(&self) -> Option<localsend::LocalSendDeviceInfo> {
        self.localsend.as_ref().map(|s| s.device_info.clone())
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn trusted_count(&self) -> usize {
        self.trusted.lock().map(|t| t.count()).unwrap_or(0)
    }

    pub fn clear_trusted(&self) -> usize {
        if let Ok(mut t) = self.trusted.lock() {
            let n = t.count();
            t.clear();
            n
        } else {
            0
        }
    }

    /// Snapshots all discovered Quick Share & LocalSend v2 devices as unified [`DiscoveredPeer`]s.
    pub fn discovered_peers(&self) -> Vec<DiscoveredPeer> {
        let mut out = Vec::new();
        let trust = self.trusted.lock().ok();
        if let Some(qs) = &self.quick_share {
            for p in qs.discovered_peers() {
                let remembered = trust
                    .as_ref()
                    .map(|t| t.is_trusted("quick_share", &p.endpoint_id))
                    .unwrap_or(false);
                let os = match p.device_type {
                    QuickShareDeviceType::Phone | QuickShareDeviceType::Tablet => PeerOs::Android,
                    QuickShareDeviceType::Laptop => PeerOs::Windows,
                    QuickShareDeviceType::Unknown => PeerOs::Android,
                };
                out.push(DiscoveredPeer {
                    device_id: format!("qs:{}", p.endpoint_id),
                    display_name: p.display_name,
                    os,
                    ip: Some(p.ip),
                    port: p.port,
                    transport: TransportKind::QuickShare,
                    wfd_device_id: None,
                    protocol_meta: Some(p.endpoint_id),
                    remembered,
                });
            }
        }
        if let Some(ls) = &self.localsend {
            for p in ls.discovered_peers() {
                let remembered = trust
                    .as_ref()
                    .map(|t| t.is_trusted("localsend", &p.fingerprint))
                    .unwrap_or(false);
                let model_low = p.device_model.to_ascii_lowercase();
                let os = if model_low.contains("iphone")
                    || model_low.contains("ipad")
                    || model_low.contains("ios")
                {
                    PeerOs::Ios
                } else if model_low.contains("mac") || model_low.contains("darwin") {
                    PeerOs::MacOs
                } else if model_low.contains("android")
                    || p.device_type.eq_ignore_ascii_case("mobile")
                {
                    PeerOs::Android
                } else if model_low.contains("windows") {
                    PeerOs::Windows
                } else if model_low.contains("linux") {
                    PeerOs::Linux
                } else {
                    PeerOs::Unknown
                };
                out.push(DiscoveredPeer {
                    device_id: format!("ls:{}", p.fingerprint),
                    display_name: p.alias,
                    os,
                    ip: Some(IpAddr::V4(p.ip)),
                    port: p.port,
                    transport: TransportKind::LocalSend,
                    wfd_device_id: None,
                    protocol_meta: Some(format!("{}:{}", p.protocol, p.fingerprint)),
                    remembered,
                });
            }
        }
        out
    }
}

/// Sends files to a mobile peer discovered via Quick Share or LocalSend v2.
pub fn send_files_to_mobile_peer(
    peer: &DiscoveredPeer,
    local_device_name: &str,
    local_ls_info: Option<&localsend::LocalSendDeviceInfo>,
    files: &[PathBuf],
    on_pin: impl Fn(&str),
    on_progress: impl Fn(&str, u64, u64),
    cancel: &AtomicBool,
) -> Result<u64, String> {
    let ip = peer
        .ip
        .ok_or("Selected mobile peer does not have a resolved IP address")?;
    match peer.transport {
        TransportKind::QuickShare => {
            let addr = SocketAddr::new(ip, peer.port);
            quick_share::send_files_to_quick_share_peer(
                addr,
                local_device_name,
                files,
                on_pin,
                on_progress,
                cancel,
            )
        }
        TransportKind::LocalSend => {
            let IpAddr::V4(v4) = ip else {
                return Err("LocalSend peer requires IPv4 address".to_owned());
            };
            let (protocol, fingerprint) = peer
                .protocol_meta
                .as_deref()
                .and_then(|m| m.split_once(':'))
                .unwrap_or(("https", ""));
            let ls_peer = LocalSendPeer {
                alias: peer.display_name.clone(),
                version: "2.0".to_owned(),
                device_model: String::new(),
                device_type: "mobile".to_owned(),
                fingerprint: fingerprint.to_owned(),
                ip: v4,
                port: peer.port,
                protocol: protocol.to_owned(),
            };
            let fallback_info = localsend::LocalSendDeviceInfo {
                alias: local_device_name.to_owned(),
                device_model: "Windows (SuperCopy)".to_owned(),
                device_type: "desktop".to_owned(),
                fingerprint: "SUPERCOPY".to_owned(),
                port: localsend::LOCALSEND_DEFAULT_PORT,
                protocol: "https".to_owned(),
            };
            let info = local_ls_info.unwrap_or(&fallback_info);
            localsend::send_files_to_localsend_peer(&ls_peer, info, files, on_progress, cancel)
        }
        _ => Err("Unsupported transport for mobile share".to_owned()),
    }
}
