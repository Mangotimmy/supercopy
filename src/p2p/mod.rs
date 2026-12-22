//! A direct radio link only supplies an IP pair. Authentication and transfer use v3.
mod ble_beacon;
mod hotspot;
pub use hotspot::{
    format_password_for_display, format_wifi_qr_payload, generate_easy_password,
    validate_hotspot_password, CODE_PREFIX as HOTSPOT_CODE_PREFIX,
};
mod wifi_direct;

pub use supercopy_peer::{
    format_pin, generate_pin, ClientAuthMode, DeviceIdentity, DiscoveredPeer, DiscoveryService,
    PeerOs, PinGuard, TransportKind, TrustedPeer, TrustedPeerStore,
};

/// Active Wi-Fi Direct peer scanner handle; stops scanning when dropped.
pub struct WfdPeerScanner(#[allow(dead_code)] wifi_direct::PeerScanner);

/// Starts continuous Wi-Fi Direct nearby SuperCopy PC discovery (Win10+), emitting each found PC
/// as a [`DiscoveredPeer`] with `TransportKind::WifiDirect`.
pub fn start_wfd_peer_scanner(
    on_peer: impl Fn(DiscoveredPeer) + Send + 'static,
) -> Result<WfdPeerScanner, String> {
    if !wireless_available() {
        return Err(crate::ui::i18n::t("direct.unsupported_windows").into());
    }
    let local = DeviceIdentity::load_or_create();
    let scanner = wifi_direct::PeerScanner::start(local.device_id, move |info| {
        let remembered = TrustedPeerStore::load_default().is_remembered(&info.device_id);
        on_peer(DiscoveredPeer {
            device_id: info.device_id,
            display_name: info.display_name,
            os: PeerOs::Windows,
            ip: None,
            port: info.port,
            transport: TransportKind::WifiDirect,
            wfd_device_id: Some(info.wfd_device_id),
            protocol_meta: None,
            remembered,
        });
    })
    .map_err(|e| e.to_string())?;
    Ok(WfdPeerScanner(scanner))
}

use crate::net_transfer::{
    duplex_session::*,
    engine::{local_hostname, ShareSessionRole, UiEventSink},
    share_code::{self, ShareTransportMode},
    v3_session,
};
use std::{
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct HotspotInvitation {
    pub ssid: String,
    pub password: String,
    pub code: String,
    pub wifi_qr_payload: String,
    pub host_ip: Ipv4Addr,
}
impl std::fmt::Debug for HotspotInvitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HotspotInvitation")
    }
}

#[derive(Clone, Debug)]
pub enum State {
    HotspotReady(HotspotInvitation),
    Discoverable {
        pin: String,
        port: u16,
    },
    PinRotated {
        new_pin: String,
    },
    NearbyPeers(Vec<DiscoveredPeer>),
    Idle,
    Advertising,
    Scanning,
    Connecting,
    FirewallWarning,
    NearbyBle {
        name: String,
    },
    Connected {
        peer_name: String,
        local_ip: Ipv4Addr,
        peer_ip: Ipv4Addr,
    },
    Error(String),
}
pub struct Controller {
    pub id: u32,
    pub session: DuplexSessionController,
    pub state: State,
    pub code: String,
    pub port: u16,
    pub hotspot: bool,
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.session.cancel.store(true, Ordering::Release);
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Com::CoUninitialize() }
    }
}

/// The direct-radio projections require Windows 10 or newer.
pub fn wireless_available() -> bool {
    crate::ui::d2d_backend::query_windows_build() >= 10240
}

impl Controller {
    pub fn start(
        code: Option<String>,
        dest: PathBuf,
        sink: UiEventSink,
        lan_port: u16,
        hotspot_host: bool,
        custom_hotspot_password: Option<String>,
        sha256_verify: bool,
    ) -> Result<Self, String> {
        if !wireless_available() {
            return Err(crate::ui::i18n::t("direct.unsupported_windows").into());
        }
        let hosting = code.is_none();
        let is_hotspot = hotspot_host || code.as_ref().is_some_and(|code| code.starts_with(HOTSPOT_CODE_PREFIX));
        let (code, id, secret, port, hotspot_peer) = if let Some(code) = code {
            let raw = code.strip_prefix(HOTSPOT_CODE_PREFIX).unwrap_or(&code);
            let payload = share_code::decode_share_code(raw)?;
            let [ep] = payload.endpoints.as_slice() else {
                return Err("Invalid pairing code".into());
            };
            let endpoint_ok = if is_hotspot { *ep.ip() == Ipv4Addr::new(192, 168, 137, 1) } else { ep.ip().is_unspecified() };
            if !endpoint_ok
                || ep.port() == 0
                || payload.mode != ShareTransportMode::Tcp
            {
                return Err("Invalid Wi-Fi Direct pairing code".into());
            }
            (
                code,
                payload.session_id,
                payload.session_secret.ok_or("Missing pairing secret")?,
                ep.port(),
                is_hotspot.then_some(*ep.ip()),
            )
        } else {
            let id = share_code::generate_session_id();
            // Use the existing SuperCopy inbound rule range, excluding the discovery listener.
            let mut port = 53319 + (id % 32) as u16;
            if port == lan_port {
                port = if port == 53350 { 53319 } else { port + 1 };
            }
            let (code, key) = share_code::encode_v3_share_code(
                ShareTransportMode::Tcp,
                id,
                vec![SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)],
                None,
            )?;
            (if hotspot_host { String::new() } else { code }, id, key, port, None)
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (outbound_tx, batches) = mpsc::channel();
        let (clipboard_tx, clips) = mpsc::channel();
        let session = DuplexSessionController {
            cancel: cancel.clone(),
            outbound_tx,
            clipboard_tx,
        };
        std::thread::Builder::new()
            .name("supercopy-wfd".into())
            .spawn(move || {
                let work = || -> Result<(), String> {
                    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                    unsafe {
                        CoInitializeEx(None, COINIT_MULTITHREADED)
                            .ok()
                            .map_err(|e| e.to_string())?;
                    }
                    let _apt = Apartment;
                    let radio_link;
                    let mut _hotspot_link = None;
                    let (local, remote, peer_name, interface) = if hotspot_host {
                        let (guard, interface, ssid, password) =
                            hotspot::start(id, custom_hotspot_password.as_deref(), &cancel)?;
                        _hotspot_link = Some(guard);
                        let payload = share_code::ShareCodePayload {
                            version: share_code::SHARE_CODE_VERSION_V3,
                            mode: ShareTransportMode::Tcp,
                            session_id: id,
                            endpoints: vec![SocketAddrV4::new(interface.ip, port)],
                            tunnel_slug: None,
                            session_secret: Some(secret),
                        };
                        let code = format!("{HOTSPOT_CODE_PREFIX}{}", share_code::encode_share_code(&payload)?);
                        let wifi_qr_payload = hotspot::format_wifi_qr_payload(&ssid, &password);
                        sink.direct(
                            id,
                            State::HotspotReady(HotspotInvitation {
                                ssid,
                                password,
                                code,
                                wifi_qr_payload,
                                host_ip: interface.ip,
                            }),
                        );
                        (interface.ip, None, String::new(), Some(interface))
                    } else if let Some(host) = hotspot_peer {
                        (hotspot::peer_interface(host)?, Some(host), String::new(), None)
                    } else {
                        let watch_sink = sink.clone();
                        let watcher = ble_beacon::Watcher::start(move |peer| {
                            watch_sink.direct(id, State::NearbyBle { name: peer.name });
                        }).ok();
                        let mut fingerprint = [0; 6];
                        fingerprint[..4].copy_from_slice(&id.to_be_bytes());
                        fingerprint[4..].copy_from_slice(&port.to_be_bytes());
                        let beacon = hosting.then(|| ble_beacon::payload(fingerprint, &local_hostname()))
                            .and_then(|payload| ble_beacon::Publisher::start(&payload).ok());
                        radio_link = wifi_direct::establish(hosting, id, port, &cancel, |s| sink.direct(id, s))?;
                        drop(watcher);
                        drop(beacon);
                        (radio_link.local, Some(radio_link.remote), radio_link.name.clone(), None)
                    };
                    if hosting && !crate::net_transfer::firewall::check_inbound_firewall_status_for_port(port).allowed {
                        sink.direct(id, State::FirewallWarning);
                    }
                    let deadline = Instant::now() + Duration::from_secs(if hotspot_host { 180 } else { 25 });
                    let active = || !cancel.load(Ordering::Acquire) && Instant::now() < deadline;
                    let (mut stream, peer_ip) = if hosting {
                        let listener = TcpListener::bind((local, port)).map_err(|e| e.to_string())?;
                        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
                        loop {
                            if !active() { return Err("TCP accept timeout".into()); }
                            match listener.accept() {
                                Ok((socket, std::net::SocketAddr::V4(addr)))
                                    if remote == Some(*addr.ip()) || interface.is_some_and(|nic| hotspot::on_link(nic.ip, *addr.ip(), nic.prefix_len)) =>
                                { break (socket, *addr.ip()); }
                                Ok(_) => continue,
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(60)),
                                Err(e) => return Err(e.to_string()),
                            }
                        }
                    } else {
                        let peer_ip = remote.ok_or("Missing direct peer address")?;
                        loop {
                            match connect_on_interface(SocketAddrV4::new(peer_ip, port),
                                Some(SocketAddrV4::new(local, 0)), Duration::from_secs(2)) {
                                Ok(socket) => break (socket, peer_ip),
                                Err(_) if active() => std::thread::sleep(Duration::from_millis(150)),
                                Err(e) => return Err(e),
                            }
                        }
                    };
                    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
                    stream
                        .set_read_timeout(Some(Duration::from_secs(8)))
                        .map_err(|e| e.to_string())?;
                    stream
                        .set_write_timeout(Some(Duration::from_secs(8)))
                        .map_err(|e| e.to_string())?;
                    let codec = if hosting {
                        v3_session::accept_v3_host_codec(&mut stream, id, &secret)?
                    } else {
                        v3_session::connect_v3_peer_codec(&mut stream, id, &secret)?
                    };
                    let (writer, reader) = codec.into_split()?;
                    if cancel.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    sink.direct(
                        id,
                        State::Connected {
                            peer_name: if peer_name.is_empty() { peer_ip.to_string() } else { peer_name.clone() },
                            local_ip: local,
                            peer_ip,
                        },
                    );
                    let events = sink.clone();
                    let role = if hosting {
                        ShareSessionRole::Host
                    } else {
                        ShareSessionRole::Receive
                    };
                    run_duplex_session(
                        stream,
                        DuplexTransport::Encrypted { writer, reader },
                        local_hostname(),
                        peer_name,
                        dest,
                        sha256_verify,
                        true,
                        batches,
                        Some(clips),
                        cancel.clone(),
                        None,
                        None,
                        Arc::new(|_| DuplexOfferDecision::Accept),
                        Arc::new(move |ev| {
                            v3_session::map_duplex_event_to_share(ev, &|event| {
                                events.share_code_event(role, event)
                            })
                        }),
                    )
                };
                let result = work();
                sink.direct(
                    id,
                    match result {
                        Err(e) if !cancel.load(Ordering::Acquire) => State::Error(e),
                        _ => State::Idle,
                    },
                );
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            id,
            session,
            state: State::Connecting,
            code,
            port,
            hotspot: is_hotspot,
        })
    }

    /// Starts a discoverable PIN-protected host (6-digit PIN + zero-PIN reconnect for remembered
    /// PCs), advertising over Wi-Fi Direct (or Windows Mobile Hotspot when `hotspot_host == true`)
    /// plus LAN mDNS so Windows, macOS, and Linux peers can discover it in the PC list.
    pub fn start_pin_host(
        dest: PathBuf,
        sink: UiEventSink,
        lan_port: u16,
        hotspot_host: bool,
        custom_hotspot_password: Option<String>,
        sha256_verify: bool,
    ) -> Result<(Self, Arc<PinGuard>), String> {
        let local = DeviceIdentity::load_or_create();
        let pin_guard = Arc::new(PinGuard::new());
        let initial_pin = pin_guard.current_pin();
        let id = share_code::generate_session_id();
        let mut port = 53319 + (id % 32) as u16;
        if port == lan_port {
            port = if port == 53350 { 53319 } else { port + 1 };
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (outbound_tx, batches) = mpsc::channel();
        let (clipboard_tx, clips) = mpsc::channel();
        let session = DuplexSessionController {
            cancel: cancel.clone(),
            outbound_tx,
            clipboard_tx,
        };
        let pg_worker = Arc::clone(&pin_guard);
        let cancel_worker = Arc::clone(&cancel);
        let sink_worker = sink.clone();
        std::thread::Builder::new()
            .name("supercopy-pin-host".into())
            .spawn(move || {
                let work = || -> Result<(), String> {
                    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                    let _apt = Apartment;

                    let mut _hotspot_link = None;
                    let bind_ip = if hotspot_host {
                        let (guard, interface, ssid, password) =
                            hotspot::start(id, custom_hotspot_password.as_deref(), &cancel_worker)?;
                        _hotspot_link = Some(guard);
                        let wifi_qr_payload = hotspot::format_wifi_qr_payload(&ssid, &password);
                        sink_worker.direct(
                            id,
                            State::HotspotReady(HotspotInvitation {
                                ssid,
                                password,
                                code: format_pin(&pg_worker.current_pin()),
                                wifi_qr_payload,
                                host_ip: interface.ip,
                            }),
                        );
                        interface.ip
                    } else {
                        sink_worker.direct(
                            id,
                            State::Discoverable {
                                pin: pg_worker.current_pin(),
                                port,
                            },
                        );
                        Ipv4Addr::UNSPECIFIED
                    };

                    let _mdns = DiscoveryService::start(&local, Some(port)).ok();

                    let listener =
                        TcpListener::bind((bind_ip, port)).map_err(|e| e.to_string())?;
                    listener.set_nonblocking(true).map_err(|e| e.to_string())?;

                    // Advertise Wi-Fi Direct in parallel when not in Hotspot mode (Win10+).
                    let _wfd_handle = if !hotspot_host && wireless_available() {
                        let local_bytes = local.device_id_bytes();
                        let host_name = local.hostname.clone();
                        let c_wfd = Arc::clone(&cancel_worker);
                        let s_wfd = sink_worker.clone();
                        std::thread::Builder::new()
                            .name("supercopy-wfd-adv".into())
                            .spawn(move || {
                                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                                let _a = Apartment;
                                let _ = wifi_direct::establish_discovered_link(
                                    true,
                                    local_bytes,
                                    &host_name,
                                    port,
                                    None,
                                    &c_wfd,
                                    |st| s_wfd.direct(id, st),
                                );
                            })
                            .ok()
                    } else {
                        None
                    };

                    let mut trusted = TrustedPeerStore::load_default();
                    let transport_tag = if hotspot_host { "hotspot" } else { "wifi_direct" };
                    let (mut stream, peer_ip, auth_out) = loop {
                        if cancel_worker.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        match listener.accept() {
                            Ok((mut sock, addr)) => {
                                let _ = sock.set_nonblocking(false);
                                let _ = sock.set_read_timeout(Some(Duration::from_secs(12)));
                                let _ = sock.set_write_timeout(Some(Duration::from_secs(12)));
                                let prev_pin = pg_worker.current_pin();
                                match supercopy_peer::host_authenticate(
                                    &mut sock,
                                    &local,
                                    &pg_worker,
                                    &mut trusted,
                                    transport_tag,
                                ) {
                                    Ok(out) => {
                                        let ip = match addr.ip() {
                                            std::net::IpAddr::V4(v4) => v4,
                                            _ => Ipv4Addr::LOCALHOST,
                                        };
                                        break (sock, ip, out);
                                    }
                                    Err(_) => {
                                        let now_pin = pg_worker.current_pin();
                                        if now_pin != prev_pin {
                                            sink_worker.direct(
                                                id,
                                                State::PinRotated { new_pin: now_pin },
                                            );
                                        }
                                        continue;
                                    }
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(60));
                            }
                            Err(e) => return Err(e.to_string()),
                        }
                    };

                    let local_ip = stream
                        .local_addr()
                        .ok()
                        .and_then(|a| match a.ip() {
                            std::net::IpAddr::V4(v4) => Some(v4),
                            _ => None,
                        })
                        .unwrap_or(Ipv4Addr::UNSPECIFIED);

                    let v3_secret: [u8; 16] = auth_out.session_key[..16].try_into().unwrap();
                    let v3_id = u32::from_le_bytes(auth_out.session_key[16..20].try_into().unwrap());
                    let codec = v3_session::accept_v3_host_codec(&mut stream, v3_id, &v3_secret)?;
                    let (writer, reader) = codec.into_split()?;
                    sink_worker.direct(
                        id,
                        State::Connected {
                            peer_name: auth_out.peer_name.clone(),
                            local_ip,
                            peer_ip,
                        },
                    );
                    let events = sink_worker.clone();
                    run_duplex_session(
                        stream,
                        DuplexTransport::Encrypted { writer, reader },
                        local_hostname(),
                        auth_out.peer_name,
                        dest,
                        sha256_verify,
                        true,
                        batches,
                        Some(clips),
                        cancel_worker.clone(),
                        None,
                        None,
                        Arc::new(|_| DuplexOfferDecision::Accept),
                        Arc::new(move |ev| {
                            v3_session::map_duplex_event_to_share(ev, &|event| {
                                events.share_code_event(ShareSessionRole::Host, event)
                            })
                        }),
                    )
                };
                let result = work();
                sink_worker.direct(
                    id,
                    match result {
                        Err(e) if !cancel_worker.load(Ordering::Acquire) => State::Error(e),
                        _ => State::Idle,
                    },
                );
            })
            .map_err(|e| e.to_string())?;

        Ok((
            Self {
                id,
                session,
                state: State::Discoverable {
                    pin: initial_pin.clone(),
                    port,
                },
                code: format_pin(&initial_pin),
                port,
                hotspot: hotspot_host,
            },
            pin_guard,
        ))
    }

    /// Connects to a discovered PC (Wi-Fi Direct or LAN) using either a stored 256-bit Remember-PC
    /// trust token (zero PIN) or a 6-digit PIN with optional `"Remember this PC"`.
    pub fn connect_discovered_peer(
        peer: DiscoveredPeer,
        pin: Option<String>,
        remember: bool,
        dest: PathBuf,
        sink: UiEventSink,
        sha256_verify: bool,
    ) -> Result<Self, String> {
        let local = DeviceIdentity::load_or_create();
        let mut trusted = TrustedPeerStore::load_default();
        let auth_mode = if let Some(tp) = trusted.get(&peer.device_id) {
            ClientAuthMode::Trusted {
                trust_key: tp.trust_key,
            }
        } else {
            let pin = pin.ok_or("6-digit PIN is required for an unremembered PC")?;
            ClientAuthMode::Pin { pin, remember }
        };

        let id = share_code::generate_session_id();
        let port = peer.port;
        let cancel = Arc::new(AtomicBool::new(false));
        let (outbound_tx, batches) = mpsc::channel();
        let (clipboard_tx, clips) = mpsc::channel();
        let session = DuplexSessionController {
            cancel: cancel.clone(),
            outbound_tx,
            clipboard_tx,
        };
        let cancel_worker = Arc::clone(&cancel);
        let sink_worker = sink.clone();
        std::thread::Builder::new()
            .name("supercopy-pin-client".into())
            .spawn(move || {
                let work = || -> Result<(), String> {
                    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                    let _apt = Apartment;

                    let _wfd_link;
                    let (local_ip, remote_ip) = if let Some(ref wfd_id) = peer.wfd_device_id {
                        let link = wifi_direct::establish_discovered_link(
                            false,
                            local.device_id_bytes(),
                            &local.hostname,
                            port,
                            Some(wfd_id),
                            &cancel_worker,
                            |st| sink_worker.direct(id, st),
                        )?;
                        let pair = (link.local, link.remote);
                        _wfd_link = Some(link);
                        pair
                    } else {
                        let ip = match peer.ip {
                            Some(std::net::IpAddr::V4(v4)) => v4,
                            _ => return Err("Discovered peer has no IPv4 address".to_owned()),
                        };
                        (Ipv4Addr::UNSPECIFIED, ip)
                    };

                    let mut stream = connect_on_interface(
                        SocketAddrV4::new(remote_ip, port),
                        (!local_ip.is_unspecified()).then_some(SocketAddrV4::new(local_ip, 0)),
                        Duration::from_secs(5),
                    )?;
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(12)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(12)));

                    let transport_label = peer.transport.label();
                    let auth_out = supercopy_peer::client_authenticate(
                        &mut stream,
                        &local,
                        auth_mode,
                        &mut trusted,
                        transport_label,
                    )?;
                    let v3_secret: [u8; 16] = auth_out.session_key[..16].try_into().unwrap();
                    let v3_id = u32::from_le_bytes(auth_out.session_key[16..20].try_into().unwrap());
                    let codec =
                        v3_session::connect_v3_peer_codec(&mut stream, v3_id, &v3_secret)?;
                    let (writer, reader) = codec.into_split()?;
                    sink_worker.direct(
                        id,
                        State::Connected {
                            peer_name: auth_out.peer_name.clone(),
                            local_ip,
                            peer_ip: remote_ip,
                        },
                    );
                    let events = sink_worker.clone();
                    run_duplex_session(
                        stream,
                        DuplexTransport::Encrypted { writer, reader },
                        local_hostname(),
                        auth_out.peer_name,
                        dest,
                        sha256_verify,
                        true,
                        batches,
                        Some(clips),
                        cancel_worker.clone(),
                        None,
                        None,
                        Arc::new(|_| DuplexOfferDecision::Accept),
                        Arc::new(move |ev| {
                            v3_session::map_duplex_event_to_share(ev, &|event| {
                                events.share_code_event(ShareSessionRole::Receive, event)
                            })
                        }),
                    )
                };
                let result = work();
                sink_worker.direct(
                    id,
                    match result {
                        Err(e) if !cancel_worker.load(Ordering::Acquire) => State::Error(e),
                        _ => State::Idle,
                    },
                );
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            id,
            session,
            state: State::Connecting,
            code: String::new(),
            port,
            hotspot: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_winrt_projection_activates_with_the_runtime_loader() {
        if wireless_available() {
            let writer = windows::Storage::Streams::DataWriter::new().unwrap();
            writer.WriteBytes(b"SC").unwrap();
            assert_eq!(writer.DetachBuffer().unwrap().Length().unwrap(), 2);
        }
    }

    #[test]
    fn pairing_uses_encrypted_v3_on_a_bound_interface() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (code, secret) = share_code::encode_v3_share_code(
            ShareTransportMode::Tcp,
            123,
            vec![SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)],
            None,
        )
        .unwrap();
        let payload = share_code::decode_share_code(&code).unwrap();
        assert_eq!(payload.session_secret, Some(secret));
        assert_eq!(payload.endpoints[0].port(), port);
        let host = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            v3_session::accept_v3_host_codec(&mut socket, 123, &secret).unwrap();
        });
        let mut peer = connect_on_interface(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(peer.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
        v3_session::connect_v3_peer_codec(&mut peer, 123, &secret).unwrap();
        host.join().unwrap();
    }
}
