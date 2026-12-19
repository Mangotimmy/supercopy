//! Remote-to-remote transfer relay (FTP/FTPS ↔ WebDAV/WebDAVS).
//!
//! A remote destination cannot be written through the local file APIs, so a remote→remote copy
//! downloads the source into a **unique local staging file** and uploads that file to the
//! destination. The staging file lives under `%TEMP%\SuperCopy`; on locked-down hosts whose
//! `%TEMP%` ACL denies writes (seen on managed machines, see `docs/verification-test-harness.md`)
//! the documented fallback is `%LOCALAPPDATA%\SuperCopy\temp`.
//!
//! Invariants (the engine and these unit tests rely on them):
//! * No local file API ever receives a remote URL: the staging path handed to [`RelayLegs`] is
//!   always a local path (the relay rejects a remote staging path defensively).
//! * The staging file is unique per transfer and removed on success, failure, cancel and
//!   pause-then-cancel (see [`run_relay`] and the [`StagingCleanup`] guard).
//! * A Move deletes the remote source only after the upload succeeded.
//! * `verify` hashes the *staged* file because the remote source is not re-read.
//!
//! [`RelayLegs`] is a trait so tests can inject failing/slow/successful legs without any live
//! network; the production implementation is [`RemoteRelayLegs`].

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::HANDLE;

use crate::core::hash::HashAlgo;
use crate::core::path_utils::is_remote_url;
use crate::core::remote::ssh::sftp::SftpClient;
use crate::core::remote::webdav::WebDavSession;
use crate::core::remote::{
    site_connect_flags, site_connect_options, FtpClient, NfsClient, RemoteEndpoint,
};

/// Directory name created under the OS temp directory for relay staging files.
pub const RELAY_STAGING_DIR_NAME: &str = "SuperCopy";

/// Which leg of the relay failed (used for the item error message).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayLeg {
    /// Creating the local staging file/directory.
    Staging,
    /// Remote source → local staging file.
    Download,
    /// Hashing the staged file after the download (`verify` option).
    Verify,
    /// Local staging file → remote destination.
    Upload,
    /// Deleting the remote source after a successful upload (Move only).
    DeleteSource,
}

impl RelayLeg {
    /// Short, stable label used in error messages ("download leg", ...).
    pub fn label(self) -> &'static str {
        match self {
            Self::Staging => "staging",
            Self::Download => "download",
            Self::Verify => "verify",
            Self::Upload => "upload",
            Self::DeleteSource => "source-delete",
        }
    }
}

/// A relay failure, already attributed to the leg that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayError {
    /// Leg that failed.
    pub leg: RelayLeg,
    /// Underlying transport/IO error (may contain remote URLs; the engine masks it for display).
    pub message: String,
    /// True when the failure was caused by the run's cancel flag rather than a real error.
    pub cancelled: bool,
}

impl RelayError {
    fn new(leg: RelayLeg, message: impl Into<String>) -> Self {
        Self {
            leg,
            message: message.into(),
            cancelled: false,
        }
    }

    fn cancelled(leg: RelayLeg) -> Self {
        Self {
            leg,
            message: "Operation cancelled".to_owned(),
            cancelled: true,
        }
    }

    /// Maps a leg error string to a `RelayError`, promoting an already-cancelled run.
    fn from_leg(leg: RelayLeg, message: impl Into<String>, cancel_flag: bool) -> Self {
        let message = message.into();
        // Only classify as user cancellation when `cancel_flag` is actually set; server/network
        // errors containing words like "aborted" (e.g. FTP 426 Transfer aborted / WSAECONNABORTED)
        // must remain failures rather than being hidden as user cancels.
        let cancelled = cancel_flag;
        Self {
            leg,
            message,
            cancelled,
        }
    }

    /// Human-readable form: names the failing leg and keeps the transport detail.
    pub fn describe(&self) -> String {
        format!("{} leg failed: {}", self.leg.label(), self.message)
    }
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.describe())
    }
}

impl std::error::Error for RelayError {}

/// One leg of a relay. Implementations may be backed by a live server ([`RemoteRelayLegs`]) or by
/// test code; the relay core only relies on this contract.
pub trait RelayLegs: Send {
    /// Downloads the remote source into `staging_path` (a local file), reporting progress.
    fn download(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String>;

    /// Uploads the local `staging_path` to the remote destination, reporting progress.
    fn upload(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String>;

    /// Deletes the remote source (called only after a successful upload, Move only).
    fn delete_source(&mut self) -> Result<(), String>;

    /// Confirms that the uploaded destination really holds the transferred data **before** a Move
    /// deletes the remote source.
    ///
    /// `expected_hash` is `Some` when [`RelayRequest::verify`] is set; `scratch_path` is a unique
    /// local path the implementation may overwrite to re-read the destination. The default
    /// implementation performs no check because a test double has no server to inspect; the
    /// production legs stat the destination and, when verification is on, download it back and
    /// compare hashes.
    fn verify_destination(
        &mut self,
        _expected_size: u64,
        _expected_hash: Option<&[u8]>,
        _hash_algo: HashAlgo,
        _scratch_path: &str,
        _cancel: &AtomicBool,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Options for one relay transfer.
pub struct RelayRequest<'a> {
    /// Verify by hashing the staged local file after the download.
    pub verify: bool,
    /// Hash algorithm used when `verify` is set.
    pub hash_algo: HashAlgo,
    /// True for a Move: delete the remote source after a successful upload.
    pub remove_source_on_success: bool,
    /// Override the staging directory (tests); `None` uses [`relay_staging_directory`].
    pub staging_directory: Option<PathBuf>,
    /// The engine's cancel flag, shared with both legs.
    pub cancel: &'a AtomicBool,
    /// The engine's pause event (manual-reset event; set = running).
    pub pause: Option<HANDLE>,
    /// Expected size of the transferred file in bytes (`0` = unknown).
    ///
    /// Used to report progress across **both** legs on one monotonic 0..=100 % scale: the download
    /// half covers 0..50 % and the upload half 50..100 %. Without it the two legs would each count
    /// from zero, so the reported progress would drop back to zero when the upload started.
    pub total_bytes: u64,
}

/// Result of a successful relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayResult {
    /// Bytes uploaded to the destination.
    pub bytes_uploaded: u64,
    /// SHA/AEAD hash of the staged file when `verify` was enabled.
    pub staged_hash: Option<Vec<u8>>,
    /// Staging file path that was used (already removed when this result is returned).
    pub staging_path: String,
    /// Set when the transfer succeeded but a Move source could not be deleted (item warning).
    pub source_delete_warning: Option<String>,
}

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns a writable directory for relay staging files.
///
/// Primary location (documented in the README): `%TEMP%\SuperCopy`.
///
/// Documented fallbacks, in order, for locked-down hosts whose temp/app-data ACLs deny writes
/// (some managed machines restrict `%TEMP%` and the profile for spawned binaries, see
/// `docs/verification-test-harness.md`):
/// 1. `%LOCALAPPDATA%\SuperCopy\temp`
/// 2. `%APPDATA%\SuperCopy\temp`
/// 3. `SuperCopy-relay-temp` next to the executable (a per-user install directory is writable;
///    this keeps the relay working when no user-wide temp location is usable).
pub fn relay_staging_directory() -> PathBuf {
    let primary = std::env::temp_dir().join(RELAY_STAGING_DIR_NAME);
    if is_writable_directory(&primary) {
        return primary;
    }
    for variable in ["LOCALAPPDATA", "APPDATA"] {
        if let Some(base) = std::env::var_os(variable) {
            let fallback = PathBuf::from(base)
                .join(RELAY_STAGING_DIR_NAME)
                .join("temp");
            if is_writable_directory(&fallback) {
                return fallback;
            }
        }
    }
    if let Some(executable_directory) = std::env::current_exe()
        .ok()
        .and_then(|executable| executable.parent().map(Path::to_path_buf))
    {
        let fallback = executable_directory.join("SuperCopy-relay-temp");
        if is_writable_directory(&fallback) {
            return fallback;
        }
    }
    primary
}

/// True when `directory` exists (or can be created) and a probe file can be written into it.
fn is_writable_directory(directory: &Path) -> bool {
    if std::fs::create_dir_all(directory).is_err() {
        return false;
    }
    let probe = directory.join(format!(
        "write-probe-{}-{}.tmp",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// A staging artefact younger than this may belong to a concurrent, live transfer.
pub const STAGING_REAP_MIN_AGE: Duration = Duration::from_secs(60 * 60);

/// True for the staging file names the engine and the relay create.
///
/// * engine: `<destination>.supercopy_tmp_<pid>_<counter>` (a sibling of the destination);
/// * relay: `supercopy-relay-<pid>-<counter>-<nanos>.part` (inside [`relay_staging_directory`]).
pub fn is_staging_artifact(name: &str) -> bool {
    name.contains(".supercopy_tmp_")
        || (name.starts_with("supercopy-relay-") && name.ends_with(".part"))
}

/// Removes crash-left staging files from `directory` (best effort; returns the removed count).
///
/// Only regular files matching [`is_staging_artifact`] older than `min_age` are removed, so a
/// staging file an in-flight transfer (this process or another) still owns is never touched.
pub fn reap_stale_staging_files(directory: &Path, min_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_staging_artifact(&name) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        // An unknown timestamp is treated as "still live" and kept.
        let old_enough = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .map(|age| age >= min_age)
            .unwrap_or(false);
        if old_enough && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Removes crash-left `<destination>.supercopy_tmp_*` siblings of one destination.
pub fn reap_stale_staging_siblings(destination: &str, min_age: Duration) -> usize {
    let path = Path::new(destination);
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return 0;
    };
    let Some(name) = name.to_str() else {
        return 0;
    };
    let prefix = format!("{name}.supercopy_tmp_");
    let parent_ext = crate::core::path_utils::to_extended_path(&parent.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(&parent_ext) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        if !entry_name.starts_with(&prefix) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let old_enough = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .map(|age| age >= min_age)
            .unwrap_or(false);
        if old_enough && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Creates a unique, empty staging file inside `directory` and returns its path.
fn create_staging_file(directory: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(directory).map_err(|error| {
        format!(
            "cannot create the relay staging directory '{}': {error}",
            directory.display()
        )
    })?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    for _ in 0..16 {
        let counter = STAGING_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = directory.join(format!(
            "supercopy-relay-{}-{counter}-{nanos}.part",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "cannot create a relay staging file in '{}': {error}",
                    directory.display()
                ))
            }
        }
    }
    Err(format!(
        "cannot create a unique relay staging file in '{}'",
        directory.display()
    ))
}

/// Removes the staging file when the relay finishes, on every path (success/failure/cancel).
struct StagingCleanup(PathBuf);

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        // Retry if `CancelSynchronousIo` from a concurrent cancel sweep aborts the first
        // `remove_file` call with `ERROR_OPERATION_ABORTED`.
        for _ in 0..8 {
            if std::fs::remove_file(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Runs one remote→remote relay through `legs`.
///
/// Order: create staging → download → (verify hashes the staged file) → upload → delete source
/// (Move only, after the upload) → remove staging. A failure on any leg removes the staging file
/// and reports which leg failed; cancellation is reported separately so the engine can classify
/// the item as Cancelled rather than Failed.
pub fn run_relay(
    legs: &mut dyn RelayLegs,
    request: &RelayRequest<'_>,
    progress: &mut dyn FnMut(u64),
) -> Result<RelayResult, RelayError> {
    let directory = request
        .staging_directory
        .clone()
        .unwrap_or_else(relay_staging_directory);
    // Guard the requested staging directory *before* creating anything: a remote staging
    // location must never reach a local file API, and the old order created the `.part` file
    // first and then returned, leaking it (the cleanup guard was installed too late).
    if is_remote_url(&directory.to_string_lossy()) {
        return Err(RelayError::new(
            RelayLeg::Staging,
            "the relay staging directory must be local, not a remote URL",
        ));
    }
    let staging = create_staging_file(&directory)
        .map_err(|message| RelayError::new(RelayLeg::Staging, message))?;
    let staging_path = staging.to_string_lossy().into_owned();
    // Install the cleanup guard immediately after the file exists: every later failure path
    // (including the defensive check below) must remove it.
    let _cleanup = StagingCleanup(staging);
    if is_remote_url(&staging_path) {
        return Err(RelayError::new(
            RelayLeg::Staging,
            "internal error: the staging path must be local, not a remote URL",
        ));
    }

    // One monotonic 0..=100 % scale over both legs (see `RelayRequest::total_bytes`).
    let mut last_reported = 0u64;
    let mut report = |leg: RelayLeg, leg_bytes: u64, downloaded_bytes: u64| {
        let value = relay_progress_value(leg, leg_bytes, downloaded_bytes, request.total_bytes)
            .max(last_reported);
        last_reported = value;
        progress(value);
    };

    let downloaded = legs
        .download(&staging_path, request.cancel, request.pause, &mut |leg_bytes| {
            report(RelayLeg::Download, leg_bytes, 0)
        })
        .map_err(|error| {
            RelayError::from_leg(
                RelayLeg::Download,
                error,
                request.cancel.load(Ordering::SeqCst),
            )
        })?;
    if request.cancel.load(Ordering::SeqCst) {
        return Err(RelayError::cancelled(RelayLeg::Download));
    }

    let staged_hash = if request.verify {
        Some(
            crate::core::engine::hash_file(&staging_path, request.hash_algo).map_err(|code| {
                RelayError::new(
                    RelayLeg::Verify,
                    format!(
                        "hashing the staged file failed: {}",
                        crate::core::handle::format_error_message(code)
                    ),
                )
            })?,
        )
    } else {
        None
    };

    let uploaded = legs
        .upload(&staging_path, request.cancel, request.pause, &mut |leg_bytes| {
            report(RelayLeg::Upload, leg_bytes, downloaded)
        })
        .map_err(|error| {
            RelayError::from_leg(
                RelayLeg::Upload,
                error,
                request.cancel.load(Ordering::SeqCst),
            )
        })?;
    // Cancellation after a successful upload is still a cancelled run: the caller must report
    // Cancelled (not Done) and a Move must never delete the remote source.
    if request.cancel.load(Ordering::SeqCst) {
        return Err(RelayError::cancelled(RelayLeg::Upload));
    }
    if uploaded != downloaded {
        return Err(RelayError::new(
            RelayLeg::Upload,
            format!(
                "uploaded {uploaded} bytes but the staged file was {downloaded} bytes"
            ),
        ));
    }

    // Verify the uploaded destination whenever verification was requested OR before a Move
    // deletes the remote source (size, plus hash when `request.verify` is true).
    let mut source_delete_warning = None;
    if request.remove_source_on_success || request.verify {
        legs.verify_destination(
            downloaded,
            staged_hash.as_deref(),
            request.hash_algo,
            &staging_path,
            request.cancel,
        )
        .map_err(|error| {
            RelayError::from_leg(
                RelayLeg::Verify,
                error,
                request.cancel.load(Ordering::SeqCst),
            )
        })?;
        if request.cancel.load(Ordering::SeqCst) {
            return Err(RelayError::cancelled(RelayLeg::Verify));
        }
    }
    if request.remove_source_on_success {
        match legs.delete_source().map_err(|error| {
            RelayError::from_leg(
                RelayLeg::DeleteSource,
                error,
                request.cancel.load(Ordering::SeqCst),
            )
        }) {
            Ok(()) => {}
            // A cancel after the upload is still a cancelled run (the source must survive).
            Err(error) if error.cancelled => return Err(error),
            // Every byte reached the destination, so a failed source delete is a warning rather
            // than a failed transfer — the same rule the single-leg transports follow.
            Err(error) => source_delete_warning = Some(error.message),
        }
    }

    Ok(RelayResult {
        bytes_uploaded: uploaded,
        staged_hash,
        staging_path,
        source_delete_warning,
    })
}

/// Maps one leg's byte counter onto the shared monotonic progress scale.
fn relay_progress_value(leg: RelayLeg, leg_bytes: u64, downloaded_bytes: u64, total: u64) -> u64 {
    if total > 0 {
        let half = total / 2;
        let scaled = ((leg_bytes.min(total) as u128 * half as u128) / total as u128) as u64;
        return match leg {
            RelayLeg::Download => scaled.min(half),
            _ => half + scaled.min(half),
        };
    }
    match leg {
        RelayLeg::Download => leg_bytes,
        _ => downloaded_bytes.saturating_add(leg_bytes),
    }
}

// ---------------------------------------------------------------------------------------------
// Production legs: FTP/FTPS and WebDAV/WebDAVS through the existing remote clients.
// ---------------------------------------------------------------------------------------------

/// Production [`RelayLegs`] backed by the FTP and WebDAV clients.
pub struct RemoteRelayLegs {
    source: RemoteEndpoint,
    destination: RemoteEndpoint,
}

impl RemoteRelayLegs {
    /// Creates the production legs for one source/destination pair.
    pub fn new(source: RemoteEndpoint, destination: RemoteEndpoint) -> Self {
        Self {
            source,
            destination,
        }
    }
}

impl RelayLegs for RemoteRelayLegs {
    fn download(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        let path = remote_endpoint_path(&self.source).to_owned();
        download_endpoint_to_local(&self.source, &path, staging_path, cancel, pause, progress)
    }

    fn upload(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        match self.destination.clone() {
            RemoteEndpoint::Ftp {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let client =
                    FtpClient::new().map_err(|error| format!("FTP initialization failed: {error}"))?;
                let session = client
                    .connect_with_options(
                        &host,
                        port,
                        user.as_deref(),
                        pass.as_deref(),
                        use_ssl,
                        site_connect_options(&host, port, user.as_deref()),
                    )
                    .map_err(|error| {
                        format!("FTP connection to {host}:{port} failed: {error}")
                    })?;
                session.upload_file_streaming(staging_path, &path, cancel, pause, |bytes| {
                    progress(bytes)
                })
            }
            RemoteEndpoint::WebDav {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let (_, accept_untrusted) =
                    site_connect_flags(&host, port, user.as_deref());
                let session = WebDavSession::connect(
                    &host,
                    port,
                    use_ssl,
                    user.as_deref(),
                    pass.as_deref(),
                    accept_untrusted,
                    "/",
                    60,
                )
                .map_err(|error| {
                    format!("WebDAV connection to {host}:{port} failed: {error}")
                })?;
                session.upload_file_streaming(staging_path, &path, cancel, pause, |bytes| {
                    progress(bytes)
                })
            }
            RemoteEndpoint::Sftp {
                host,
                port,
                user,
                pass,
                path,
            } => {
                let client = SftpClient::new()
                    .map_err(|error| format!("SFTP initialization failed: {error}"))?;
                let mut session = client
                    .connect(&host, port, user.as_deref().unwrap_or(""), pass.as_deref())
                    .map_err(|error| format!("SFTP connection to {host}:{port} failed: {error}"))?;
                session.upload_file_streaming(staging_path, &path, cancel, pause, |bytes| {
                    progress(bytes)
                })
            }
            RemoteEndpoint::Nfs3 {
                host,
                port,
                mount_port,
                export,
                path,
                uid,
                gid,
            } => {
                let client = NfsClient::new()
                    .map_err(|error| format!("NFS initialization failed: {error}"))?;
                let mut session = client
                    .connect(&host, port, mount_port, &export, uid, gid)
                    .map_err(|error| {
                        format!("NFS mount of '{export}' on {host} failed: {error}")
                    })?;
                let result = session.upload_file_streaming(staging_path, &path, cancel, pause, |bytes| {
                    progress(bytes)
                });
                session.disconnect("relay upload complete");
                result
            }
            _ => Err("the relay destination is not a remote endpoint".to_owned()),
        }
    }

    fn delete_source(&mut self) -> Result<(), String> {
        match self.source.clone() {
            RemoteEndpoint::Ftp {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let client =
                    FtpClient::new().map_err(|error| format!("FTP initialization failed: {error}"))?;
                let session = client
                    .connect_with_options(
                        &host,
                        port,
                        user.as_deref(),
                        pass.as_deref(),
                        use_ssl,
                        site_connect_options(&host, port, user.as_deref()),
                    )
                    .map_err(|error| {
                        format!("FTP connection to {host}:{port} failed: {error}")
                    })?;
                session.delete_file(&path)
            }
            RemoteEndpoint::WebDav {
                host,
                port,
                user,
                pass,
                path,
                use_ssl,
            } => {
                let (_, accept_untrusted) =
                    site_connect_flags(&host, port, user.as_deref());
                let session = WebDavSession::connect(
                    &host,
                    port,
                    use_ssl,
                    user.as_deref(),
                    pass.as_deref(),
                    accept_untrusted,
                    "/",
                    60,
                )
                .map_err(|error| {
                    format!("WebDAV connection to {host}:{port} failed: {error}")
                })?;
                session.delete(&path)
            }
            RemoteEndpoint::Sftp {
                host,
                port,
                user,
                pass,
                path,
            } => {
                let client = SftpClient::new()
                    .map_err(|error| format!("SFTP initialization failed: {error}"))?;
                let mut session = client
                    .connect(&host, port, user.as_deref().unwrap_or(""), pass.as_deref())
                    .map_err(|error| format!("SFTP connection to {host}:{port} failed: {error}"))?;
                session.remove_file(&path)
            }
            RemoteEndpoint::Nfs3 {
                host,
                port,
                mount_port,
                export,
                path,
                uid,
                gid,
            } => {
                let client = NfsClient::new()
                    .map_err(|error| format!("NFS initialization failed: {error}"))?;
                let mut session = client
                    .connect(&host, port, mount_port, &export, uid, gid)
                    .map_err(|error| {
                        format!("NFS mount of '{export}' on {host} failed: {error}")
                    })?;
                let result = session.remove_file(&path);
                session.disconnect("relay delete complete");
                result
            }
            _ => Err("the relay source is not a remote endpoint".to_owned()),
        }
    }

    fn verify_destination(
        &mut self,
        expected_size: u64,
        expected_hash: Option<&[u8]>,
        hash_algo: HashAlgo,
        scratch_path: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        // 1. Size from the server's own view: an upload that reported success but left a short or
        // missing file must never let a Move delete the source.
        let size = remote_file_size(&self.destination)?
            .ok_or_else(|| "the uploaded destination file is missing on the server".to_owned())?;
        if size != expected_size {
            return Err(format!(
                "the destination holds {size} bytes but {expected_size} bytes were uploaded"
            ));
        }
        // 2. Hash (only when the run asked for verification): re-read the destination and compare.
        let Some(expected_hash) = expected_hash else {
            return Ok(());
        };
        let remote_path = remote_endpoint_path(&self.destination).to_owned();
        download_endpoint_to_local(
            &self.destination,
            &remote_path,
            scratch_path,
            cancel,
            None,
            &mut |_| {},
        )?;
        let hash = crate::core::engine::hash_file(scratch_path, hash_algo).map_err(|code| {
            format!(
                "hashing the re-read destination failed: {}",
                crate::core::handle::format_error_message(code)
            )
        })?;
        if hash != expected_hash {
            return Err(
                "the re-read destination hash does not match the source hash".to_owned(),
            );
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Remote endpoint helpers (path arithmetic + size/existence probes without a local file API).
// ---------------------------------------------------------------------------------------------

/// Remote path component of `endpoint` (empty for local/UNC endpoints).
pub fn remote_endpoint_path(endpoint: &RemoteEndpoint) -> &str {
    match endpoint {
        RemoteEndpoint::Ftp { path, .. }
        | RemoteEndpoint::WebDav { path, .. }
        | RemoteEndpoint::Sftp { path, .. }
        | RemoteEndpoint::Nfs3 { path, .. } => path,
        RemoteEndpoint::Local(_) | RemoteEndpoint::Nfs(_) => "",
    }
}

/// Returns `endpoint` with its remote path replaced (local/UNC endpoints are returned unchanged).
pub fn remote_endpoint_with_path(endpoint: &RemoteEndpoint, path: &str) -> RemoteEndpoint {
    match endpoint {
        RemoteEndpoint::Ftp {
            host,
            port,
            user,
            pass,
            use_ssl,
            ..
        } => RemoteEndpoint::Ftp {
            host: host.clone(),
            port: *port,
            user: user.clone(),
            pass: pass.clone(),
            path: path.to_owned(),
            use_ssl: *use_ssl,
        },
        RemoteEndpoint::WebDav {
            host,
            port,
            user,
            pass,
            use_ssl,
            ..
        } => RemoteEndpoint::WebDav {
            host: host.clone(),
            port: *port,
            user: user.clone(),
            pass: pass.clone(),
            path: path.to_owned(),
            use_ssl: *use_ssl,
        },
        RemoteEndpoint::Sftp {
            host,
            port,
            user,
            pass,
            ..
        } => RemoteEndpoint::Sftp {
            host: host.clone(),
            port: *port,
            user: user.clone(),
            pass: pass.clone(),
            path: path.to_owned(),
        },
        RemoteEndpoint::Nfs3 {
            host,
            port,
            mount_port,
            export,
            uid,
            gid,
            ..
        } => RemoteEndpoint::Nfs3 {
            host: host.clone(),
            port: *port,
            mount_port: *mount_port,
            export: export.clone(),
            path: path.to_owned(),
            uid: *uid,
            gid: *gid,
        },
        other => other.clone(),
    }
}

/// Returns `original` with its URL path replaced, keeping the original scheme, authority and query
/// string verbatim.
///
/// Use this — never [`remote_endpoint_url`] — whenever a URL is stored back into a `JobItem`, a
/// log line or any other rendered text. [`RemoteEndpoint::parse`] resolves the saved-site password
/// into the endpoint, so serialising a parsed endpoint would paste a credential the user never
/// typed into the item (and from there into the file log and the item list). This helper only
/// swaps the path of the URL the caller already had.
pub fn remote_url_with_path(original: &str, path: &str) -> Option<String> {
    let scheme_end = original.find("://")?;
    let scheme = &original[..scheme_end + 3];
    let rest = &original[scheme_end + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let suffix = &rest[authority_end..];
    // Keep NFS query parameters (`?export=/volume1&mountport=…`) and drop nothing else.
    let query = match suffix.find('?') {
        Some(index) => &suffix[index..],
        None => "",
    };
    let new_path = path.trim_start_matches('/');
    Some(if new_path.is_empty() {
        format!("{scheme}{authority}/{query}")
    } else {
        format!("{scheme}{authority}/{new_path}{query}")
    })
}

/// Rebuilds the URL form of a remote endpoint (credentials percent-encoded as supplied).
///
/// **Never use the result in a log line or in `JobItem::destination`:** a parsed endpoint already
/// contains the password resolved from the saved site. Use [`remote_url_with_path`] on the original
/// user-supplied URL instead.
pub fn remote_endpoint_url(endpoint: &RemoteEndpoint) -> Option<String> {
    let userinfo = |user: &Option<String>, pass: &Option<String>| match (user, pass) {
        (Some(user), Some(pass)) => format!(
            "{}:{}@",
            crate::core::remote::percent_encode_userinfo(user),
            crate::core::remote::percent_encode_userinfo(pass)
        ),
        (Some(user), None) => format!("{}@", crate::core::remote::percent_encode_userinfo(user)),
        _ => String::new(),
    };
    match endpoint {
        RemoteEndpoint::Ftp {
            host,
            port,
            user,
            pass,
            path,
            use_ssl,
        } => Some(format!(
            "{}://{}{}:{}/{}",
            if *use_ssl { "ftps" } else { "ftp" },
            userinfo(user, pass),
            host,
            port,
            path.trim_start_matches('/')
        )),
        RemoteEndpoint::WebDav {
            host,
            port,
            user,
            pass,
            path,
            use_ssl,
        } => Some(format!(
            "{}://{}{}:{}/{}",
            if *use_ssl { "webdavs" } else { "webdav" },
            userinfo(user, pass),
            host,
            port,
            path.trim_start_matches('/')
        )),
        RemoteEndpoint::Sftp {
            host,
            port,
            user,
            pass,
            path,
        } => Some(format!(
            "sftp://{}{}:{}/{}",
            userinfo(user, pass),
            host,
            port,
            path.trim_start_matches('/')
        )),
        RemoteEndpoint::Nfs3 {
            host,
            port,
            mount_port,
            export,
            path,
            uid,
            gid,
        } => {
            let mut url = format!("nfs://{host}");
            if *port != 0 {
                url.push_str(&format!(":{port}"));
            }
            let normalized_export = export.trim_end_matches('/');
            url.push_str(normalized_export);
            url.push_str(path);
            let mut query: Vec<String> = Vec::new();
            // A nested export (or the server root) cannot be recovered from the first path
            // component, so it travels in the explicit `export` parameter.
            if normalized_export.is_empty() || normalized_export.contains('/') {
                query.push(format!(
                    "export={}",
                    crate::core::remote::percent_encode_userinfo(export)
                ));
            }
            if *mount_port != 0 {
                query.push(format!("mountport={mount_port}"));
            }
            if *uid != 0 {
                query.push(format!("uid={uid}"));
            }
            if *gid != 0 {
                query.push(format!("gid={gid}"));
            }
            if !query.is_empty() {
                url.push('?');
                url.push_str(&query.join("&"));
            }
            Some(url)
        }
        RemoteEndpoint::Local(_) | RemoteEndpoint::Nfs(_) => None,
    }
}

/// True when a server listing entry refers to the URL's leaf name.
///
/// A URL leaf is percent-encoded (`report%20final.pdf`) while servers list the decoded name
/// (`report final.pdf`), so the two are compared in decoded form; the raw form is also accepted
/// for servers that name files literally with percent escapes.
pub fn remote_name_matches(listed: &str, url_leaf: &str) -> bool {
    listed == url_leaf || listed == crate::core::remote::percent_decode(url_leaf)
}

/// Size of the remote file in bytes, or `None` when the server has no such file.
pub fn remote_file_size(endpoint: &RemoteEndpoint) -> Result<Option<u64>, String> {
    match endpoint {
        RemoteEndpoint::Sftp { .. } => match remote_sftp_stat(endpoint) {
            Ok(attributes) => Ok(Some(attributes.size.unwrap_or(0))),
            Err(error) if sftp_error_is_not_found(&error) => Ok(None),
            Err(error) => Err(error),
        },
        RemoteEndpoint::Nfs3 { .. } => match remote_nfs_stat(endpoint) {
            Ok(attributes) => Ok(Some(attributes.size)),
            Err(error) if nfs_error_is_not_found(&error) => Ok(None),
            Err(error) => Err(error),
        },
        _ => {
            let name = remote_file_name(remote_endpoint_path(endpoint));
            Ok(remote_listing(endpoint)?
                .into_iter()
                .find(|entry| remote_name_matches(&entry.name, &name))
                .map(|entry| entry.size))
        }
    }
}

/// True when the remote path already exists (file or directory).
pub fn remote_path_exists(endpoint: &RemoteEndpoint) -> Result<bool, String> {
    match endpoint {
        RemoteEndpoint::Sftp { .. } => match remote_sftp_stat(endpoint) {
            Ok(_) => Ok(true),
            Err(error) if sftp_error_is_not_found(&error) => Ok(false),
            Err(error) => Err(error),
        },
        RemoteEndpoint::Nfs3 { .. } => match remote_nfs_stat(endpoint) {
            Ok(_) => Ok(true),
            Err(error) if nfs_error_is_not_found(&error) => Ok(false),
            Err(error) => Err(error),
        },
        _ => {
            if remote_endpoint_path(endpoint).trim_matches('/').is_empty() {
                return Ok(true); // the server root always exists
            }
            let name = remote_file_name(remote_endpoint_path(endpoint));
            Ok(remote_listing(endpoint)?
                .into_iter()
                .any(|entry| remote_name_matches(&entry.name, &name)))
        }
    }
}

/// First free `name (N).ext` remote path, starting at `N = 1` (remote counterpart of
/// [`crate::core::conflict::generate_renamed_path`], which only probes local paths).
pub fn unique_remote_path(endpoint: &RemoteEndpoint) -> Result<RemoteEndpoint, String> {
    let path = remote_endpoint_path(endpoint);
    for index in 1..10_000u32 {
        let candidate = remote_renamed(path, index);
        let candidate_endpoint = remote_endpoint_with_path(endpoint, &candidate);
        if !remote_exists_with_injection(&candidate_endpoint)? {
            return Ok(candidate_endpoint);
        }
    }
    Err("cannot find a free remote name after 9999 attempts".to_owned())
}

/// Existence probe used by the engine and by [`unique_remote_path`]; honours the test injection.
pub(crate) fn remote_exists_with_injection(endpoint: &RemoteEndpoint) -> Result<bool, String> {
    if let Some(probe) = INJECTED_REMOTE_PROBE
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().cloned())
    {
        return probe(endpoint);
    }
    remote_path_exists(endpoint)
}

/// Parent remote directory of `path` (`/` for a top-level file, `.` for a bare name).
pub(crate) fn remote_parent(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(index) => path[..index].to_owned(),
        None => ".".to_owned(),
    }
}

/// Last path segment of a remote path.
pub(crate) fn remote_file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

/// `name (index).ext` for a remote path.
fn remote_renamed(path: &str, index: u32) -> String {
    let parent = remote_parent(path);
    let name = remote_file_name(path);
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name.as_str(), ""),
    };
    let renamed = format!("{stem} ({index}){extension}");
    if parent == "/" {
        format!("/{renamed}")
    } else if parent.is_empty() || parent == "." {
        renamed
    } else {
        format!("{parent}/{renamed}")
    }
}

/// One directory listing of the endpoint's parent: `(leaf name, size)` entries.
fn remote_listing(endpoint: &RemoteEndpoint) -> Result<Vec<RemoteListEntry>, String> {
    let parent = remote_parent(remote_endpoint_path(endpoint));
    list_remote_directory(&remote_endpoint_with_path(endpoint, &parent))
}

pub(crate) fn list_remote_directory(endpoint: &RemoteEndpoint) -> Result<Vec<RemoteListEntry>, String> {
    let directory = remote_endpoint_path(endpoint);
    match endpoint.clone() {
        RemoteEndpoint::Ftp {
            host,
            port,
            user,
            pass,
            use_ssl,
            ..
        } => {
            let client =
                FtpClient::new().map_err(|error| format!("FTP initialization failed: {error}"))?;
            let session = client
                .connect_with_options(
                    &host,
                    port,
                    user.as_deref(),
                    pass.as_deref(),
                    use_ssl,
                    site_connect_options(&host, port, user.as_deref()),
                )
                .map_err(|error| format!("FTP connection to {host}:{port} failed: {error}"))?;
            Ok(session
                .list_directory(directory)?
                .into_iter()
                .map(|entry| RemoteListEntry {
                    name: entry.name,
                    size: entry.size,
                    is_directory: entry.is_directory,
                })
                .collect())
        }
        RemoteEndpoint::WebDav {
            host,
            port,
            user,
            pass,
            use_ssl,
            ..
        } => {
            let (_, accept_untrusted) = site_connect_flags(&host, port, user.as_deref());
            let session = WebDavSession::connect(
                &host,
                port,
                use_ssl,
                user.as_deref(),
                pass.as_deref(),
                accept_untrusted,
                "/",
                60,
            )
            .map_err(|error| format!("WebDAV connection to {host}:{port} failed: {error}"))?;
            Ok(session
                .list_directory(directory)?
                .into_iter()
                .map(|entry| RemoteListEntry {
                    name: entry.name,
                    size: entry.size,
                    is_directory: entry.is_directory,
                })
                .collect())
        }
        RemoteEndpoint::Nfs3 {
            host,
            port,
            mount_port,
            export,
            uid,
            gid,
            ..
        } => {
            let client = NfsClient::new()
                .map_err(|error| format!("NFS initialization failed: {error}"))?;
            let mut session = client
                .connect(&host, port, mount_port, &export, uid, gid)
                .map_err(|error| format!("NFS mount of '{export}' on {host} failed: {error}"))?;
            let listing = session.list_directory(directory).map_err(|error| {
                format!("NFS READDIRPLUS '{directory}' on {host} failed: {error}")
            });
            session.disconnect("listing complete");
            Ok(listing?
                .into_iter()
                .map(|entry| RemoteListEntry {
                    name: entry.name,
                    size: entry.size,
                    is_directory: entry.is_directory,
                })
                .collect())
        }
        RemoteEndpoint::Sftp { host, port, user, pass, .. } => {
            let client = SftpClient::new()?;
            let mut session = client.connect(&host, port, user.as_deref().unwrap_or(""), pass.as_deref())?;
            let entries = session.list_directory(directory);
            session.disconnect("listing complete");
            Ok(entries?.into_iter().filter(|entry| !entry.is_symlink).map(|entry| RemoteListEntry {
                name: entry.name,
                size: entry.size,
                is_directory: entry.is_directory,
            }).collect())
        }
        _ => Err("the endpoint is not a listable remote endpoint".to_owned()),
    }
}

/// File-system entry shared by protocol directory listings.
pub(crate) struct RemoteListEntry {
    pub name: String,
    pub size: u64,
    pub is_directory: bool,
}

fn remote_sftp_stat(
    endpoint: &RemoteEndpoint,
) -> Result<crate::core::remote::ssh::sftp::SftpAttrs, String> {
    let RemoteEndpoint::Sftp {
        host,
        port,
        user,
        pass,
        path,
    } = endpoint
    else {
        return Err("the endpoint is not an SFTP endpoint".to_owned());
    };
    let client = SftpClient::new().map_err(|error| format!("SFTP initialization failed: {error}"))?;
    let mut session = client
        .connect(host, *port, user.as_deref().unwrap_or(""), pass.as_deref())
        .map_err(|error| format!("SFTP connection to {host}:{port} failed: {error}"))?;
    session.stat(path)
}

/// SFTP "no such file" is the only stat error that means "does not exist".
fn sftp_error_is_not_found(message: &str) -> bool {
    message.contains("not found")
}

fn remote_nfs_stat(endpoint: &RemoteEndpoint) -> Result<crate::core::remote::NfsAttrs, String> {
    let RemoteEndpoint::Nfs3 {
        host,
        port,
        mount_port,
        export,
        path,
        uid,
        gid,
    } = endpoint
    else {
        return Err("the endpoint is not an NFSv3 endpoint".to_owned());
    };
    let client = NfsClient::new().map_err(|error| format!("NFS initialization failed: {error}"))?;
    let mut session = client
        .connect(host, *port, *mount_port, export, *uid, *gid)
        .map_err(|error| format!("NFS mount of '{export}' on {host} failed: {error}"))?;
    let result = session.stat(path);
    session.disconnect("stat complete");
    result
}

/// The NFS "no such file" status is the only stat error that means "does not exist".
fn nfs_error_is_not_found(message: &str) -> bool {
    message.contains("no such file")
}

/// Downloads a remote endpoint's own path to a local file.
///
/// Single-leg verification helper for the engine: it re-reads a remote file (the source for a
/// download, the uploaded object for an upload) without reporting progress, because the transfer
/// itself already reported it.
pub fn download_remote_to(
    endpoint: &RemoteEndpoint,
    local_path: &str,
    cancel: &AtomicBool,
    pause: Option<HANDLE>,
) -> Result<u64, String> {
    let path = remote_endpoint_path(endpoint).to_owned();
    download_endpoint_to_local(endpoint, &path, local_path, cancel, pause, &mut |_| {})
}

/// Connects to `endpoint`, downloads `remote_path` into the local `local_path`.
fn download_endpoint_to_local(
    endpoint: &RemoteEndpoint,
    remote_path: &str,
    local_path: &str,
    cancel: &AtomicBool,
    pause: Option<HANDLE>,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, String> {
    match endpoint.clone() {
        RemoteEndpoint::Ftp {
            host,
            port,
            user,
            pass,
            use_ssl,
            ..
        } => {
            let client =
                FtpClient::new().map_err(|error| format!("FTP initialization failed: {error}"))?;
            let session = client
                .connect_with_options(
                    &host,
                    port,
                    user.as_deref(),
                    pass.as_deref(),
                    use_ssl,
                    site_connect_options(&host, port, user.as_deref()),
                )
                .map_err(|error| format!("FTP connection to {host}:{port} failed: {error}"))?;
            session.download_file_streaming(remote_path, local_path, cancel, pause, |bytes| {
                progress(bytes)
            })
        }
        RemoteEndpoint::WebDav {
            host,
            port,
            user,
            pass,
            use_ssl,
            ..
        } => {
            let (_, accept_untrusted) = site_connect_flags(&host, port, user.as_deref());
            let session = WebDavSession::connect(
                &host,
                port,
                use_ssl,
                user.as_deref(),
                pass.as_deref(),
                accept_untrusted,
                "/",
                60,
            )
            .map_err(|error| format!("WebDAV connection to {host}:{port} failed: {error}"))?;
            session.download_file_streaming(remote_path, local_path, cancel, pause, |bytes| {
                progress(bytes)
            })
        }
        RemoteEndpoint::Sftp {
            host,
            port,
            user,
            pass,
            ..
        } => {
            let client = SftpClient::new()
                .map_err(|error| format!("SFTP initialization failed: {error}"))?;
            let mut session = client
                .connect(&host, port, user.as_deref().unwrap_or(""), pass.as_deref())
                .map_err(|error| format!("SFTP connection to {host}:{port} failed: {error}"))?;
            session.download_file_streaming(remote_path, local_path, cancel, pause, |bytes| {
                progress(bytes)
            })
        }
        RemoteEndpoint::Nfs3 {
            host,
            port,
            mount_port,
            export,
            uid,
            gid,
            ..
        } => {
            let client = NfsClient::new()
                .map_err(|error| format!("NFS initialization failed: {error}"))?;
            let mut session = client
                .connect(&host, port, mount_port, &export, uid, gid)
                .map_err(|error| format!("NFS mount of '{export}' on {host} failed: {error}"))?;
            let result = session.download_file_streaming(remote_path, local_path, cancel, pause, |bytes| {
                progress(bytes)
            });
            session.disconnect("relay download complete");
            result
        }
        _ => Err("the relay source is not a remote endpoint".to_owned()),
    }
}

// ---------------------------------------------------------------------------------------------
// Test injection (no live network required).
// ---------------------------------------------------------------------------------------------

/// Factory used to substitute the production legs in tests.
pub type RelayLegsFactory = Arc<dyn Fn() -> Box<dyn RelayLegs> + Send + Sync>;

static INJECTED_RELAY_LEGS: Mutex<Option<RelayLegsFactory>> = Mutex::new(None);

/// Test seam: replaces the remote existence probe (conflict policy / unique remote names) so the
/// engine's remote conflict handling can be exercised without a live server.
pub type RemoteProbe = Arc<dyn Fn(&RemoteEndpoint) -> Result<bool, String> + Send + Sync>;

static INJECTED_REMOTE_PROBE: Mutex<Option<RemoteProbe>> = Mutex::new(None);

/// Installs a remote-existence probe for subsequent transfers (integration-test hook only).
#[doc(hidden)]
pub fn inject_remote_probe(probe: RemoteProbe) {
    if let Ok(mut guard) = INJECTED_REMOTE_PROBE.lock() {
        *guard = Some(probe);
    }
}

/// Removes an injected remote-existence probe again.
#[doc(hidden)]
pub fn clear_remote_probe() {
    if let Ok(mut guard) = INJECTED_REMOTE_PROBE.lock() {
        *guard = None;
    }
}

/// Replaces the legs used by subsequent engine relay transfers (integration-test hook only).
#[doc(hidden)]
pub fn inject_relay_legs(factory: RelayLegsFactory) {
    if let Ok(mut guard) = INJECTED_RELAY_LEGS.lock() {
        *guard = Some(factory);
    }
}

/// Removes an injected leg factory again.
#[doc(hidden)]
pub fn clear_injected_relay_legs() {
    if let Ok(mut guard) = INJECTED_RELAY_LEGS.lock() {
        *guard = None;
    }
}

/// Legs for one transfer: the injected factory in tests, otherwise the real FTP/WebDAV legs.
pub(crate) fn relay_legs_for(
    source: &RemoteEndpoint,
    destination: &RemoteEndpoint,
) -> Box<dyn RelayLegs> {
    let injected = INJECTED_RELAY_LEGS
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().cloned());
    if let Some(factory) = injected {
        return factory();
    }
    Box::new(RemoteRelayLegs::new(source.clone(), destination.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::handle::test_support::TestDir;

    #[test]
    fn staging_artifacts_are_recognised() {
        assert!(is_staging_artifact("supercopy-relay-12-1-99.part"));
        assert!(is_staging_artifact("report.pdf.supercopy_tmp_12_3"));
        assert!(!is_staging_artifact("report.pdf"));
        assert!(!is_staging_artifact("report.pdf.part"));
        assert!(!is_staging_artifact("supercopy-relay-12-1-99.txt"));
    }

    #[test]
    fn reaper_removes_only_stale_staging_files() {
        let dir = TestDir::new("relay_reaper");
        std::fs::write(dir.join("supercopy-relay-12-1-99.part"), b"x").unwrap();
        std::fs::write(dir.join("dest.txt.supercopy_tmp_12_3"), b"x").unwrap();
        std::fs::write(dir.join("keep.txt"), b"x").unwrap();
        // Age zero qualifies every staging artefact; ordinary files are never removed.
        assert_eq!(reap_stale_staging_files(dir.path(), Duration::ZERO), 2);
        assert!(dir.path().join("keep.txt").exists());
        // A fresh staging file is preserved by the production threshold.
        std::fs::write(dir.path().join("supercopy-relay-99-1-1.part"), b"x").unwrap();
        assert_eq!(reap_stale_staging_files(dir.path(), STAGING_REAP_MIN_AGE), 0);
        assert!(dir.path().join("supercopy-relay-99-1-1.part").exists());
    }

    #[test]
    fn reaper_removes_destination_staging_siblings_only() {
        let dir = TestDir::new("relay_reaper_siblings");
        let destination = dir.join("report.pdf");
        std::fs::write(&destination, b"dest").unwrap();
        std::fs::write(dir.join("report.pdf.supercopy_tmp_1_1"), b"old").unwrap();
        std::fs::write(dir.join("report.pdf.bak"), b"keep").unwrap();
        std::fs::write(dir.join("other.pdf.supercopy_tmp_1_1"), b"keep").unwrap();
        assert_eq!(reap_stale_staging_siblings(&destination, Duration::ZERO), 1);
        assert!(!dir.path().join("report.pdf.supercopy_tmp_1_1").exists());
        assert!(dir.path().join("report.pdf.bak").exists());
        assert!(dir.path().join("other.pdf.supercopy_tmp_1_1").exists());
    }

    #[test]
    fn probe_compares_decoded_names() {
        // A URL leaf is percent-encoded; the server lists the decoded name.
        assert!(remote_name_matches("report final.pdf", "report%20final.pdf"));
        assert!(remote_name_matches("report%20final.pdf", "report%20final.pdf"));
        assert!(remote_name_matches("plain.txt", "plain.txt"));
        assert!(!remote_name_matches("other.txt", "plain.txt"));
        assert!(!remote_name_matches("report-final.pdf", "report%20final.pdf"));
    }
}
