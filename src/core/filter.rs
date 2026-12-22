//! File and directory filtering engine (include/exclude patterns and size limits).
//!
//! FastCopy / Robocopy parity: supports semicolon-delimited wildcard patterns (`*.jpg;*.png`),
//! exclusion patterns (`*.tmp;*.bak;~$*`), folder exclusion (`.git;node_modules`), and file size bounds.

use crate::core::path_utils;
use crate::core::types::JobItem;
use crate::platform::settings::Settings;

/// Evaluates file and directory inclusion/exclusion criteria.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    /// Semicolon-split include file patterns (e.g. `["*.jpg", "*.png"]`).
    pub include_files: Vec<String>,
    /// Semicolon-split exclude file patterns (e.g. `["*.tmp", "*.bak", "~$*"]`).
    pub exclude_files: Vec<String>,
    /// Semicolon-split exclude folder names/patterns (e.g. `[".git", "node_modules"]`).
    pub exclude_folders: Vec<String>,
    /// Minimum file size in bytes (0 = no lower bound).
    pub min_size_bytes: u64,
    /// Maximum file size in bytes (0 = no upper bound).
    pub max_size_bytes: u64,
    /// Minimum file last-modified timestamp in Unix seconds (0 = no lower bound).
    pub from_date_unix: u64,
    /// Maximum file last-modified timestamp in Unix seconds (0 = no upper bound).
    pub to_date_unix: u64,
}

impl Default for FileFilter {
    fn default() -> Self {
        Self {
            include_files: vec!["*".to_owned()],
            exclude_files: Vec::new(),
            exclude_folders: Vec::new(),
            min_size_bytes: 0,
            max_size_bytes: 0,
            from_date_unix: 0,
            to_date_unix: 0,
        }
    }
}

impl FileFilter {
    /// Opt-in developer preset excluding common VCS, build artifact, and OS metadata entries.
    pub fn developer_preset() -> Self {
        Self {
            include_files: vec!["*".to_owned()],
            exclude_files: vec![
                "*.tmp".to_owned(),
                "*.bak".to_owned(),
                "~$*".to_owned(),
                "Thumbs.db".to_owned(),
                "desktop.ini".to_owned(),
                ".DS_Store".to_owned(),
            ],
            exclude_folders: vec![
                ".git".to_owned(),
                ".svn".to_owned(),
                "node_modules".to_owned(),
                "target".to_owned(),
                "obj".to_owned(),
                "bin".to_owned(),
                "$RECYCLE.BIN".to_owned(),
                "System Volume Information".to_owned(),
            ],
            min_size_bytes: 0,
            max_size_bytes: 0,
            from_date_unix: 0,
            to_date_unix: 0,
        }
    }

    /// Constructs a `FileFilter` from application settings.
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            include_files: parse_patterns(&settings.filter_include_files),
            exclude_files: parse_patterns(&settings.filter_exclude_files),
            exclude_folders: parse_patterns(&settings.filter_exclude_folders),
            min_size_bytes: settings.filter_min_size_bytes,
            max_size_bytes: settings.filter_max_size_bytes,
            from_date_unix: parse_date_to_unix(&settings.filter_from_date),
            to_date_unix: parse_date_to_unix(&settings.filter_to_date),
        }
    }

    /// Determines whether a folder name matches any exclusion rule.
    pub fn is_folder_excluded(&self, folder_name: &str) -> bool {
        let name = folder_name.trim_matches(&['\\', '/'][..]);
        if name.is_empty() {
            return false;
        }
        for pattern in &self.exclude_folders {
            if wildcard_match(pattern, name) {
                return true;
            }
        }
        false
    }

    /// Determines whether any segment in `path` matches an excluded folder.
    pub fn path_contains_excluded_folder(&self, path: &str) -> bool {
        for segment in path.split(&['\\', '/'][..]) {
            let seg = segment.trim();
            if !seg.is_empty() && self.is_folder_excluded(seg) {
                return true;
            }
        }
        false
    }

    /// Determines whether a `JobItem` should be processed.
    pub fn should_include(&self, item: &JobItem) -> bool {
        self.should_include_relative(item, "")
    }

    /// Determines whether a `JobItem` should be processed while scoping `exclude_folders` strictly
    /// to path segments *below* `source_root` (so copying from `C:\bin\MyGame` or `\\nas\target\data`
    /// never excludes every item because an ancestor outside the copied tree matched a folder rule).
    pub fn should_include_relative(&self, item: &JobItem, source_root: &str) -> bool {
        let relative_source: String = if source_root.is_empty() {
            item.source.clone()
        } else {
            let norm_item = path_utils::strip_extended_prefix(&item.source).replace('/', "\\");
            let norm_root = path_utils::strip_extended_prefix(source_root)
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_owned();
            let item_lower = norm_item.to_lowercase();
            let root_lower = norm_root.to_lowercase();
            if item_lower == root_lower {
                String::new()
            } else if item_lower.starts_with(&format!("{root_lower}\\")) {
                norm_item[norm_root.len() + 1..].to_owned()
            } else {
                norm_item
            }
        };

        if item.is_directory {
            if relative_source.is_empty() {
                return true;
            }
            return !self.path_contains_excluded_folder(&relative_source);
        }

        // Check parent path segments strictly inside `source_root` for excluded folders.
        let filename = path_utils::get_file_name(&item.source);
        let parent = path_utils::get_parent_directory(&relative_source);
        if !parent.is_empty() && self.path_contains_excluded_folder(&parent) {
            return false;
        }

        // Check file size bounds
        if self.min_size_bytes > 0 && item.size < self.min_size_bytes {
            return false;
        }
        if self.max_size_bytes > 0 && item.size > self.max_size_bytes {
            return false;
        }

        // Check date bounds if specified
        if self.from_date_unix > 0 || self.to_date_unix > 0 {
            if let Some(mtime) = crate::core::metadata::get_file_last_write_unix(&item.source) {
                if self.from_date_unix > 0 && mtime < self.from_date_unix {
                    return false;
                }
                if self.to_date_unix > 0 && mtime > self.to_date_unix {
                    return false;
                }
            }
        }

        // Check file exclusions (supports glob, `re:<regex>`, `cat:<category>`)
        for pattern in &self.exclude_files {
            if pattern_matches_filename(pattern, &filename) {
                return false;
            }
        }

        // Check file inclusions
        if self.include_files.is_empty() || (self.include_files.len() == 1 && self.include_files[0] == "*") {
            return true;
        }

        for pattern in &self.include_files {
            if pattern_matches_filename(pattern, &filename) {
                return true;
            }
        }

        false
    }
}

/// Matches a single filename against either a glob wildcard, a `re:<pattern>` regex, or a
/// `cat:<images|videos|audio|documents|archives|code>` category via [`crate::core::smart_filter`].
fn pattern_matches_filename(pattern: &str, filename: &str) -> bool {
    let trimmed = pattern.trim();
    if let Some(re_pat) = trimmed
        .strip_prefix("re:")
        .or_else(|| trimmed.strip_prefix("RE:"))
    {
        if let Ok(re) = crate::core::smart_filter::SimpleRegex::compile(re_pat, true) {
            return re.is_match(filename);
        }
        return false;
    }
    if let Some(cat_name) = trimmed
        .strip_prefix("cat:")
        .or_else(|| trimmed.strip_prefix("CAT:"))
    {
        let cat = match cat_name.trim().to_ascii_lowercase().as_str() {
            "image" | "images" => Some(crate::core::smart_filter::FileCategory::Images),
            "video" | "videos" => Some(crate::core::smart_filter::FileCategory::Videos),
            "audio" | "music" => Some(crate::core::smart_filter::FileCategory::Audio),
            "doc" | "docs" | "document" | "documents" => {
                Some(crate::core::smart_filter::FileCategory::Documents)
            }
            "archive" | "archives" => Some(crate::core::smart_filter::FileCategory::Archives),
            "code" | "src" | "source" => Some(crate::core::smart_filter::FileCategory::Code),
            _ => None,
        };
        if let Some(c) = cat {
            let ext = std::path::Path::new(filename)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            return c.matches_extension(ext);
        }
        return false;
    }
    wildcard_match(trimmed, filename)
}
fn parse_patterns(input: &str) -> Vec<String> {
    input
        .split(&[';', ','][..])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_owned())
        .collect()
}

/// Converts a civil date (YYYY, MM, DD) to Unix timestamp seconds using Howard Hinnant's algorithm.
pub fn ymd_to_unix(year: i32, month: u32, day: u32) -> u64 {
    if year < 1970 || month < 1 || month > 12 || day < 1 || day > 31 {
        return 0;
    }
    let y = if month <= 2 { year - 1 } else { year } as i64;
    let m = if month <= 2 { month + 9 } else { month - 3 } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let doy = (153 * m as u64 + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe as i64 - 719468;
    if days < 0 {
        0
    } else {
        (days as u64) * 86400
    }
}

/// Parses a date string (`YYYY/MM/DD`, `YYYY-MM-DD`, or integer seconds) into Unix timestamp seconds.
pub fn parse_date_to_unix(s: &str) -> u64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Ok(num) = trimmed.parse::<u64>() {
        return num;
    }
    let parts: Vec<&str> = trimmed.split(&['/', '-', '.'][..]).collect();
    if parts.len() == 3 {
        if let (Ok(y), Ok(m), Ok(d)) = (
            parts[0].parse::<i32>(),
            parts[1].parse::<u32>(),
            parts[2].parse::<u32>(),
        ) {
            return ymd_to_unix(y, m, d);
        }
    }
    0
}

/// Case-insensitive glob wildcard matching (`*` matches 0 or more chars, `?` matches 1 char).
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p_chars: Vec<char> = pattern.to_lowercase().chars().collect();
    let t_chars: Vec<char> = text.to_lowercase().chars().collect();
    let mut p_idx = 0;
    let mut t_idx = 0;
    let mut star_idx = None;
    let mut match_idx = 0;

    while t_idx < t_chars.len() {
        if p_idx < p_chars.len() && (p_chars[p_idx] == '?' || p_chars[p_idx] == t_chars[t_idx]) {
            p_idx += 1;
            t_idx += 1;
        } else if p_idx < p_chars.len() && p_chars[p_idx] == '*' {
            star_idx = Some(p_idx);
            match_idx = t_idx;
            p_idx += 1;
        } else if let Some(star) = star_idx {
            p_idx = star + 1;
            match_idx += 1;
            t_idx = match_idx;
        } else {
            return false;
        }
    }

    while p_idx < p_chars.len() && p_chars[p_idx] == '*' {
        p_idx += 1;
    }

    p_idx == p_chars.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::{ItemState, JobKind};

    #[test]
    fn test_wildcard_matching() {
        assert!(wildcard_match("*", "anything.txt"));
        assert!(wildcard_match("*.txt", "readme.txt"));
        assert!(wildcard_match("*.TXT", "readme.txt"));
        assert!(wildcard_match("*.txt", "README.TXT"));
        assert!(!wildcard_match("*.txt", "readme.doc"));
        assert!(wildcard_match("test_??.dat", "test_01.dat"));
        assert!(!wildcard_match("test_??.dat", "test_001.dat"));
        assert!(wildcard_match("~$*", "~$doc.docx"));
        assert!(!wildcard_match("~$*", "doc.docx"));
        assert!(wildcard_match(".git", ".git"));
        assert!(wildcard_match("*test*", "my_test_file.rs"));
    }

    #[test]
    fn test_file_filter_defaults() {
        // Default filter copies all files and subfolders faithfully (including `bin`/`obj`/`target`).
        let default_filter = FileFilter::default();
        let bin_file = JobItem {
            id: 1,
            source: "C:\\Game\\sub\\bin\\engine.dll".to_owned(),
            destination: "D:\\Backup\\sub\\bin\\engine.dll".to_owned(),
            size: 1024,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(default_filter.should_include(&bin_file));

        // Explicit developer preset excludes `.tmp`, `.git`, `bin`, etc., and relative scoping
        // ignores ancestor folders outside `source_root`.
        let filter = FileFilter::developer_preset();

        let normal_file = JobItem {
            id: 1,
            source: "C:\\Project\\src\\main.rs".to_owned(),
            destination: "D:\\Backup\\main.rs".to_owned(),
            size: 1024,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(filter.should_include(&normal_file));

        // Ancestor `bin` outside `source_root` (`C:\bin\MyGame`) must NOT drop files inside `MyGame`.
        let under_bin_ancestor = JobItem {
            id: 5,
            source: "C:\\bin\\MyGame\\assets\\map.pak".to_owned(),
            destination: "D:\\Backup\\MyGame\\assets\\map.pak".to_owned(),
            size: 4096,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(filter.should_include_relative(&under_bin_ancestor, "C:\\bin\\MyGame"));

        let tmp_file = JobItem {
            id: 2,
            source: "C:\\Project\\temp\\output.tmp".to_owned(),
            destination: "D:\\Backup\\output.tmp".to_owned(),
            size: 2048,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(!filter.should_include(&tmp_file));

        let git_dir = JobItem {
            id: 3,
            source: "C:\\Project\\.git".to_owned(),
            destination: "D:\\Backup\\.git".to_owned(),
            size: 0,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: true,
            verified: false,
        };
        assert!(!filter.should_include(&git_dir));

        let file_inside_git = JobItem {
            id: 4,
            source: "C:\\Project\\.git\\config".to_owned(),
            destination: "D:\\Backup\\.git\\config".to_owned(),
            size: 512,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(!filter.should_include(&file_inside_git));
    }

    #[test]
    fn test_file_filter_size_bounds() {
        let mut filter = FileFilter::default();
        filter.min_size_bytes = 1000;
        filter.max_size_bytes = 5000;

        let small = JobItem {
            id: 1,
            source: "C:\\test\\small.bin".to_owned(),
            destination: "D:\\test\\small.bin".to_owned(),
            size: 500,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(!filter.should_include(&small));

        let ok = JobItem {
            id: 2,
            source: "C:\\test\\ok.bin".to_owned(),
            destination: "D:\\test\\ok.bin".to_owned(),
            size: 2500,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(filter.should_include(&ok));

        let big = JobItem {
            id: 3,
            source: "C:\\test\\big.bin".to_owned(),
            destination: "D:\\test\\big.bin".to_owned(),
            size: 10000,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };
        assert!(!filter.should_include(&big));
    }

    #[test]
    fn test_file_filter_supports_regex_and_category_patterns() {
        let mut filter = FileFilter::default();
        filter.include_files = parse_patterns("re:^report_\\d{4}\\.pdf$;cat:images");
        filter.exclude_files = parse_patterns("re:_draft\\.pdf$");

        let make_item = |name: &str| JobItem {
            id: 1,
            source: format!("C:\\test\\{name}"),
            destination: format!("D:\\out\\{name}"),
            size: 128,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: false,
            verified: false,
        };

        assert!(filter.should_include(&make_item("report_2026.pdf")));
        assert!(filter.should_include(&make_item("photo.PNG")));
        assert!(!filter.should_include(&make_item("report_2026_draft.pdf")));
        assert!(!filter.should_include(&make_item("notes.txt")));
    }
}
