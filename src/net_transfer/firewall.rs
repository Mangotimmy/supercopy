//! Windows Defender Firewall Inspection & UAC Auto-Fix (`src/net_transfer/firewall.rs`).
//!
//! Uses COM `INetFwPolicy2` on a background thread (`COINIT_MULTITHREADED`) to check whether
//! inbound traffic is permitted for `SuperCopy.exe` or our named rule `"SuperCopy LAN P2P Inbound"`,
//! and offers a one-click elevated `ShellExecuteW("runas", "netsh.exe", ...)` auto-fix.

use windows::core::{Interface, IUnknown, BSTR, PCWSTR, VARIANT};
use windows::Win32::Foundation::{GetLastError, ERROR_CANCELLED, HWND, VARIANT_TRUE};
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, NetFwPolicy2, NetFwRule, NET_FW_ACTION_ALLOW, NET_FW_PROFILE_TYPE2,
    NET_FW_RULE_DIR_IN,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::platform::setup_support;

/// Canonical Windows Firewall inbound rule names created by SuperCopy.
pub const FIREWALL_RULE_NAME: &str = "SuperCopy LAN P2P Inbound";pub const FIREWALL_APP_RULE_NAME: &str = "SuperCopy LAN P2P (App)";
pub const FIREWALL_TCP_PORT_RULE_NAME: &str = "SuperCopy LAN P2P Port 53318 (TCP)";
pub const FIREWALL_UDP_PORT_RULE_NAME: &str = "SuperCopy LAN P2P Port 53318 (UDP)";
pub const FIREWALL_RANGE_TCP_RULE_NAME: &str = "SuperCopy LAN P2P Ports 53318-53350 (TCP)";
pub const FIREWALL_RANGE_UDP_RULE_NAME: &str = "SuperCopy LAN P2P Ports 53318-53350 (UDP)";

/// Copy-paste instructions shown when the one-click elevated fix cannot run (no admin account,
/// blocked UAC, or a failed rule write). Kept next to the rule names so they cannot drift.
pub const MANUAL_FIREWALL_HINT: &str = "手動放行（以「系統管理員」身分開啟命令提示字元）：\n\
netsh advfirewall firewall add rule name=\"SuperCopy LAN P2P Ports 53318-53350 (TCP)\" dir=in action=allow protocol=TCP localport=53318-53350 profile=any\n\
netsh advfirewall firewall add rule name=\"SuperCopy LAN P2P Ports 53318-53350 (UDP)\" dir=in action=allow protocol=UDP localport=53318-53350 profile=any";

/// Result of inspecting the Windows Defender Firewall inbound rule status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallStatus {
    pub allowed: bool,
    pub detail: String,
}

/// Raw signals observed while requesting elevation, kept separate so the decision logic is
/// testable without an interactive UAC prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElevationSignals {
    /// `ShellExecuteExW("runas")` returned success.
    pub launched: bool,
    /// `GetLastError()` when the launch failed.
    pub last_error: u32,
    /// `WaitForSingleObject` observed process exit (not a timeout).
    pub wait_ok: bool,
    /// Exit code reported by the elevated helper.
    pub exit_code: u32,
}

impl ElevationSignals {
    /// Classifies the signals into an [`ElevationOutcome`].
    ///
    /// This is the part of the UAC path that used to be untestable: the branch that maps a
    /// dismissed prompt (`ERROR_CANCELLED`) to "cancelled", a policy-blocked elevation to
    /// "unavailable", and a nonzero helper exit to a failure code.
    pub fn classify(self) -> ElevationOutcome {
        if !self.launched {
            return if self.last_error == ERROR_CANCELLED.0 {
                ElevationOutcome::Cancelled
            } else {
                ElevationOutcome::Unavailable
            };
        }
        if !self.wait_ok {
            return ElevationOutcome::Failed(1460); // WAIT_TIMEOUT
        }
        if self.exit_code == 0 {
            ElevationOutcome::Applied
        } else {
            ElevationOutcome::Failed(self.exit_code)
        }
    }
}

/// Result of asking Windows to run the elevated `--fix-firewall` helper.
///
/// Distinguishing these cases matters: a dismissed UAC prompt and a policy-blocked elevation are
/// both "no rule was written", but the user needs different instructions for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationOutcome {
    /// The elevated helper ran and reported success.
    Applied,
    /// The user dismissed the UAC prompt (`ERROR_CANCELLED`).
    Cancelled,
    /// Elevation could not be started (no administrator account, blocked by policy, …).
    Unavailable,
    /// The helper started but failed; carries its exit code or `WAIT_TIMEOUT` (1460).
    Failed(u32),
}

impl ElevationOutcome {
    /// Numeric form transported through `WM_APP + 61` (`WPARAM`).
    pub fn code(self) -> usize {
        match self {
            Self::Applied => 1,
            Self::Cancelled => 2,
            Self::Unavailable => 3,
            Self::Failed(_) => 4,
        }
    }

    /// Rebuilds the outcome from the `WPARAM`/`LPARAM` pair posted by the worker thread.
    pub fn from_message(wparam: usize, lparam: isize) -> Self {
        match wparam {
            1 => Self::Applied,
            2 => Self::Cancelled,
            3 => Self::Unavailable,
            4 => Self::Failed(lparam as u32),
            _ => Self::Unavailable,
        }
    }

    /// Human-readable hint used by the LAN workspace when the fix did not apply.
    pub fn failure_hint(self) -> &'static str {
        match self {
            Self::Applied => "",
            Self::Cancelled => {
                "UAC 授權已取消 — 未寫入任何防火牆規則。需要管理員同意後才能放行。"
            }
            Self::Unavailable => {
                "無法啟動管理員授權（可能沒有管理員帳號，或群組原則封鎖 UAC）。請改用手動放行。"
            }
            Self::Failed(_) => {
                "已取得管理員授權，但防火牆規則寫入失敗。請查看 %TEMP%\\SuperCopy-firewall 記錄。"
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Runs `netsh.exe` with the given arguments, discarding its console output.
///
/// Arguments are passed as a single `argv` array (no shell), so values with spaces must **not** be
/// quoted — `netsh` would treat the quote characters as part of the rule name and fail to parse.
fn run_netsh(args: &[String]) -> bool {
    use std::process::{Command, Stdio};
    Command::new("netsh.exe")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Builds the `netsh advfirewall` command arguments that register an inbound allow rule
/// for `exe_path`.
pub fn build_netsh_firewall_args(exe_path: &str) -> String {
    format!(
        "advfirewall firewall add rule name=\"{}\" dir=in action=allow program=\"{}\" enable=yes profile=private,domain,public",
        FIREWALL_RULE_NAME, exe_path
    )
}

/// Inspects Windows Defender Firewall via COM `INetFwPolicy2` to determine if SuperCopy's
/// inbound LAN rule is active for `port` or if the firewall is disabled on the current profile.
pub fn check_inbound_firewall_status_for_port(port: u16) -> FirewallStatus {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let must_uninit = hr.is_ok();
        let status = inspect_policy_inner(port);
        if must_uninit {
            CoUninitialize();
        }
        status
    }
}

/// Inspects Windows Defender Firewall via COM `INetFwPolicy2` for the default LAN port (`53318`).
pub fn check_inbound_firewall_status() -> FirewallStatus {
    check_inbound_firewall_status_for_port(crate::net_transfer::discovery::DEFAULT_LAN_PORT)
}

/// Non-admin-safe registry check: returns `true` when Windows Firewall is disabled across
/// standard/public profiles (readable by every standard user via `KEY_READ`).
fn check_firewall_disabled_via_registry() -> bool {
    const PROFILES: &[&str] = &[
        r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\StandardProfile",
        r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\PublicProfile",
    ];
    let val_name = to_wide("EnableFirewall");
    let mut saw_any = false;
    let mut all_disabled = true;
    unsafe {
        for subkey in PROFILES {
            let sub_w = to_wide(subkey);
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR::from_raw(sub_w.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_ok()
            {
                let mut val: u32 = 1;
                let mut cb = std::mem::size_of::<u32>() as u32;
                let ok = RegQueryValueExW(
                    hkey,
                    PCWSTR::from_raw(val_name.as_ptr()),
                    None,
                    None,
                    Some(&mut val as *mut u32 as *mut u8),
                    Some(&mut cb),
                )
                .is_ok();
                let _ = RegCloseKey(hkey);
                if ok {
                    saw_any = true;
                    if val != 0 {
                        all_disabled = false;
                    }
                }
            }
        }
    }
    saw_any && all_disabled
}

/// Normalizes a Windows Firewall `ApplicationName` or executable path for reliable
/// case-insensitive comparison: expands `%VAR%` environment placeholders (e.g.
/// `%USERPROFILE%`, `%LOCALAPPDATA%`, `%SYSTEMDRIVE%`), strips `\\?\`, and uppercases.
fn normalize_fw_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return String::new();
    }
    let mut expanded = String::with_capacity(trimmed.len());
    let mut rest = trimmed;
    while let Some(start) = rest.find('%') {
        expanded.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty() {
                if let Ok(val) = std::env::var(var_name) {
                    expanded.push_str(&val);
                } else {
                    expanded.push('%');
                    expanded.push_str(var_name);
                    expanded.push('%');
                }
            }
            rest = &after[end + 1..];
        } else {
            expanded.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    expanded.push_str(rest);
    let stripped = expanded
        .strip_prefix(r"\\?\")
        .unwrap_or(expanded.as_str());
    stripped.replace('/', "\\").to_ascii_uppercase()
}

/// Returns `true` if a Windows Firewall `LocalPorts` string (e.g. `"53318"`,
/// `"53318,53330"`, `"53318-53350"`) explicitly permits `target_port`.
fn local_ports_match(local_ports: &str, target_port: u16) -> bool {
    for token in local_ports.split(',') {
        let t = token.trim();
        if t.is_empty() || t == "*" {
            continue;
        }
        if let Ok(single) = t.parse::<u16>() {
            if single == target_port {
                return true;
            }
        } else if let Some((lo, hi)) = t.split_once('-') {
            if let (Ok(a), Ok(b)) = (lo.trim().parse::<u16>(), hi.trim().parse::<u16>()) {
                if target_port >= a && target_port <= b {
                    return true;
                }
            }
        }
    }
    false
}

unsafe fn inspect_policy_inner(port: u16) -> FirewallStatus {
    let port_s = port.to_string();
    if check_firewall_disabled_via_registry() {
        return FirewallStatus {
            allowed: true,
            detail: crate::ui::i18n::tf("lan.fw.disabled").to_string(),
        };
    }

    let Ok(policy) = CoCreateInstance::<_, INetFwPolicy2>(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)
    else {
        return FirewallStatus {
            allowed: false,
            detail: crate::ui::i18n::tf("lan.fw.unreadable").to_string(),
        };
    };

    let active_profile_mask = policy.CurrentProfileTypes().unwrap_or(0x7FFF_FFFF);
    for bit in [1i32, 2i32, 4i32] {
        if (active_profile_mask & bit) != 0 {
            if let Ok(enabled) = policy.get_FirewallEnabled(NET_FW_PROFILE_TYPE2(bit)) {
                if !enabled.as_bool() {
                    return FirewallStatus {
                        allowed: true,
                        detail: crate::ui::i18n::tf("lan.fw.disabled").to_string(),
                    };
                }
            }
        }
    }

    let Ok(rules) = policy.Rules() else {
        return FirewallStatus {
            allowed: false,
            detail: crate::ui::i18n::tf("lan.fw.unreadable").to_string(),
        };
    };

    let current_exe_norm = std::env::current_exe()
        .ok()
        .map(|p| normalize_fw_path(&p.to_string_lossy()));

    // Enumerate ALL Windows Defender Firewall rules so that manually allowed rules
    // (e.g. Windows-created "SuperCopy.exe" or custom names) and port rules are detected
    // accurately even when earlier duplicate disabled rules exist with the same name.
    let mut matched_port_rule = false;
    if let Ok(unk_enum) = rules._NewEnum() {
        if let Ok(enum_var) = unk_enum.cast::<IEnumVARIANT>() {
            let mut batch: [VARIANT; 32] = std::array::from_fn(|_| VARIANT::default());
            loop {
                let mut fetched: u32 = 0;
                let hr = enum_var.Next(&mut batch, &mut fetched);
                if hr.is_err() || fetched == 0 {
                    break;
                }
                for var in &batch[..fetched as usize] {
                    // INetFwRules::_NewEnum() yields VT_DISPATCH variants (IDispatch),
                    // NOT VT_UNKNOWN — try IDispatch first, falling back to IUnknown.
                    let rule_opt = IDispatch::try_from(var)
                        .ok()
                        .and_then(|d| d.cast::<INetFwRule>().ok())
                        .or_else(|| {
                            IUnknown::try_from(var)
                                .ok()
                                .and_then(|u| u.cast::<INetFwRule>().ok())
                        });
                    let Some(rule) = rule_opt else {
                        continue;
                    };
                    if !rule.Enabled().map(|v| v.as_bool()).unwrap_or(false) {
                        continue;
                    }
                    if rule.Action().unwrap_or_default() != NET_FW_ACTION_ALLOW {
                        continue;
                    }
                    if rule.Direction().unwrap_or_default() != NET_FW_RULE_DIR_IN {
                        continue;
                    }
                    let rule_profiles = rule.Profiles().unwrap_or(0);
                    if active_profile_mask != 0 && (rule_profiles & active_profile_mask) == 0 {
                        continue;
                    }

                    let app_norm = rule
                        .ApplicationName()
                        .ok()
                        .map(|b| normalize_fw_path(&b.to_string()))
                        .unwrap_or_default();
                    if !app_norm.is_empty() {
                        if let Some(ref cur) = current_exe_norm {
                            if cur == &app_norm {
                                return FirewallStatus {
                                    allowed: true,
                                    detail: crate::ui::i18n::fill_template(
                                        crate::ui::i18n::tf("lan.fw.allowed_port"),
                                        &[&port_s],
                                    ),
                                };
                            }
                        }
                    } else if let Ok(ports_bstr) = rule.LocalPorts() {
                        if local_ports_match(&ports_bstr.to_string(), port) {
                            matched_port_rule = true;
                        }
                    }
                }
                // Reset slots before next batch fetch
                for slot in &mut batch[..fetched as usize] {
                    *slot = VARIANT::default();
                }
                if (fetched as usize) < batch.len() {
                    break;
                }
            }
        }
    }

    if matched_port_rule {
        return FirewallStatus {
            allowed: true,
            detail: crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("lan.fw.allowed_port"),
                &[&port_s],
            ),
        };
    }

    // Fallback direct lookup by canonical rule names if _NewEnum() was unavailable.
    let port_tcp_name = format!("SuperCopy LAN P2P Port {port} (TCP)");
    for candidate in [
        FIREWALL_RANGE_TCP_RULE_NAME,
        port_tcp_name.as_str(),
        FIREWALL_APP_RULE_NAME,
        FIREWALL_RULE_NAME,
    ] {
        let name_bstr = BSTR::from(candidate);
        if let Ok(rule) = rules.Item(&name_bstr) {
            if rule.Enabled().map(|v| v.as_bool()).unwrap_or(false)
                && rule.Action().unwrap_or_default() == NET_FW_ACTION_ALLOW
                && rule.Direction().unwrap_or_default() == NET_FW_RULE_DIR_IN
                && (active_profile_mask == 0
                    || (rule.Profiles().unwrap_or(0) & active_profile_mask) != 0)
            {
                let app_norm = rule
                    .ApplicationName()
                    .ok()
                    .map(|b| normalize_fw_path(&b.to_string()))
                    .unwrap_or_default();
                if app_norm.is_empty() {
                    if let Ok(ports_bstr) = rule.LocalPorts() {
                        if local_ports_match(&ports_bstr.to_string(), port) {
                            return FirewallStatus {
                                allowed: true,
                                detail: crate::ui::i18n::fill_template(
                                    crate::ui::i18n::tf("lan.fw.allowed_port"),
                                    &[&port_s],
                                ),
                            };
                        }
                    }
                } else if current_exe_norm.as_deref() == Some(app_norm.as_str()) {
                    return FirewallStatus {
                        allowed: true,
                        detail: crate::ui::i18n::fill_template(
                            crate::ui::i18n::tf("lan.fw.allowed_port"),
                            &[&port_s],
                        ),
                    };
                }
            }
        }
    }

    FirewallStatus {
        allowed: false,
        detail: crate::ui::i18n::tf("lan.fw.blocked").to_string(),
    }
}

/// Returns a human-readable diagnostic dump of Windows Defender Firewall status for `--check-firewall`.
///
/// Every COM step reports its `HRESULT`, so a machine that behaves differently can be diagnosed
/// from the dump alone instead of guessing which call failed.
pub fn diagnose_firewall_for_port(port: u16) -> String {
    let st = check_inbound_firewall_status_for_port(port);
    let exe = std::env::current_exe()
        .ok()
        .map(|p| normalize_fw_path(&p.to_string_lossy()))
        .unwrap_or_default();
    let mut out = format!(
        "SuperCopy Firewall Diagnostic (port={port})\n  exe: {exe}\n  allowed: {}\n  verdict: {}\n  detail: {}\n",
        st.allowed,
        if st.allowed { "allow" } else { "block" },
        st.detail
    );
    let integrity = crate::platform::security::process_integrity_rid();
    out.push_str(&format!(
        "  integrity: {}\n",
        integrity
            .map(|rid| format!(
                "{} (0x{rid:04X})",
                crate::platform::security::integrity_label_name(rid)
            ))
            .unwrap_or_else(|| "unknown".to_string())
    ));
    if crate::platform::security::is_process_low_integrity() {
        out.push_str(
            "  note: low integrity — firewall rules cannot be read reliably; copy the exe to a normal folder\n",
        );
    }
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        out.push_str(&format!("  coinit_hr: 0x{:08X}\n", hr.0 as u32));
        match CoCreateInstance::<_, INetFwPolicy2>(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) {
            Err(error) => out.push_str(&format!("  policy_error: {error}\n")),
            Ok(policy) => {
                match policy.CurrentProfileTypes() {
                    Ok(mask) => out.push_str(&format!("  active_profile_mask: {mask}\n")),
                    Err(error) => out.push_str(&format!("  active_profile_error: {error}\n")),
                }
                for (bit, label) in [(1i32, "domain"), (2i32, "private"), (4i32, "public")] {
                    if let Ok(enabled) = policy.get_FirewallEnabled(NET_FW_PROFILE_TYPE2(bit)) {
                        out.push_str(&format!(
                            "  firewall_enabled[{label}]: {}\n",
                            enabled.as_bool()
                        ));
                    }
                }
                match policy.Rules() {
                    Err(error) => out.push_str(&format!("  rules_error: {error}\n")),
                    Ok(rules) => match rules._NewEnum() {
                        Err(error) => out.push_str(&format!("  new_enum_error: {error}\n")),
                        Ok(unknown) => match unknown.cast::<IEnumVARIANT>() {
                            Err(error) => out.push_str(&format!("  enum_cast_error: {error}\n")),
                            Ok(ev) => {
                                let mut total = 0usize;
                                let mut matched = 0usize;
                                let mut batch: [VARIANT; 32] =
                                    std::array::from_fn(|_| VARIANT::default());
                                loop {
                                    let mut fetched = 0u32;
                                    let next = ev.Next(&mut batch, &mut fetched);
                                    if next.is_err() || fetched == 0 {
                                        break;
                                    }
                                    for var in &batch[..fetched as usize] {
                                        total += 1;
                                        let rule_opt = IDispatch::try_from(var)
                                            .ok()
                                            .and_then(|d| d.cast::<INetFwRule>().ok())
                                            .or_else(|| {
                                                IUnknown::try_from(var)
                                                    .ok()
                                                    .and_then(|u| u.cast::<INetFwRule>().ok())
                                            });
                                        let Some(rule) = rule_opt else {
                                            continue;
                                        };
                                        let name =
                                            rule.Name().map(|b| b.to_string()).unwrap_or_default();
                                        let app = rule
                                            .ApplicationName()
                                            .map(|b| b.to_string())
                                            .unwrap_or_default();
                                        if name.to_ascii_lowercase().contains("supercopy")
                                            || app.to_ascii_lowercase().contains("supercopy")
                                        {
                                            matched += 1;
                                            let enabled =
                                                rule.Enabled().map(|v| v.0).unwrap_or(0);
                                            let action = rule.Action().map(|v| v.0).unwrap_or(-1);
                                            let direction =
                                                rule.Direction().map(|v| v.0).unwrap_or(-1);
                                            let profiles = rule.Profiles().unwrap_or(0);
                                            let ports = rule
                                                .LocalPorts()
                                                .map(|b| b.to_string())
                                                .unwrap_or_default();
                                            out.push_str(&format!(
                                                "  [rule] name=\"{name}\" en={enabled} act={action} dir={direction} prof={profiles} ports=\"{ports}\" app=\"{app}\"\n"
                                            ));
                                        }
                                    }
                                    for slot in &mut batch[..fetched as usize] {
                                        *slot = VARIANT::default();
                                    }
                                    if (fetched as usize) < batch.len() {
                                        break;
                                    }
                                }
                                out.push_str(&format!(
                                    "  enum_total_rules: {total}, supercopy_rules: {matched}\n"
                                ));
                            }
                        },
                    },
                }
            }
        }
        if hr.is_ok() {
            CoUninitialize();
        }
    }
    out
}

/// Executed inside the UAC-elevated `SuperCopy.exe --remove-firewall` helper process.
/// Enumerates ALL Windows Defender Firewall rules via COM (`IDispatch`) and removes
/// every single rule whose Name or ApplicationName contains `"supercopy"` (including
/// duplicate `"SuperCopy LAN P2P Inbound"` entries and stale `"SuperCopy.exe"` rules).
pub fn remove_all_supercopy_firewall_rules_elevated() -> Result<usize, String> {
    let mut names_to_delete: Vec<String> = Vec::new();
    let removed = unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<usize, String> {
            let policy: INetFwPolicy2 =
                CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("INetFwPolicy2 失敗: {e}"))?;
            let rules = policy.Rules().map_err(|e| format!("Rules() 失敗: {e}"))?;

            if let Ok(unk_enum) = rules._NewEnum() {
                if let Ok(enum_var) = unk_enum.cast::<IEnumVARIANT>() {
                    let mut batch: [VARIANT; 32] = std::array::from_fn(|_| VARIANT::default());
                    loop {
                        let mut fetched: u32 = 0;
                        let next_hr = enum_var.Next(&mut batch, &mut fetched);
                        if next_hr.is_err() || fetched == 0 {
                            break;
                        }
                        for var in &batch[..fetched as usize] {
                            let rule_opt = IDispatch::try_from(var)
                                .ok()
                                .and_then(|d| d.cast::<INetFwRule>().ok())
                                .or_else(|| {
                                    IUnknown::try_from(var)
                                        .ok()
                                        .and_then(|u| u.cast::<INetFwRule>().ok())
                                });
                            let Some(rule) = rule_opt else {
                                continue;
                            };
                            let name = rule.Name().map(|b| b.to_string()).unwrap_or_default();
                            let app = rule
                                .ApplicationName()
                                .map(|b| b.to_string())
                                .unwrap_or_default();
                            if name.to_ascii_lowercase().contains("supercopy")
                                || app.to_ascii_lowercase().contains("supercopy")
                            {
                                if !name.is_empty() && !names_to_delete.contains(&name) {
                                    names_to_delete.push(name);
                                }
                            }
                        }
                        for slot in &mut batch[..fetched as usize] {
                            *slot = VARIANT::default();
                        }
                        if (fetched as usize) < batch.len() {
                            break;
                        }
                    }
                }
            }

            let mut count = 0usize;
            for name in &names_to_delete {
                let bname = BSTR::from(name.as_str());
                // Remove in a loop so duplicate rules with identical names are all purged.
                for _ in 0..64 {
                    if rules.Item(&bname).is_err() {
                        break;
                    }
                    if rules.Remove(&bname).is_ok() {
                        count += 1;
                    } else {
                        break;
                    }
                }
            }
            Ok(count)
        })();
        if hr.is_ok() {
            CoUninitialize();
        }
        res
    };

    // Belt-and-suspenders netsh cleanup for every collected rule name + canonical names.
    for extra in [
        FIREWALL_RULE_NAME,
        FIREWALL_APP_RULE_NAME,
        FIREWALL_TCP_PORT_RULE_NAME,
        FIREWALL_UDP_PORT_RULE_NAME,
        "SuperCopy.exe",
        "supercopy.exe",
    ] {
        if !names_to_delete.iter().any(|n| n.eq_ignore_ascii_case(extra)) {
            names_to_delete.push(extra.to_string());
        }
    }
    for name in &names_to_delete {
        // Values are passed as a single `argv` entry (no shell): spaces are preserved by the
        // process API, so the rule name must not contain quote characters.
        let _ = run_netsh(&setup_support::netsh_delete_rule_args(name));
    }

    removed
}

/// Parses a comma/semicolon/space separated port list (`--fix-firewall --port 53318,53319`).
/// Keeps only `1024..=65000`, preserves order and removes duplicates.
pub fn parse_port_list(raw: &str) -> Vec<u16> {
    let mut ports: Vec<u16> = Vec::new();
    for piece in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let Ok(value) = piece.trim().parse::<u32>() else {
            continue;
        };
        if (1024..=65000).contains(&value) {
            let port = value as u16;
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

/// Executed inside the UAC-elevated `SuperCopy.exe --fix-firewall [--port N[,M]]` helper process.
/// Completely purges any duplicate or stale rules (including disabled Windows auto-created
/// `SuperCopy.exe` rules for the current executable path), then uses the official Windows
/// Defender Firewall COM API and netsh to authorize inbound traffic for `SuperCopy.exe`,
/// the LAN listener range (`53318-53350`) and every supplied port outside that range
/// (e.g. the fixed WAN share-code port) across all network profiles.
pub fn apply_firewall_rules_elevated_in_process_for_ports(ports: &[u16]) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("無法取得執行檔路徑: {e}"))?
        .to_string_lossy()
        .into_owned();

    let normalized: Vec<u16> = ports.iter().map(|port| (*port).clamp(1024, 65000)).collect();
    let mut purge: Vec<String> = vec![
        FIREWALL_RULE_NAME.to_string(),
        FIREWALL_APP_RULE_NAME.to_string(),
        FIREWALL_TCP_PORT_RULE_NAME.to_string(),
        FIREWALL_UDP_PORT_RULE_NAME.to_string(),
        FIREWALL_RANGE_TCP_RULE_NAME.to_string(),
        FIREWALL_RANGE_UDP_RULE_NAME.to_string(),
    ];
    for port in &normalized {
        purge.push(format!("SuperCopy LAN P2P Port {port} (TCP)"));
        purge.push(format!("SuperCopy LAN P2P Port {port} (UDP)"));
    }

    // 1. Purge ALL stale/duplicate firewall rules with netsh. Values go through `argv`, so the
    //    spaces in rule names are preserved without quote characters.
    for rule_to_delete in &purge {
        let _ = run_netsh(&setup_support::netsh_delete_rule_args(rule_to_delete));
    }

    // Also purge any stale/disabled Windows auto-generated "SuperCopy.exe" rules for this exact
    // exe path (e.g. Enabled=False, Profile=Domain rules left behind when a Windows Security
    // Alert was dismissed).
    let _ = run_netsh(&setup_support::netsh_delete_program_rule_args(
        "SuperCopy.exe",
        &exe,
    ));

    // 2. Register the Application Inbound Rule via the COM API.
    let com_result = unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<(), String> {
            let policy: INetFwPolicy2 =
                CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("INetFwPolicy2 失敗: {e}"))?;
            let rules = policy.Rules().map_err(|e| format!("Rules() 失敗: {e}"))?;

            let rule_name = BSTR::from(FIREWALL_RULE_NAME);
            let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("INetFwRule 失敗: {e}"))?;
            let _ = rule.SetName(&rule_name);
            let _ = rule.SetDescription(&BSTR::from(
                "Allow SuperCopy LAN P2P high-speed file transfer",
            ));
            let _ = rule.SetApplicationName(&BSTR::from(exe.as_str()));
            let _ = rule.SetDirection(NET_FW_RULE_DIR_IN);
            let _ = rule.SetAction(NET_FW_ACTION_ALLOW);
            let _ = rule.SetProfiles(0x7FFF_FFFF); // NET_FW_PROFILE2_ALL
            let _ = rule.SetEnabled(VARIANT_TRUE);
            rules.Add(&rule).map_err(|e| format!("Rules::Add 失敗: {e}"))?;
            Ok(())
        })();
        if hr.is_ok() {
            CoUninitialize();
        }
        res
    };

    // 3. Register the program-agnostic port rules (these survive moving the executable).
    let port_result = add_port_range_rules_for(&normalized);

    com_result.and(port_result)
}

/// Single-port wrapper kept for the existing callers and the UAC helper.
pub fn apply_firewall_rules_elevated_in_process_for_port(port: u16) -> Result<(), String> {
    apply_firewall_rules_elevated_in_process_for_ports(&[port])
}

/// Creates the program-agnostic inbound allow rules for the LAN port range (`53318-53350`) plus
/// every supplied port that falls outside that range.
///
/// Requires elevation. Kept separate from the per-executable rule so the installer (and portable
/// users who move the exe) can grant a machine-wide allowance that is never path-bound.
pub fn add_port_range_rules_for(ports: &[u16]) -> Result<(), String> {
    let mut failed: Vec<String> = Vec::new();

    for (name, protocol) in [
        (FIREWALL_RANGE_TCP_RULE_NAME, "TCP"),
        (FIREWALL_RANGE_UDP_RULE_NAME, "UDP"),
    ] {
        let ok = run_netsh(&setup_support::netsh_add_port_rule_args(
            name,
            protocol,
            "53318-53350",
        ));
        if !ok {
            failed.push(name.to_string());
        }
    }

    let mut seen: Vec<u16> = Vec::new();
    for &port in ports {
        let port = port.clamp(1024, 65000);
        if (53318..=53350).contains(&port) || seen.contains(&port) {
            continue;
        }
        seen.push(port);
        for (protocol, suffix) in [("TCP", "(TCP)"), ("UDP", "(UDP)")] {
            let name = format!("SuperCopy LAN P2P Port {port} {suffix}");
            let ok = run_netsh(&setup_support::netsh_add_port_rule_args(
                &name,
                protocol,
                &port.to_string(),
            ));
            if !ok {
                failed.push(name);
            }
        }
    }

    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("netsh 未能建立規則: {}", failed.join(", ")))
    }
}

/// Single-port wrapper kept for the existing callers.
pub fn add_port_range_rules(port: u16) -> Result<(), String> {
    add_port_range_rules_for(&[port])
}

/// Legacy wrapper authorizing the default port (`53318`).
pub fn apply_firewall_rules_elevated_in_process() -> Result<(), String> {
    apply_firewall_rules_elevated_in_process_for_port(
        crate::net_transfer::discovery::DEFAULT_LAN_PORT,
    )
}

/// Triggers the standard Windows UAC elevation prompt (`ShellExecuteExW` with `"runas"`,
/// COM STA initialized, and parent `owner` HWND attached) to run
/// `SuperCopy.exe --fix-firewall --port <N[,M,...]>` using the official Windows Defender Firewall
/// COM API.
///
/// Returns a typed [`ElevationOutcome`] so the UI can distinguish a dismissed prompt from a
/// policy-blocked elevation instead of showing one generic failure.
pub fn request_elevated_firewall_rule_fix_blocking_for_ports(
    owner: HWND,
    ports: &[u16],
) -> ElevationOutcome {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

    let exe = match std::env::current_exe() {
        Ok(exe) => exe.to_string_lossy().into_owned(),
        Err(_) => return ElevationOutcome::Unavailable,
    };
    let verb_w = to_wide("runas");
    let file_w = to_wide(&exe);
    let port_list = if ports.is_empty() {
        crate::net_transfer::discovery::DEFAULT_LAN_PORT.to_string()
    } else {
        ports
            .iter()
            .map(|port| (*port).clamp(1024, 65000).to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let args_str = format!("--fix-firewall --port {port_list}");
    let args_w = to_wide(&args_str);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: owner,
        lpVerb: PCWSTR::from_raw(verb_w.as_ptr()),
        lpFile: PCWSTR::from_raw(file_w.as_ptr()),
        lpParameters: PCWSTR::from_raw(args_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let outcome = (|| -> ElevationOutcome {
            if ShellExecuteExW(&mut sei).is_err() {
                return ElevationSignals {
                    launched: false,
                    last_error: GetLastError().0,
                    wait_ok: false,
                    exit_code: 0,
                }
                .classify();
            }
            let h_process = sei.hProcess;
            if h_process.is_invalid() {
                return ElevationOutcome::Applied;
            }
            let wait_res = WaitForSingleObject(h_process, 20_000);
            let mut exit_code: u32 = 1;
            let _ = GetExitCodeProcess(h_process, &mut exit_code);
            let _ = CloseHandle(h_process);
            ElevationSignals {
                launched: true,
                last_error: 0,
                wait_ok: wait_res == WAIT_OBJECT_0,
                exit_code,
            }
            .classify()
        })();
        if com_hr.is_ok() {
            CoUninitialize();
        }
        outcome
    }
}

/// Single-port wrapper kept for the existing callers.
pub fn request_elevated_firewall_rule_fix_blocking_for_port(
    owner: HWND,
    port: u16,
) -> ElevationOutcome {
    request_elevated_firewall_rule_fix_blocking_for_ports(owner, &[port])
}

/// Triggers the standard Windows UAC elevation prompt for the default port (`53318`).
pub fn request_elevated_firewall_rule_fix_blocking(owner: HWND) -> ElevationOutcome {
    request_elevated_firewall_rule_fix_blocking_for_port(
        owner,
        crate::net_transfer::discovery::DEFAULT_LAN_PORT,
    )
}

/// Legacy alias kept for compatibility.
pub fn request_elevated_firewall_rule_fix() -> ElevationOutcome {
    request_elevated_firewall_rule_fix_blocking(HWND::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netsh_args_include_rule_name_and_program_path() {
        let cmd = build_netsh_firewall_args("C:\\Program Files\\SuperCopy\\SuperCopy.exe");
        assert!(cmd.contains(FIREWALL_RULE_NAME));
        assert!(cmd.contains("dir=in action=allow"));
        assert!(cmd.contains("C:\\Program Files\\SuperCopy\\SuperCopy.exe"));
    }

    #[test]
    fn port_list_parses_comma_separated_and_drops_invalid_ports() {
        assert_eq!(parse_port_list("53318, 53319,53319"), vec![53318, 53319]);
        assert_eq!(parse_port_list("53318;53319 53320"), vec![53318, 53319, 53320]);
        assert_eq!(parse_port_list("1024,65000"), vec![1024, 65000]);
        assert!(parse_port_list("80, 65535, abc").is_empty());
        assert!(parse_port_list("").is_empty());
    }

    #[test]
    fn firewall_status_query_does_not_panic() {
        let st = check_inbound_firewall_status();
        assert!(!st.detail.is_empty());
    }

    #[test]
    fn normalize_fw_path_handles_case_prefix_and_env_vars() {
        assert_eq!(
            normalize_fw_path(r"\\?\c:/Users/Mango/SuperCopy.exe"),
            r"C:\USERS\MANGO\SUPERCOPY.EXE"
        );
        if let Ok(profile) = std::env::var("USERPROFILE") {
            assert_eq!(
                normalize_fw_path(r"%USERPROFILE%\dist\SuperCopy.exe"),
                format!(r"{}\DIST\SUPERCOPY.EXE", profile.to_ascii_uppercase())
            );
        }
    }

    #[test]
    fn local_ports_match_handles_single_list_and_ranges() {
        assert!(local_ports_match("53318", 53318));
        assert!(local_ports_match("80, 53330, 443", 53330));
        assert!(local_ports_match("53318-53350", 53330));
        assert!(!local_ports_match("53318", 53330));
        assert!(!local_ports_match("*", 53318));
    }

    #[test]
    fn elevation_outcome_round_trips_through_message() {
        assert_eq!(ElevationOutcome::Applied.code(), 1);
        assert_eq!(ElevationOutcome::from_message(1, 0), ElevationOutcome::Applied);
        assert_eq!(ElevationOutcome::from_message(2, 0), ElevationOutcome::Cancelled);
        assert_eq!(ElevationOutcome::from_message(3, 0), ElevationOutcome::Unavailable);
        assert_eq!(ElevationOutcome::from_message(4, 5), ElevationOutcome::Failed(5));
        assert!(!ElevationOutcome::Cancelled.failure_hint().is_empty());
        assert!(ElevationOutcome::Applied.failure_hint().is_empty());
    }

    #[test]
    fn elevation_signals_classify_each_branch() {
        // The user dismissed the UAC prompt.
        assert_eq!(
            ElevationSignals {
                launched: false,
                last_error: ERROR_CANCELLED.0,
                wait_ok: false,
                exit_code: 0,
            }
            .classify(),
            ElevationOutcome::Cancelled
        );
        // Elevation could not start at all (policy / no admin account).
        assert_eq!(
            ElevationSignals {
                launched: false,
                last_error: 5,
                wait_ok: false,
                exit_code: 0,
            }
            .classify(),
            ElevationOutcome::Unavailable
        );
        // The helper started but never finished within the wait budget.
        assert_eq!(
            ElevationSignals {
                launched: true,
                last_error: 0,
                wait_ok: false,
                exit_code: 1,
            }
            .classify(),
            ElevationOutcome::Failed(1460)
        );
        // Success and a reported failure code.
        assert_eq!(
            ElevationSignals {
                launched: true,
                last_error: 0,
                wait_ok: true,
                exit_code: 0,
            }
            .classify(),
            ElevationOutcome::Applied
        );
        assert_eq!(
            ElevationSignals {
                launched: true,
                last_error: 0,
                wait_ok: true,
                exit_code: 7,
            }
            .classify(),
            ElevationOutcome::Failed(7)
        );
    }
}
