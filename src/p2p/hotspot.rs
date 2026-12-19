//! Windows Mobile Hotspot ownership and adapter selection.
use crate::net_transfer::discovery::{enumerate_ipv4_interfaces_with_mode, PhysicalIpv4Interface};
use std::{
    net::Ipv4Addr,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::HSTRING,
    Foundation::{AsyncStatus, IAsyncOperation},
    Networking::{
        Connectivity::{NetworkConnectivityLevel, NetworkInformation},
        NetworkOperators::*,
    },
};

pub const CODE_PREFIX: &str = "SC-HOTSPOT:";

pub struct Hotspot(NetworkOperatorTetheringManager);
impl Drop for Hotspot {
    fn drop(&mut self) {
        if let Ok(operation) = self.0.StopTetheringAsync() {
            let _ = wait(operation, Duration::from_secs(12));
        }
    }
}

fn wait(
    op: IAsyncOperation<NetworkOperatorTetheringOperationResult>,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while op.Status().map_err(|e| e.to_string())? == AsyncStatus::Started {
        if Instant::now() >= deadline {
            let _ = op.Cancel();
            return Err("Windows hotspot operation timed out".into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let result = op.GetResults().map_err(|e| e.to_string())?;
    let status = result.Status().map_err(|e| e.to_string())?;
    if status != TetheringOperationStatus::Success {
        let detail = result.AdditionalErrorMessage().unwrap_or_default();
        return Err(format!("Windows hotspot {status:?} {detail}").trim().to_owned());
    }
    Ok(())
}

pub fn start(id: u32, cancel: &AtomicBool) -> Result<(Hotspot, PhysicalIpv4Interface, String, String), String> {
    let mut profiles = Vec::new();
    if let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() {
        profiles.push(profile);
    }
    if let Ok(all) = NetworkInformation::GetConnectionProfiles() {
        for profile in &all {
            if profile.GetNetworkConnectivityLevel().ok()
                .is_some_and(|level| level != NetworkConnectivityLevel::None) {
                profiles.push(profile);
            }
        }
    }
    let mut reason = "Windows has no eligible connection profile for Mobile Hotspot".to_owned();
    let manager = profiles.into_iter().find_map(|profile| {
        match NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&profile) {
            Ok(TetheringCapability::Enabled) => {}
            Ok(status) => { reason = format!("Windows hotspot capability {status:?}"); return None; }
            Err(error) => { reason = error.to_string(); return None; }
        }
        NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile)
            .map_err(|e| reason = e.to_string()).ok()
    }).ok_or(reason)?;
    if manager.TetheringOperationalState().map_err(|e| e.to_string())? != TetheringOperationalState::Off {
        return Err("Windows Mobile Hotspot is already active or transitioning".into());
    }
    let previous = enumerate_ipv4_interfaces_with_mode(true);
    let mut bytes = [0u8; 12];
    crate::core::remote::ssh::cng::random_bytes(&mut bytes)?;
    let mut password = bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let mut ssid = format!("SuperCopy-{:04X}", id as u16);
    // Per-session configuration leaves the user's saved Windows hotspot profile intact.
    let temporary = (|| -> windows::core::Result<_> {
        let config = NetworkOperatorTetheringSessionAccessPointConfiguration::new()?;
        config.SetSsid(&HSTRING::from(&ssid))?;
        config.SetPassphrase(&HSTRING::from(&password))?;
        manager.StartTetheringAsync2(&config)
    })();
    let operation = match temporary {
        Ok(operation) => operation,
        Err(error) if matches!(error.code().0 as u32, 0x80004002 | 0x80004001 | 0x80040154) => {
            // Earlier Windows builds can start the saved profile without changing it.
            let saved = manager.GetCurrentAccessPointConfiguration().map_err(|e| e.to_string())?;
            ssid = saved.Ssid().map_err(|e| e.to_string())?.to_string();
            password = saved.Passphrase().map_err(|e| e.to_string())?.to_string();
            if ssid.is_empty() || password.is_empty() {
                return Err("Configure a hotspot network and password in Windows Settings first".into());
            }
            manager.StartTetheringAsync().map_err(|e| e.to_string())?
        }
        Err(error) => return Err(format!("Windows could not start a temporary hotspot: {error}")),
    };
    wait(operation, Duration::from_secs(35))?;
    let guard = Hotspot(manager);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !cancel.load(Ordering::Acquire) && Instant::now() < deadline {
        let candidates = enumerate_ipv4_interfaces_with_mode(true);
        // Windows ICS normally assigns 192.168.137.1. Refuse to bind an existing NIC.
        if let Some(interface) = candidates.into_iter().find(|adapter| {
            adapter.ip == Ipv4Addr::new(192,168,137,1)
                && !previous.iter().any(|old| old.ip == adapter.ip)
        }) {
            return Ok((guard, interface, ssid, password));
        }
        thread::sleep(Duration::from_millis(150));
    }
    Err("Windows did not assign the expected hotspot IPv4 address".into())
}

pub fn on_link(a: Ipv4Addr, b: Ipv4Addr, prefix: u8) -> bool {
    if !(1..=30).contains(&prefix) || a == b { return false; }
    let mask = u32::MAX << (32 - prefix);
    let host = u32::from(b) & !mask;
    u32::from(a) & mask == u32::from(b) & mask && host != 0 && host != !mask
}

pub fn peer_interface(host: Ipv4Addr) -> Result<Ipv4Addr, String> {
    let mut adapters = enumerate_ipv4_interfaces_with_mode(true).into_iter()
        .filter(|adapter| on_link(adapter.ip, host, adapter.prefix_len));
    match (adapters.next(), adapters.next()) {
        (Some(adapter), None) => Ok(adapter.ip),
        (None, _) => Err("Join the SuperCopy hotspot in Wi-Fi settings first".into()),
        _ => Err("Multiple adapters can reach the hotspot subnet".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hotspot_subnet_accepts_only_unicast_peers() {
        let host = Ipv4Addr::new(192, 168, 137, 1);
        assert!(on_link(host, Ipv4Addr::new(192,168,137,22), 24));
        for peer in [host, Ipv4Addr::new(192,168,137,0), Ipv4Addr::new(192,168,137,255), Ipv4Addr::LOCALHOST] {
            assert!(!on_link(host, peer, 24));
        }
    }
}
