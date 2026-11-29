//! Portable mode & Windows 11 modern context menu (`IExplorerCommand` sparse MSIX) (Feature #20).
//!
//! - **Portable mode**: activates automatically when `portable.flag` (or `SuperCopy.portable`)
//!   exists beside `SuperCopy.exe`, or when `--portable` is passed on the command line. Redirects
//!   configuration, jobs, logs, and history into `<exe_dir>\SuperCopyData\`.
//! - **Windows 11 modern context menu**: generates a ready-to-register sparse MSIX
//!   `AppxManifest.xml` declaring the `desktop4:FileExplorerContextMenus` + `IExplorerCommand`
//!   COM CLSID so SuperCopy can appear directly on the top-level Windows 11 Explorer menu.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static PORTABLE_CLI_OVERRIDE: AtomicBool = AtomicBool::new(false);

/// Fixed COM CLSID for SuperCopy's `IExplorerCommand` Windows 11 shell extension.
pub const EXPLORER_COMMAND_CLSID: &str = "{A7C9E412-5B3F-4E91-9A28-4D1F8C302B11}";

/// Marker filename placed next to `SuperCopy.exe` to enable portable mode automatically.
pub const PORTABLE_MARKER_FILE: &str = "portable.flag";

/// Enables portable mode for the current process (called when `--portable` is parsed).
pub fn set_portable_mode_override(enabled: bool) {
    PORTABLE_CLI_OVERRIDE.store(enabled, Ordering::SeqCst);
}

/// Returns `true` if portable mode is active via `--portable` or a marker file next to the exe.
pub fn is_portable_mode() -> bool {
    if PORTABLE_CLI_OVERRIDE.load(Ordering::SeqCst) {
        return true;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return is_portable_dir(dir);
        }
    }
    false
}

/// Checks whether `exe_dir` contains a portable mode marker file.
pub fn is_portable_dir(exe_dir: &Path) -> bool {
    exe_dir.join(PORTABLE_MARKER_FILE).exists() || exe_dir.join("SuperCopy.portable").exists()
}

/// Resolves the application data directory:
/// - In portable mode: `<exe_dir>\SuperCopyData`
/// - Otherwise: `%APPDATA%\SuperCopy` (falling back to `.`)
pub fn resolve_data_dir() -> PathBuf {
    if is_portable_mode() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("SuperCopyData");
            }
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("SuperCopy");
        }
    }
    PathBuf::from("SuperCopyData")
}

/// Enables portable mode in `exe_dir` by creating `portable.flag` and `SuperCopyData\`.
pub fn enable_portable_mode(exe_dir: &Path) -> Result<PathBuf, String> {
    let flag = exe_dir.join(PORTABLE_MARKER_FILE);
    fs::write(&flag, "SuperCopy Portable Mode\n")
        .map_err(|e| format!("create {}: {e}", flag.display()))?;
    let data_dir = exe_dir.join("SuperCopyData");
    fs::create_dir_all(&data_dir)
        .map_err(|e| format!("create {}: {e}", data_dir.display()))?;
    Ok(data_dir)
}

/// Disables portable mode in `exe_dir` by removing the marker file (leaves data intact).
pub fn disable_portable_mode(exe_dir: &Path) -> Result<(), String> {
    for name in [PORTABLE_MARKER_FILE, "SuperCopy.portable"] {
        let p = exe_dir.join(name);
        if p.exists() {
            fs::remove_file(&p).map_err(|e| format!("remove {}: {e}", p.display()))?;
        }
    }
    Ok(())
}

/// Configuration for generating a Windows 11 sparse MSIX `AppxManifest.xml` for `IExplorerCommand`.
#[derive(Debug, Clone)]
pub struct Win11ContextMenuConfig {
    pub package_name: String,
    pub publisher: String,
    pub version: String,
    pub display_name: String,
    pub exe_name: String,
    pub shell_ext_dll: String,
}

impl Default for Win11ContextMenuConfig {
    fn default() -> Self {
        Self {
            package_name: "SuperCopy.ShellMenu".to_string(),
            publisher: "CN=SuperCopy".to_string(),
            version: concat!(env!("CARGO_PKG_VERSION"), ".0").to_string(),
            display_name: "SuperCopy".to_string(),
            exe_name: "SuperCopy.exe".to_string(),
            shell_ext_dll: "SuperCopyShellExt.dll".to_string(),
        }
    }
}

/// Generates a Windows 11 sparse MSIX `AppxManifest.xml` declaring `desktop4:FileExplorerContextMenus`
/// and `com:Class` for `IExplorerCommand` (`EXPLORER_COMMAND_CLSID`).
pub fn generate_sparse_appx_manifest(cfg: &Win11ContextMenuConfig) -> String {
    let clsid_bare = EXPLORER_COMMAND_CLSID.trim_matches(['{', '}']);
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<Package
  xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
  xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
  xmlns:uap10="http://schemas.microsoft.com/appx/manifest/uap/windows10/10"
  xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
  xmlns:desktop4="http://schemas.microsoft.com/appx/manifest/desktop/windows10/4"
  xmlns:desktop5="http://schemas.microsoft.com/appx/manifest/desktop/windows10/5"
  xmlns:com="http://schemas.microsoft.com/appx/manifest/com/windows10"
  IgnorableNamespaces="uap uap10 rescap desktop4 desktop5 com">
  <Identity Name="{pkg}" Publisher="{pub}" Version="{ver}" ProcessorArchitecture="x64" />
  <Properties>
    <DisplayName>{disp}</DisplayName>
    <PublisherDisplayName>{disp}</PublisherDisplayName>
    <uap10:AllowExternalContent>true</uap10:AllowExternalContent>
  </Properties>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.22000.0" MaxVersionTested="10.0.26100.0" />
  </Dependencies>
  <Applications>
    <Application Id="SuperCopyApp" Executable="{exe}" uap10:TrustLevel="mediumIL" uap10:RuntimeBehavior="win32App">
      <uap:VisualElements DisplayName="{disp}" Description="SuperCopy High-Performance File Copier" BackgroundColor="transparent" />
      <Extensions>
        <desktop4:Extension Category="windows.fileExplorerContextMenus">
          <desktop4:FileExplorerContextMenus>
            <desktop5:ItemType Type="*">
              <desktop5:Verb Id="SuperCopyVerb" Clsid="{clsid}" />
            </desktop5:ItemType>
            <desktop5:ItemType Type="Directory">
              <desktop5:Verb Id="SuperCopyDirVerb" Clsid="{clsid}" />
            </desktop5:ItemType>
          </desktop4:FileExplorerContextMenus>
        </desktop4:Extension>
        <com:Extension Category="windows.comServer">
          <com:ComServer>
            <com:SurrogateServer DisplayName="SuperCopy ExplorerCommand">
              <com:Class Id="{clsid}" Path="{dll}" ThreadingModel="STA" />
            </com:SurrogateServer>
          </com:ComServer>
        </com:Extension>
      </Extensions>
    </Application>
  </Applications>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
  </Capabilities>
</Package>
"#,
        pkg = cfg.package_name,
        pub = cfg.publisher,
        ver = cfg.version,
        disp = cfg.display_name,
        exe = cfg.exe_name,
        dll = cfg.shell_ext_dll,
        clsid = clsid_bare,
    )
}

/// Writes the Windows 11 sparse package manifest to `output_path`.
pub fn write_sparse_appx_manifest(
    output_path: &Path,
    cfg: &Win11ContextMenuConfig,
) -> Result<(), String> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(output_path, generate_sparse_appx_manifest(cfg))
        .map_err(|e| format!("write AppxManifest.xml: {e}"))
}
