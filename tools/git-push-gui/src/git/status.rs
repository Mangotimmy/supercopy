use std::fs;
use std::path::Path;

use super::{run_git_bytes, GitError};

pub const LARGE_FILE_WARN_BYTES: u64 = 95 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

impl FileStatus {
    pub fn badge(self) -> &'static str {
        match self {
            FileStatus::Modified => "M",
            FileStatus::Added => "A",
            FileStatus::Deleted => "D",
            FileStatus::Renamed => "R",
            FileStatus::Untracked => "U",
            FileStatus::Conflicted => "!",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub orig_path: Option<String>,
    pub status: FileStatus,
    pub staged: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedStatus {
    pub staged_files: Vec<FileEntry>,
    pub unstaged_files: Vec<FileEntry>,
    /// Files > 95 MiB (path, size_bytes) for proactive Git LFS warning.
    pub large_files: Vec<(String, u64)>,
}

fn char_to_status(c: u8) -> Option<FileStatus> {
    match c {
        b'M' => Some(FileStatus::Modified),
        b'A' => Some(FileStatus::Added),
        b'D' => Some(FileStatus::Deleted),
        b'R' | b'C' => Some(FileStatus::Renamed),
        b'?' => Some(FileStatus::Untracked),
        b'U' => Some(FileStatus::Conflicted),
        _ => None,
    }
}

/// Parses `git status --porcelain=v1 -z` NUL-delimited bytes into staged & unstaged lists.
pub fn parse_porcelain_z(raw: &[u8]) -> ParsedStatus {
    let mut out = ParsedStatus::default();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(rec) = parts.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let path = String::from_utf8_lossy(&rec[3..]).into_owned();
        if path.is_empty() {
            continue;
        }
        // In `-z` porcelain v1, rename/copy records emit the original path as the NEXT NUL entry.
        let orig_path = if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            parts
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .filter(|s| !s.is_empty())
        } else {
            None
        };

        if x == b'?' && y == b'?' {
            out.unstaged_files.push(FileEntry {
                path,
                orig_path: None,
                status: FileStatus::Untracked,
                staged: false,
            });
            continue;
        }
        if x == b'!' && y == b'!' {
            continue;
        }
        if x != b' ' {
            if let Some(st) = char_to_status(x) {
                out.staged_files.push(FileEntry {
                    path: path.clone(),
                    orig_path: orig_path.clone(),
                    status: st,
                    staged: true,
                });
            }
        }
        if y != b' ' {
            if let Some(st) = char_to_status(y) {
                out.unstaged_files.push(FileEntry {
                    path,
                    orig_path,
                    status: st,
                    staged: false,
                });
            }
        }
    }
    out
}

pub fn query_status(repo_root: &Path) -> Result<ParsedStatus, GitError> {
    let bytes = run_git_bytes(repo_root, &["status", "--porcelain=v1", "-z"])?;
    let mut parsed = parse_porcelain_z(&bytes);

    // Proactive >95 MB large-file LFS guard across changed/untracked files
    for entry in parsed
        .staged_files
        .iter()
        .chain(parsed.unstaged_files.iter())
    {
        if entry.status == FileStatus::Deleted {
            continue;
        }
        let full = repo_root.join(&entry.path);
        if let Ok(meta) = fs::metadata(&full) {
            if meta.is_file() && meta.len() >= LARGE_FILE_WARN_BYTES {
                if !parsed.large_files.iter().any(|(p, _)| p == &entry.path) {
                    parsed.large_files.push((entry.path.clone(), meta.len()));
                }
            }
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_staged_unstaged_untracked_and_renamed_porcelain_z() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"M  src/main.rs\0");
        buf.extend_from_slice(b"MM src/both.rs\0");
        buf.extend_from_slice(b"?? docs/\xE4\xB8\xAD\xE6\x96\x87 file.md\0");
        buf.extend_from_slice(b"R  new_name.rs\0old_name.rs\0");
        buf.extend_from_slice(b" D removed.txt\0");

        let parsed = parse_porcelain_z(&buf);
        assert_eq!(parsed.staged_files.len(), 3);
        assert_eq!(parsed.staged_files[0].path, "src/main.rs");
        assert_eq!(parsed.staged_files[1].path, "src/both.rs");
        assert_eq!(parsed.staged_files[2].status, FileStatus::Renamed);
        assert_eq!(
            parsed.staged_files[2].orig_path.as_deref(),
            Some("old_name.rs")
        );

        assert_eq!(parsed.unstaged_files.len(), 3);
        assert_eq!(parsed.unstaged_files[0].path, "src/both.rs");
        assert_eq!(parsed.unstaged_files[1].path, "docs/中文 file.md");
        assert_eq!(parsed.unstaged_files[1].status, FileStatus::Untracked);
        assert_eq!(parsed.unstaged_files[2].status, FileStatus::Deleted);
    }
}
