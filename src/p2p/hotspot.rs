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

/// Unambiguous lowercase alphanumeric alphabet (31 chars: excludes `0`, `O`, `1`, `l`, `I`).
/// Easy to type on mobile keyboards without Shift while yielding ~40 bits of entropy in 8 chars.
pub const EASY_PASSWORD_ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
pub const EASY_PASSWORD_LEN: usize = 8;

/// Generates an easy-to-type 8-character unambiguous lowercase alphanumeric WPA2 passphrase.
pub fn generate_easy_password() -> Result<String, String> {
    let mut out = String::with_capacity(EASY_PASSWORD_LEN);
    let mut buf = [0u8; 32];
    let n = EASY_PASSWORD_ALPHABET.len();
    let limit = (256usize / n) * n; // 248: rejection sampling avoids modulo bias
    while out.len() < EASY_PASSWORD_LEN {
        crate::core::remote::ssh::cng::random_bytes(&mut buf)?;
        for &b in &buf {
            if (b as usize) < limit {
                out.push(EASY_PASSWORD_ALPHABET[(b as usize) % n] as char);
                if out.len() == EASY_PASSWORD_LEN {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Validates a custom WPA2-Personal passphrase (IEEE 802.11i: 8..=63 printable ASCII bytes).
pub fn validate_hotspot_password(pw: &str) -> Result<(), String> {
    let len = pw.len();
    if !(8..=63).contains(&len) {
        return Err("Hotspot password must be 8 to 63 ASCII characters".to_owned());
    }
    if !pw.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return Err("Hotspot password must contain only printable ASCII characters".to_owned());
    }
    Ok(())
}

/// Formats an 8-character password with a subtle visual space (`k7m4 p9r2`) for easier reading;
/// longer custom passwords are returned verbatim.
pub fn format_password_for_display(pw: &str) -> String {
    if pw.len() == 8 && pw.is_ascii() {
        format!("{} {}", &pw[..4], &pw[4..])
    } else {
        pw.to_owned()
    }
}

/// Escapes special characters per the ZXing / Apple / Android Wi-Fi QR payload standard.
fn escape_wifi_qr_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Encodes a standard `WIFI:T:WPA;S:<ssid>;P:<pass>;;` QR payload for one-scan phone joining.
pub fn format_wifi_qr_payload(ssid: &str, password: &str) -> String {
    format!(
        "WIFI:T:WPA;S:{};P:{};;",
        escape_wifi_qr_field(ssid),
        escape_wifi_qr_field(password)
    )
}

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

pub fn start(
    id: u32,
    custom_password: Option<&str>,
    cancel: &AtomicBool,
) -> Result<(Hotspot, PhysicalIpv4Interface, String, String), String> {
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
    let mut password = match custom_password.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            validate_hotspot_password(custom)?;
            custom.to_owned()
        }
        None => generate_easy_password()?,
    };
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

    #[test]
    fn easy_password_is_8_unambiguous_lowercase_alnum_chars() {
        for _ in 0..32 {
            let pw = generate_easy_password().expect("CNG random easy password");
            assert_eq!(pw.len(), 8);
            assert!(validate_hotspot_password(&pw).is_ok());
            for ch in pw.chars() {
                assert!(
                    EASY_PASSWORD_ALPHABET.contains(&(ch as u8)),
                    "unexpected char {ch} in {pw}"
                );
                assert!(!matches!(ch, '0' | 'O' | 'o' | '1' | 'l' | 'I'));
            }
            let disp = format_password_for_display(&pw);
            assert_eq!(disp.len(), 9);
            assert_eq!(&disp[4..5], " ");
        }
    }

    #[test]
    fn custom_password_validation_and_wifi_qr_escaping() {
        assert!(validate_hotspot_password("short").is_err());
        assert!(validate_hotspot_password("k7m4p9r2").is_ok());
        assert!(validate_hotspot_password(&"a".repeat(64)).is_err());
        assert!(validate_hotspot_password("pass\nword").is_err());
        assert_eq!(
            format_wifi_qr_payload("SuperCopy-1A2B", "k7m4p9r2"),
            "WIFI:T:WPA;S:SuperCopy-1A2B;P:k7m4p9r2;;"
        );
        assert_eq!(
            format_wifi_qr_payload("My;Net:1", r#"a\b,c"d"#),
            r#"WIFI:T:WPA;S:My\;Net\:1;P:a\\b\,c\"d;;"#
        );
    }
}
