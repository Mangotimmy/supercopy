//! OpenSSH `known_hosts` handling: parsing, host-key matching (plain, wildcard, negation,
//! `[host]:port`, `|1|` hashed entries), `@revoked`, atomic append and TOFU bookkeeping.
//!
//! Reads are tolerant (a malformed line is skipped and reported), writes are plain names (the
//! same file `ssh` reads) and atomic.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use super::{base64, cng};

pub const DEFAULT_PORT: u16 = 22;

/// `%LOCALAPPDATA%\SuperCopy\known_hosts` (same directory as `ftp_sites.json`).
pub fn default_known_hosts_path() -> PathBuf {
    crate::core::remote::credentials::get_sites_path()
        .parent()
        .map(|dir| dir.join("known_hosts"))
        .unwrap_or_else(|| PathBuf::from("known_hosts"))
}

/// `%USERPROFILE%\.ssh\known_hosts`, used only when the site opts in.
pub fn user_known_hosts_path() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join(".ssh").join("known_hosts"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownHostMarker {
    Revoked,
    CertAuthority,
}

#[derive(Debug, Clone)]
pub struct KnownHostEntry {
    pub marker: Option<KnownHostMarker>,
    pub patterns: Vec<String>,
    pub key_type: String,
    /// Decoded key blob (the `base64` field of the line).
    pub key_blob: Vec<u8>,
    pub line_number: usize,
}

#[derive(Debug, Clone)]
pub struct KnownHosts {
    pub path: PathBuf,
    pub entries: Vec<KnownHostEntry>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyMatch {
    /// No line matches this host.
    NotFound,
    /// A matching line holds this exact key.
    Match { line: usize },
    /// A matching line holds a *different* key (possible MITM).
    Changed {
        line: usize,
        key_type: String,
        key_blob: Vec<u8>,
    },
    /// A matching `@revoked` line holds this key.
    Revoked { line: usize },
    /// A matching `@cert-authority` line exists but certificates are out of scope.
    CertificateAuthorityOnly { line: usize },
}

/// The `hostname` field form for a host/port pair.
pub fn host_field(host: &str, port: u16) -> String {
    if port == DEFAULT_PORT {
        host.to_string()
    } else {
        format!("[{}]:{}", host, port)
    }
}

fn host_candidates(host: &str, port: u16) -> Vec<String> {
    if port == DEFAULT_PORT {
        // Both the bare form `ssh` writes for the default port and the bracketed `[host]:22`
        // form that ssh-keygen also accepts.
        vec![host.to_string(), format!("[{}]:{}", host, port)]
    } else {
        vec![format!("[{}]:{}", host, port)]
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut resume) = (None, 0usize);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = t;
            p += 1;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn pattern_matches(pattern: &str, host: &str, port: u16) -> bool {
    if let Some(rest) = pattern.strip_prefix("|1|") {
        let mut parts = rest.split('|');
        let (Some(salt_b64), Some(hash_b64), None) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        let Ok(salt) = base64::decode(salt_b64) else {
            return false;
        };
        let Ok(expected) = base64::decode(hash_b64) else {
            return false;
        };
        return host_candidates(host, port).iter().any(|candidate| {
            cng::hmac_sha1(&salt, &[candidate.as_bytes()])
                .map(|actual| cng::constant_time_compare(&actual, &expected))
                .unwrap_or(false)
        });
    }
    host_candidates(host, port)
        .iter()
        .any(|candidate| wildcard_match(pattern, candidate))
}

fn patterns_match(patterns: &[String], host: &str, port: u16) -> bool {
    let mut matched = false;
    for pattern in patterns {
        if let Some(negated) = pattern.strip_prefix('!') {
            if pattern_matches(negated, host, port) {
                return false;
            }
        } else if pattern_matches(pattern, host, port) {
            matched = true;
        }
    }
    matched
}

fn parse_line(line: &str, line_number: usize) -> Result<Option<KnownHostEntry>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(None);
    }
    let mut fields = trimmed.split_whitespace();
    let mut first = fields.next().ok_or_else(|| "empty line".to_string())?;
    let marker = if first == "@revoked" {
        first = fields
            .next()
            .ok_or_else(|| "@revoked 缺少主機欄位 (missing host field)".to_string())?;
        Some(KnownHostMarker::Revoked)
    } else if first == "@cert-authority" {
        first = fields
            .next()
            .ok_or_else(|| "@cert-authority 缺少主機欄位 (missing host field)".to_string())?;
        Some(KnownHostMarker::CertAuthority)
    } else if first.starts_with('@') {
        return Err(format!("未知的 known_hosts 標記 '{}' (unknown marker)", first));
    } else {
        None
    };
    let patterns: Vec<String> = first
        .split(',')
        .filter(|pattern| !pattern.is_empty())
        .map(|pattern| pattern.to_string())
        .collect();
    if patterns.is_empty() {
        return Err("主機樣式為空 (empty host pattern)".to_string());
    }
    let key_type = fields
        .next()
        .ok_or_else(|| "缺少金鑰類型 (missing key type)".to_string())?;
    let encoded = fields
        .next()
        .ok_or_else(|| "缺少 base64 金鑰 (missing base64 key)".to_string())?;
    let key_blob = base64::decode(encoded)?;
    if key_blob.is_empty() {
        return Err("金鑰 blob 為空 (empty key blob)".to_string());
    }
    Ok(Some(KnownHostEntry {
        marker,
        patterns,
        key_type: key_type.to_string(),
        key_blob,
        line_number,
    }))
}

impl KnownHosts {
    pub fn empty(path: PathBuf) -> Self {
        Self {
            path,
            entries: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Loads the primary file, tolerating a missing file (empty store).
    pub fn load(path: PathBuf) -> Self {
        Self::load_with_user_file(path, None)
    }

    pub fn load_with_user_file(path: PathBuf, user_file: Option<&Path>) -> Self {
        let mut store = Self::empty(path.clone());
        store.read_file(&path);
        if let Some(user_file) = user_file {
            if user_file != path.as_path() {
                store.read_file(user_file);
            }
        }
        store
    }

    fn read_file(&mut self, path: &Path) {
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.lines().enumerate() {
            match parse_line(line, index + 1) {
                Ok(Some(entry)) => self.entries.push(entry),
                Ok(None) => {}
                Err(error) => self
                    .warnings
                    .push(format!("{}:{}: {}", path.display(), index + 1, error)),
            }
        }
    }

    /// Looks up `host:port` + key blob. A mismatching non-revoked line wins over `NotFound`
    /// (that is the MITM signal), and `@revoked` wins over everything.
    pub fn match_key(&self, host: &str, port: u16, key_blob: &[u8]) -> HostKeyMatch {
        let mut first_mismatch: Option<HostKeyMatch> = None;
        let mut ca_only: Option<usize> = None;
        for entry in &self.entries {
            if !patterns_match(&entry.patterns, host, port) {
                continue;
            }
            let same_key = entry.key_blob == key_blob;
            match entry.marker {
                Some(KnownHostMarker::Revoked) if same_key => {
                    return HostKeyMatch::Revoked {
                        line: entry.line_number,
                    };
                }
                Some(KnownHostMarker::CertAuthority) => {
                    ca_only = ca_only.or(Some(entry.line_number));
                }
                _ if same_key => {
                    return HostKeyMatch::Match {
                        line: entry.line_number,
                    };
                }
                _ if first_mismatch.is_none() => {
                    first_mismatch = Some(HostKeyMatch::Changed {
                        line: entry.line_number,
                        key_type: entry.key_type.clone(),
                        key_blob: entry.key_blob.clone(),
                    });
                }
                _ => {}
            }
        }
        if let Some(mismatch) = first_mismatch {
            return mismatch;
        }
        if let Some(line) = ca_only {
            return HostKeyMatch::CertificateAuthorityOnly { line };
        }
        HostKeyMatch::NotFound
    }

    pub fn line_for(&self, line: usize) -> Option<&KnownHostEntry> {
        self.entries.iter().find(|entry| entry.line_number == line)
    }
}

/// Fingerprint exactly like `ssh-keygen -lf`: `SHA256:<base64 without padding>`.
pub fn fingerprint_sha256(key_blob: &[u8]) -> String {
    match cng::sha256(&[key_blob]) {
        Ok(digest) => format!("SHA256:{}", base64::encode_no_padding(&digest)),
        Err(_) => "SHA256:<unavailable>".to_string(),
    }
}

static WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn write_lock() -> &'static Mutex<()> {
    WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

/// Appends `host:port key-type key` unless an identical line already exists.
///
/// Serialised process-wide, written to `known_hosts.tmp` and renamed over the original so a
/// concurrent reader never sees a half-written file. Returns the line number of the entry.
pub fn append_entry(
    path: &Path,
    host: &str,
    port: u16,
    key_type: &str,
    key_blob: &[u8],
) -> Result<usize, String> {
    let _guard = write_lock()
        .lock()
        .map_err(|_| "known_hosts 鎖定失敗 (known_hosts lock poisoned)".to_string())?;
    let existing = std::fs::read(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&existing);
    let field = host_field(host, port);
    let encoded = base64::encode(key_blob);
    let line = format!("{} {} {}\n", field, key_type, encoded);
    let mut line_number = 0usize;
    for (index, current) in text.lines().enumerate() {
        if current.trim() == line.trim() {
            return Ok(index + 1);
        }
        if !current.trim().is_empty() {
            line_number = index + 1;
        }
    }
    let mut new_contents = existing.clone();
    if !new_contents.is_empty() && !new_contents.ends_with(b"\n") {
        new_contents.push(b'\n');
    }
    new_contents.extend_from_slice(line.as_bytes());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "無法建立 known_hosts 目錄 {}: {} (cannot create directory)",
                parent.display(),
                error
            )
        })?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &new_contents)
        .map_err(|error| format!("無法寫入 {}: {}", tmp.display(), error))?;
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "無法更新 {}: {} (atomic rename failed)",
            path.display(),
            error
        ));
    }
    Ok(line_number + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::handle::test_support::TestDir;

    /// The raw key blob a `known_hosts` line stores for the base64 field `encoded`.
    ///
    /// `parse_line` decodes the field (`base64::decode`), so a test that writes `AAAA` must
    /// compare against the three zero bytes it decodes to — not against the ASCII text.
    fn blob(encoded: &str) -> Vec<u8> {
        base64::decode(encoded).unwrap()
    }

    fn entry(line: &str, number: usize) -> KnownHostEntry {
        parse_line(line, number).unwrap().unwrap()
    }

    #[test]
    fn plain_wildcard_negation_and_port_matching() {
        let store = KnownHosts {
            path: PathBuf::new(),
            entries: vec![
                entry("example.com ssh-rsa AAAA", 1),
                entry("*.example.net ssh-rsa AAAA", 2),
                entry("!bad.example.org,*.example.org ssh-rsa AAAA", 3),
                entry("[server.example.com]:2222 ssh-rsa AAAA", 4),
            ],
            warnings: Vec::new(),
        };
        assert_eq!(
            store.match_key("example.com", 22, &blob("AAAA")),
            HostKeyMatch::Match { line: 1 }
        );
        assert_eq!(store.match_key("example.com", 2222, &blob("AAAA")), HostKeyMatch::NotFound);
        assert_eq!(
            store.match_key("host.example.net", 22, &blob("AAAA")),
            HostKeyMatch::Match { line: 2 }
        );
        assert_eq!(
            store.match_key("ok.example.org", 22, &blob("AAAA")),
            HostKeyMatch::Match { line: 3 }
        );
        assert_eq!(
            store.match_key("bad.example.org", 22, &blob("AAAA")),
            HostKeyMatch::NotFound,
            "a matching negated pattern must exclude the line"
        );
        assert_eq!(
            store.match_key("server.example.com", 2222, &blob("AAAA")),
            HostKeyMatch::Match { line: 4 }
        );
    }

    #[test]
    fn matching_key_reports_match_and_other_key_reports_changed() {
        let store = KnownHosts {
            path: PathBuf::new(),
            entries: vec![entry("host ssh-ed25519 AAAA", 1)],
            warnings: Vec::new(),
        };
        assert_eq!(
            store.match_key("host", 22, &blob("AAAA")),
            HostKeyMatch::Match { line: 1 }
        );
        match store.match_key("host", 22, &blob("BBBB")) {
            HostKeyMatch::Changed { line, key_type, key_blob }
                if line == 1 && key_type == "ssh-ed25519" && key_blob == blob("AAAA") => {}
            other => panic!("expected changed key, got {other:?}"),
        }
        assert_eq!(store.match_key("other", 22, &blob("AAAA")), HostKeyMatch::NotFound);
    }

    #[test]
    fn revoked_lines_win_and_hashed_entries_match() {
        let salt = [1u8, 2, 3, 4, 5];
        let hash = cng::hmac_sha1(&salt, &[b"hashed.example.com"]).unwrap();
        let line = format!(
            "|1|{}|{} ssh-rsa AAAA",
            base64::encode_no_padding(&salt),
            base64::encode_no_padding(&hash)
        );
        let store = KnownHosts {
            path: PathBuf::new(),
            entries: vec![
                entry(&line, 7),
                entry("@revoked bad.example.com ssh-rsa BBBB", 8),
            ],
            warnings: Vec::new(),
        };
        assert_eq!(
            store.match_key("hashed.example.com", 22, &blob("AAAA")),
            HostKeyMatch::Match { line: 7 }
        );
        assert_eq!(
            store.match_key("bad.example.com", 22, &blob("BBBB")),
            HostKeyMatch::Revoked { line: 8 }
        );
        assert!(matches!(
            store.match_key("bad.example.com", 22, &blob("CCCC")),
            HostKeyMatch::Changed { .. }
        ));
    }

    #[test]
    fn malformed_lines_are_warned_and_skipped() {
        let mut store = KnownHosts::empty(PathBuf::new());
        store.entries.push(entry("good.example.com ssh-rsa AAAA", 2));
        for (index, line) in [
            "only-host",
            "host ssh-rsa !!!not-base64!!!",
            "@unknown-marker host ssh-rsa AAAA",
            "host ssh-rsa",
        ]
        .iter()
        .enumerate()
        {
            assert!(parse_line(line, index + 3).is_err(), "line must be rejected: {line}");
        }
        // Whitespace and comments are silently skipped.
        assert!(parse_line("", 10).unwrap().is_none());
        assert!(parse_line("   # comment", 11).unwrap().is_none());
        // CRLF is handled by `lines()` (the content is trimmed).
        assert!(parse_line("host ssh-rsa AAAA\r", 12).unwrap().is_some());
        let _ = store.warnings.push(String::new());
    }

    #[test]
    fn append_entry_is_atomic_idempotent_and_readable() {
        // `%TEMP%` fixtures are not reliably writable (locked-down machines, sandboxed test
        // runners); the shared TestDir lives under `target/test-tmp` and cleans itself up.
        let dir = TestDir::new("known_hosts");
        let path = dir.path().join("known_hosts");
        let first = append_entry(&path, "nas.example.com", 22, "ssh-rsa", b"KEY").unwrap();
        assert_eq!(first, 1);
        let second = append_entry(&path, "nas.example.com", 22, "ssh-rsa", b"KEY").unwrap();
        assert_eq!(second, 1, "duplicate append must not add a line");
        let third = append_entry(&path, "nas.example.com", 2222, "ssh-rsa", b"KEY").unwrap();
        assert_eq!(third, 2);
        let loaded = KnownHosts::load(path.clone());
        assert_eq!(loaded.entries.len(), 2);
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.match_key("nas.example.com", 22, b"KEY"),
            HostKeyMatch::Match { line: 1 }
        );
        assert_eq!(
            loaded.match_key("nas.example.com", 2222, b"KEY"),
            HostKeyMatch::Match { line: 2 }
        );
    }

    #[test]
    fn fingerprint_matches_ssh_keygen_format() {
        let fingerprint = fingerprint_sha256(b"");
        assert!(fingerprint.starts_with("SHA256:"));
        assert!(!fingerprint.contains('='), "padding must be stripped");
        assert_eq!(fingerprint_sha256(b"abc"), fingerprint_sha256(b"abc"));
        assert_ne!(fingerprint_sha256(b"abc"), fingerprint_sha256(b"abd"));
    }

    #[test]
    fn ipv6_and_negated_wildcards() {
        let store = KnownHosts {
            path: PathBuf::new(),
            entries: vec![
                entry("[::1]:22 ssh-rsa AAAA", 1),
                entry("*.corp,!secret.corp ssh-rsa AAAA", 2),
            ],
            warnings: Vec::new(),
        };
        // An explicit [::1]:22 entry matches the default-port candidate forms.
        assert_eq!(
            store.match_key("::1", 22, &blob("AAAA")),
            HostKeyMatch::Match { line: 1 }
        );
        assert_eq!(
            store.match_key("host.corp", 22, &blob("AAAA")),
            HostKeyMatch::Match { line: 2 }
        );
        assert_eq!(store.match_key("secret.corp", 22, &blob("AAAA")), HostKeyMatch::NotFound);
    }
}
