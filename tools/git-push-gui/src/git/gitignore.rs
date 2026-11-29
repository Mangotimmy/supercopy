use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::Path;

use super::run_git;

#[derive(Debug, Clone)]
pub struct GitIgnoreError(pub String);

impl fmt::Display for GitIgnoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone)]
pub struct AppendReport {
    pub added: Vec<String>,
    pub skipped_duplicates: usize,
    pub tracked_matches: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RepoTreeItem {
    pub rel_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub is_ignored: bool,
}

/// Converts a selected file/directory path into a normalized POSIX `.gitignore` pattern
/// verified to lie strictly inside `repo_root`.
pub fn to_gitignore_pattern(
    repo_root: &Path,
    selected_path: &Path,
    is_dir: bool,
) -> Result<String, GitIgnoreError> {
    let canon_root = fs::canonicalize(repo_root)
        .map_err(|e| GitIgnoreError(format!("Cannot resolve repo root: {e}")))?;
    let canon_sel = fs::canonicalize(selected_path)
        .map_err(|e| GitIgnoreError(format!("Cannot resolve selected path: {e}")))?;

    let rel = canon_sel.strip_prefix(&canon_root).map_err(|_| {
        GitIgnoreError("Selected path is outside the current repository root.".to_owned())
    })?;

    let mut posix = rel
        .to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_owned();
    if posix.is_empty() {
        return Err(GitIgnoreError("Cannot ignore the repository root itself.".to_owned()));
    }
    if is_dir && !posix.ends_with('/') {
        posix.push('/');
    }
    Ok(posix)
}

/// Appends new `.gitignore` patterns without duplicating existing rules, and checks if any
/// matching files are already tracked in the Git index.
pub fn append_to_gitignore(
    repo_root: &Path,
    patterns: &[String],
) -> Result<AppendReport, GitIgnoreError> {
    let ign_path = repo_root.join(".gitignore");
    let existing_raw = fs::read_to_string(&ign_path).unwrap_or_default();
    let mut existing_set: HashSet<String> = existing_raw
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();

    let mut out = existing_raw.replace("\r\n", "\n");
    let mut added = Vec::new();
    let mut skipped_duplicates = 0usize;

    for pat in patterns {
        let trimmed = pat.trim();
        if trimmed.is_empty() {
            continue;
        }
        if existing_set.contains(trimmed) {
            skipped_duplicates += 1;
            continue;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(trimmed);
        out.push('\n');
        existing_set.insert(trimmed.to_owned());
        added.push(trimmed.to_owned());
    }

    if !added.is_empty() || !ign_path.exists() {
        fs::write(&ign_path, out)
            .map_err(|e| GitIgnoreError(format!("Failed to write .gitignore: {e}")))?;
    }

    let mut tracked_matches = Vec::new();
    for pat in &added {
        let clean = pat.trim_end_matches('/');
        if let Ok(list) = run_git(repo_root, &["ls-files", "--", clean]) {
            for line in list.lines().map(|l| l.trim()).filter(|l| !l.is_empty()) {
                tracked_matches.push(line.to_owned());
            }
        }
    }

    Ok(AppendReport {
        added,
        skipped_duplicates,
        tracked_matches,
    })
}

/// Untracks all currently indexed files that are now ignored by `.gitignore` (keeps local files).
pub fn check_and_untrack_cached(repo_root: &Path) -> Result<usize, GitIgnoreError> {
    let list = run_git(repo_root, &["ls-files", "-i", "--exclude-standard"])
        .map_err(|e| GitIgnoreError(e.to_string()))?;
    let files: Vec<&str> = list
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    for f in &files {
        let _ = run_git(repo_root, &["rm", "--cached", "--quiet", "--", f]);
    }
    Ok(files.len())
}

/// Scans top-level + depth-2 entries of `repo_root` with sizes and `git check-ignore` badges.
pub fn scan_repo_tree(repo_root: &Path, show_ignored: bool) -> Vec<RepoTreeItem> {
    let mut items = Vec::new();
    let Ok(rd) = fs::read_dir(repo_root) else {
        return items;
    };
    let mut raw_paths = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        let is_dir = path.is_dir();
        let size_bytes = if is_dir {
            quick_dir_size(&path, 2)
        } else {
            entry.metadata().map(|m| m.len()).unwrap_or(0)
        };
        let rel = if is_dir { format!("{name}/") } else { name };
        raw_paths.push((rel, is_dir, size_bytes));
    }
    raw_paths.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    // Batch check ignored status via `git check-ignore`
    let mut ignored_set = HashSet::new();
    if !raw_paths.is_empty() {
        let mut args: Vec<&str> = vec!["check-ignore", "--"];
        for (rel, _, _) in &raw_paths {
            args.push(rel.trim_end_matches('/'));
        }
        if let Ok(out) = run_git(repo_root, &args) {
            for line in out.lines() {
                ignored_set.insert(line.trim().trim_end_matches('/').to_owned());
            }
        }
    }

    for (rel_path, is_dir, size_bytes) in raw_paths {
        let is_ignored = ignored_set.contains(rel_path.trim_end_matches('/'));
        if !show_ignored && is_ignored {
            continue;
        }
        items.push(RepoTreeItem {
            rel_path,
            is_dir,
            size_bytes,
            is_ignored,
        });
    }
    items
}

fn quick_dir_size(dir: &Path, depth: u8) -> u64 {
    if depth == 0 {
        return 0;
    }
    let mut total = 0u64;
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten().take(120) {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(quick_dir_size(&p, depth - 1));
            } else if let Ok(m) = entry.metadata() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

pub fn human_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub fn template_body(index: usize) -> (&'static str, &'static str) {
    match index {
        0 => (
            "Rust",
            "# Rust\ntarget/\n**/*.rs.bk\n*.pdb\n.env\n",
        ),
        1 => (
            "Node/JS",
            "# Node / JS / TS\nnode_modules/\ndist/\nbuild/\n.next/\n.env\n.env.local\n*.log\n",
        ),
        2 => (
            "Python",
            "# Python\n__pycache__/\n*.py[cod]\n.venv/\nvenv/\ndist/\nbuild/\n.pytest_cache/\n.env\n",
        ),
        3 => (
            "C/C++",
            "# C / C++ / CMake\nbuild/\nout/\n*.o\n*.obj\n*.exe\n*.dll\n*.pdb\n.vs/\nCMakeFiles/\n",
        ),
        4 => (
            "C#/Unity",
            "# C# / .NET / Unity\nbin/\nobj/\n.vs/\n*.user\nLibrary/\nTemp/\nLogs/\n",
        ),
        _ => (
            "Windows/IDE",
            "# Windows / macOS / IDE\nThumbs.db\nDesktop.ini\n.DS_Store\n.vscode/\n.idea/\n*.tmp\n*.bak\n",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_windows_path_and_prevents_duplicates() {
        let tmp = std::env::temp_dir().join(format!("gpgui_ign_test_{}", std::process::id()));
        let sub = tmp.join("logs").join("archive");
        let _ = fs::create_dir_all(&sub);
        let file = sub.join("app.log");
        let _ = fs::write(&file, "hello");

        let dir_pat = to_gitignore_pattern(&tmp, &sub, true).unwrap();
        assert_eq!(dir_pat, "logs/archive/");
        let file_pat = to_gitignore_pattern(&tmp, &file, false).unwrap();
        assert_eq!(file_pat, "logs/archive/app.log");

        let r1 = append_to_gitignore(&tmp, &[dir_pat.clone(), file_pat.clone()]).unwrap();
        assert_eq!(r1.added.len(), 2);
        let r2 = append_to_gitignore(&tmp, &[dir_pat, file_pat]).unwrap();
        assert_eq!(r2.added.len(), 0);
        assert_eq!(r2.skipped_duplicates, 2);

        let _ = fs::remove_dir_all(&tmp);
    }
}
