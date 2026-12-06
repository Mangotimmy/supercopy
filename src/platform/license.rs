//! Machine-ID Hardware Fingerprinting & Cryptographic Licensing System.
//!
//! Provides hardware-locked offline license verification and generation for SuperCopy Pro.
//!
//! Invariants:
//! - Pure Rust + Win32: zero external dependencies, offline verification.
//! - Cryptographic HMAC-SHA256 signature with CRC16 integrity checking.
//! - Machine ID is stable across reboots and tied to volume serial + system GUID.

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};

use crate::core::crypto_hash::{crc16, hmac_sha256, sha256};
use crate::core::path_utils::to_wide;

/// Master secret seed used to sign and verify licenses.
const MASTER_SIGNING_SEED: &[u8] = b"SUPERCOPY_PRO_KEYGEN_MASTER_SEED_2026_OFFLINE_SECRET";

/// License tier codes.
pub const TIER_PRO_PERPETUAL: u16 = 0x0001;
pub const TIER_ENTERPRISE: u16 = 0x0002;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseInfo {
    pub tier: u16,
    pub is_pro: bool,
    pub tier_name: String,
    pub machine_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseError {
    InvalidFormat,
    InvalidChecksum,
    MachineIdMismatch,
    InvalidSignature,
}

impl std::fmt::Display for LicenseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LicenseError::InvalidFormat => write!(f, "Invalid license key format."),
            LicenseError::InvalidChecksum => write!(f, "Invalid key checksum (typo detected)."),
            LicenseError::MachineIdMismatch => write!(f, "License key is locked to a different computer."),
            LicenseError::InvalidSignature => write!(f, "Invalid cryptographic signature."),
        }
    }
}

/// Generates a stable, hardware-locked Machine ID for this computer (cached process-wide).
/// Format: `SC-XXXX-XXXX-XXXX-XXXX`
pub fn get_machine_id() -> String {
    static CACHED_MACHINE_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHED_MACHINE_ID
        .get_or_init(compute_machine_id_uncached)
        .clone()
}

fn compute_machine_id_uncached() -> String {
    let mut tokens = Vec::new();

    // 1. System volume serial number (typically C:\)
    let root = to_wide("C:\\");
    let mut serial: u32 = 0;
    unsafe {
        let _ = GetVolumeInformationW(
            PCWSTR::from_raw(root.as_ptr()),
            None,
            Some(&mut serial),
            None,
            None,
            None,
        );
    }
    tokens.extend_from_slice(&serial.to_le_bytes());

    // 2. Computer Name from environment or registry
    if let Ok(comp_name) = std::env::var("COMPUTERNAME") {
        tokens.extend_from_slice(comp_name.as_bytes());
    } else {
        tokens.extend_from_slice(b"DEFAULT_SUPERCOPY_PC");
    }

    // 3. MachineGuid from registry (HKLM\SOFTWARE\Microsoft\Cryptography)
    let subkey = to_wide("SOFTWARE\\Microsoft\\Cryptography");
    let val_name = to_wide("MachineGuid");
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR::from_raw(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let mut guid_buf = [0u8; 128];
            let mut guid_len = guid_buf.len() as u32;
            let mut reg_type = REG_SZ;
            if RegQueryValueExW(
                hkey,
                PCWSTR::from_raw(val_name.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(guid_buf.as_mut_ptr()),
                Some(&mut guid_len),
            )
            .is_ok()
            {
                tokens.extend_from_slice(&guid_buf[..guid_len as usize]);
            }
            let _ = RegCloseKey(hkey);
        }
    }

    if tokens.is_empty() {
        tokens.extend_from_slice(b"SUPERCOPY_FALLBACK_DEFAULT_HW");
    }

    let hash = sha256(&tokens);
    format!(
        "SC-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}",
        hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7]
    )
}

/// Normalized machine ID string (trimmed, uppercase, hyphens kept).
pub fn normalize_machine_id(id: &str) -> String {
    let clean = id.trim().to_uppercase();
    if clean.starts_with("SC-") {
        clean
    } else {
        format!("SC-{}", clean)
    }
}

/// Generates a randomized, cryptographically signed license key locked to `machine_id`.
///
/// Output format: `SCPRO-XXXX-XXXX-XXXX-XXXX-XXXX`
pub fn generate_license_key(machine_id: &str, tier: u16) -> Result<String, String> {
    let norm_id = normalize_machine_id(machine_id);
    if norm_id.len() < 10 {
        return Err("Machine ID is too short or invalid.".to_string());
    }

    // Generate pseudo-random 16-bit salt using high-res time
    let salt = get_random_salt();

    let key_str = format_license_key(&norm_id, tier, salt);
    Ok(key_str)
}

fn get_random_salt() -> u16 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0x12345678);
    let bytes = nanos.to_le_bytes();
    let h = sha256(&bytes);
    ((h[0] as u16) << 8) | (h[1] as u16)
}

fn format_license_key(norm_machine_id: &str, tier: u16, salt: u16) -> String {
    let msg = format!("{}:{}:{:04X}", norm_machine_id, tier, salt);
    let sig = hmac_sha256(MASTER_SIGNING_SEED, msg.as_bytes());

    let sig_hi = ((sig[0] as u16) << 8) | (sig[1] as u16);
    let sig_lo = ((sig[2] as u16) << 8) | (sig[3] as u16);

    // Payload: [salt (2B), tier (2B), sig_hi (2B), sig_lo (2B)] = 8 bytes
    let mut payload = [0u8; 8];
    payload[0..2].copy_from_slice(&salt.to_be_bytes());
    payload[2..4].copy_from_slice(&tier.to_be_bytes());
    payload[4..6].copy_from_slice(&sig_hi.to_be_bytes());
    payload[6..8].copy_from_slice(&sig_lo.to_be_bytes());

    let crc = crc16(&payload);

    format!(
        "SCPRO-{:04X}-{:04X}-{:04X}-{:04X}-{:04X}",
        salt, tier, sig_hi, sig_lo, crc
    )
}

/// Verifies a license key against the local or expected Machine ID.
pub fn verify_license_key(key: &str, expected_machine_id: &str) -> Result<LicenseInfo, LicenseError> {
    let clean = key.trim().to_uppercase();
    let parts: Vec<&str> = clean.split('-').collect();

    if parts.len() != 6 || parts[0] != "SCPRO" {
        return Err(LicenseError::InvalidFormat);
    }

    let salt = u16::from_str_radix(parts[1], 16).map_err(|_| LicenseError::InvalidFormat)?;
    let tier = u16::from_str_radix(parts[2], 16).map_err(|_| LicenseError::InvalidFormat)?;
    let sig_hi = u16::from_str_radix(parts[3], 16).map_err(|_| LicenseError::InvalidFormat)?;
    let sig_lo = u16::from_str_radix(parts[4], 16).map_err(|_| LicenseError::InvalidFormat)?;
    let crc = u16::from_str_radix(parts[5], 16).map_err(|_| LicenseError::InvalidFormat)?;

    // 1. Verify CRC16 checksum
    let mut payload = [0u8; 8];
    payload[0..2].copy_from_slice(&salt.to_be_bytes());
    payload[2..4].copy_from_slice(&tier.to_be_bytes());
    payload[4..6].copy_from_slice(&sig_hi.to_be_bytes());
    payload[6..8].copy_from_slice(&sig_lo.to_be_bytes());

    if crc16(&payload) != crc {
        return Err(LicenseError::InvalidChecksum);
    }

    // 2. Verify HMAC signature against Machine ID
    let norm_machine_id = normalize_machine_id(expected_machine_id);
    let expected_key = format_license_key(&norm_machine_id, tier, salt);

    if clean != expected_key {
        return Err(LicenseError::MachineIdMismatch);
    }

    let tier_name = match tier {
        TIER_PRO_PERPETUAL => "SuperCopy Pro (Perpetual)".to_string(),
        TIER_ENTERPRISE => "SuperCopy Enterprise".to_string(),
        _ => "SuperCopy Pro".to_string(),
    };

    Ok(LicenseInfo {
        tier,
        is_pro: true,
        tier_name,
        machine_id: norm_machine_id,
    })
}

/// Checks whether the application is activated under the current settings.
pub fn is_pro_activated(license_key: &str) -> bool {
    if license_key.trim().is_empty() {
        return false;
    }
    let local_id = get_machine_id();
    verify_license_key(license_key, &local_id).is_ok()
}

/// True when this installation is licensed, by **either** scheme.
///
/// 1. The offline machine-locked key (`license_key` in settings) — kept forever so existing
///    customers never lose access.
/// 2. A verified online licence blob (`activation::current_license`), which is re-verified from the
///    DPAPI cache on every call, so hand-editing the cached file unlocks nothing.
pub fn is_pro_active() -> bool {
    if crate::platform::activation::is_activated() {
        return true;
    }
    if let Ok(s) = crate::platform::settings::Settings::load() {
        is_pro_activated(&s.license_key)
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_machine_id_format() {
        let id = get_machine_id();
        assert!(id.starts_with("SC-"));
        assert_eq!(id.len(), 22); // SC-XXXX-XXXX-XXXX-XXXX (3 + 16 + 3 = 22)
    }

    #[test]
    fn test_keygen_and_verification_success() {
        let machine_id = "SC-A1B2-C3D4-E5F6-7890";
        let key = generate_license_key(machine_id, TIER_PRO_PERPETUAL).expect("keygen failed");
        assert!(key.starts_with("SCPRO-"));

        let info = verify_license_key(&key, machine_id).expect("verification should succeed");
        assert!(info.is_pro);
        assert_eq!(info.tier, TIER_PRO_PERPETUAL);
    }

    #[test]
    fn test_keygen_fails_on_different_machine() {
        let machine_a = "SC-1111-2222-3333-4444";
        let machine_b = "SC-AAAA-BBBB-CCCC-DDDD";
        let key = generate_license_key(machine_a, TIER_PRO_PERPETUAL).unwrap();

        let err = verify_license_key(&key, machine_b).unwrap_err();
        assert_eq!(err, LicenseError::MachineIdMismatch);
    }

    #[test]
    fn test_corrupt_key_rejected() {
        let machine_id = "SC-A1B2-C3D4-E5F6-7890";
        let mut key = generate_license_key(machine_id, TIER_PRO_PERPETUAL).unwrap();
        // Tamper with last character
        let last_char = key.pop().unwrap();
        let new_char = if last_char == '0' { '1' } else { '0' };
        key.push(new_char);

        let err = verify_license_key(&key, machine_id).unwrap_err();
        assert_eq!(err, LicenseError::InvalidChecksum);
    }

    #[test]
    fn test_keygen_randomness() {
        let machine_id = "SC-A1B2-C3D4-E5F6-7890";
        let key1 = format_license_key(machine_id, TIER_PRO_PERPETUAL, 0x1234);
        let key2 = format_license_key(machine_id, TIER_PRO_PERPETUAL, 0x5678);
        assert_ne!(key1, key2);
        assert!(verify_license_key(&key1, machine_id).is_ok());
        assert!(verify_license_key(&key2, machine_id).is_ok());
    }
}
