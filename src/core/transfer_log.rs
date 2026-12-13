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

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use crate::core::hash::{FileHasher, HashAlgo};
use crate::core::remote::mask_url_password;
use crate::core::types::CopyOptions;

/// Upper bound on `history_count` kept in an in-memory ring buffer so trimming never re-reads the
/// file from disk during normal capped logging while avoiding unbounded RAM for huge limits.
const IN_MEMORY_HISTORY_CAP: usize = 65_536;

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
    recent_lines: VecDeque<String>,
    writer: Option<std::io::BufWriter<std::fs::File>>,
    dirty_ring: bool,
    pending_writes: usize,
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
        let limit = config.history_count as usize;
        let (line_count, recent_lines) = if limit > 0 && limit <= IN_MEMORY_HISTORY_CAP {
            let mut ring = VecDeque::with_capacity(limit);
            let mut total = 0usize;
            if let Ok(file) = std::fs::File::open(&config.path) {
                for line in BufReader::new(file).lines().map_while(Result::ok) {
                    total = total.saturating_add(1);
                    if ring.len() == limit {
                        ring.pop_front();
                    }
                    ring.push_back(line);
                }
            }
            if total > limit {
                write_lines(&config.path, &ring);
            }
            (ring.len(), ring)
        } else if limit > 0 {
            let mut count = log_line_count(&config.path);
            if count > limit {
                trim_history(&config.path, limit);
                count = limit;
            }
            (count, VecDeque::new())
        } else {
            (0, VecDeque::new())
        };
        let writer = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&config.path)
            .ok()
            .map(|f| std::io::BufWriter::with_capacity(64 * 1024, f));
        Some(Self {
            config,
            line_count,
            recent_lines,
            writer,
            dirty_ring: false,
            pending_writes: 0,
        })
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
        self.flush();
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
        self.flush();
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
        self.flush();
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
        self.flush();
    }

    /// Flushes buffered log lines and enforces `history_count` on disk.
    pub fn flush(&mut self) {
        let limit = self.config.history_count as usize;
        if self.dirty_ring && limit > 0 && limit <= IN_MEMORY_HISTORY_CAP {
            self.writer = None;
            write_lines(&self.config.path, &self.recent_lines);
            self.dirty_ring = false;
            self.pending_writes = 0;
            self.writer = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.config.path)
                .ok()
                .map(|f| std::io::BufWriter::with_capacity(64 * 1024, f));
            return;
        }
        if let Some(ref mut w) = self.writer {
            let _ = w.flush();
        }
        self.pending_writes = 0;
        if limit > 0 && self.line_count > limit {
            self.writer = None;
            trim_history(&self.config.path, limit);
            self.line_count = limit;
            self.writer = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.config.path)
                .ok()
                .map(|f| std::io::BufWriter::with_capacity(64 * 1024, f));
        }
    }

    /// Appends one line using a persistent `BufWriter<File>`, amortizing flushes and
    /// `history_count` truncation instead of rewriting the entire file on every small file.
    fn append(&mut self, line: &str) {
        let limit = self.config.history_count as usize;
        if limit > 0 && limit <= IN_MEMORY_HISTORY_CAP {
            if self.line_count < limit && !self.dirty_ring {
                if self.writer.is_none() {
                    self.writer = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&self.config.path)
                        .ok()
                        .map(|f| std::io::BufWriter::with_capacity(64 * 1024, f));
                }
                if let Some(ref mut w) = self.writer {
                    if writeln!(w, "{line}").is_ok() {
                        self.recent_lines.push_back(line.to_owned());
                        self.line_count = self.recent_lines.len();
                        self.pending_writes += 1;
                        if self.pending_writes >= 256 {
                            let _ = w.flush();
                            self.pending_writes = 0;
                        }
                    }
                }
            } else {
                while self.recent_lines.len() >= limit {
                    self.recent_lines.pop_front();
                }
                self.recent_lines.push_back(line.to_owned());
                self.line_count = self.recent_lines.len();
                self.dirty_ring = true;
                self.pending_writes += 1;
                if self.pending_writes >= 4096 {
                    self.flush();
                }
            }
            return;
        }

        if self.writer.is_none() {
            self.writer = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.config.path)
                .ok()
                .map(|f| std::io::BufWriter::with_capacity(64 * 1024, f));
        }
        if let Some(ref mut w) = self.writer {
            if writeln!(w, "{line}").is_err() {
                return;
            }
            self.line_count = self.line_count.saturating_add(1);
            self.pending_writes += 1;
            if limit > 0 && self.line_count >= limit.saturating_add(4096) {
                self.flush();
            } else if self.pending_writes >= 256 {
                let _ = w.flush();
                self.pending_writes = 0;
            }
        }
    }
}

impl Drop for TransferLog {
    fn drop(&mut self) {
        self.flush();
        self.writer = None;
    }
}

fn write_lines(path: &str, lines: &VecDeque<String>) {
    if let Ok(out) = std::fs::File::create(path) {
        let mut writer = std::io::BufWriter::new(out);
        for line in lines {
            let _ = writeln!(writer, "{line}");
        }
        let _ = writer.flush();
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
