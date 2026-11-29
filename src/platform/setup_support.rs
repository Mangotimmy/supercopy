//! UI-free helpers shared by `SuperCopySetup.exe`, the elevated firewall helpers, and the
//! self-check: installation-failure classification, directory probing, uninstaller identity,
//! and Windows Firewall `netsh` argument assembly.
//!
//! Keeping these here (instead of inside the `setup` binary) makes them unit-testable and lets
//! the main executable reuse the same `netsh` quoting rules.

use std::io::{Error, ErrorKind};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};

/// Roots that every standard user needs administrator rights for.
const PROTECTED_ROOTS: &[&str] = &[
    r"C:\PROGRAM FILES",
    r"C:\PROGRAM FILES (X86)",
    r"C:\PROGRAMDATA",
    r"C:\WINDOWS",
];

/// Outcome of inspecting an installation directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirState {
    /// The directory (and its parent) do not exist yet.
    Missing,
    /// The current user can create, write, and delete files in the directory.
    Writable,
    /// The directory is visible, but the current user may not write to it (ACL denial).
    Denied { code: u32 },
    /// The directory exists yet cannot be inspected: queued for deletion, locked, or a file
    /// occupies the path.
    Inaccessible { code: u32 },
}

/// Classified installation failure.
///
/// Only [`InstallFailure::ProtectedLocation`] justifies offering a UAC relaunch; every other
/// variant means elevation would not help and the user needs the real cause instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallFailure {
    /// The target lives under a root that always needs administrator rights.
    ProtectedLocation { path: PathBuf, code: u32 },
    /// A user-writable location refused the write: an ACL problem, not an elevation problem.
    UserLocationDenied { path: PathBuf, code: u32 },
    /// The path is locked, queued for deletion, or temporarily unavailable.
    TransientLock { path: PathBuf, code: u32 },
    /// Anything else; the raw code is preserved for the log.
    Other { path: PathBuf, code: u32 },
}

impl InstallFailure {
    /// Raw Win32 error code that produced the failure (`0` when the OS did not report one).
    pub fn code(&self) -> u32 {
        match self {
            Self::ProtectedLocation { code, .. }
            | Self::UserLocationDenied { code, .. }
            | Self::TransientLock { code, .. }
            | Self::Other { code, .. } => *code,
        }
    }

    /// Path that failed.
    pub fn path(&self) -> &Path {
        match self {
            Self::ProtectedLocation { path, .. }
            | Self::UserLocationDenied { path, .. }
            | Self::TransientLock { path, .. }
            | Self::Other { path, .. } => path,
        }
    }

    /// Stable machine-readable kind for log lines and tests.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ProtectedLocation { .. } => "protected_location",
            Self::UserLocationDenied { .. } => "user_location_denied",
            Self::TransientLock { .. } => "transient_lock",
            Self::Other { .. } => "other",
        }
    }

    /// Whether a UAC relaunch could plausibly fix this failure.
    pub fn is_uac_appropriate(&self) -> bool {
        matches!(self, Self::ProtectedLocation { .. })
    }

    /// One technical line for the installer log.
    pub fn summary(&self) -> String {
        format!(
            "{} path=\"{}\" win32={}",
            self.kind(),
            self.path().display(),
            self.code()
        )
    }
}

/// Normalizes a path for prefix comparison: expands `%VAR%`, strips `\\?\`, unifies separators,
/// uppercases, and drops a trailing separator.
fn normalize_for_compare(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut expanded = String::with_capacity(raw.len());
    let mut rest: &str = &raw;
    while let Some(start) = rest.find('%') {
        expanded.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if var.is_empty() {
                expanded.push('%');
            } else if let Ok(value) = std::env::var(var) {
                expanded.push_str(&value);
            } else {
                expanded.push('%');
                expanded.push_str(var);
                expanded.push('%');
            }
            rest = &after[end + 1..];
        } else {
            expanded.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    expanded.push_str(rest);
    let stripped = expanded.strip_prefix(r"\\?\").unwrap_or(&expanded);
    stripped
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_uppercase()
}

/// Returns `true` when `path` sits under a root that always requires administrator rights.
pub fn is_protected_path(path: &Path) -> bool {
    let normalized = normalize_for_compare(path);
    PROTECTED_ROOTS.iter().any(|root| {
        normalized == *root
            || normalized
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('\\'))
    })
}

/// Reads the Win32 file attributes of `path`; `None` when the path is absent or unreadable.
///
/// A directory queued for deletion (`STATUS_DELETE_PENDING`) reports "not found"/"denied" here
/// even though `metadata` may still see it — that difference is what separates a transient lock
/// from a plain ACL denial.
pub fn file_attributes(path: &Path) -> Option<u32> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let attributes = unsafe { GetFileAttributesW(PCWSTR::from_raw(wide.as_ptr())) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        None
    } else {
        Some(attributes)
    }
}

/// Creates and removes a probe file to prove the directory is genuinely writable.
pub fn probe_writable(dir: &Path) -> Result<(), Error> {
    let probe = dir.join(format!(".supercopy_write_probe_{}", std::process::id()));
    std::fs::write(&probe, b"ok")?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Reports whether `dir` is missing, writable, denied, or currently inaccessible.
pub fn dir_state(dir: &Path) -> DirState {
    match std::fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => match probe_writable(dir) {
            Ok(()) => DirState::Writable,
            Err(error) => {
                let code = error.raw_os_error().unwrap_or(0) as u32;
                if file_attributes(dir).is_some() {
                    DirState::Denied { code }
                } else {
                    DirState::Inaccessible { code }
                }
            }
        },
        Ok(_) => DirState::Inaccessible { code: 267 }, // ERROR_DIRECTORY: a file occupies the path
        Err(error) => match error.kind() {
            ErrorKind::NotFound => DirState::Missing,
            _ => DirState::Inaccessible {
                code: error.raw_os_error().unwrap_or(0) as u32,
            },
        },
    }
}

/// Classifies an installation error against the target path and the requested install root.
pub fn classify_dir_failure(error: &Error, target: &Path, install_root: &Path) -> InstallFailure {
    let code = error.raw_os_error().unwrap_or(0) as u32;
    let path = target.to_path_buf();
    if is_protected_path(install_root) {
        return InstallFailure::ProtectedLocation { path, code };
    }
    match code {
        // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION / ERROR_DIR_NOT_EMPTY
        32 | 33 | 267 => InstallFailure::TransientLock { path, code },
        // ERROR_ACCESS_DENIED: a readable directory means the ACL said no; an unreadable one is
        // usually queued for deletion or held open, which resolves on its own.
        5 => {
            if file_attributes(target).is_some() {
                InstallFailure::UserLocationDenied { path, code }
            } else {
                InstallFailure::TransientLock { path, code }
            }
        }
        _ => InstallFailure::Other { path, code },
    }
}

/// Returns `true` when the executable file name marks a copied uninstaller
/// (`SuperCopyUninstall.exe`, `supercopy-uninstall.exe`, `Uninst.exe`, …).
pub fn uninstaller_name_matches(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or(lower.as_str());
    stem.contains("uninstall") || stem.starts_with("uninst")
}

/// Formats one `netsh` argument pair.
///
/// SuperCopy always passes arguments through `Command::args` — an `argv` array, not a shell — so
/// spaces in values are preserved by the process API and quote characters must **not** be added.
/// `netsh` would treat an embedded quote as part of the rule name and reject the command.
pub fn netsh_arg(key: &str, value: &str) -> String {
    format!("{key}={value}")
}

/// Arguments after `netsh.exe` that delete every rule with the given display name.
pub fn netsh_delete_rule_args(name: &str) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "delete".into(),
        "rule".into(),
        netsh_arg("name", name),
    ]
}

/// Arguments after `netsh.exe` that delete a program-scoped rule with the given name.
pub fn netsh_delete_program_rule_args(name: &str, program: &str) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "delete".into(),
        "rule".into(),
        netsh_arg("name", name),
        netsh_arg("program", program),
    ]
}

/// Arguments after `netsh.exe` that add an inbound allow rule for one executable.
pub fn netsh_add_program_rule_args(name: &str, program: &str) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        netsh_arg("name", name),
        "dir=in".into(),
        "action=allow".into(),
        netsh_arg("program", program),
        "enable=yes".into(),
        "profile=private,domain,public".into(),
    ]
}

/// Arguments after `netsh.exe` that add an inbound allow rule for a port range.
pub fn netsh_add_port_rule_args(name: &str, protocol: &str, ports: &str) -> Vec<String> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        "add".into(),
        "rule".into(),
        netsh_arg("name", name),
        "dir=in".into(),
        "action=allow".into(),
        format!("protocol={protocol}"),
        netsh_arg("localport", ports),
        "enable=yes".into(),
        "profile=private,domain,public".into(),
    ]
}

/// Smart installation status computed by [`detect_existing_installation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallStatus {
    /// No existing SuperCopy installation found at the target directory.
    Fresh,
    /// An older version is installed; installing will upgrade it.
    Upgrade { installed_version: String },
    /// The exact same version is already installed and all required files are present.
    UpToDate { installed_version: String },
    /// Same or existing version is installed, but one or more required files are missing.
    Repair {
        installed_version: String,
        missing_files: Vec<String>,
    },
    /// A newer version is already installed; installing will downgrade it.
    Downgrade { installed_version: String },
}

/// Compares dotted semantic version strings (e.g. `"1.0.12"` vs `"1.0.9"`).
pub fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| -> Vec<u32> {
        s.trim()
            .trim_start_matches('v')
            .split('.')
            .map(|part| {
                part.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u32>()
                    .unwrap_or(0)
            })
            .collect()
    };
    let va = parse(a);
    let vb = parse(b);
    let max_len = va.len().max(vb.len());
    for i in 0..max_len {
        let pa = va.get(i).copied().unwrap_or(0);
        let pb = vb.get(i).copied().unwrap_or(0);
        match pa.cmp(&pb) {
            std::cmp::Ordering::Equal => continue,
            ord => return ord,
        }
    }
    std::cmp::Ordering::Equal
}

/// Reads `DisplayVersion` from Windows Uninstall registry for SuperCopy (HKCU then HKLM).
pub fn read_installed_version_from_registry() -> Option<String> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_SZ, REG_VALUE_TYPE,
    };
    let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SuperCopy"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name: Vec<u16> = "DisplayVersion"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut hkey = HKEY::default();
        let open_ok = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR::from_raw(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_ok()
        };
        if !open_ok {
            continue;
        }
        let mut buf = [0u16; 128];
        let mut cb = (buf.len() * 2) as u32;
        let mut kind = REG_VALUE_TYPE::default();
        let q_ok = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR::from_raw(val_name.as_ptr()),
                None,
                Some(&mut kind),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut cb),
            )
            .is_ok()
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if q_ok && kind == REG_SZ && cb >= 2 {
            let len = (cb as usize / 2).min(buf.len());
            let s = String::from_utf16_lossy(&buf[..len])
                .trim_end_matches('\0')
                .trim()
                .to_owned();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// Inspects `install_dir` and `installed_version_override` (if `None`, reads Windows Uninstall
/// registry) against `incoming_version` and `required_files` to determine Fresh / Upgrade /
/// UpToDate / Repair / Downgrade status.
pub fn detect_existing_installation(
    install_dir: &Path,
    incoming_version: &str,
    required_files: &[&str],
    installed_version_override: Option<&str>,
) -> InstallStatus {
    let missing: Vec<String> = required_files
        .iter()
        .filter(|f| !install_dir.join(f).is_file())
        .map(|f| (*f).to_owned())
        .collect();
    let any_present = required_files.len() > missing.len();
    let reg_ver = installed_version_override
        .map(str::to_owned)
        .or_else(read_installed_version_from_registry);

    let Some(installed_ver) = reg_ver else {
        if any_present && !missing.is_empty() {
            return InstallStatus::Repair {
                installed_version: String::new(),
                missing_files: missing,
            };
        }
        if any_present {
            return InstallStatus::Upgrade {
                installed_version: "unknown".to_owned(),
            };
        }
        return InstallStatus::Fresh;
    };

    if !any_present {
        // Registry exists (e.g. different folder or manually deleted): treat as Fresh unless dir has partial files.
        return InstallStatus::Fresh;
    }

    match compare_semver(incoming_version, &installed_ver) {
        std::cmp::Ordering::Greater => InstallStatus::Upgrade {
            installed_version: installed_ver,
        },
        std::cmp::Ordering::Less => InstallStatus::Downgrade {
            installed_version: installed_ver,
        },
        std::cmp::Ordering::Equal => {
            if !missing.is_empty() {
                InstallStatus::Repair {
                    installed_version: installed_ver,
                    missing_files: missing,
                }
            } else {
                InstallStatus::UpToDate {
                    installed_version: installed_ver,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        // The workspace can be low-integrity-labelled (sandboxed builds), which denies `%TEMP%`;
        // a directory under `target/` is always writable by the test process.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-temp");
        let dir = root.join(format!("setup-support-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn uninstaller_names_are_recognised() {
        assert!(uninstaller_name_matches("SuperCopyUninstall.exe"));
        assert!(uninstaller_name_matches("supercopy-uninstall.exe"));
        assert!(uninstaller_name_matches("Uninst.exe"));
        assert!(!uninstaller_name_matches("SuperCopy.exe"));
        assert!(!uninstaller_name_matches("SuperCopySetup.exe"));
    }

    #[test]
    fn protected_paths_are_recognised() {
        assert!(is_protected_path(Path::new(r"C:\Program Files\SuperCopy")));
        assert!(is_protected_path(Path::new(r"C:\ProgramData\SuperCopy")));
        assert!(is_protected_path(Path::new(r"C:\Windows\System32\x")));
        assert!(!is_protected_path(Path::new(
            r"C:\Users\mangoau\AppData\Local\Programs\SuperCopy"
        )));
        // A sibling whose name merely starts with a protected root is not protected.
        assert!(!is_protected_path(Path::new(r"C:\ProgramDataExtra\x")));
    }

    #[test]
    fn user_denial_is_not_treated_as_protected() {
        let dir = temp_dir("classify-denied");
        let quiet = Error::from_raw_os_error(5);
        let failure = classify_dir_failure(&quiet, &dir, &dir);
        assert_eq!(
            failure,
            InstallFailure::UserLocationDenied {
                path: dir.clone(),
                code: 5
            }
        );
        assert!(!failure.is_uac_appropriate());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn protected_failure_suggests_uac() {
        let target = PathBuf::from(r"C:\Program Files\SuperCopy");
        let quiet = Error::from_raw_os_error(5);
        let failure = classify_dir_failure(&quiet, &target, &target);
        assert!(failure.is_uac_appropriate());
        assert_eq!(failure.kind(), "protected_location");
    }

    #[test]
    fn sharing_violation_is_transient() {
        let dir = temp_dir("classify-sharing");
        let busy = Error::from_raw_os_error(32);
        let failure = classify_dir_failure(&busy, &dir, &dir);
        assert_eq!(failure.kind(), "transient_lock");
        assert!(!failure.is_uac_appropriate());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dir_state_reports_missing_and_writable() {
        let dir = temp_dir("dir-state");
        assert_eq!(dir_state(&dir), DirState::Writable);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(dir_state(&dir), DirState::Missing);
    }

    #[test]
    fn netsh_names_with_spaces_are_passed_unquoted() {
        let args = netsh_delete_rule_args("SuperCopy LAN P2P Ports 53318-53350 (TCP)");
        assert_eq!(args[0], "advfirewall");
        assert_eq!(args[2], "delete");
        // One argv element, spaces preserved, no quote characters (netsh rejects embedded quotes).
        assert_eq!(args[4], "name=SuperCopy LAN P2P Ports 53318-53350 (TCP)");
        assert_eq!(netsh_arg("name", "SuperCopy"), "name=SuperCopy");
    }

    #[test]
    fn netsh_port_rule_args_cover_protocol_and_range() {
        let args = netsh_add_port_rule_args("Range TCP", "TCP", "53318-53350");
        assert!(args.contains(&"protocol=TCP".to_string()));
        assert!(args.contains(&"localport=53318-53350".to_string()));
        assert!(args.contains(&"dir=in".to_string()));
        assert!(args.contains(&"action=allow".to_string()));
        assert!(args.contains(&"name=Range TCP".to_string()));
    }

    #[test]
    fn netsh_program_rule_args_keep_spaced_paths_intact() {
        let args = netsh_add_program_rule_args(
            "SuperCopy LAN P2P Inbound",
            r"C:\Program Files\SuperCopy\SuperCopy.exe",
        );
        assert!(args.contains(&r"program=C:\Program Files\SuperCopy\SuperCopy.exe".to_string()));
    }

    #[test]
    fn smart_installer_detects_fresh_upgrade_uptodate_repair_and_downgrade() {
        assert_eq!(compare_semver("1.0.12", "1.0.9"), std::cmp::Ordering::Greater);
        assert_eq!(compare_semver("1.0.12", "1.0.12"), std::cmp::Ordering::Equal);
        assert_eq!(compare_semver("1.0.11", "1.0.12"), std::cmp::Ordering::Less);

        let dir = temp_dir("smart-install");
        let req = ["SuperCopy.exe", "SuperCopyUninstall.exe"];
        assert_eq!(
            detect_existing_installation(&dir, "1.0.12", &req, Some("1.0.12")),
            InstallStatus::Fresh
        );
        std::fs::write(dir.join("SuperCopy.exe"), b"exe").unwrap();
        assert_eq!(
            detect_existing_installation(&dir, "1.0.12", &req, Some("1.0.12")),
            InstallStatus::Repair {
                installed_version: "1.0.12".to_owned(),
                missing_files: vec!["SuperCopyUninstall.exe".to_owned()],
            }
        );
        std::fs::write(dir.join("SuperCopyUninstall.exe"), b"uninst").unwrap();
        assert_eq!(
            detect_existing_installation(&dir, "1.0.12", &req, Some("1.0.12")),
            InstallStatus::UpToDate {
                installed_version: "1.0.12".to_owned(),
            }
        );
        assert_eq!(
            detect_existing_installation(&dir, "1.0.13", &req, Some("1.0.12")),
            InstallStatus::Upgrade {
                installed_version: "1.0.12".to_owned(),
            }
        );
        assert_eq!(
            detect_existing_installation(&dir, "1.0.11", &req, Some("1.0.12")),
            InstallStatus::Downgrade {
                installed_version: "1.0.12".to_owned(),
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
