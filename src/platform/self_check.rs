//! Machine-environment self-check (`SuperCopy.exe --self-check`).
//!
//! Answers "why does this PC behave differently?" without guesswork: it captures the OS build,
//! elevation state, UAC policy, Smart App Control / WDAC state, the install directory's ACL and
//! writability, the firewall verdict, and the LAN addresses into one text report. The report is
//! written to `%TEMP%` so it can be attached to a bug report.

use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_SZ, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};

use crate::platform::portable;
use crate::platform::security;
use crate::platform::setup_support;

const UNINSTALL_APP_DIR: &str = "Programs\\SuperCopy";

/// Reads a `REG_SZ` value; `None` when the key or value is missing.
fn read_string(root: HKEY, subkey: &str, name: &str) -> Option<String> {
    read_string_with_access(root, subkey, name, KEY_READ)
}

pub(crate) fn read_string_with_access(
    root: HKEY, subkey: &str, name: &str,
    access: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Option<String> {
    let sub = to_wide(subkey);
    let value_name = to_wide(name);
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR::from_raw(sub.as_ptr()), 0, access, &mut key).is_err() {
            return None;
        }
        let mut size = 0u32;
        let mut kind = REG_SZ;
        let probe = RegQueryValueExW(
            key,
            PCWSTR::from_raw(value_name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        );
        if probe.is_err() || size == 0 {
            let _ = RegCloseKey(key);
            return None;
        }
        let mut buffer = vec![0u16; (size as usize / 2) + 1];
        let mut read = size;
        let status = RegQueryValueExW(
            key,
            PCWSTR::from_raw(value_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buffer.as_mut_ptr() as *mut u8),
            Some(&mut read),
        );
        let _ = RegCloseKey(key);
        if status.is_err() {
            return None;
        }
        buffer.truncate(read as usize / 2);
        while buffer.last() == Some(&0) {
            buffer.pop();
        }
        Some(String::from_utf16_lossy(&buffer))
    }
}

/// Reads a `REG_DWORD` value; `None` when missing.
fn read_dword(root: HKEY, subkey: &str, name: &str) -> Option<u32> {
    let sub = to_wide(subkey);
    let value_name = to_wide(name);
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR::from_raw(sub.as_ptr()), 0, KEY_READ, &mut key).is_err() {
            return None;
        }
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_DWORD;
        let status = RegQueryValueExW(
            key,
            PCWSTR::from_raw(value_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(key);
        if status.is_err() || size < 4 {
            None
        } else {
            Some(value)
        }
    }
}

fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Default per-user install directory (`%LOCALAPPDATA%\Programs\SuperCopy`).
pub fn install_dir() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|value| !value.is_empty())
        .map(|local| Path::new(&local).join(UNINSTALL_APP_DIR))
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\SuperCopy"))
}

/// Captures raw `icacls` output for `dir` (owner/DACL is locale-independent enough as text).
fn icacls(dir: &Path) -> String {
    match std::process::Command::new("icacls").arg(dir).output() {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if stdout.is_empty() {
                format!("(icacls silent, exit {:?})", output.status.code())
            } else {
                stdout
            }
        }
        Err(error) => format!("(icacls unavailable: {error})"),
    }
}

/// Builds the full self-check report.
pub fn run() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let build_date = option_env!("SUPERCOPY_BUILD_DATE").unwrap_or("unknown");
    let exe = std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "<unknown>".to_string());

    let mut out = String::new();
    out.push_str("SuperCopy self-check\n");
    out.push_str(&format!("  version: {version} (build {build_date})\n"));
    out.push_str(&format!("  exe: {exe}\n"));
    out.push_str(&format!(
        "  portable_mode: {}\n",
        portable::is_portable_mode()
    ));
    out.push_str(&format!(
        "  elevated: {}\n",
        security::is_process_elevated()
    ));
    match security::process_integrity_rid() {
        Some(rid) => out.push_str(&format!(
            "  integrity: {} (0x{rid:04X}){}\n",
            security::integrity_label_name(rid),
            if rid == 0x1000 {
                " — low integrity cannot write the user profile; copy the exe to a normal folder"
            } else {
                ""
            }
        )),
        None => out.push_str("  integrity: unknown\n"),
    }

    // OS
    let product = read_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "ProductName",
    )
    .unwrap_or_default();
    let edition = read_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "EditionID",
    )
    .unwrap_or_default();
    let display_version = read_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "DisplayVersion",
    )
    .unwrap_or_default();
    let build = read_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuild",
    )
    .unwrap_or_default();
    let ubr = read_dword(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "UBR",
    )
    .unwrap_or(0);
    out.push_str(&format!(
        "  os: {product} ({edition}) {display_version} build {build}.{ubr}\n"
    ));

    // UAC policy
    let uac_key = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
    out.push_str(&format!(
        "  uac: EnableLUA={:?} ConsentPromptBehaviorAdmin={:?} ConsentPromptBehaviorUser={:?} PromptOnSecureDesktop={:?} EnableInstallerDetection={:?}\n",
        read_dword(HKEY_LOCAL_MACHINE, uac_key, "EnableLUA"),
        read_dword(HKEY_LOCAL_MACHINE, uac_key, "ConsentPromptBehaviorAdmin"),
        read_dword(HKEY_LOCAL_MACHINE, uac_key, "ConsentPromptBehaviorUser"),
        read_dword(HKEY_LOCAL_MACHINE, uac_key, "PromptOnSecureDesktop"),
        read_dword(HKEY_LOCAL_MACHINE, uac_key, "EnableInstallerDetection"),
    ));

    // Smart App Control + WDAС policy files
    out.push_str(&format!(
        "  smart_app_control: VerifiedAndReputablePolicyState={:?} (0 off, 1 enforced, 2 evaluation)\n",
        read_dword(
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\CI\Policy",
            "VerifiedAndReputablePolicyState"
        )
    ));
    let policy_dir = Path::new(r"C:\Windows\System32\CodeIntegrity\CiPolicies\Active");
    let mut policies: Vec<String> = std::fs::read_dir(policy_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    policies.sort();
    out.push_str(&format!(
        "  wdac_policies ({}): {}\n",
        policies.len(),
        if policies.is_empty() {
            "none".to_string()
        } else {
            policies.join(", ")
        }
    ));

    // Install directory state
    let dir = install_dir();
    out.push_str(&format!("  install_dir: {}\n", dir.display()));
    let state = setup_support::dir_state(&dir);
    let state_text = match state {
        setup_support::DirState::Missing => "missing".to_string(),
        setup_support::DirState::Writable => "writable".to_string(),
        setup_support::DirState::Denied { code } => format!("denied (win32 {code})"),
        setup_support::DirState::Inaccessible { code } => {
            format!("inaccessible (win32 {code})")
        }
    };
    out.push_str(&format!("    state: {state_text}\n"));
    out.push_str(&format!(
        "    protected_path: {}\n",
        setup_support::is_protected_path(&dir)
    ));
    let parent = dir.parent().unwrap_or(Path::new("."));
    out.push_str(&format!(
        "    parent: {} state: {:?}\n",
        parent.display(),
        setup_support::dir_state(parent)
    ));
    if dir.exists() {
        for line in icacls(&dir).lines() {
            let trimmed = line.trim_end();
            // `icacls` prints a localized summary using the OEM code page, which does not decode
            // as UTF-8; skip those lines instead of embedding mojibake.
            if trimmed.is_empty() || trimmed.contains('\u{FFFD}') {
                continue;
            }
            out.push_str(&format!("    icacls:{trimmed}\n"));
        }
    }

    // Firewall verdict and full rule dump
    out.push_str("  firewall:\n");
    let diag = crate::net_transfer::firewall::diagnose_firewall_for_port(
        crate::net_transfer::discovery::DEFAULT_LAN_PORT,
    );
    for line in diag.lines() {
        out.push_str(&format!("    {line}\n"));
    }

    // LAN addresses
    let ips: Vec<String> = crate::net_transfer::discovery::enumerate_physical_ipv4_addresses()
        .iter()
        .map(|ip| ip.to_string())
        .collect();
    out.push_str(&format!(
        "  lan_ips: {}\n",
        if ips.is_empty() {
            "none".to_string()
        } else {
            ips.join(", ")
        }
    ));

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_readers_do_not_panic() {
        let _ = read_string(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "ProductName",
        );
        let _ = read_dword(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
            "EnableLUA",
        );
    }

    #[test]
    fn report_contains_required_sections() {
        let report = run();
        assert!(report.contains("SuperCopy self-check"), "{report}");
        assert!(report.contains("install_dir:"), "{report}");
        assert!(report.contains("firewall:"), "{report}");
        assert!(report.contains("elevated:"), "{report}");
    }
}
