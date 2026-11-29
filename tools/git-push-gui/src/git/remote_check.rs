use std::path::Path;

use super::{auth, run_gh, run_git, GitError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoHealthState {
    NotAGitRepo,
    NoRemoteLinked,
    AuthRequired { remote_url: String, detail: String },
    RemoteNotFound { remote_url: String },
    ConflictRisk {
        remote_url: String,
        ahead: usize,
        behind: usize,
        dirty: usize,
    },
    ConnectedPrivate {
        remote_url: String,
        ahead: usize,
        behind: usize,
        dirty: usize,
    },
    ConnectedPublic {
        remote_url: String,
        ahead: usize,
        behind: usize,
        dirty: usize,
    },
    Connected {
        remote_url: String,
        ahead: usize,
        behind: usize,
        dirty: usize,
    },
}

impl RepoHealthState {
    pub fn remote_url(&self) -> Option<&str> {
        match self {
            Self::AuthRequired { remote_url, .. }
            | Self::RemoteNotFound { remote_url }
            | Self::ConflictRisk { remote_url, .. }
            | Self::ConnectedPrivate { remote_url, .. }
            | Self::ConnectedPublic { remote_url, .. }
            | Self::Connected { remote_url, .. } => Some(remote_url.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemoteUpdateOutcome {
    pub clean_url: String,
    pub health: RepoHealthState,
}

/// Extracts a clean Git HTTPS or SSH URL even if the user pasted an entire GitHub command snippet.
pub fn sanitize_git_url(raw: &str) -> Option<String> {
    for token in raw.split_whitespace() {
        let t = token.trim_matches(|c| matches!(c, '"' | '\'' | ';' | ',' | '<' | '>'));
        if t.starts_with("https://")
            || t.starts_with("http://")
            || t.starts_with("ssh://")
            || t.starts_with("git@")
        {
            return Some(t.to_owned());
        }
    }
    None
}

pub fn parse_github_owner_repo(remote_url: &str) -> Option<String> {
    let u = remote_url.trim().trim_end_matches(".git");
    for prefix in [
        "https://github.com/",
        "http://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ] {
        if let Some(rest) = u.strip_prefix(prefix) {
            let clean = rest.trim_matches('/');
            if clean.contains('/') {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

pub fn check_remote_health(
    repo_path: &Path,
    ahead: usize,
    behind: usize,
    dirty: usize,
) -> RepoHealthState {
    if !repo_path.join(".git").exists() && super::git_toplevel(repo_path).is_none() {
        return RepoHealthState::NotAGitRepo;
    }
    let Ok(url_raw) = run_git(repo_path, &["remote", "get-url", "origin"]) else {
        return RepoHealthState::NoRemoteLinked;
    };
    let remote_url = url_raw.trim().to_owned();
    if remote_url.is_empty() {
        return RepoHealthState::NoRemoteLinked;
    }

    match run_git(repo_path, &["ls-remote", "--exit-code", "origin", "HEAD"]) {
        Ok(_) => {
            if behind > 0 && dirty > 0 {
                return RepoHealthState::ConflictRisk {
                    remote_url,
                    ahead,
                    behind,
                    dirty,
                };
            }
            // Optional visibility check via `gh repo view --json isPrivate`
            if let Ok(vis) = run_gh(repo_path, &["repo", "view", "--json", "isPrivate"]) {
                if vis.contains("true") {
                    return RepoHealthState::ConnectedPrivate {
                        remote_url,
                        ahead,
                        behind,
                        dirty,
                    };
                } else if vis.contains("false") {
                    return RepoHealthState::ConnectedPublic {
                        remote_url,
                        ahead,
                        behind,
                        dirty,
                    };
                }
            }
            RepoHealthState::Connected {
                remote_url,
                ahead,
                behind,
                dirty,
            }
        }
        Err(err) => {
            let low = err.stderr.to_ascii_lowercase();
            // Empty newly-created repo returns exit code 2 on `ls-remote --exit-code origin HEAD`
            if err.code == Some(2) {
                return RepoHealthState::Connected {
                    remote_url,
                    ahead,
                    behind,
                    dirty,
                };
            }
            let auth_hint = low.contains("authentication failed")
                || low.contains("permission denied")
                || low.contains("could not read username")
                || low.contains("terminal prompts disabled")
                || low.contains("invalid username or password")
                || (low.contains("repository not found")
                    && !auth::is_gh_authenticated()
                    && auth::load_pat().is_none());
            if auth_hint {
                RepoHealthState::AuthRequired {
                    remote_url,
                    detail: err.stderr.trim().to_owned(),
                }
            } else {
                RepoHealthState::RemoteNotFound { remote_url }
            }
        }
    }
}

/// Updates or adds `origin` remote URL and immediately re-checks health.
pub fn upsert_remote_url(
    repo_path: &Path,
    new_url: &str,
    ahead: usize,
    behind: usize,
    dirty: usize,
) -> Result<RemoteUpdateOutcome, GitError> {
    let clean_url = sanitize_git_url(new_url).ok_or_else(|| GitError {
        command: "upsert_remote_url".to_owned(),
        code: None,
        stderr: format!("Invalid Git URL: '{new_url}'"),
    })?;
    if run_git(repo_path, &["remote", "get-url", "origin"]).is_ok() {
        run_git(repo_path, &["remote", "set-url", "origin", &clean_url])?;
    } else {
        run_git(repo_path, &["remote", "add", "origin", &clean_url])?;
    }
    let health = check_remote_health(repo_path, ahead, behind, dirty);
    Ok(RemoteUpdateOutcome { clean_url, health })
}

/// Creates a new GitHub repository via `gh repo create` with Private/Public visibility.
pub fn create_github_repo(
    repo_path: &Path,
    repo_name: &str,
    is_private: bool,
) -> Result<String, GitError> {
    let vis = if is_private { "--private" } else { "--public" };
    run_gh(
        repo_path,
        &[
            "repo",
            "create",
            repo_name,
            vis,
            "--source=.",
            "--remote=origin",
            "--push",
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_pasted_github_snippets_and_ssh_urls() {
        let snippet = "git remote add origin https://github.com/octocat/hello-world.git\ngit branch -M main";
        assert_eq!(
            sanitize_git_url(snippet).as_deref(),
            Some("https://github.com/octocat/hello-world.git")
        );
        let ssh = "  git remote set-url origin git@github.com:octocat/private-repo.git  ";
        assert_eq!(
            sanitize_git_url(ssh).as_deref(),
            Some("git@github.com:octocat/private-repo.git")
        );
        assert_eq!(
            parse_github_owner_repo("git@github.com:octocat/private-repo.git").as_deref(),
            Some("octocat/private-repo")
        );
    }
}
