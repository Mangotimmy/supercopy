pub mod actions;
pub mod auth;
pub mod gitignore;
pub mod remote_check;
pub mod status;

use std::fmt;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use auth::{TempAskPass, CREATE_NO_WINDOW};

#[derive(Debug, Clone)]
pub struct GitError {
    pub command: String,
    pub code: Option<i32>,
    pub stderr: String,
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} failed (exit {:?}): {}",
            self.command,
            self.code,
            self.stderr.trim()
        )
    }
}

impl std::error::Error for GitError {}

/// Safe, non-interactive UTF-8 Git command runner with `CREATE_NO_WINDOW` and `GIT_TERMINAL_PROMPT=0`.
pub fn run_git(dir: &Path, args: &[&str]) -> Result<String, GitError> {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(dir)
        .creation_flags(CREATE_NO_WINDOW);
    let _askpass = TempAskPass::prepare(&mut cmd);

    let out = cmd.output().map_err(|e| GitError {
        command: format!("git {}", args.join(" ")),
        code: None,
        stderr: format!("Failed to spawn git: {e}"),
    })?;

    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(if stdout.trim().is_empty() && !stderr.trim().is_empty() {
            stderr
        } else {
            stdout
        })
    } else {
        Err(GitError {
            command: format!("git {}", args.join(" ")),
            code: out.status.code(),
            stderr: if stderr.trim().is_empty() {
                stdout
            } else {
                stderr
            },
        })
    }
}

/// Raw stdout bytes runner (used for NUL-delimited `git status --porcelain=v1 -z`).
pub fn run_git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(dir)
        .creation_flags(CREATE_NO_WINDOW);
    let _askpass = TempAskPass::prepare(&mut cmd);

    let out = cmd.output().map_err(|e| GitError {
        command: format!("git {}", args.join(" ")),
        code: None,
        stderr: format!("Failed to spawn git: {e}"),
    })?;

    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(GitError {
            command: format!("git {}", args.join(" ")),
            code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

pub fn run_gh(dir: &Path, args: &[&str]) -> Result<String, GitError> {
    let out = Command::new("gh")
        .args(args)
        .current_dir(dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| GitError {
            command: format!("gh {}", args.join(" ")),
            code: None,
            stderr: format!("Failed to spawn gh CLI: {e}"),
        })?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(if stdout.trim().is_empty() { stderr } else { stdout })
    } else {
        Err(GitError {
            command: format!("gh {}", args.join(" ")),
            code: out.status.code(),
            stderr: if stderr.trim().is_empty() { stdout } else { stderr },
        })
    }
}

pub fn git_toplevel(dir: &Path) -> Option<String> {
    run_git(dir, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(|s| s.trim().replace('/', "\\"))
        .filter(|s| !s.is_empty())
}

pub fn stage_file(dir: &Path, rel_path: &str) -> Result<String, GitError> {
    run_git(dir, &["add", "--", rel_path])
}

pub fn unstage_file(dir: &Path, rel_path: &str) -> Result<String, GitError> {
    // Handle unborn HEAD gracefully
    if run_git(dir, &["rev-parse", "--verify", "HEAD"]).is_ok() {
        run_git(dir, &["reset", "HEAD", "--", rel_path])
    } else {
        run_git(dir, &["rm", "--cached", "--", rel_path])
    }
}

pub fn discard_file(dir: &Path, rel_path: &str, is_untracked: bool) -> Result<String, GitError> {
    if is_untracked {
        let full = dir.join(rel_path);
        if full.is_dir() {
            fs::remove_dir_all(&full).map_err(|e| GitError {
                command: format!("remove_dir_all({rel_path})"),
                code: None,
                stderr: e.to_string(),
            })?;
        } else if full.exists() {
            fs::remove_file(&full).map_err(|e| GitError {
                command: format!("remove_file({rel_path})"),
                code: None,
                stderr: e.to_string(),
            })?;
        }
        Ok(format!("Removed untracked path: {rel_path}"))
    } else {
        run_git(dir, &["checkout", "--", rel_path])
    }
}

pub fn get_file_diff(
    dir: &Path,
    rel_path: &str,
    staged: bool,
    is_untracked: bool,
) -> Result<String, GitError> {
    if is_untracked && !staged {
        let full = dir.join(rel_path);
        if full.is_dir() {
            return Ok(format!("@@ New directory: {rel_path} @@"));
        }
        let bytes = fs::read(&full).map_err(|e| GitError {
            command: format!("read({rel_path})"),
            code: None,
            stderr: e.to_string(),
        })?;
        if bytes.iter().take(4096).any(|&b| b == 0) {
            return Ok(format!("@@ Binary file ({} bytes): {rel_path} @@", bytes.len()));
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut out = format!("--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{} @@\n", text.lines().count());
        for line in text.lines().take(1500) {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        return Ok(out);
    }
    if staged {
        run_git(dir, &["diff", "--cached", "--", rel_path])
    } else {
        run_git(dir, &["diff", "--", rel_path])
    }
}

/// Complete "Link & First Push" pipeline (GitHub New Repository / Existing Repo Quick-Link).
pub fn link_and_first_push(
    repo_path: &Path,
    remote_url: &str,
    branch: &str,
    commit_msg: Option<&str>,
    emit: &dyn Fn(&str),
) -> Result<Vec<String>, GitError> {
    let mut logs = Vec::new();
    let mut log = |msg: String| {
        emit(&msg);
        logs.push(msg);
    };

    // 1. Smart URL Sanitizer
    let clean_url = remote_check::sanitize_git_url(remote_url).ok_or_else(|| GitError {
        command: "sanitize_git_url".to_owned(),
        code: None,
        stderr: format!("Could not extract a valid Git HTTPS/SSH URL from: '{remote_url}'"),
    })?;
    let branch = if branch.trim().is_empty() {
        "main"
    } else {
        branch.trim()
    };

    // 2. If .git does not exist: ensure README.md if empty, then git init
    if !repo_path.join(".git").exists() {
        let is_empty = fs::read_dir(repo_path)
            .map(|mut d| d.next().is_none())
            .unwrap_or(false);
        if is_empty {
            let folder_name = repo_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "project".to_owned());
            let readme = repo_path.join("README.md");
            let _ = fs::write(&readme, format!("# {folder_name}\n"));
            log(format!(">> Created initial README.md (# {folder_name})"));
        }
        log(">> git init".to_owned());
        let o = run_git(repo_path, &["init"])?;
        if !o.trim().is_empty() {
            log(o);
        }
    }

    // 3. Configure Branch & Remote
    log(format!(">> git branch -M {branch}"));
    let _ = run_git(repo_path, &["branch", "-M", branch]);

    if run_git(repo_path, &["remote", "get-url", "origin"]).is_ok() {
        log(format!(">> git remote set-url origin {clean_url}"));
        run_git(repo_path, &["remote", "set-url", "origin", &clean_url])?;
    } else {
        log(format!(">> git remote add origin {clean_url}"));
        run_git(repo_path, &["remote", "add", "origin", &clean_url])?;
    }

    // 4. Ensure Initial Commit Exists
    if run_git(repo_path, &["rev-parse", "--verify", "HEAD"]).is_err() {
        log(">> git add .".to_owned());
        run_git(repo_path, &["add", "."])?;
        let msg = commit_msg
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
            .unwrap_or("first commit");
        log(format!(">> git commit -m \"{msg}\""));
        let o = run_git(repo_path, &["commit", "-m", msg])?;
        if !o.trim().is_empty() {
            log(o);
        }
    }

    // 5. Smart First Push (with Unrelated Histories Protection)
    log(format!(">> git ls-remote --exit-code origin {branch}"));
    if run_git(repo_path, &["ls-remote", "--exit-code", "origin", branch]).is_ok() {
        log(format!(
            ">> Remote branch '{branch}' already exists — merging unrelated histories safely..."
        ));
        let pull_out = run_git(
            repo_path,
            &[
                "pull",
                "origin",
                branch,
                "--allow-unrelated-histories",
                "--no-edit",
            ],
        )?;
        if !pull_out.trim().is_empty() {
            log(pull_out);
        }
    }

    log(format!(">> git push -u origin {branch}"));
    let push_out = run_git(repo_path, &["push", "-u", "origin", branch])?;
    log(format!("First push succeeded!\n{push_out}"));
    Ok(logs)
}
