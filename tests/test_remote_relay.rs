//! Integration tests for the remote?emote relay (FTP/FTPS ??WebDAV/WebDAVS).
//!
//! No live network is used: [`RelayLegs`](supercopy::core::relay::RelayLegs) is injected with fake
//! legs for both the relay core and the engine. The tests prove the staging-hop contract:
//! unique local staging under the documented directory, removal on every exit path (success,
//! failure, cancel, pause-then-cancel), verify hashing the staged file, Move deleting the remote
//! source only after a successful upload, progress forwarding, masked leg errors, and that no
//! remote URL is ever handed to a leg as a local path.

mod common;
use common::TestTempDir;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

use supercopy::core::engine::{failure_details, CopyEngine};
use supercopy::core::hash::{digest, HashAlgo};
use supercopy::core::path_utils::is_remote_url;
use supercopy::core::relay::{
    clear_injected_relay_legs, clear_remote_probe, inject_relay_legs, inject_remote_probe,
    relay_staging_directory, run_relay, RelayError, RelayLeg, RelayLegs, RelayRequest, RelayResult,
};
use supercopy::core::remote::RemoteEndpoint;
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{
    ConflictPolicy, CopyOptions, ItemStatusCallback, JobItem, JobKind,
};

const PAYLOAD: &[u8] = b"remote relay payload bytes";

/// `HANDLE` is not `Send`; signalling the pause event from the test's canceller thread is safe
/// because the handle stays valid for the whole test.
#[derive(Clone, Copy)]
struct SendEvent(HANDLE);
unsafe impl Send for SendEvent {}

impl SendEvent {
    fn signal(self) {
        // SAFETY: the caller keeps the event alive for the duration of the test.
        let _ = unsafe { SetEvent(self.0) };
    }
}

#[derive(Default)]
struct RelayLog {
    order: Vec<&'static str>,
    download_paths: Vec<String>,
    upload_paths: Vec<String>,
    pause_handle_seen: bool,
}

impl RelayLog {
    fn order_text(&self) -> String {
        self.order.join(",")
    }
}

struct FakeConfig {
    payload: Vec<u8>,
    fail_download: Option<String>,
    fail_upload: Option<String>,
    fail_delete: Option<String>,
    wait_for_cancel: bool,
    wait_on_pause: bool,
    /// Sets the cancel flag from inside the upload leg and reports a cancelled transfer.
    cancel_in_upload: bool,
    /// Sets the cancel flag from inside the upload leg but reports a successful upload
    /// (cancellation arrives after the bytes reached the destination).
    cancel_after_upload: bool,
    /// Destination-verification failure (`verify_destination`).
    fail_verify_destination: Option<String>,
    /// Server-reported destination size override (simulates a truncated upload).
    destination_size: Option<u64>,
}

impl Default for FakeConfig {
    fn default() -> Self {
        Self {
            payload: PAYLOAD.to_vec(),
            fail_download: None,
            fail_upload: None,
            fail_delete: None,
            wait_for_cancel: false,
            wait_on_pause: false,
            cancel_in_upload: false,
            cancel_after_upload: false,
            fail_verify_destination: None,
            destination_size: None,
        }
    }
}

/// Shared `verify_destination` behaviour for both fake leg types.
fn fake_verify_destination(
    config: &FakeConfig,
    log: &Mutex<RelayLog>,
    expected_size: u64,
    expected_hash: Option<&[u8]>,
) -> Result<(), String> {
    log.lock().unwrap().order.push("verify_destination");
    if let Some(message) = &config.fail_verify_destination {
        return Err(message.clone());
    }
    let reported = config.destination_size.unwrap_or(expected_size);
    if reported != expected_size {
        return Err(format!(
            "the destination holds {reported} bytes but {expected_size} bytes were uploaded"
        ));
    }
    if let Some(expected_hash) = expected_hash {
        let actual = digest(HashAlgo::Sha256, &config.payload);
        if actual.as_slice() != expected_hash {
            return Err("the re-read destination hash does not match the source hash".to_owned());
        }
    }
    Ok(())
}

struct FakeLegs {
    config: Arc<FakeConfig>,
    log: Arc<Mutex<RelayLog>>,
    started: Arc<(Mutex<bool>, Condvar)>,
}

impl FakeLegs {
    fn signal_started(&self) {
        let (lock, condition) = &*self.started;
        let mut started = lock.lock().unwrap();
        *started = true;
        condition.notify_all();
    }

    fn cancel_if_requested(cancel: &AtomicBool) -> Result<(), String> {
        if cancel.load(Ordering::SeqCst) {
            Err("Operation cancelled".to_string())
        } else {
            Ok(())
        }
    }
}

impl RelayLegs for FakeLegs {
    fn download(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        let mut log = self.log.lock().unwrap();
        log.order.push("download");
        log.download_paths.push(staging_path.to_string());
        log.pause_handle_seen |= pause.is_some();
        drop(log);
        self.signal_started();

        if self.config.wait_for_cancel {
            while !cancel.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            return Err("Operation cancelled".to_string());
        }
        if self.config.wait_on_pause {
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return Err("Operation cancelled".to_string());
                }
                match pause {
                    // SAFETY: the pause event is owned by the engine/test and lives across the wait.
                    Some(pause_event) => unsafe {
                        WaitForSingleObject(pause_event, 20);
                    },
                    None => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
        Self::cancel_if_requested(cancel)?;
        if let Some(message) = &self.config.fail_download {
            return Err(message.clone());
        }
        std::fs::write(staging_path, &self.config.payload)
            .map_err(|error| format!("fake download write failed: {error}"))?;
        let length = self.config.payload.len() as u64;
        if length > 0 {
            progress(length);
        }
        Ok(length)
    }

    fn upload(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        {
            let mut log = self.log.lock().unwrap();
            log.order.push("upload");
            log.upload_paths.push(staging_path.to_string());
            log.pause_handle_seen |= pause.is_some();
        }
        if self.config.cancel_in_upload {
            cancel.store(true, Ordering::SeqCst);
            return Err("Operation cancelled".to_string());
        }
        Self::cancel_if_requested(cancel)?;
        if let Some(message) = &self.config.fail_upload {
            return Err(message.clone());
        }
        let staged = std::fs::read(staging_path)
            .map_err(|error| format!("fake upload read failed: {error}"))?;
        assert_eq!(
            staged, self.config.payload,
            "the upload leg must receive exactly the downloaded staging bytes"
        );
        let length = staged.len() as u64;
        if length > 0 {
            progress(length);
        }
        if self.config.cancel_after_upload {
            cancel.store(true, Ordering::SeqCst);
        }
        Ok(length)
    }

    fn delete_source(&mut self) -> Result<(), String> {
        self.log.lock().unwrap().order.push("delete_source");
        match &self.config.fail_delete {
            Some(message) => Err(message.clone()),
            None => Ok(()),
        }
    }

    fn verify_destination(
        &mut self,
        expected_size: u64,
        expected_hash: Option<&[u8]>,
        _hash_algo: HashAlgo,
        _scratch_path: &str,
        _cancel: &AtomicBool,
    ) -> Result<(), String> {
        fake_verify_destination(&self.config, &self.log, expected_size, expected_hash)
    }
}

struct RelayFixture {
    dir: TestTempDir,
    log: Arc<Mutex<RelayLog>>,
    started: Arc<(Mutex<bool>, Condvar)>,
    config: Arc<FakeConfig>,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Vec<u64>>>,
}

impl RelayFixture {
    fn new(tag: &str, config: FakeConfig) -> Self {
        Self {
            dir: TestTempDir::new(tag),
            log: Arc::new(Mutex::new(RelayLog::default())),
            started: Arc::new((Mutex::new(false), Condvar::new())),
            config: Arc::new(config),
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn staging_directory(&self) -> PathBuf {
        PathBuf::from(self.dir.join_str("staging"))
    }

    fn legs(&self) -> FakeLegs {
        FakeLegs {
            config: Arc::clone(&self.config),
            log: Arc::clone(&self.log),
            started: Arc::clone(&self.started),
        }
    }

    fn request(&self, verify: bool, remove_source: bool, pause: Option<HANDLE>) -> RelayRequest<'_> {
        RelayRequest {
            verify,
            hash_algo: HashAlgo::Sha256,
            remove_source_on_success: remove_source,
            staging_directory: Some(self.staging_directory()),
            cancel: self.cancel.as_ref(),
            pause,
            total_bytes: 0,
        }
    }

    fn run(&self, request: &RelayRequest<'_>) -> Result<RelayResult, RelayError> {
        let mut legs = self.legs();
        let progress = Arc::clone(&self.progress);
        run_relay(&mut legs, request, &mut |bytes| {
            progress.lock().unwrap().push(bytes)
        })
    }

    fn staging_leftovers(&self) -> Vec<String> {
        std::fs::read_dir(self.staging_directory())
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[test]
fn staging_directory_is_local_and_writable_with_a_documented_name() {
    let directory = relay_staging_directory();
    let display = directory.to_string_lossy().into_owned();
    assert!(!is_remote_url(&display), "staging must be local: {display}");
    assert!(
        display.to_lowercase().contains("supercopy"),
        "staging directory must be the documented SuperCopy location: {display}"
    );

    std::fs::create_dir_all(&directory).expect("create the staging directory");
    let probe = directory.join(format!("write-probe-{}.tmp", std::process::id()));
    std::fs::write(&probe, b"probe").expect("the staged directory must be writable");
    std::fs::remove_file(&probe).expect("remove the staging probe");
}

#[test]
fn success_removes_the_staging_file_and_uploads_the_staged_bytes() {
    let fixture = RelayFixture::new("relay_success", FakeConfig::default());
    let result = fixture
        .run(&fixture.request(false, false, None))
        .expect("relay succeeds");

    assert_eq!(result.bytes_uploaded, PAYLOAD.len() as u64);
    assert!(result.staged_hash.is_none());
    assert!(
        !is_remote_url(&result.staging_path),
        "the staging path must be local: {}",
        result.staging_path
    );
    assert!(
        !std::path::Path::new(&result.staging_path).exists(),
        "the staging file must be removed on success"
    );
    assert!(fixture.staging_leftovers().is_empty());
    assert_eq!(fixture.log.lock().unwrap().order_text(), "download,upload");
    // Without a known total size the two legs count on one continuous scale (download bytes, then
    // downloaded + uploaded), so the upload phase can never reset progress back to zero.
    let progress = fixture.progress.lock().unwrap().clone();
    assert_eq!(
        progress,
        vec![PAYLOAD.len() as u64, 2 * PAYLOAD.len() as u64]
    );
}

#[test]
fn staging_files_are_unique_and_removed() {
    let directory = TestTempDir::new("relay_unique");
    let staging_directory = PathBuf::from(directory.join_str("staging"));
    let config = Arc::new(FakeConfig::default());
    let log = Arc::new(Mutex::new(RelayLog::default()));
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let progress = Arc::new(Mutex::new(Vec::new()));
    let cancel = AtomicBool::new(false);

    let mut paths = Vec::new();
    for _ in 0..2 {
        let mut legs = FakeLegs {
            config: Arc::clone(&config),
            log: Arc::clone(&log),
            started: Arc::clone(&started),
        };
        let request = RelayRequest {
            verify: false,
            hash_algo: HashAlgo::Sha256,
            remove_source_on_success: false,
            staging_directory: Some(staging_directory.clone()),
            cancel: &cancel,
            pause: None,
            total_bytes: 0,
        };
        let progress_callback = Arc::clone(&progress);
        let result = run_relay(&mut legs, &request, &mut |bytes| {
            progress_callback.lock().unwrap().push(bytes)
        })
        .expect("relay succeeds");
        assert!(!std::path::Path::new(&result.staging_path).exists());
        paths.push(result.staging_path);
    }
    assert_ne!(
        paths[0], paths[1],
        "every relay transfer must use a unique staging file"
    );
}

#[test]
fn verify_hashes_the_staged_file() {
    let fixture = RelayFixture::new("relay_verify", FakeConfig::default());
    let result = fixture
        .run(&fixture.request(true, false, None))
        .expect("relay with verify succeeds");

    assert_eq!(
        result.staged_hash.as_deref(),
        Some(digest(HashAlgo::Sha256, PAYLOAD).as_slice()),
        "verify must hash the local staging file"
    );
    assert!(fixture.staging_leftovers().is_empty());
}

#[test]
fn move_deletes_the_source_only_after_a_successful_upload() {
    let fixture = RelayFixture::new("relay_move", FakeConfig::default());
    fixture
        .run(&fixture.request(false, true, None))
        .expect("relay move succeeds");
    assert_eq!(
        fixture.log.lock().unwrap().order_text(),
        "download,upload,verify_destination,delete_source",
        "a Move must verify the uploaded destination before deleting the remote source"
    );

    let failed_upload = RelayFixture::new(
        "relay_move_upload_fail",
        FakeConfig {
            fail_upload: Some("destination rejected the upload".to_string()),
            ..FakeConfig::default()
        },
    );
    let error = failed_upload
        .run(&failed_upload.request(false, true, None))
        .expect_err("upload failure");
    assert_eq!(error.leg, RelayLeg::Upload);
    assert!(error.describe().contains("upload leg"));
    assert!(!error.cancelled);
    assert_eq!(
        failed_upload.log.lock().unwrap().order_text(),
        "download,upload",
        "a failed upload must never delete the remote source"
    );
    assert!(failed_upload.staging_leftovers().is_empty());
}

#[test]
fn move_refuses_to_delete_the_source_when_the_destination_size_differs() {
    // The upload leg reports success but the server ended up with fewer bytes (truncated write):
    // the source must survive and the error must name the verify leg.
    let fixture = RelayFixture::new(
        "relay_move_destination_size",
        FakeConfig {
            destination_size: Some(PAYLOAD.len() as u64 - 3),
            ..FakeConfig::default()
        },
    );
    let error = fixture
        .run(&fixture.request(false, true, None))
        .expect_err("destination size mismatch");
    assert_eq!(error.leg, RelayLeg::Verify);
    assert!(error.message.contains("bytes"), "{}", error.message);
    assert_eq!(
        fixture.log.lock().unwrap().order_text(),
        "download,upload,verify_destination",
        "a Move must never delete the remote source after a failed destination verification"
    );
    assert!(fixture.staging_leftovers().is_empty());
}

#[test]
fn move_refuses_to_delete_the_source_when_the_destination_hash_differs() {
    let fixture = RelayFixture::new(
        "relay_move_destination_hash",
        FakeConfig {
            fail_verify_destination: Some(
                "the re-read destination hash does not match the source hash".to_string(),
            ),
            ..FakeConfig::default()
        },
    );
    let error = fixture
        .run(&fixture.request(true, true, None))
        .expect_err("destination hash mismatch");
    assert_eq!(error.leg, RelayLeg::Verify);
    assert_eq!(
        fixture.log.lock().unwrap().order_text(),
        "download,upload,verify_destination"
    );
}

#[test]
fn cancel_after_a_successful_upload_is_reported_as_cancelled_without_deleting_the_source() {
    let fixture = RelayFixture::new(
        "relay_cancel_after_upload",
        FakeConfig {
            cancel_after_upload: true,
            ..FakeConfig::default()
        },
    );
    let error = fixture
        .run(&fixture.request(false, true, None))
        .expect_err("cancelled after upload");
    assert!(error.cancelled, "cancel after upload must stay a cancellation");
    assert_eq!(error.leg, RelayLeg::Upload);
    assert_eq!(
        fixture.log.lock().unwrap().order_text(),
        "download,upload",
        "a cancelled Move must not verify or delete the remote source"
    );
    assert!(fixture.staging_leftovers().is_empty());
}

#[test]
fn relay_progress_is_monotonic_across_both_legs() {
    let fixture = RelayFixture::new("relay_progress_monotonic", FakeConfig::default());
    let mut request = fixture.request(false, false, None);
    request.total_bytes = PAYLOAD.len() as u64;
    fixture.run(&request).expect("relay succeeds");

    let progress = fixture.progress.lock().unwrap().clone();
    assert_eq!(
        progress,
        vec![
            PAYLOAD.len() as u64 / 2,
            (PAYLOAD.len() as u64 / 2) * 2
        ],
        "the download half covers 0..50% and the upload half 50..100%"
    );
    assert!(
        progress.windows(2).all(|pair| pair[0] <= pair[1]),
        "relay progress must never move backwards: {progress:?}"
    );
}

#[test]
fn a_remote_staging_directory_is_rejected_without_creating_anything() {
    let fixture = RelayFixture::new("relay_remote_staging", FakeConfig::default());
    let mut request = fixture.request(false, false, None);
    request.staging_directory = Some(PathBuf::from("ftp://alice:secret@host.invalid/tmp"));
    let error = fixture
        .run(&request)
        .expect_err("a remote staging directory must be refused");
    assert_eq!(error.leg, RelayLeg::Staging);
    assert!(
        !fixture.staging_directory().exists() || fixture.staging_leftovers().is_empty(),
        "the rejected request must not leave a staging file behind"
    );
}

#[test]
fn failures_name_the_failing_leg_and_remove_the_staging_file() {
    let fixture = RelayFixture::new(
        "relay_download_fail",
        FakeConfig {
            fail_download: Some("source host refused the connection".to_string()),
            ..FakeConfig::default()
        },
    );
    let error = fixture
        .run(&fixture.request(false, false, None))
        .expect_err("download failure");
    assert_eq!(error.leg, RelayLeg::Download);
    assert!(error.describe().contains("download leg"));
    assert!(!error.cancelled);
    assert_eq!(fixture.log.lock().unwrap().order_text(), "download");
    assert!(fixture.staging_leftovers().is_empty());

    // A Move source delete failure is a warning, not a failed transfer: every byte reached the
    // destination, so the relay succeeds and the caller reports the failed delete as an item
    // warning (matching the single-leg FTP/WebDAV/SFTP/NFS transports).
    let delete_failure = RelayFixture::new(
        "relay_delete_fail",
        FakeConfig {
            fail_delete: Some("source delete rejected".to_string()),
            ..FakeConfig::default()
        },
    );
    let result = delete_failure
        .run(&delete_failure.request(false, true, None))
        .expect("a failed source delete must not fail the transfer");
    assert_eq!(
        result.source_delete_warning.as_deref(),
        Some("source delete rejected")
    );
    assert_eq!(
        delete_failure.log.lock().unwrap().order_text(),
        "download,upload,verify_destination,delete_source"
    );
    assert!(delete_failure.staging_leftovers().is_empty());
}

#[test]
fn cancel_during_either_leg_removes_the_staging_file() {
    let fixture = RelayFixture::new(
        "relay_cancel_download",
        FakeConfig {
            wait_for_cancel: true,
            ..FakeConfig::default()
        },
    );
    // Cancel from another thread shortly after the download leg started.
    let cancel_flag = Arc::clone(&fixture.cancel);
    let started = Arc::clone(&fixture.started);
    let canceller = std::thread::spawn(move || {
        let (lock, condition) = &*started;
        let mut lock = lock.lock().unwrap();
        while !*lock {
            lock = condition
                .wait_timeout(lock, Duration::from_secs(5))
                .unwrap()
                .0;
        }
        drop(lock);
        cancel_flag.store(true, Ordering::SeqCst);
    });
    let error = fixture
        .run(&fixture.request(false, false, None))
        .expect_err("cancelled download");
    canceller.join().unwrap();
    assert!(error.cancelled, "{error:?}");
    assert_eq!(error.leg, RelayLeg::Download);
    assert!(fixture.staging_leftovers().is_empty());

    let upload_cancel = RelayFixture::new(
        "relay_cancel_upload",
        FakeConfig {
            cancel_in_upload: true,
            ..FakeConfig::default()
        },
    );
    let error = upload_cancel
        .run(&upload_cancel.request(false, true, None))
        .expect_err("cancelled upload");
    assert!(error.cancelled);
    assert_eq!(error.leg, RelayLeg::Upload);
    assert!(upload_cancel.staging_leftovers().is_empty());
}

#[test]
fn pause_then_cancel_removes_the_staging_file() {
    let fixture = RelayFixture::new(
        "relay_pause_cancel",
        FakeConfig {
            wait_on_pause: true,
            ..FakeConfig::default()
        },
    );
    // Manual-reset pause event, initially reset (paused), like the engine's event after pause().
    // SAFETY: the event is created and closed by this test.
    let pause_event = unsafe { CreateEventW(None, BOOL(1), BOOL(0), windows::core::PCWSTR::null()) }
        .expect("create pause event");
    let cancel_flag = Arc::clone(&fixture.cancel);
    let pause_raw = SendEvent(pause_event);
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        cancel_flag.store(true, Ordering::SeqCst);
        pause_raw.signal();
    });
    let mut request = fixture.request(false, true, None);
    request.pause = Some(pause_event);
    let error = fixture.run(&request).expect_err("pause-then-cancel");
    canceller.join().unwrap();
    // SAFETY: the event handle is no longer used.
    let _ = unsafe { CloseHandle(pause_event) };

    assert!(error.cancelled, "{error:?}");
    assert!(
        fixture.log.lock().unwrap().pause_handle_seen,
        "the pause event must be forwarded to the legs"
    );
    assert!(
        fixture.staging_leftovers().is_empty(),
        "pause-then-cancel must remove the staging file"
    );
    assert_eq!(fixture.log.lock().unwrap().order_text(), "download");
}

// ---------------------------------------------------------------------------------------------
// Engine-level relay tests with injected legs (no network).
// ---------------------------------------------------------------------------------------------
/// The injected-leg factory is process-global, so engine tests run one at a time.
static RELAY_ENGINE_LOCK: Mutex<()> = Mutex::new(());

fn engine_lock() -> MutexGuard<'static, ()> {
    RELAY_ENGINE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct EngineRelay {
    log: Arc<Mutex<RelayLog>>,
    started: Arc<(Mutex<bool>, Condvar)>,
    config: Arc<FakeConfig>,
}

impl EngineRelay {
    fn new(config: FakeConfig) -> Self {
        let relay = Self {
            log: Arc::new(Mutex::new(RelayLog::default())),
            started: Arc::new((Mutex::new(false), Condvar::new())),
            config: Arc::new(config),
        };
        let log = Arc::clone(&relay.log);
        let started = Arc::clone(&relay.started);
        let config = Arc::clone(&relay.config);
        inject_relay_legs(Arc::new(move || {
            Box::new(EngineFakeLegs {
                config: Arc::clone(&config),
                log: Arc::clone(&log),
                started: Arc::clone(&started),
            })
        }));
        relay
    }

    fn wait_started(&self, engine: &CopyEngine) {
        let (lock, condition) = &*self.started;
        let mut started = lock.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !*started {
            let (guard, timeout) = condition
                .wait_timeout(started, Duration::from_millis(100))
                .unwrap();
            started = guard;
            if timeout.timed_out() && std::time::Instant::now() >= deadline {
                panic!(
                    "the relay legs never started; state={:?} progress={:?} failures={:?}",
                    engine.state(),
                    engine.progress(),
                    failure_details()
                );
            }
        }
    }
}

impl Drop for EngineRelay {
    fn drop(&mut self) {
        clear_injected_relay_legs();
    }
}

struct EngineFakeLegs {
    config: Arc<FakeConfig>,
    log: Arc<Mutex<RelayLog>>,
    started: Arc<(Mutex<bool>, Condvar)>,
}

impl RelayLegs for EngineFakeLegs {
    fn download(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        {
            let mut log = self.log.lock().unwrap();
            log.order.push("download");
            log.download_paths.push(staging_path.to_string());
            log.pause_handle_seen |= pause.is_some();
        }
        let (lock, condition) = &*self.started;
        *lock.lock().unwrap() = true;
        condition.notify_all();

        if self.config.wait_for_cancel {
            while !cancel.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            return Err("Operation cancelled".to_string());
        }
        if self.config.wait_on_pause {
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return Err("Operation cancelled".to_string());
                }
                match pause {
                    // SAFETY: the engine owns the pause event for the duration of the run.
                    Some(pause_event) => unsafe {
                        WaitForSingleObject(pause_event, 20);
                    },
                    None => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
        if cancel.load(Ordering::SeqCst) {
            return Err("Operation cancelled".to_string());
        }
        if let Some(message) = &self.config.fail_download {
            return Err(message.clone());
        }
        std::fs::write(staging_path, &self.config.payload)
            .map_err(|error| format!("fake download write failed: {error}"))?;
        let length = self.config.payload.len() as u64;
        progress(length);
        Ok(length)
    }

    fn upload(
        &mut self,
        staging_path: &str,
        cancel: &AtomicBool,
        _pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        {
            let mut log = self.log.lock().unwrap();
            log.order.push("upload");
            log.upload_paths.push(staging_path.to_string());
        }
        if self.config.cancel_in_upload {
            cancel.store(true, Ordering::SeqCst);
            return Err("Operation cancelled".to_string());
        }
        if cancel.load(Ordering::SeqCst) {
            return Err("Operation cancelled".to_string());
        }
        if let Some(message) = &self.config.fail_upload {
            return Err(message.clone());
        }
        let staged = std::fs::read(staging_path)
            .map_err(|error| format!("fake upload read failed: {error}"))?;
        let length = staged.len() as u64;
        progress(length);
        if self.config.cancel_after_upload {
            cancel.store(true, Ordering::SeqCst);
        }
        Ok(length)
    }

    fn delete_source(&mut self) -> Result<(), String> {
        self.log.lock().unwrap().order.push("delete_source");
        Ok(())
    }

    fn verify_destination(
        &mut self,
        expected_size: u64,
        expected_hash: Option<&[u8]>,
        _hash_algo: HashAlgo,
        _scratch_path: &str,
        _cancel: &AtomicBool,
    ) -> Result<(), String> {
        fake_verify_destination(&self.config, &self.log, expected_size, expected_hash)
    }
}

fn remote_relay_item(id: u64, kind: JobKind, size: u64) -> JobItem {
    JobItem {
        id,
        source: "ftp://alice:secret@source.invalid/files/a.bin".to_string(),
        destination: "webdavs://bob:hunter2@destination.invalid/files/b.bin".to_string(),
        size,
        kind,
        ..JobItem::default()
    }
}

fn engine_options(verify: bool) -> CopyOptions {
    CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0,
        verify,
        ..CopyOptions::default()
    }
}

#[test]
fn engine_relays_remote_to_remote_through_a_staging_file() {
    let _guard = engine_lock();
    let relay = EngineRelay::new(FakeConfig::default());
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(1, JobKind::Copy, PAYLOAD.len() as u64)],
        &engine_options(true)
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        failure_details()
    );
    assert_eq!(engine.progress().completed_bytes, PAYLOAD.len() as u64);
    assert_eq!(engine.progress().failed_files, 0);

    let log = relay.log.lock().unwrap();
    // `engine_options(true)` enables verification, so Copy+Verify must verify the destination too.
    assert_eq!(log.order_text(), "download,upload,verify_destination");
    assert_eq!(log.download_paths.len(), 1);
    assert_eq!(log.upload_paths.len(), 1);
    assert_eq!(log.download_paths[0], log.upload_paths[0]);
    assert!(
        !is_remote_url(&log.download_paths[0]),
        "no remote URL may be handed to a local file API: {}",
        log.download_paths[0]
    );
    assert!(
        !std::path::Path::new(&log.download_paths[0]).exists(),
        "the staging file must be removed when the item completes"
    );
}

#[test]
fn engine_relay_move_deletes_the_source_after_the_upload() {
    let _guard = engine_lock();
    let relay = EngineRelay::new(FakeConfig::default());
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(2, JobKind::Move, PAYLOAD.len() as u64)],
        &engine_options(false)
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(
        relay.log.lock().unwrap().order_text(),
        "download,upload,verify_destination,delete_source"
    );
}

#[test]
fn engine_relay_cancel_after_upload_flips_the_move_to_cancelled_and_keeps_the_source() {
    let _guard = engine_lock();
    let relay = EngineRelay::new(FakeConfig {
        cancel_after_upload: true,
        ..FakeConfig::default()
    });
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(6, JobKind::Move, PAYLOAD.len() as u64)],
        &engine_options(false)
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Cancelled);
    let log = relay.log.lock().unwrap();
    assert_eq!(log.order_text(), "download,upload");
}

#[test]
fn engine_relay_supports_all_four_remote_protocol_combinations() {
    let _guard = engine_lock();
    let pairs = [
        (
            "ftp://alice:secret@source.invalid/a.bin",
            "ftp://bob:hunter2@destination.invalid/b.bin",
        ),
        (
            "ftp://alice:secret@source.invalid/a.bin",
            "webdavs://bob:hunter2@destination.invalid/b.bin",
        ),
        (
            "webdav://alice:secret@source.invalid/a.bin",
            "ftp://bob:hunter2@destination.invalid/b.bin",
        ),
        (
            "webdavs://alice:secret@source.invalid/a.bin",
            "webdav://bob:hunter2@destination.invalid/b.bin",
        ),
    ];
    for (index, (source, destination)) in pairs.into_iter().enumerate() {
        let relay = EngineRelay::new(FakeConfig::default());
        let mut item = remote_relay_item(index as u64 + 10, JobKind::Copy, PAYLOAD.len() as u64);
        item.source = source.to_string();
        item.destination = destination.to_string();
        let mut engine = CopyEngine::new();
        assert!(engine.start(&[item], &engine_options(false)));
        engine.wait();
        assert_eq!(
            engine.state(),
            EngineState::Completed,
            "{source} -> {destination}: {:?}",
            failure_details()
        );
        assert_eq!(relay.log.lock().unwrap().order_text(), "download,upload");
        drop(relay); // clears the injected legs before the next pair
    }
}

#[test]
fn engine_relay_errors_name_the_leg_and_mask_the_credentials() {
    let _guard = engine_lock();
    let _relay = EngineRelay::new(FakeConfig {
        fail_download: Some("source host refused the connection".to_string()),
        ..FakeConfig::default()
    });
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(3, JobKind::Copy, PAYLOAD.len() as u64)],
        &engine_options(false)
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Failed);
    assert_eq!(engine.progress().failed_files, 1);
    let details = failure_details().join("\n");
    assert!(details.contains("download leg"), "{details}");
    assert!(details.contains("alice:***"), "{details}");
    assert!(details.contains("bob:***"), "{details}");
    assert!(!details.contains("secret"), "password leaked: {details}");
    assert!(!details.contains("hunter2"), "password leaked: {details}");
}

#[test]
fn engine_relay_cancel_flips_the_item_to_cancelled_and_removes_staging() {
    let _guard = engine_lock();
    let relay = EngineRelay::new(FakeConfig {
        wait_for_cancel: true,
        ..FakeConfig::default()
    });
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(4, JobKind::Copy, PAYLOAD.len() as u64)],
        &engine_options(false)
    ));
    relay.wait_started(&engine);
    engine.cancel();
    engine.wait();

    assert!(engine.is_cancelled());
    assert_eq!(engine.state(), EngineState::Cancelled);
    let log = relay.log.lock().unwrap();
    assert_eq!(log.order_text(), "download");
    assert!(
        log.download_paths
            .iter()
            .all(|path| !std::path::Path::new(path).exists()),
        "cancel must remove the staging file"
    );
}

#[test]
fn engine_relay_pause_then_cancel_removes_staging_and_passes_the_pause_event() {
    let _guard = engine_lock();
    let relay = EngineRelay::new(FakeConfig {
        wait_on_pause: true,
        ..FakeConfig::default()
    });
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(5, JobKind::Copy, PAYLOAD.len() as u64)],
        &engine_options(false)
    ));
    relay.wait_started(&engine);
    engine.pause();
    assert!(engine.is_paused());
    std::thread::sleep(Duration::from_millis(50));
    engine.cancel();
    engine.wait();

    assert!(engine.is_cancelled());
    assert_eq!(engine.state(), EngineState::Cancelled);
    let log = relay.log.lock().unwrap();
    assert!(log.pause_handle_seen, "the engine must forward its pause event");
    assert_eq!(log.order_text(), "download");
    assert!(
        log.download_paths
            .iter()
            .all(|path| !std::path::Path::new(path).exists()),
        "pause-then-cancel must remove the staging file"
    );
}

// ---------------------------------------------------------------------------------------------
// Remote conflict policy (r-engine advisory): a remote destination URL never reaches the local
// `resolve_conflict_ext` probe, so the engine used to overwrite it regardless of the policy.
// ---------------------------------------------------------------------------------------------

/// Installs a process-global remote-existence probe for one test and clears it on drop.
struct ProbeGuard;

impl ProbeGuard {
    fn new(probe: impl Fn(&RemoteEndpoint) -> Result<bool, String> + Send + Sync + 'static) -> Self {
        inject_remote_probe(Arc::new(probe));
        Self
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        clear_remote_probe();
    }
}

#[test]
fn remote_destination_conflict_skip_keeps_the_existing_remote_file() {
    let _guard = engine_lock();
    let _probe = ProbeGuard::new(|_endpoint| Ok(true));
    let relay = EngineRelay::new(FakeConfig::default());
    let mut options = engine_options(false);
    options.conflict = ConflictPolicy::Skip;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(7, JobKind::Copy, PAYLOAD.len() as u64)],
        &options
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().skipped_files, 1);
    assert_eq!(engine.progress().completed_files, 0);
    assert_eq!(
        relay.log.lock().unwrap().order_text(),
        "",
        "a skipped conflict must never start the relay"
    );
}

#[test]
fn remote_destination_conflict_rename_picks_a_free_remote_name() {
    let _guard = engine_lock();
    let _probe = ProbeGuard::new(|endpoint| match endpoint {
        RemoteEndpoint::WebDav { path, .. } => {
            Ok(path.ends_with("b.bin") || path.ends_with("b (1).bin"))
        }
        _ => Ok(false),
    });
    let relay = EngineRelay::new(FakeConfig::default());
    let mut options = engine_options(false);
    options.conflict = ConflictPolicy::Rename;
    let mut engine = CopyEngine::new();
    let destinations = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&destinations);
    let callback: ItemStatusCallback = Arc::new(move |item: &JobItem| {
        if item.state == supercopy::core::types::ItemState::Done {
            captured.lock().unwrap().push(item.destination.clone());
        }
    });
    engine.set_item_status_callback(Some(callback));
    assert!(engine.start(
        &[remote_relay_item(8, JobKind::Copy, PAYLOAD.len() as u64)],
        &options
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        failure_details()
    );
    assert_eq!(relay.log.lock().unwrap().order_text(), "download,upload");
    let destinations = destinations.lock().unwrap();
    assert_eq!(destinations.len(), 1, "{destinations:?}");
    assert!(
        destinations[0].contains("b (2).bin"),
        "the rename must pick the first free remote name: {}",
        destinations[0]
    );
    assert!(
        destinations[0].starts_with("webdavs://"),
        "the rebuilt destination must keep the protocol: {}",
        destinations[0]
    );
    // The rename must reuse the URL the caller supplied; it must never be rebuilt from the parsed
    // endpoint, which would paste the password resolved from the saved site into the item.
    assert!(
        destinations[0].contains("bob:hunter2@"),
        "the supplied userinfo must survive verbatim: {}",
        destinations[0]
    );
    assert_eq!(
        destinations[0].matches('@').count(),
        1,
        "exactly one authority separator: {}",
        destinations[0]
    );
}

#[test]
fn engine_relay_transfer_log_masks_remote_credentials() {
    // t9 HIGH: the per-transfer file log is a shareable artefact; it must never contain a remote
    // password (typed or resolved from the saved site).
    let _guard = engine_lock();
    let _relay = EngineRelay::new(FakeConfig::default());
    let temp = TestTempDir::new("relay_log_mask");
    let log_path = temp.join_str("relay.log");
    let mut options = engine_options(false);
    options.file_log_enabled = true;
    options.file_log_path = log_path.clone();
    options.log_verbosity = 1;
    options.error_log = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(11, JobKind::Copy, PAYLOAD.len() as u64)],
        &options
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        failure_details()
    );
    let contents = std::fs::read_to_string(&log_path).expect("relay log written");
    assert!(contents.contains("alice:***"), "{contents}");
    assert!(contents.contains("bob:***"), "{contents}");
    assert!(
        !contents.contains("secret"),
        "the transfer log leaked a password: {contents}"
    );
    assert!(
        !contents.contains("hunter2"),
        "the transfer log leaked a password: {contents}"
    );
}

#[test]
fn a_failing_remote_probe_does_not_block_the_transfer() {
    let _guard = engine_lock();
    let _probe = ProbeGuard::new(|_endpoint| Err("the server did not answer".to_string()));
    let relay = EngineRelay::new(FakeConfig::default());
    let mut options = engine_options(false);
    options.conflict = ConflictPolicy::Skip;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[remote_relay_item(9, JobKind::Copy, PAYLOAD.len() as u64)],
        &options
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "a failed existence probe must not turn into a conflict: {:?}",
        failure_details()
    );
    assert_eq!(engine.progress().skipped_files, 0);
    assert_eq!(relay.log.lock().unwrap().order_text(), "download,upload");
}

