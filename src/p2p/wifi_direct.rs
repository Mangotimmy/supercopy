//! Radio ownership stays on the dedicated MTA worker, including asynchronous teardown.
use super::ble_beacon::{buffer, read};
use std::net::Ipv4Addr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use windows::core::{Result, HSTRING};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationKind, DeviceWatcher};
use windows::Devices::WiFiDirect::*;
use windows::Foundation::{
    AsyncStatus, Collections::IIterable, EventRegistrationToken, TypedEventHandler,
};

// Locally administered identifier. No credential or address is ever broadcast.
const OUI: [u8; 3] = [0x02, 0x53, 0x43];
const OUI_TYPE_LEGACY_SESSION: u8 = 1;
const OUI_TYPE_PEER_DISCOVERY: u8 = 2;

fn identifier(session: u32, port: u16) -> Vec<u8> {
    let mut info = b"_supercopy._tcp\x01".to_vec();
    info.extend_from_slice(&session.to_be_bytes());
    info.extend_from_slice(&port.to_be_bytes());
    info
}

#[derive(Debug, Clone)]
pub(super) struct WfdPeerInfo {
    pub device_id: String,
    pub display_name: String,
    pub port: u16,
    pub wfd_device_id: String,
}

/// Encodes a compact Wi-Fi Direct Peer Discovery IE (`OuiType = 2`):
/// `[device_id: 16B][port: 2B BE][name_utf8: <=40B]`. No PIN or secret is ever broadcast.
pub(super) fn encode_peer_ie(device_id_bytes: &[u8; 16], port: u16, hostname: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(18 + hostname.len().min(40));
    out.extend_from_slice(device_id_bytes);
    out.extend_from_slice(&port.to_be_bytes());
    let name_bytes = hostname.as_bytes();
    let take = name_bytes.len().min(40);
    out.extend_from_slice(&name_bytes[..take]);
    out
}

pub(super) fn decode_peer_ie(raw: &[u8], wfd_device_id: String, fallback_name: String) -> Option<WfdPeerInfo> {
    if raw.len() < 18 {
        return None;
    }
    let mut id_hex = String::with_capacity(32);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in &raw[..16] {
        id_hex.push(HEX[(b >> 4) as usize] as char);
        id_hex.push(HEX[(b & 0x0f) as usize] as char);
    }
    let port = u16::from_be_bytes([raw[16], raw[17]]);
    if port == 0 {
        return None;
    }
    let name = String::from_utf8_lossy(&raw[18..]).trim().to_owned();
    Some(WfdPeerInfo {
        device_id: id_hex,
        display_name: if name.is_empty() { fallback_name } else { name },
        port,
        wfd_device_id,
    })
}

struct Host {
    publisher: WiFiDirectAdvertisementPublisher,
    listener: WiFiDirectConnectionListener,
    token: EventRegistrationToken,
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.listener.RemoveConnectionRequested(self.token);
        let _ = self.publisher.Stop();
    }
}
struct Scan(DeviceWatcher, EventRegistrationToken);
impl Drop for Scan {
    fn drop(&mut self) {
        let _ = self.0.RemoveAdded(self.1);
        let _ = self.0.Stop();
    }
}
struct Pending(WiFiDirectConnectionRequest);
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

fn advertise_with_oui_type(info: &[u8], oui_type: u8, tx: mpsc::SyncSender<Pending>) -> Result<Host> {
    let publisher = WiFiDirectAdvertisementPublisher::new()?;
    let ad = publisher.Advertisement()?;
    ad.SetIsAutonomousGroupOwnerEnabled(true)?;
    let ie = WiFiDirectInformationElement::new()?;
    ie.SetOui(&buffer(&OUI)?)?;
    ie.SetOuiType(oui_type)?;
    ie.SetValue(&buffer(info)?)?;
    ad.InformationElements()?.Append(&ie)?;
    let listener = WiFiDirectConnectionListener::new()?;
    let token = listener.ConnectionRequested(&TypedEventHandler::<
        WiFiDirectConnectionListener,
        WiFiDirectConnectionRequestedEventArgs,
    >::new(move |_, args| {
        if let Some(args) = args {
            let _ = tx.try_send(Pending(args.GetConnectionRequest()?));
        }
        Ok(())
    }))?;
    let host = Host {
        publisher,
        listener,
        token,
    };
    host.publisher.Start()?;
    Ok(host)
}

fn advertise(info: &[u8], tx: mpsc::SyncSender<Pending>) -> Result<Host> {
    advertise_with_oui_type(info, OUI_TYPE_LEGACY_SESSION, tx)
}

fn extract_peer_ie(info: &DeviceInformation) -> Result<Option<WfdPeerInfo>> {
    let ies = WiFiDirectInformationElement::CreateFromDeviceInformation(info)?;
    let wfd_id = info.Id()?.to_string();
    let fallback = info.Name().unwrap_or_default().to_string();
    for i in 0..ies.Size()? {
        let ie = ies.GetAt(i)?;
        if ie.OuiType()? == OUI_TYPE_PEER_DISCOVERY && read(ie.Oui()?, 3)? == OUI {
            let val = read(ie.Value()?, 64)?;
            if let Some(peer) = decode_peer_ie(&val, wfd_id.clone(), fallback.clone()) {
                return Ok(Some(peer));
            }
        }
    }
    Ok(None)
}

/// Continuously watches for ALL nearby SuperCopy Wi-Fi Direct hosts advertising `OuiType = 2`.
pub(super) struct PeerScanner(#[allow(dead_code)] Scan);

impl PeerScanner {
    pub(super) fn start(
        local_device_id: String,
        on_peer: impl Fn(WfdPeerInfo) + Send + 'static,
    ) -> Result<Self> {
        let selector =
            WiFiDirectDevice::GetDeviceSelector2(WiFiDirectDeviceSelectorType::AssociationEndpoint)?;
        let props = IIterable::<HSTRING>::try_from(vec![HSTRING::from(
            "System.Devices.WiFiDirect.InformationElements",
        )])?;
        let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
            &selector,
            &props,
            DeviceInformationKind::AssociationEndpoint,
        )?;
        let token = watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
            move |_, device| {
                if let Some(device) = device {
                    if let Ok(Some(peer)) = extract_peer_ie(device) {
                        if !peer.device_id.eq_ignore_ascii_case(&local_device_id) {
                            on_peer(peer);
                        }
                    }
                }
                Ok(())
            },
        ))?;
        let scan = Scan(watcher, token);
        scan.0.Start()?;
        Ok(Self(scan))
    }
}

/// Establishes a Wi-Fi Direct IPv4 link using live peer discovery (`OuiType = 2`) and
/// `DisplayPin`/`ProvidePin` (instead of fragile `PushButton`) for unpaired peers.
pub(super) fn establish_discovered_link(
    hosting: bool,
    local_id_bytes: [u8; 16],
    hostname: &str,
    port: u16,
    target_wfd_device_id: Option<&str>,
    cancel: &AtomicBool,
    changed: impl Fn(super::State),
) -> std::result::Result<Link, String> {
    let deadline = Instant::now() + Duration::from_secs(150);
    let active = || !cancel.load(Ordering::Acquire) && Instant::now() < deadline;
    let host;
    let pending;
    let device_id_hstring: HSTRING;
    let device_name: String;
    let already_paired: bool;

    if hosting {
        let ie = encode_peer_ie(&local_id_bytes, port, hostname);
        let (tx, rx) = mpsc::sync_channel(1);
        host = Some(
            advertise_with_oui_type(&ie, OUI_TYPE_PEER_DISCOVERY, tx).map_err(|e| e.to_string())?,
        );
        changed(super::State::Advertising);
        pending = loop {
            if !active()
                || host.as_ref().unwrap().publisher.Status().ok()
                    == Some(WiFiDirectAdvertisementPublisherStatus::Aborted)
            {
                return Err("Wi-Fi Direct advertisement stopped".into());
            }
            if let Ok(request) = rx.recv_timeout(Duration::from_millis(100)) {
                break request;
            }
        };
        let dev_info = pending.0.DeviceInformation().map_err(|e| e.to_string())?;
        device_id_hstring = dev_info.Id().map_err(|e| e.to_string())?;
        device_name = dev_info.Name().unwrap_or_default().to_string();
        already_paired = dev_info
            .Pairing()
            .and_then(|p| p.IsPaired())
            .unwrap_or(false);
    } else {
        host = None;
        let target = target_wfd_device_id.ok_or("Missing Wi-Fi Direct target device ID")?;
        device_id_hstring = HSTRING::from(target);
        device_name = String::new();
        already_paired = false;
    }

    changed(super::State::Connecting);
    let connect = || -> Result<_> {
        let params = WiFiDirectConnectionParameters::new()?;
        params.SetGroupOwnerIntent(if hosting { 15 } else { 0 })?;
        if !already_paired {
            let methods = params.PreferenceOrderedConfigurationMethods()?;
            if hosting {
                methods.Append(WiFiDirectConfigurationMethod::DisplayPin)?;
            } else {
                methods.Append(WiFiDirectConfigurationMethod::ProvidePin)?;
            }
            methods.Append(WiFiDirectConfigurationMethod::PushButton)?;
        }
        WiFiDirectDevice::FromIdAsync2(&device_id_hstring, &params)
    };
    let op = connect().map_err(|e| e.to_string())?;
    while op.Status().map_err(|e| e.to_string())? == AsyncStatus::Started {
        if !active() {
            let _ = op.Cancel();
            return Err("Wi-Fi Direct connection timeout".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut link = Link {
        device: op.GetResults().map_err(|e| e.to_string())?,
        name: device_name,
        _host: host,
        local: Ipv4Addr::UNSPECIFIED,
        remote: Ipv4Addr::UNSPECIFIED,
    };
    while active() {
        if let Ok(pairs) = link.device.GetConnectionEndpointPairs() {
            for i in 0..pairs.Size().unwrap_or(0) {
                let Ok(pair) = pairs.GetAt(i) else {
                    continue;
                };
                let addr = |host: windows::Networking::HostName| {
                    host.CanonicalName()
                        .ok()?
                        .to_string()
                        .parse::<Ipv4Addr>()
                        .ok()
                        .filter(|ip| {
                            !ip.is_unspecified()
                                && !ip.is_multicast()
                                && !ip.is_loopback()
                                && !ip.is_broadcast()
                        })
                };
                if let (Some(local), Some(remote)) = (
                    pair.LocalHostName().ok().and_then(addr),
                    pair.RemoteHostName().ok().and_then(addr),
                ) {
                    if local != remote {
                        link.local = local;
                        link.remote = remote;
                        return Ok(link);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("No Wi-Fi Direct IPv4 pair".into())
}

fn matches(info: &DeviceInformation, expected: &[u8]) -> Result<bool> {
    let ies = WiFiDirectInformationElement::CreateFromDeviceInformation(info)?;
    for i in 0..ies.Size()? {
        let ie = ies.GetAt(i)?;
        if ie.OuiType()? == 1 && read(ie.Oui()?, 3)? == OUI && read(ie.Value()?, 32)? == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

fn watch(expected: Vec<u8>, tx: mpsc::SyncSender<DeviceInformation>) -> Result<Scan> {
    let selector =
        WiFiDirectDevice::GetDeviceSelector2(WiFiDirectDeviceSelectorType::AssociationEndpoint)?;
    let props = IIterable::<HSTRING>::try_from(vec![HSTRING::from(
        "System.Devices.WiFiDirect.InformationElements",
    )])?;
    let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
        &selector,
        &props,
        DeviceInformationKind::AssociationEndpoint,
    )?;
    let token = watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(
        move |_, device| {
            if let Some(device) = device {
                if matches(device, &expected).unwrap_or(false) {
                    let _ = tx.try_send(device.clone());
                }
            }
            Ok(())
        },
    ))?;
    let scan = Scan(watcher, token);
    scan.0.Start()?;
    Ok(scan)
}

pub(super) struct Link {
    device: WiFiDirectDevice,
    _host: Option<Host>,
    pub name: String,
    pub local: Ipv4Addr,
    pub remote: Ipv4Addr,
}
impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.device.Close();
    }
}

pub(super) fn establish(
    hosting: bool,
    id: u32,
    port: u16,
    cancel: &AtomicBool,
    changed: impl Fn(super::State),
) -> std::result::Result<Link, String> {
    let deadline = Instant::now() + Duration::from_secs(150);
    let active = || !cancel.load(Ordering::Acquire) && Instant::now() < deadline;
    let info = identifier(id, port);
    let host;
    let pending;
    let device = if hosting {
        let (tx, rx) = mpsc::sync_channel(1);
        host = Some(advertise(&info, tx).map_err(|e| e.to_string())?);
        changed(super::State::Advertising);
        pending = loop {
            if !active()
                || host.as_ref().unwrap().publisher.Status().ok()
                    == Some(WiFiDirectAdvertisementPublisherStatus::Aborted)
            {
                return Err("Wi-Fi Direct advertisement stopped".into());
            }
            if let Ok(request) = rx.recv_timeout(Duration::from_millis(100)) {
                break request;
            }
        };
        pending.0.DeviceInformation().map_err(|e| e.to_string())?
    } else {
        host = None;
        let (tx, rx) = mpsc::sync_channel(1);
        let _scan = watch(info, tx).map_err(|e| e.to_string())?;
        changed(super::State::Scanning);
        loop {
            if !active() {
                return Err("Discovery timeout".into());
            }
            if let Ok(device) = rx.recv_timeout(Duration::from_millis(100)) {
                break device;
            }
        }
    };
    changed(super::State::Connecting);
    let name = device.Name().unwrap_or_default().to_string();
    let connect = || -> Result<_> {
        let params = WiFiDirectConnectionParameters::new()?;
        params.SetGroupOwnerIntent(if hosting { 15 } else { 0 })?;
        if !device.Pairing()?.IsPaired()? {
            params
                .PreferenceOrderedConfigurationMethods()?
                .Append(WiFiDirectConfigurationMethod::PushButton)?;
        }
        WiFiDirectDevice::FromIdAsync2(&device.Id()?, &params)
    };
    let op = connect().map_err(|e| e.to_string())?;
    while op.Status().map_err(|e| e.to_string())? == AsyncStatus::Started {
        if !active() {
            let _ = op.Cancel();
            return Err("Wi-Fi Direct connection timeout".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut link = Link {
        device: op.GetResults().map_err(|e| e.to_string())?,
        name,
        _host: host,
        local: Ipv4Addr::UNSPECIFIED,
        remote: Ipv4Addr::UNSPECIFIED,
    };
    while active() {
        if let Ok(pairs) = link.device.GetConnectionEndpointPairs() {
            for i in 0..pairs.Size().unwrap_or(0) {
                let Ok(pair) = pairs.GetAt(i) else {
                    continue;
                };
                let addr = |host: windows::Networking::HostName| {
                    host.CanonicalName()
                        .ok()?
                        .to_string()
                        .parse::<Ipv4Addr>()
                        .ok()
                        .filter(|ip| {
                            !ip.is_unspecified()
                                && !ip.is_multicast()
                                && !ip.is_loopback()
                                && !ip.is_broadcast()
                        })
                };
                if let (Some(local), Some(remote)) = (
                    pair.LocalHostName().ok().and_then(addr),
                    pair.RemoteHostName().ok().and_then(addr),
                ) {
                    if local != remote {
                        link.local = local;
                        link.remote = remote;
                        return Ok(link);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("No Wi-Fi Direct IPv4 pair".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_discovery_ie_roundtrips_without_leaking_secrets() {
        let id = [0xABu8; 16];
        let ie = encode_peer_ie(&id, 53321, "Gaming-PC");
        let parsed = decode_peer_ie(&ie, "wfd#1".to_owned(), "Fallback".to_owned()).unwrap();
        assert_eq!(parsed.device_id, "abababababababababababababababab");
        assert_eq!(parsed.port, 53321);
        assert_eq!(parsed.display_name, "Gaming-PC");
        assert_eq!(parsed.wfd_device_id, "wfd#1");
    }
}
