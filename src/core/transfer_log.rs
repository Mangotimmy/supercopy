//! UI-free per-transfer file log with capped history.
//!
//! This is the engine-side writer for the Behaviour/Advanced page logging settings:
//! `file_log_enabled`, `error_log_enabled`, `log_path`, `log_verbosity`, `history_count`,
//! `log_src_hash`, `log_acl_errors` and `log_ads_errors`. It never touches UI code: the engine
//! writes one line per completed/failed item and the optional ACL/ADS diagnostics.
//!
//! Format (stable, one record per line):
//! `OK  source="..." dest="..." bytes=N [hash=<algo>:<hex>]`
//! `ERR source="..." error="..."`
//! `WARN source="..." acl|ads error="..."`
//!
//! `history_count > 0` keeps at most that many lines in the file: after every append the oldest
//! lines are dropped, so a long-running transfer cannot grow the log without bound.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use crate::core::hash::{FileHasher, HashAlgo};
use crate::core::remote::mask_url_password;
use crate::core::types::CopyOptions;

/// Effective logging configuration derived from [`CopyOptions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferLogConfig {
    /// Master switch. The writer is also enabled when only `error_log_enabled` is on.
    pub enabled: bool,
    /// Destination file (empty = writer disabled).
    pub path: String,
    /// 0 = errors only, 1 = one line per file, 2 = verbose (hash details).
    pub verbosity: u8,
    /// Maximum retained lines; 0 = unlimited.
    pub history_count: u32,
    /// Write failed items.
    pub error_log: bool,
    /// Include the source hash on success lines.
    pub log_src_hash: bool,
    /// Write ACL copy diagnostics.
    pub log_acl_errors: bool,
    /// Write alternate-stream diagnostics.
    pub log_ads_errors: bool,
    /// Hash algorithm for `log_src_hash`.
    pub hash_algo: HashAlgo,
}

impl TransferLogConfig {
    /// Builds the writer configuration from engine options.
    ///
    /// `file_log_enabled` is the master switch, but an explicit `error_log` request also opens the
    /// writer so error logging works even when the success log is off (the UI forwards
    /// `error_log_enabled` independently).
    pub fn from_options(options: &CopyOptions) -> Self {
        let path = options.file_log_path.trim().to_owned();
        Self {
            enabled: (options.file_log_enabled || options.error_log) && !path.is_empty(),
            path,
            verbosity: options.log_verbosity,
            history_count: options.history_count,
            error_log: options.error_log,
            log_src_hash: options.log_src_hash,
            log_acl_errors: options.log_acl_errors,
            log_ads_errors: options.log_ads_errors,
            hash_algo: options.hash_algo,
        }
    }

    /// True when this configuration would write anything at all.
    pub fn is_active(&self) -> bool {
        self.enabled && !self.path.is_empty()
    }
}

/// Engine-side transfer log writer (see the module documentation for the format).
pub struct TransferLog {
    config: TransferLogConfig,
    line_count: usize,
}

impl TransferLog {
    /// Opens the configured log (creating parent directories). `None` when logging is disabled or
    /// the file cannot be opened — logging must never fail a transfer.
    pub fn open(config: TransferLogConfig) -> Option<Self> {
        if !config.is_active() {
            return None;
        }
        if let Some(parent) = Path::new(&config.path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&config.path)
            .ok()?;
        let line_count = if config.history_count > 0 {
            log_line_count(&config.path)
        } else {
            0
        };
        Some(Self { config, line_count })
    }

    /// Configuration this writer was created with.
    pub fn config(&self) -> &TransferLogConfig {
        &self.config
    }

    /// Records one completed item. `verbosity == 0` keeps the log to errors only.
    ///
    /// Every URL-shaped field is masked (`mask_url_password`) before it reaches the file: the log
    /// is a plain-text artefact a user may share, so it must never contain a remote password —
    /// neither the one typed into the URL nor one resolved from the saved site.
    pub fn record_success(&mut self, source: &str, destination: &str, bytes: u64) {
        let computed = if self.config.verbosity > 0
            && (self.config.log_src_hash || self.config.verbosity >= 2)
        {
            source_hash(source, self.config.hash_algo)
        } else {
            None
        };
        self.record_success_with_hash(source, destination, bytes, computed.as_deref());
    }

    /// Records one completed item with an already-computed hash (so callers can compute hashes
    /// outside the log mutex without stalling other worker threads).
    pub fn record_success_with_hash(
        &mut self,
        source: &str,
        destination: &str,
        bytes: u64,
        precomputed_hash: Option<&[u8]>,
    ) {
        if self.config.verbosity == 0 {
            return;
        }
        let mut line = format!(
            "OK  source=\"{}\" dest=\"{}\" bytes={}",
            escape(&mask_url_password(source)),
            escape(&mask_url_password(destination)),
            bytes
        );
        if self.config.log_src_hash || self.config.verbosity >= 2 {
            if let Some(hash) = precomputed_hash {
                line.push_str(&format!(
                    " hash={}:{}",
                    self.config.hash_algo.key(),
                    crate::core::hash::to_hex(hash)
                ));
            }
        }
        self.append(&line);
    }

    /// Records one failed item (`error_log_enabled`).
    pub fn record_failure(&mut self, source: &str, error: &str) {
        if !self.config.error_log {
            return;
        }
        let line = format!(
            "ERR source=\"{}\" error=\"{}\"",
            escape(&mask_url_password(source)),
            escape(&mask_url_password(error))
        );
        self.append(&line);
    }

    /// Records a non-fatal ACL copy diagnostic (`log_acl_errors`).
    pub fn record_acl_error(&mut self, source: &str, error: &str) {
        if !self.config.log_acl_errors {
            return;
        }
        self.append(&format!(
            "WARN source=\"{}\" acl error=\"{}\"",
            escape(&mask_url_password(source)),
            escape(&mask_url_password(error))
        ));
    }

    /// Records a non-fatal alternate-stream diagnostic (`log_ads_errors`).
    pub fn record_ads_error(&mut self, source: &str, error: &str) {
        if !self.config.log_ads_errors {
            return;
        }
        self.append(&format!(
            "WARN source=\"{}\" ads error=\"{}\"",
            escape(&mask_url_password(source)),
            escape(&mask_url_password(error))
        ));
    }

    /// Records a non-fatal post-transfer warning (e.g. a Move source that could not be removed).
    ///
    /// The transfer itself succeeded, so this is a `WARN` line, not an `ERR` one.
    pub fn record_warning(&mut self, source: &str, message: &str) {
        self.append(&format!(
            "WARN source=\"{}\" message=\"{}\"",
            escape(&mask_url_password(source)),
            escape(&mask_url_password(message))
        ));
    }

    /// Appends one line and amortizes `history_count` trimming to avoid O(N * limit) rewrites.
    fn append(&mut self, line: &str) {
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.config.path)
        else {
            return;
        };
        let _ = writeln!(file, "{line}");
        drop(file);
        self.line_count = self.line_count.saturating_add(1);
        let limit = self.config.history_count as usize;
        let hysteresis = (limit / 2).max(256);
        if limit > 0 && self.line_count > limit.saturating_add(hysteresis) {
            trim_history(&self.config.path, limit);
            self.line_count = limit;
        }
    }
}

impl Drop for TransferLog {
    fn drop(&mut self) {
        let limit = self.config.history_count as usize;
        if limit > 0 && self.line_count > limit {
            trim_history(&self.config.path, limit);
            self.line_count = limit;
        }
    }
}

/// Reads the log file and keeps only the newest `limit` lines using buffered writing.
fn trim_history(path: &str, limit: usize) {
    if limit == 0 {
        return;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let lines: Vec<String> = BufReader::new(file).lines().map_while(Result::ok).collect();
    if lines.len() <= limit {
        return;
    }
    let keep = &lines[lines.len() - limit..];
    if let Ok(out) = std::fs::File::create(path) {
        let mut writer = std::io::BufWriter::new(out);
        for line in keep {
            let _ = writeln!(writer, "{line}");
        }
        let _ = writer.flush();
    }
}

/// Counts the lines currently in a log file (test/diagnostic helper).
pub fn log_line_count(path: &str) -> usize {
    std::fs::File::open(path)
        .map(|file| BufReader::new(file).lines().map_while(Result::ok).count())
        .unwrap_or(0)
}

fn escape(value: &str) -> String {
    value.replace('"', "'").replace(['\r', '\n'], " ")
}

fn source_hash(path: &str, algo: HashAlgo) -> Option<Vec<u8>> {
    let extended = crate::core::path_utils::to_extended_path(path);
    let mut file = std::fs::File::open(&extended).ok()?;
    let mut hasher = FileHasher::new(algo);
    let mut buffer = [0u8; 64 * 1024];
    loop {
        use std::io::Read;
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]).ok()?;
    }
    hasher.finish().ok()
}
