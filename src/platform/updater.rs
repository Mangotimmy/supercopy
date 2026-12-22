//! Update check / download — port of `src/core/Updater.h` (DESIGN.md section 13).
//!
//! ## Update source policy
//!
//! The product path for an activated machine is the **licence-gated** route
//! `GET {licence_server}/v1/update/check` (implemented in the server crate): the server checks the
//! licence/seat entitlement and only then reveals a release URL together with its SHA-256. The app
//! downloads that asset, verifies the hash and performs a self-replace after exit.
//!
//! A free install (no verified online licence) keeps the **public release feed**
//! (`updateFeedUrl`) for check-and-notify only: that feed publishes no hash, so the client never
//! auto-installs from it and points the user at the release page instead.
//!
//! The network is never touched at startup unless `checkForUpdates` is on (see
//! [`should_check_for_updates_at_startup`]); the silent startup check only notifies, while download
//! and install require an explicit manual check.
//!
//! The C++ implementation uses WinHTTP + BCrypt CNG directly. The fixed dependency feature set of
//! this port does not enable `Win32_Networking_WinHttp` or `Win32_Security_Cryptography`, so the
//! implementation loads `winhttp.dll` through `Win32_System_LibraryLoader` (already enabled) and
//! computes SHA-256 locally. The public API below is unaffected: HTTP handles are opaque.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::BOOL;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

/// Running application version (automatically synced with `Cargo.toml`).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const TIMEOUT_MS: i32 = 3000;
const TOTAL_DEADLINE_MS: u64 = 15000;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 128 * 1024 * 1024;

/// Cooperative cancellation for background update work (port of `struct UpdaterCancel`).
///
/// `request` stores an opaque `HINTERNET` (as `usize`) so the owner can close it from another
/// thread; `usize` keeps this type `Send + Sync` without exposing the WinHTTP binding.
#[derive(Debug, Default)]
pub struct UpdaterCancel {
    /// Set by the owner to stop the HTTP loop.
    pub stop: AtomicBool,
    /// Published `HINTERNET` request handle (`0` = none).
    pub request: AtomicUsize,
}

impl UpdaterCancel {
    /// Creates a cancel token with no request in flight.
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the HTTP loop to stop.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// True when cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Publishes the current `HINTERNET` so another thread can close it.
    pub fn publish_request(&self, request: usize) {
        self.request.store(request, Ordering::SeqCst);
    }

    /// Clears the published request handle.
    pub fn clear_request(&self) {
        self.request.store(0, Ordering::SeqCst);
    }

    /// Reads the published request handle (`0` = none).
    pub fn request(&self) -> usize {
        self.request.load(Ordering::SeqCst)
    }
}

/// Which feed produced an [`UpdateInfo`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UpdateOrigin {
    /// The public GitHub-style release feed (`updateFeedUrl`): version check + notify only; it does
    /// not publish hashes, so the client never auto-installs from it.
    #[default]
    PublicFeed,
    /// The licence-gated `GET {licence_server}/v1/update/check` route: returns an entitled offer
    /// with the asset URL and its SHA-256, which is what makes a verified self-replace possible.
    LicenceServer,
}

impl UpdateOrigin {
    /// Display label used by the update messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PublicFeed => "public release feed",
            Self::LicenceServer => "licence server",
        }
    }
}

/// Result of a successful update check (port of `struct UpdateInfo`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateInfo {
    /// A complete check was performed.
    pub checked: bool,
    /// The latest version is newer than the running one.
    pub available: bool,
    /// Latest tag with the version prefix stripped.
    pub latest_version: String,
    /// Human-facing release page.
    pub release_url: String,
    /// Preferred Windows x64 asset name.
    pub asset_name: String,
    /// Asset download URL.
    pub asset_url: String,
    /// SHA-256 (hex) the publisher states for the asset; empty when the source has none.
    pub sha256: String,
    /// Asset size in bytes (`0` when unknown).
    pub size: u64,
    /// Release-notes URL (`0`/empty when the source has none).
    pub notes_url: String,
    /// Oldest version the publisher still supports (informational).
    pub min_version: String,
    /// Which feed produced this result.
    pub origin: UpdateOrigin,
}

impl UpdateInfo {
    /// True when the offer can be downloaded **and verified** by this client: it needs both an
    /// asset URL and a well-formed SHA-256. The public release feed never qualifies (no hashes),
    /// the licence-gated route normally does.
    pub fn is_installable(&self) -> bool {
        !self.asset_url.trim().is_empty() && is_valid_sha256_hex(&self.sha256)
    }
}

/// True when `value` is a 64-character ASCII-hex SHA-256 digest (case-insensitive).
pub fn is_valid_sha256_hex(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Chooses where an update check should go.
///
/// The licence-gated `/v1/update/check` route is the product path for a machine with a verified
/// online licence (it enforces entitlement and supplies the asset hash). Without an online licence
/// the public feed is used for check-and-notify only; when neither is configured there is nothing
/// to check. Startup checks additionally require the `checkForUpdates` setting (see
/// [`should_check_for_updates_at_startup`]).
pub fn choose_update_origin(
    has_online_licence: bool,
    licence_server_base_url: &str,
    public_feed_url: &str,
) -> Option<UpdateOrigin> {
    if has_online_licence && !licence_server_base_url.trim().is_empty() {
        return Some(UpdateOrigin::LicenceServer);
    }
    if !public_feed_url.trim().is_empty() {
        return Some(UpdateOrigin::PublicFeed);
    }
    None
}

/// True when the silent startup update check may run.
///
/// The app never touches the network at startup unless `checkForUpdates` is on, a source is
/// configured, and this is not the `--selftest` harness.
pub fn should_check_for_updates_at_startup(
    check_for_updates: bool,
    has_update_source: bool,
    self_test: bool,
) -> bool {
    check_for_updates && has_update_source && !self_test
}

/// Parsed GitHub "latest" release payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseAsset {
    /// Release tag (e.g. `v1.2.3`).
    pub tag: String,
    /// Preferred asset file name.
    pub asset_name: String,
    /// Asset download URL.
    pub asset_url: String,
    /// Human-facing release page (`html_url`), empty when absent.
    pub release_url: String,
}

/// Update checker/downloader (port of `class Updater`). All functions are UI-free and may run on a
/// background thread; network failures are reported as errors and are safe to ignore.
pub struct Updater;

impl Updater {
    /// Running version.
    pub fn get_current_version() -> &'static str {
        env!("SUPERCOPY_VERSION")
    }

    /// Strips a leading `v`/`V` (and any `refs/tags/` prefix) from a release tag.
    ///
    /// Port of `Updater::VersionFromTag`.
    pub fn version_from_tag(tag: &str) -> String {
        let mut t = tag.trim();
        if let Some(stripped) = t.strip_prefix("refs/tags/") {
            t = stripped;
        }
        if t.starts_with('v') || t.starts_with('V') {
            t = &t[1..];
        }
        t.to_owned()
    }

    /// Parses the GitHub Releases "latest" JSON for the tag and preferred Windows x64 asset.
    ///
    /// Port of `Updater::ParseLatestReleaseJson`.
    pub fn parse_latest_release_json(json: &str) -> Option<ReleaseAsset> {
        let tag = find_json_string(json, "tag_name", 0)?;

        let assets_pos = json.find("\"assets\"")?;
        let open_bracket = json[assets_pos..].find('[')? + assets_pos;

        let mut best_name = String::new();
        let mut best_url = String::new();

        // Architecture-aware matching: prefer the exact SuperCopy main binary for this CPU arch
        // and exclude installers, keygen, uninstaller, and CLI binaries.
        let arch_tag = match std::env::consts::ARCH {
            "x86" => "win-x86",
            "aarch64" => "win-arm64",
            _ => "win-x64",
        };
        let is_excluded = |lower: &str| {
            lower.contains("keygen")
                || lower.contains("setup")
                || lower.contains("uninstaller")
                || lower.contains("cli")
                || lower.contains("innosetup")
        };

        let mut fallback_name = String::new();
        let mut fallback_url = String::new();
        let mut pos = open_bracket + 1;
        while pos < json.len() {
            let Some(open_brace_rel) = json[pos..].find('{') else {
                break;
            };
            let open_brace = pos + open_brace_rel;
            let Some(close_brace) = find_matching_brace(json, open_brace) else {
                break;
            };
            let obj = &json[open_brace..=close_brace];

            if let (Some(name), Some(url)) = (
                find_json_string(obj, "name", 0),
                find_json_string(obj, "browser_download_url", 0),
            ) {
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".exe") && lower.contains("supercopy") && !is_excluded(&lower) {
                    if lower.contains(arch_tag) {
                        best_name = name;
                        best_url = url;
                        break;
                    }
                    if fallback_url.is_empty() {
                        fallback_name = name;
                        fallback_url = url;
                    }
                }
            }
            pos = close_brace + 1;
        }
        if best_url.is_empty() && !fallback_url.is_empty() {
            best_name = fallback_name;
            best_url = fallback_url;
        }

        // Pass 2 (fallback): look for any .exe asset
        if best_url.is_empty() {
            pos = open_bracket + 1;
            while pos < json.len() {
                let Some(open_brace_rel) = json[pos..].find('{') else {
                    break;
                };
                let open_brace = pos + open_brace_rel;
                let Some(close_brace) = find_matching_brace(json, open_brace) else {
                    break;
                };
                let obj = &json[open_brace..=close_brace];

                if let (Some(name), Some(url)) = (
                    find_json_string(obj, "name", 0),
                    find_json_string(obj, "browser_download_url", 0),
                ) {
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with(".exe") {
                        best_name = name;
                        best_url = url;
                        break;
                    }
                }
                pos = close_brace + 1;
            }
        }

        if best_name.is_empty() || best_url.is_empty() {
            return None;
        }

        Some(ReleaseAsset {
            tag,
            asset_name: best_name,
            asset_url: best_url,
            release_url: find_json_string(json, "html_url", 0).unwrap_or_default(),
        })
    }

    /// Semantic-version comparison (numeric core + prerelease ordering).
    ///
    /// Port of `Updater::IsNewerVersion`.
    pub fn is_newer_version(latest: &str, current: &str) -> bool {
        let Some(latest_ver) = parse_semver(latest) else {
            return false;
        };
        let Some(current_ver) = parse_semver(current) else {
            return false;
        };

        if latest_ver.major != current_ver.major {
            return latest_ver.major > current_ver.major;
        }
        if latest_ver.minor != current_ver.minor {
            return latest_ver.minor > current_ver.minor;
        }
        if latest_ver.patch != current_ver.patch {
            return latest_ver.patch > current_ver.patch;
        }

        if latest_ver.prerelease.is_empty() && current_ver.prerelease.is_empty() {
            return false;
        }
        // Stable is newer than any prerelease with identical core.
        if latest_ver.prerelease.is_empty() {
            return true;
        }
        if current_ver.prerelease.is_empty() {
            return false;
        }

        let count = latest_ver
            .prerelease
            .len()
            .min(current_ver.prerelease.len());
        for i in 0..count {
            let cmp = compare_identifiers(&latest_ver.prerelease[i], &current_ver.prerelease[i]);
            if cmp != 0 {
                return cmp > 0;
            }
        }
        latest_ver.prerelease.len() > current_ver.prerelease.len()
    }

    /// Compares a file's SHA-256 with `expected_hex` (case-insensitive).
    ///
    /// Port of `Updater::VerifySha256`.
    pub fn verify_sha256(file_path: &str, expected_hex: &str) -> bool {
        let expected_trimmed = expected_hex.trim();
        if expected_trimmed.len() != 64 {
            return false;
        }

        let mut expected = [0u8; 32];
        for i in 0..32 {
            let high = match char_to_hex_digit(expected_trimmed.as_bytes()[i * 2]) {
                Some(d) => d,
                None => return false,
            };
            let low = match char_to_hex_digit(expected_trimmed.as_bytes()[i * 2 + 1]) {
                Some(d) => d,
                None => return false,
            };
            expected[i] = (high << 4) | low;
        }

        let mut file = match File::open(file_path) {
            Ok(f) => f,
            Err(_) => return false,
        };

        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buffer[..n]),
                Err(_) => return false,
            }
        }

        let digest = hasher.finalize();

        // Constant-time difference check
        let mut diff = 0u8;
        for i in 0..32 {
            diff |= digest[i] ^ expected[i];
        }
        diff == 0
    }

    /// HTTPS GET of the GitHub "latest" API with short timeouts. On success returns the check
    /// result (even when no update is available); network/parse failures return an error string.
    ///
    /// Port of `Updater::CheckForUpdate`.
    pub fn check_for_update(
        feed_url: &str,
        current_version: &str,
        cancel: Option<&UpdaterCancel>,
    ) -> Result<UpdateInfo, String> {
        if feed_url.is_empty() {
            return Err("updater: no update feed URL is configured.".to_owned());
        }

        let body = http_get(feed_url, false, None, cancel)?;

        let asset = Self::parse_latest_release_json(&body)
            .ok_or_else(|| "updater: the update feed response could not be parsed.".to_owned())?;

        let latest_ver = Self::version_from_tag(&asset.tag);
        let available = Self::is_newer_version(&latest_ver, current_version);

        Ok(UpdateInfo {
            checked: true,
            available,
            latest_version: latest_ver,
            release_url: asset.release_url.clone(),
            asset_name: asset.asset_name,
            asset_url: asset.asset_url,
            sha256: String::new(),
            size: 0,
            notes_url: asset.release_url.clone(),
            min_version: String::new(),
            origin: UpdateOrigin::PublicFeed,
        })
    }

    /// Parses the licence-gated `GET /v1/update/check` JSON.
    ///
    /// Contract (server `src/routes.rs`):
    /// `{"entitled":true,"update_available":bool,"version":"1.0.8","url":"https://…","sha256":"<64 hex>",
    ///   "size":123,"notes_url":"…","min_version":"1.0.0"}`; a non-entitled licence gets
    /// `{"entitled":false,"reason":"expired"}` with **no URL at all**.
    pub fn parse_licensed_update_json(
        json: &str,
        current_version: &str,
    ) -> Result<UpdateInfo, String> {
        let entitled = find_json_string(json, "entitled", 0)
            .map(|value| value.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if !entitled {
            let reason = find_json_string(json, "reason", 0).unwrap_or_else(|| "not_entitled".to_owned());
            let message = find_json_string(json, "message", 0).unwrap_or_default();
            return Err(format!(
                "updater: the licence server did not entitle this machine to updates ({reason}{}).",
                if message.is_empty() {
                    String::new()
                } else {
                    format!(": {message}")
                }
            ));
        }

        let version = find_json_string(json, "version", 0).unwrap_or_default();
        let update_available = find_json_string(json, "update_available", 0)
            .map(|value| value.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let asset_url = find_json_string(json, "url", 0).unwrap_or_default();
        let sha256 = find_json_string(json, "sha256", 0)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let size = find_json_string(json, "size", 0)
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let notes_url = find_json_string(json, "notes_url", 0).unwrap_or_default();
        let min_version = find_json_string(json, "min_version", 0).unwrap_or_default();
        let asset_name = asset_url
            .rsplit('/')
            .next()
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("")
            .to_owned();

        // Never trust a "update available" flag for a version this build would not move forward
        // to: a stale or misconfigured release row must not cause a downgrade.
        let available = update_available
            && !version.trim().is_empty()
            && Self::is_newer_version(&Self::version_from_tag(&version), current_version);

        Ok(UpdateInfo {
            checked: true,
            available,
            latest_version: Self::version_from_tag(&version),
            release_url: notes_url.clone(),
            asset_name,
            asset_url,
            sha256,
            size,
            notes_url,
            min_version,
            origin: UpdateOrigin::LicenceServer,
        })
    }

    /// Builds the licence-gated update-check URL with every value percent-encoded.
    pub fn build_licensed_update_url(
        base_url: &str,
        product: &str,
        license_uuid: &str,
        device_uuid: &str,
        machine_id: &str,
        version: &str,
        channel: &str,
    ) -> String {
        let encode = crate::core::remote::percent_encode_userinfo;
        let mut url = format!(
            "{}/v1/update/check?product={}&license_uuid={}&device_uuid={}&version={}&channel={}",
            base_url.trim_end_matches('/'),
            encode(product),
            encode(license_uuid),
            encode(device_uuid),
            encode(version),
            encode(channel)
        );
        if !machine_id.trim().is_empty() {
            url.push_str("&machine_id=");
            url.push_str(&encode(machine_id));
        }
        url
    }

    /// Licence-gated update check (`GET {base}/v1/update/check`).
    ///
    /// Returns the entitlement-checked offer; a non-entitled licence is an error with the server's
    /// honest reason. The returned [`UpdateInfo`] carries the asset SHA-256, so
    /// [`UpdateInfo::is_installable`] is true when the server published a release.
    pub fn check_for_update_licensed(
        base_url: &str,
        product: &str,
        license_uuid: &str,
        device_uuid: &str,
        machine_id: &str,
        current_version: &str,
        channel: &str,
        cancel: Option<&UpdaterCancel>,
    ) -> Result<UpdateInfo, String> {
        if base_url.trim().is_empty() {
            return Err("updater: no licence server is configured.".to_owned());
        }
        if license_uuid.trim().is_empty() || device_uuid.trim().is_empty() {
            return Err("updater: the machine is not activated, so updates are not entitled.".to_owned());
        }
        let url = Self::build_licensed_update_url(
            base_url,
            product,
            license_uuid,
            device_uuid,
            machine_id,
            current_version,
            channel,
        );
        let body = http_get(&url, false, None, cancel)?;
        Self::parse_licensed_update_json(&body, current_version)
    }

    /// Downloads `url` to `destination_path` and verifies its SHA-256 before returning.
    ///
    /// A hash mismatch deletes the downloaded file and fails: the caller must never install an
    /// unverified update.
    pub fn download_and_verify(
        url: &str,
        sha256_hex: &str,
        destination_path: &str,
        cancel: Option<&UpdaterCancel>,
    ) -> Result<(), String> {
        if !is_valid_sha256_hex(sha256_hex) {
            return Err(
                "updater: the publisher did not supply a valid SHA-256, so the download was refused."
                    .to_owned(),
            );
        }
        if url.trim().is_empty() {
            return Err("updater: the update has no download URL.".to_owned());
        }
        Self::download_file(url, destination_path, cancel)?;
        if !Self::verify_sha256(destination_path, sha256_hex) {
            let _ = fs::remove_file(destination_path);
            return Err(
                "updater: the downloaded update failed SHA-256 verification and was discarded."
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// Staging path for a downloaded update (`%TEMP%\SuperCopy-update-<version>\SuperCopy.exe`).
    pub fn staged_update_path(version: &str, temp_dir: &str) -> String {
        let safe_version: String = version
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let folder = format!("SuperCopy-update-{safe_version}");
        Path::new(temp_dir).join(folder).join("SuperCopy.exe").to_string_lossy().into_owned()
    }

    /// Builds the detached self-replace script used after the app exits.
    ///
    /// The running executable cannot be overwritten in place, so a short `cmd.exe` script waits for
    /// this process id to disappear, moves the verified download over the target, restarts it and
    /// deletes itself. Kept as a pure string builder so the quoting/wait loop is testable without
    /// replacing the test binary.
    pub fn build_self_replace_script(pid: u32, staged_path: &str, target_path: &str) -> String {
        let sanitize = |p: &str| {
            p.replace(['"', '\r', '\n'], "")
                .replace('%', "%%")
        };
        let staged = sanitize(staged_path);
        let target = sanitize(target_path);
        format!(
            "@echo off\r\n\
             setlocal\r\n\
             set /a tries=0\r\n\
             :wait\r\n\
             set /a tries+=1\r\n\
             if %tries% gtr 60 goto domove\r\n\
             tasklist /FI \"PID eq {pid}\" /NH 2>nul | find \"{pid}\" >nul\r\n\
             if not errorlevel 1 (\r\n\
               ping -n 2 127.0.0.1 >nul\r\n\
               goto wait\r\n\
             )\r\n\
             :domove\r\n\
             set /a mv=0\r\n\
             :retry_move\r\n\
             set /a mv+=1\r\n\
             move /Y \"{staged}\" \"{target}\" >nul 2>nul\r\n\
             if errorlevel 1 (\r\n\
               if %mv% lss 10 (\r\n\
                 ping -n 2 127.0.0.1 >nul\r\n\
                 goto retry_move\r\n\
               )\r\n\
               start \"\" \"{target}\"\r\n\
               del \"%~f0\"\r\n\
               exit /b 1\r\n\
             )\r\n\
             start \"\" \"{target}\"\r\n\
             del \"%~f0\"\r\n",
            pid = pid,
            staged = staged,
            target = target
        )
    }

    /// Installs a verified download: writes the self-replace script and launches it detached.
    ///
    /// The caller must exit the process right after this returns so the script can replace the
    /// running executable. Only call this with a file that already passed
    /// [`Self::download_and_verify`].
    pub fn apply_update(staged_path: &str, target_path: &str) -> Result<String, String> {
        if !Path::new(staged_path).is_file() {
            return Err(format!(
                "updater: the verified update '{staged_path}' is missing."
            ));
        }
        if !Path::new(target_path).is_file() {
            return Err(format!(
                "updater: the running executable '{target_path}' could not be located."
            ));
        }
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!(
            "SuperCopy-self-replace-{}.cmd",
            std::process::id()
        ));
        let script = Self::build_self_replace_script(
            std::process::id(),
            staged_path,
            target_path,
        );
        fs::write(&script_path, script.as_bytes())
            .map_err(|e| format!("updater: cannot write the self-replace script: {e}"))?;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/C", &script_path.to_string_lossy()])
            .spawn()
            .map_err(|e| format!("updater: cannot start the self-replace script: {e}"))?;
        Ok(script_path.to_string_lossy().into_owned())
    }

    /// Downloads an asset over HTTPS to `destination_path` with short timeouts.
    ///
    /// Port of `Updater::DownloadFile`.
    pub fn download_file(
        url: &str,
        destination_path: &str,
        cancel: Option<&UpdaterCancel>,
    ) -> Result<(), String> {
        if destination_path.is_empty() {
            return Err("updater: empty download destination.".to_owned());
        }
        http_get(url, true, Some(destination_path), cancel).map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// SemVer implementation
// ---------------------------------------------------------------------------

struct SemVer {
    major: i32,
    minor: i32,
    patch: i32,
    prerelease: Vec<String>,
}

fn parse_semver(text: &str) -> Option<SemVer> {
    let mut val = text.trim();
    if val.starts_with('v') || val.starts_with('V') {
        val = &val[1..];
    }
    if val.is_empty() {
        return None;
    }
    // Strip build metadata ("+...").
    if let Some(pos) = val.find('+') {
        val = &val[..pos];
    }

    let (core_str, pre_str) = match val.find('-') {
        Some(pos) => (&val[..pos], Some(&val[pos + 1..])),
        None => (val, None),
    };

    let mut prerelease = Vec::new();
    if let Some(pre) = pre_str {
        for ident in pre.split('.') {
            if ident.is_empty() {
                return None;
            }
            prerelease.push(ident.to_owned());
        }
    }

    let mut components = [0i32; 3];
    let parts: Vec<&str> = core_str.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }

    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) || part.len() > 9 {
            return None;
        }
        components[i] = part.parse().ok()?;
    }

    Some(SemVer {
        major: components[0],
        minor: components[1],
        patch: components[2],
        prerelease,
    })
}

fn compare_identifiers(left: &str, right: &str) -> i32 {
    let left_num = !left.is_empty() && left.chars().all(|c| c.is_ascii_digit());
    let right_num = !right.is_empty() && right.chars().all(|c| c.is_ascii_digit());

    if left_num && right_num {
        let a: u64 = left.parse().unwrap_or(0);
        let b: u64 = right.parse().unwrap_or(0);
        return match a.cmp(&b) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
    }
    // Numeric identifiers sort before alphanumeric ones
    if left_num {
        return -1;
    }
    if right_num {
        return 1;
    }
    match left.cmp(right) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

// ---------------------------------------------------------------------------
// JSON helper functions
// ---------------------------------------------------------------------------

fn parse_json_string_at(json: &str, quote_pos: usize) -> Option<String> {
    let bytes = json.as_bytes();
    if quote_pos >= bytes.len() || bytes[quote_pos] != b'"' {
        return None;
    }
    let mut out = String::new();
    let mut pos = quote_pos + 1;
    while pos < bytes.len() {
        let current = bytes[pos];
        pos += 1;
        if current == b'"' {
            return Some(out);
        }
        if current != b'\\' {
            out.push(current as char);
            continue;
        }
        if pos >= bytes.len() {
            return None;
        }
        let escape = bytes[pos];
        pos += 1;
        match escape {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\x08'),
            b'f' => out.push('\x0C'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                if pos + 4 > bytes.len() {
                    return None;
                }
                pos += 4;
                out.push('?');
            }
            _ => return None,
        }
    }
    None
}

fn find_json_string(json: &str, key: &str, start_pos: usize) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut pos = json[start_pos..].find(&needle)? + start_pos;
    pos = json[pos + needle.len()..].find(':')? + pos + needle.len() + 1;

    let bytes = json.as_bytes();
    while pos < bytes.len()
        && (bytes[pos] == b' ' || bytes[pos] == b'\t' || bytes[pos] == b'\r' || bytes[pos] == b'\n')
    {
        pos += 1;
    }
    if let Some(value) = parse_json_string_at(json, pos) {
        return Some(value);
    }
    // Bare JSON tokens (true/false/numbers) are used by the licence-gated update response
    // (`"entitled":true`, `"update_available":true`, `"size":123`) — read them too.
    let start = pos;
    while pos < bytes.len()
        && bytes[pos] != b','
        && bytes[pos] != b'}'
        && bytes[pos] != b']'
        && !bytes[pos].is_ascii_whitespace()
    {
        pos += 1;
    }
    if pos > start {
        return Some(json[start..pos].to_owned());
    }
    None
}

fn find_matching_brace(json: &str, open_pos: usize) -> Option<usize> {
    let bytes = json.as_bytes();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;

    for (pos, &current) in bytes.iter().enumerate().skip(open_pos) {
        if in_string {
            if escaped {
                escaped = false;
            } else if current == b'\\' {
                escaped = true;
            } else if current == b'"' {
                in_string = false;
            }
            continue;
        }
        if current == b'"' {
            in_string = true;
        } else if current == b'{' {
            depth += 1;
        } else if current == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(pos);
            }
        }
    }
    None
}

fn char_to_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Pure Rust SHA-256 implementation (FIPS 180-4)
// ---------------------------------------------------------------------------

struct Sha256 {
    state: [u32; 8],
    count: u64,
    buffer: [u8; 64],
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            count: 0,
            buffer: [0u8; 64],
        }
    }

    fn update(&mut self, data: &[u8]) {
        let idx = (self.count & 0x3F) as usize;
        self.count += data.len() as u64;

        let mut data_pos = 0;
        let mut data_len = data.len();

        if idx > 0 {
            let space = 64 - idx;
            if data_len >= space {
                self.buffer[idx..64].copy_from_slice(&data[..space]);
                Self::compress(&mut self.state, &self.buffer);
                data_pos += space;
                data_len -= space;
            } else {
                self.buffer[idx..idx + data_len].copy_from_slice(data);
                return;
            }
        }

        while data_len >= 64 {
            let block: &[u8; 64] = data[data_pos..data_pos + 64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data_pos += 64;
            data_len -= 64;
        }

        if data_len > 0 {
            self.buffer[..data_len].copy_from_slice(&data[data_pos..]);
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_count = self.count * 8;
        let idx = (self.count & 0x3F) as usize;

        self.buffer[idx] = 0x80;
        if idx + 1 > 56 {
            self.buffer[idx + 1..64].fill(0);
            Self::compress(&mut self.state, &self.buffer);
            self.buffer[..56].fill(0);
        } else {
            self.buffer[idx + 1..56].fill(0);
        }

        self.buffer[56..64].copy_from_slice(&bit_count.to_be_bytes());
        Self::compress(&mut self.state, &self.buffer);

        let mut out = [0u8; 32];
        for (i, val) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&val.to_be_bytes());
        }
        out
    }

    #[inline(always)]
    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];

        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..(i + 1) * 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

// ---------------------------------------------------------------------------
// Dynamic WinHTTP client loader
// ---------------------------------------------------------------------------

type HINTERNET = *mut core::ffi::c_void;
#[allow(non_camel_case_types)]
type INTERNET_PORT = u16;

#[repr(C)]
struct URL_COMPONENTS {
    dw_struct_size: u32,
    lpsz_scheme: *mut u16,
    dw_scheme_length: u32,
    n_scheme: i32,
    lpsz_host_name: *mut u16,
    dw_host_name_length: u32,
    n_port: INTERNET_PORT,
    lpsz_user_name: *mut u16,
    dw_user_name_length: u32,
    lpsz_password: *mut u16,
    dw_password_length: u32,
    lpsz_url_path: *mut u16,
    dw_url_path_length: u32,
    lpsz_extra_info: *mut u16,
    dw_extra_info_length: u32,
}

#[derive(Clone, Copy)]
struct WinHttpLib {
    open: unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> HINTERNET,
    set_timeouts: unsafe extern "system" fn(HINTERNET, i32, i32, i32, i32) -> BOOL,
    connect: unsafe extern "system" fn(HINTERNET, *const u16, INTERNET_PORT, u32) -> HINTERNET,
    open_request: unsafe extern "system" fn(
        HINTERNET,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        *const *const u16,
        u32,
    ) -> HINTERNET,
    send_request: unsafe extern "system" fn(
        HINTERNET,
        *const u16,
        u32,
        *const core::ffi::c_void,
        u32,
        u32,
        usize,
    ) -> BOOL,
    receive_response: unsafe extern "system" fn(HINTERNET, *mut core::ffi::c_void) -> BOOL,
    query_headers: unsafe extern "system" fn(
        HINTERNET,
        u32,
        *const u16,
        *mut core::ffi::c_void,
        *mut u32,
        *mut u32,
    ) -> BOOL,
    query_data_available: unsafe extern "system" fn(HINTERNET, *mut u32) -> BOOL,
    read_data: unsafe extern "system" fn(HINTERNET, *mut core::ffi::c_void, u32, *mut u32) -> BOOL,
    close_handle: unsafe extern "system" fn(HINTERNET) -> BOOL,
    crack_url: unsafe extern "system" fn(*const u16, u32, u32, *mut URL_COMPONENTS) -> BOOL,
}

impl WinHttpLib {
    fn load() -> Result<Self, String> {
        static CACHE: std::sync::OnceLock<Result<WinHttpLib, String>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| unsafe {
                let module = LoadLibraryW(w!("winhttp.dll"))
                    .map_err(|e| format!("updater: cannot initialize WinHTTP: {e}"))?;

                macro_rules! get_proc {
                    ($sym:expr) => {
                        match GetProcAddress(module, $sym) {
                            Some(p) => std::mem::transmute(p),
                            None => return Err(format!("updater: missing export in winhttp.dll")),
                        }
                    };
                }

                Ok(Self {
                    open: get_proc!(s!("WinHttpOpen")),
                    set_timeouts: get_proc!(s!("WinHttpSetTimeouts")),
                    connect: get_proc!(s!("WinHttpConnect")),
                    open_request: get_proc!(s!("WinHttpOpenRequest")),
                    send_request: get_proc!(s!("WinHttpSendRequest")),
                    receive_response: get_proc!(s!("WinHttpReceiveResponse")),
                    query_headers: get_proc!(s!("WinHttpQueryHeaders")),
                    query_data_available: get_proc!(s!("WinHttpQueryDataAvailable")),
                    read_data: get_proc!(s!("WinHttpReadData")),
                    close_handle: get_proc!(s!("WinHttpCloseHandle")),
                    crack_url: get_proc!(s!("WinHttpCrackUrl")),
                })
            })
            .clone()
    }
}

fn is_loopback_http_url(url: &str) -> bool {
    for prefix in ["http://127.0.0.1", "http://localhost"] {
        if let Some(rest) = url.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with(':') || rest.starts_with('/') {
                return true;
            }
        }
    }
    false
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn http_get(
    url: &str,
    download: bool,
    dest_path: Option<&str>,
    cancel: Option<&UpdaterCancel>,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_millis(TOTAL_DEADLINE_MS);
    let is_cancelled = || cancel.map_or(false, |c| c.stop.load(Ordering::Acquire));
    let deadline_exceeded = || Instant::now() >= deadline;

    if is_cancelled() {
        return Err("updater: cancelled.".to_owned());
    }
    // HTTPS is mandatory for anything remote. Plain HTTP is allowed only for the loopback address,
    // exactly like the licence client, so a staging server (and the localhost tests) can be used.
    let secure = url.starts_with("https://");
    let allow_loopback = is_loopback_http_url(url);
    if !secure && !allow_loopback {
        return Err(
            "updater: only HTTPS URLs are supported (http://127.0.0.1 is allowed for local staging)."
                .to_owned(),
        );
    }

    let winhttp = WinHttpLib::load()?;

    let wide_url = to_wide_null(url);
    let mut components = URL_COMPONENTS {
        dw_struct_size: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpsz_scheme: std::ptr::null_mut(),
        dw_scheme_length: !0,
        n_scheme: 0,
        lpsz_host_name: std::ptr::null_mut(),
        dw_host_name_length: !0,
        n_port: 0,
        lpsz_user_name: std::ptr::null_mut(),
        dw_user_name_length: 0,
        lpsz_password: std::ptr::null_mut(),
        dw_password_length: 0,
        lpsz_url_path: std::ptr::null_mut(),
        dw_url_path_length: !0,
        lpsz_extra_info: std::ptr::null_mut(),
        dw_extra_info_length: !0,
    };

    let crack_ok = unsafe {
        (winhttp.crack_url)(
            wide_url.as_ptr(),
            (wide_url.len() - 1) as u32,
            0,
            &mut components,
        )
    };

    if crack_ok.as_bool() == false
        || (secure && components.n_scheme != 2)
        || (!secure && components.n_scheme != 1)
    {
        return Err(
            "updater: only HTTPS URLs are supported (http://127.0.0.1 is allowed for local staging)."
                .to_owned(),
        );
    }

    let host_slice = unsafe {
        std::slice::from_raw_parts(
            components.lpsz_host_name,
            components.dw_host_name_length as usize,
        )
    };
    let mut host_vec: Vec<u16> = host_slice.to_vec();
    host_vec.push(0);

    let mut path_vec: Vec<u16> = unsafe {
        std::slice::from_raw_parts(
            components.lpsz_url_path,
            components.dw_url_path_length as usize,
        )
        .to_vec()
    };
    if components.dw_extra_info_length > 0 {
        let extra = unsafe {
            std::slice::from_raw_parts(
                components.lpsz_extra_info,
                components.dw_extra_info_length as usize,
            )
        };
        path_vec.extend_from_slice(extra);
    }
    path_vec.push(0);

    let session = unsafe {
        (winhttp.open)(
            w!("SuperCopy/1.0").as_ptr(),
            0, // WINHTTP_ACCESS_TYPE_DEFAULT_PROXY
            PCWSTR::null().as_ptr(),
            PCWSTR::null().as_ptr(),
            0,
        )
    };
    if session.is_null() {
        return Err("updater: cannot initialize WinHTTP.".to_owned());
    }

    unsafe {
        let _ = (winhttp.set_timeouts)(session, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS);
    }

    let connect = unsafe { (winhttp.connect)(session, host_vec.as_ptr(), components.n_port, 0) };
    if connect.is_null() {
        unsafe {
            let _ = (winhttp.close_handle)(session);
        }
        return Err("updater: cannot connect to the update server.".to_owned());
    }

    let request = unsafe {
        (winhttp.open_request)(
            connect,
            w!("GET").as_ptr(),
            path_vec.as_ptr(),
            PCWSTR::null().as_ptr(),
            PCWSTR::null().as_ptr(),
            PCWSTR::null().as_ptr() as *const *const u16,
            if secure { 0x00800000 } else { 0 }, // WINHTTP_FLAG_SECURE
        )
    };

    if request.is_null() {
        unsafe {
            let _ = (winhttp.close_handle)(connect);
            let _ = (winhttp.close_handle)(session);
        }
        return Err("updater: cannot create the HTTP request.".to_owned());
    }

    if let Some(c) = cancel {
        c.publish_request(request as usize);
    }

    struct RequestGuard<'a> {
        cancel: Option<&'a UpdaterCancel>,
        winhttp: &'a WinHttpLib,
        request: HINTERNET,
        connect: HINTERNET,
        session: HINTERNET,
    }
    impl<'a> Drop for RequestGuard<'a> {
        fn drop(&mut self) {
            if let Some(c) = self.cancel {
                c.clear_request();
            }
            unsafe {
                let _ = (self.winhttp.close_handle)(self.request);
                let _ = (self.winhttp.close_handle)(self.connect);
                let _ = (self.winhttp.close_handle)(self.session);
            }
        }
    }
    let _guard = RequestGuard {
        cancel,
        winhttp: &winhttp,
        request,
        connect,
        session,
    };

    if is_cancelled() {
        return Err("updater: cancelled.".to_owned());
    }
    if deadline_exceeded() {
        return Err("updater: request timed out.".to_owned());
    }

    let headers = w!("User-Agent: SuperCopy/1.0\r\nAccept: application/json\r\n");
    let send_ok = unsafe {
        (winhttp.send_request)(request, headers.as_ptr(), !0, core::ptr::null(), 0, 0, 0)
    };
    if send_ok.as_bool() == false {
        return Err("updater: the update server did not respond.".to_owned());
    }

    let recv_ok = unsafe { (winhttp.receive_response)(request, core::ptr::null_mut()) };
    if recv_ok.as_bool() == false {
        return Err("updater: the update server did not respond.".to_owned());
    }

    let mut status_code = 0u32;
    let mut status_size = std::mem::size_of::<u32>() as u32;
    unsafe {
        let _ = (winhttp.query_headers)(
            request,
            19 | 0x20000000, // WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER
            PCWSTR::null().as_ptr(),
            &mut status_code as *mut u32 as *mut core::ffi::c_void,
            &mut status_size,
            core::ptr::null_mut(),
        );
    }

    if !(200..300).contains(&status_code) {
        return Err(format!(
            "updater: the update server returned HTTP {status_code}."
        ));
    }

    let mut out_file = if download {
        let dest = dest_path.ok_or_else(|| "updater: empty download destination.".to_owned())?;
        let p = Path::new(dest);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|_| "updater: cannot create the download directory.".to_owned())?;
            }
        }
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(p)
            .map_err(|_| "updater: cannot create the download file.".to_owned())?;
        Some(f)
    } else {
        None
    };

    let limit = if download {
        MAX_DOWNLOAD_BYTES
    } else {
        MAX_BODY_BYTES
    };
    let mut total_read = 0usize;
    let mut body_bytes = Vec::new();
    let mut buffer = [0u8; 64 * 1024];

    let cleanup_partial = |out_file: &mut Option<File>| {
        if out_file.take().is_some() {
            if let Some(path) = dest_path {
                let _ = fs::remove_file(path);
            }
        }
    };

    loop {
        if is_cancelled() {
            cleanup_partial(&mut out_file);
            return Err("updater: cancelled.".to_owned());
        }
        if deadline_exceeded() {
            cleanup_partial(&mut out_file);
            return Err("updater: request timed out.".to_owned());
        }

        let mut available = 0u32;
        let query_ok = unsafe { (winhttp.query_data_available)(request, &mut available) };
        if query_ok.as_bool() == false {
            cleanup_partial(&mut out_file);
            return Err("updater: download interrupted.".to_owned());
        }
        if available == 0 {
            break;
        }

        let chunk = available.min(buffer.len() as u32);
        let mut read = 0u32;
        let read_ok = unsafe {
            (winhttp.read_data)(
                request,
                buffer.as_mut_ptr() as *mut core::ffi::c_void,
                chunk,
                &mut read,
            )
        };
        if read_ok.as_bool() == false {
            cleanup_partial(&mut out_file);
            return Err("updater: download interrupted.".to_owned());
        }
        if read == 0 {
            break;
        }

        total_read += read as usize;
        if total_read > limit {
            cleanup_partial(&mut out_file);
            return Err("updater: update payload is too large.".to_owned());
        }

        if let Some(ref mut f) = out_file {
            if f.write_all(&buffer[..read as usize]).is_err() {
                cleanup_partial(&mut out_file);
                return Err("updater: cannot write the downloaded update.".to_owned());
            }
        } else {
            body_bytes.extend_from_slice(&buffer[..read as usize]);
        }
    }

    if let Some(mut f) = out_file {
        if f.flush().is_err() {
            drop(f);
            if let Some(path) = dest_path {
                let _ = fs::remove_file(path);
            }
            return Err("updater: cannot write the downloaded update.".to_owned());
        }
        Ok(String::new())
    } else {
        String::from_utf8(body_bytes)
            .map_err(|_| "updater: the update feed response could not be parsed.".to_owned())
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_from_tag_stripping() {
        assert_eq!(Updater::version_from_tag("v1.2.3"), "1.2.3");
        assert_eq!(Updater::version_from_tag("V2.0.0"), "2.0.0");
        assert_eq!(Updater::version_from_tag("refs/tags/v3.1.4"), "3.1.4");
        assert_eq!(Updater::version_from_tag("refs/tags/4.5.6"), "4.5.6");
        assert_eq!(Updater::version_from_tag("1.0"), "1.0");
    }

    #[test]
    fn semver_comparison_ordering() {
        // Equal
        assert!(!Updater::is_newer_version("1.0.0", "1.0.0"));
        assert!(!Updater::is_newer_version("v1.0.0", "1.0.0"));

        // Core numbers
        assert!(Updater::is_newer_version("1.0.1", "1.0.0"));
        assert!(Updater::is_newer_version("1.1.0", "1.0.9"));
        assert!(Updater::is_newer_version("2.0.0", "1.99.99"));
        assert!(!Updater::is_newer_version("1.0.0", "1.0.1"));
        assert!(!Updater::is_newer_version("1.0.0", "2.0.0"));

        // Stable > Prerelease for same core
        assert!(Updater::is_newer_version("1.0.0", "1.0.0-alpha"));
        assert!(Updater::is_newer_version("1.0.0", "1.0.0-rc.1"));
        assert!(!Updater::is_newer_version("1.0.0-alpha", "1.0.0"));

        // Prerelease comparisons
        assert!(Updater::is_newer_version("1.0.0-beta", "1.0.0-alpha"));
        assert!(Updater::is_newer_version("1.0.0-alpha.2", "1.0.0-alpha.1"));
        assert!(Updater::is_newer_version("1.0.0-alpha.1", "1.0.0-alpha")); // longer chain wins
        assert!(Updater::is_newer_version(
            "1.0.0-alpha.beta",
            "1.0.0-alpha.1"
        )); // string > numeric
        assert!(!Updater::is_newer_version(
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta"
        ));
    }

    #[test]
    fn parse_latest_release_json_matching() {
        let json = r#"{
            "tag_name": "v1.2.0",
            "assets": [
                {
                    "name": "supercopy-linux.tar.gz",
                    "browser_download_url": "https://example.com/linux"
                },
                {
                    "name": "SuperCopy-1.2.0-x64.exe",
                    "browser_download_url": "https://example.com/SuperCopy.exe"
                },
                {
                    "name": "other-tool.exe",
                    "browser_download_url": "https://example.com/other.exe"
                }
            ]
        }"#;

        let asset = Updater::parse_latest_release_json(json).expect("should find supercopy exe");
        assert_eq!(asset.tag, "v1.2.0");
        assert_eq!(asset.asset_name, "SuperCopy-1.2.0-x64.exe");
        assert_eq!(asset.asset_url, "https://example.com/SuperCopy.exe");

        // Fallback to first .exe if none named supercopy
        let fallback_json = r#"{
            "tag_name": "v2.0.0",
            "assets": [
                {
                    "name": "archive.zip",
                    "browser_download_url": "https://example.com/zip"
                },
                {
                    "name": "setup.exe",
                    "browser_download_url": "https://example.com/setup.exe"
                }
            ]
        }"#;
        let fallback_asset =
            Updater::parse_latest_release_json(fallback_json).expect("should find fallback");
        assert_eq!(fallback_asset.asset_name, "setup.exe");

        // Invalid JSON or no exe
        assert!(Updater::parse_latest_release_json("not json").is_none());
        assert!(Updater::parse_latest_release_json(r#"{"tag_name":"v1"}"#).is_none());
    }

    #[test]
    fn sha256_verify_file_hash() {
        let temp_dir = std::path::PathBuf::from("target")
            .join(format!("test-tmp-updater-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let test_file = temp_dir.join("test.bin");

        // Empty file SHA-256 = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
        fs::write(&test_file, b"").unwrap();
        assert!(Updater::verify_sha256(
            test_file.to_str().unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        ));
        // Case insensitive
        assert!(Updater::verify_sha256(
            test_file.to_str().unwrap(),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        ));

        // "hello world" SHA-256 = b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9
        fs::write(&test_file, b"hello world").unwrap();
        assert!(Updater::verify_sha256(
            test_file.to_str().unwrap(),
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        ));

        // Wrong hash fails
        assert!(!Updater::verify_sha256(
            test_file.to_str().unwrap(),
            "0000000000000000000000000000000000000000000000000000000000000000"
        ));

        // Bad length fails
        assert!(!Updater::verify_sha256(test_file.to_str().unwrap(), "1234"));

        // Nonexistent file fails
        assert!(!Updater::verify_sha256(
            "nonexistent_file_path.xyz",
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        ));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn updater_cancel_token() {
        let cancel = UpdaterCancel::new();
        assert!(!cancel.is_cancelled());
        assert_eq!(cancel.request(), 0);

        cancel.publish_request(12345);
        assert_eq!(cancel.request(), 12345);

        cancel.cancel();
        assert!(cancel.is_cancelled());

        cancel.clear_request();
        assert_eq!(cancel.request(), 0);
    }
}
