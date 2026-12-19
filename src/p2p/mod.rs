//! A direct radio link only supplies an IP pair. Authentication and transfer use v3.
mod ble_beacon;
mod hotspot;
pub use hotspot::CODE_PREFIX as HOTSPOT_CODE_PREFIX;
mod wifi_direct;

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
}
impl std::fmt::Debug for HotspotInvitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HotspotInvitation")
    }
}

#[derive(Clone, Debug)]
pub enum State {
    HotspotReady(HotspotInvitation),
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
    pub fn start(code: Option<String>, dest: PathBuf, sink: UiEventSink, lan_port: u16, hotspot_host: bool, sha256_verify: bool) -> Result<Self, String> {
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
                        let (guard, interface, ssid, password) = hotspot::start(id, &cancel)?;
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
                        sink.direct(id, State::HotspotReady(HotspotInvitation { ssid, password, code }));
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
