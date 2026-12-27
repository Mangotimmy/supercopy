//! Interactive Windows Diagnostics & Troubleshooter backend.
//!
//! Runs live Windows system checks (rendering/GPU, firewall/SMB/P2P, permissions/config JSON
//! health, and recent crash/hang logs) off the UI thread, executes safe one-click repairs, and
//! exports a single sanitized `.zip` diagnostics bundle using the existing `zip` crate.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use crate::platform::{crash_guard, diagnostics, portable, security, self_check, smb_discovery};

/// Health severity of a single diagnostic check item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warning,
    Error,
}

/// Safe one-click repair action offered for a diagnostic item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TroubleshooterFix {
    None,
    ResetRenderCache,
    SwitchCpuSafeMode,
    FixFirewall,
    ClearSmbCache,
    BackupResetCorruptConfig,
    RelaunchElevated,
    OpenLogFolder,
}

/// One diagnostic finding displayed in the Windows Diagnostics Troubleshooter UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticCheckItem {
    pub category_key: &'static str,
    pub title_key: &'static str,
    pub status: CheckStatus,
    pub detail: String,
    pub fix: TroubleshooterFix,
}

/// Full snapshot produced by [`run_windows_diagnostics`].
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsReport {
    pub items: Vec<DiagnosticCheckItem>,
    pub incident_logs: Vec<PathBuf>,
    pub raw_self_check: String,
}

fn check_json_file(path: &Path, label: &str) -> (CheckStatus, String) {
    if !path.exists() {
        return (CheckStatus::Ok, format!("{label}: default (not yet created)"));
    }
    match fs::read_to_string(path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || (!trimmed.starts_with('{') && !trimmed.starts_with('[')) {
                (
                    CheckStatus::Error,
                    format!("{label}: malformed JSON ({})", path.display()),
                )
            } else {
                (
                    CheckStatus::Ok,
                    format!("{label}: OK ({} bytes)", raw.len()),
                )
            }
        }
        Err(e) => (
            CheckStatus::Error,
            format!("{label}: unreadable ({e})"),
        ),
    }
}

/// Checks Windows 11 SMB `AllowInsecureGuestAuth` policy from HKLM.
fn query_smb_guest_policy() -> Option<u32> {
    use windows::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    let sub: Vec<u16> = r"SYSTEM\CurrentControlSet\Services\LanmanWorkstation\Parameters"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val: Vec<u16> = "AllowInsecureGuestAuth"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            windows::core::PCWSTR::from_raw(sub.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut out = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_DWORD;
        let rc = RegQueryValueExW(
            hkey,
            windows::core::PCWSTR::from_raw(val.as_ptr()),
            None,
            Some(&mut kind),
            Some(&mut out as *mut u32 as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if rc.is_ok() {
            Some(out)
        } else {
            None
        }
    }
}

/// Runs all 4 Windows diagnostic categories off the UI thread.
pub fn run_windows_diagnostics(
    render_summary: &str,
    lan_port: u16,
    share_port: u16,
) -> DiagnosticsReport {
    let mut items = Vec::new();
    let raw_self_check = self_check::run();

    // 1. Rendering & GPU health
    let gpu_mode = crate::platform::gpu_compute::compute_mode();
    let render_status = if render_summary.to_ascii_lowercase().contains("error")
        || render_summary.to_ascii_lowercase().contains("fallback")
    {
        CheckStatus::Warning
    } else {
        CheckStatus::Ok
    };
    items.push(DiagnosticCheckItem {
        category_key: "diag.cat.render",
        title_key: "diag.item.render_tier",
        status: render_status,
        detail: format!("Mode: {:?} | {}", gpu_mode, render_summary),
        fix: if render_status != CheckStatus::Ok {
            TroubleshooterFix::SwitchCpuSafeMode
        } else {
            TroubleshooterFix::ResetRenderCache
        },
    });

    // 2. Network, Firewall & SMB/P2P health
    let fw_lan = crate::net_transfer::firewall::check_inbound_firewall_status_for_port(lan_port);
    let fw_share =
        crate::net_transfer::firewall::check_inbound_firewall_status_for_port(share_port);
    let fw_ok = fw_lan.allowed && fw_share.allowed;
    let fw_detail = if !fw_lan.detail.trim().is_empty() {
        fw_lan.detail.clone()
    } else if !fw_share.detail.trim().is_empty() {
        fw_share.detail.clone()
    } else {
        format!("LAN:{lan_port} / Share:{share_port} allowed={fw_ok}")
    };
    items.push(DiagnosticCheckItem {
        category_key: "diag.cat.network",
        title_key: "diag.item.firewall",
        status: if fw_ok {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        detail: fw_detail,
        fix: if fw_ok {
            TroubleshooterFix::None
        } else {
            TroubleshooterFix::FixFirewall
        },
    });

    let guest_policy = query_smb_guest_policy();
    let smb_detail = match guest_policy {
        Some(1) => "AllowInsecureGuestAuth = 1 (guest shares permitted)".to_string(),
        _ => "Windows blocks unauthenticated guest SMB by default (use custom credentials for guest NAS shares)".to_string(),
    };
    items.push(DiagnosticCheckItem {
        category_key: "diag.cat.network",
        title_key: "diag.item.smb_policy",
        status: CheckStatus::Ok,
        detail: smb_detail,
        fix: TroubleshooterFix::ClearSmbCache,
    });

    // 3. Permissions, Data Directory & Config JSON integrity
    let data_dir = portable::resolve_data_dir();
    let probe_ok = fs::create_dir_all(&data_dir).is_ok() && {
        let p = data_dir.join(format!(".diag-probe-{}", std::process::id()));
        let ok = fs::write(&p, b"ok").is_ok();
        let _ = fs::remove_file(&p);
        ok
    };
    items.push(DiagnosticCheckItem {
        category_key: "diag.cat.system",
        title_key: "diag.item.data_dir",
        status: if probe_ok {
            CheckStatus::Ok
        } else {
            CheckStatus::Error
        },
        detail: format!(
            "{} (writable={probe_ok}, elevated={})",
            data_dir.display(),
            security::is_process_elevated()
        ),
        fix: if probe_ok {
            TroubleshooterFix::None
        } else {
            TroubleshooterFix::RelaunchElevated
        },
    });

    let settings_file = data_dir.join("settings.json");
    let sites_file = data_dir.join("sites.json");
    let jobs_file = data_dir.join("jobs.json");
    let (s_st, s_msg) = check_json_file(&settings_file, "settings.json");
    let (si_st, si_msg) = check_json_file(&sites_file, "sites.json");
    let (j_st, j_msg) = check_json_file(&jobs_file, "jobs.json");
    let worst_cfg = if s_st == CheckStatus::Error
        || si_st == CheckStatus::Error
        || j_st == CheckStatus::Error
    {
        CheckStatus::Error
    } else {
        CheckStatus::Ok
    };
    items.push(DiagnosticCheckItem {
        category_key: "diag.cat.system",
        title_key: "diag.item.config_files",
        status: worst_cfg,
        detail: format!("{s_msg} | {si_msg} | {j_msg}"),
        fix: if worst_cfg == CheckStatus::Error {
            TroubleshooterFix::BackupResetCorruptConfig
        } else {
            TroubleshooterFix::None
        },
    });

    // 4. Incident Crash & Hang logs
    let incident_logs = crash_guard::list_recent_incident_logs(16);
    items.push(DiagnosticCheckItem {
        category_key: "diag.cat.incidents",
        title_key: "diag.item.incidents",
        status: if incident_logs.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        detail: if incident_logs.is_empty() {
            "No crash or hang logs recorded.".to_string()
        } else {
            format!("{} incident file(s) found in {}", incident_logs.len(), diagnostics::log_dir().display())
        },
        fix: TroubleshooterFix::OpenLogFolder,
    });

    DiagnosticsReport {
        items,
        incident_logs,
        raw_self_check,
    }
}

/// Backs up any corrupt JSON config file in the data directory to `.corrupt.bak` so defaults load cleanly.
pub fn backup_and_reset_corrupt_configs() -> Result<Vec<String>, String> {
    let data_dir = portable::resolve_data_dir();
    let mut fixed = Vec::new();
    for name in ["settings.json", "sites.json", "jobs.json"] {
        let path = data_dir.join(name);
        if !path.exists() {
            continue;
        }
        let (st, _) = check_json_file(&path, name);
        if st == CheckStatus::Error {
            let bak = data_dir.join(format!("{name}.corrupt.bak"));
            let _ = fs::remove_file(&bak);
            fs::rename(&path, &bak).map_err(|e| format!("Failed to back up {name}: {e}"))?;
            fixed.push(name.to_string());
        }
    }
    Ok(fixed)
}

/// Clears cached SMB sessions for all saved UNC sites so stale credentials/1219 conflicts resolve.
pub fn clear_saved_smb_sessions() -> usize {
    let sites = crate::core::remote::credentials::load_sites();
    let mut cleared = 0usize;
    for site in sites {
        if site.protocol.eq_ignore_ascii_case("unc") && !site.remote_path.trim().is_empty() {
            if smb_discovery::disconnect_smb_target(&site.remote_path) {
                cleared += 1;
            }
        }
    }
    cleared
}

/// Exports a single sanitized diagnostics `.zip` bundle to `out_path` (or `<log_dir>/SuperCopy-Diagnostics-<epoch>.zip`).
pub fn export_diagnostics_zip(
    report: &DiagnosticsReport,
    out_path: Option<&Path>,
) -> Result<PathBuf, String> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dest = out_path.map(PathBuf::from).unwrap_or_else(|| {
        diagnostics::log_dir().join(format!("SuperCopy-Diagnostics-{epoch}.zip"))
    });
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = File::create(&dest).map_err(|e| format!("Cannot create diagnostics zip: {e}"))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    // 1. Self-check report
    zip.start_file("self_check.txt", opts)
        .map_err(|e| format!("zip entry error: {e}"))?;
    let sanitized_sc = crash_guard::sanitize_diagnostic_text(&report.raw_self_check);
    zip.write_all(sanitized_sc.as_bytes())
        .map_err(|e| format!("zip write error: {e}"))?;

    // 2. Troubleshooter summary
    zip.start_file("diagnostics_summary.txt", opts)
        .map_err(|e| format!("zip entry error: {e}"))?;
    let mut summary = String::new();
    for item in &report.items {
        summary.push_str(&format!(
            "[{:?}] {} — {}\n",
            item.status,
            item.title_key,
            crash_guard::sanitize_diagnostic_text(&item.detail).trim()
        ));
    }
    zip.write_all(summary.as_bytes())
        .map_err(|e| format!("zip write error: {e}"))?;

    // 3. Recent console events (sanitized)
    zip.start_file("recent_events.txt", opts)
        .map_err(|e| format!("zip entry error: {e}"))?;
    let events = crash_guard::sanitize_diagnostic_text(
        &crate::platform::console::recent_lines(200).join("\n"),
    );
    zip.write_all(events.as_bytes())
        .map_err(|e| format!("zip write error: {e}"))?;

    // 4. Up to 5 newest text crash/hang logs (sanitized)
    for path in report.incident_logs.iter().take(5) {
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if fname.to_ascii_lowercase().ends_with(".dmp") {
            continue;
        }
        if let Ok(text) = fs::read_to_string(path) {
            let clean = crash_guard::sanitize_diagnostic_text(&text);
            let entry_name = format!("incidents/{fname}");
            if zip.start_file(&entry_name, opts).is_ok() {
                let _ = zip.write_all(clean.as_bytes());
            }
        }
    }

    zip.finish().map_err(|e| format!("zip finalize error: {e}"))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_sanitized_diagnostics_zip() {
        let report = DiagnosticsReport {
            items: vec![DiagnosticCheckItem {
                category_key: "diag.cat.network",
                title_key: "diag.item.firewall",
                status: CheckStatus::Ok,
                detail: "ftp://bob:topsecret@10.0.0.1/pub OK".to_string(),
                fix: TroubleshooterFix::None,
            }],
            incident_logs: Vec::new(),
            raw_self_check: "SuperCopy self-check\npassword=supersecret\nOS=Win11".to_string(),
        };
        let out = std::env::temp_dir().join(format!("sc_diag_test_{}.zip", std::process::id()));
        let _ = fs::remove_file(&out);
        let written = export_diagnostics_zip(&report, Some(&out)).expect("zip export must succeed");
        assert!(written.is_file());
        let file = File::open(&written).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut sc = String::new();
        std::io::Read::read_to_string(&mut archive.by_name("self_check.txt").unwrap(), &mut sc)
            .unwrap();
        assert!(!sc.contains("supersecret"));
        assert!(sc.contains("OS=Win11"));

        let mut sum = String::new();
        std::io::Read::read_to_string(
            &mut archive.by_name("diagnostics_summary.txt").unwrap(),
            &mut sum,
        )
        .unwrap();
        assert!(!sum.contains("topsecret"));
        let _ = fs::remove_file(&written);
    }
}
