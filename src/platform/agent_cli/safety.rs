//! Balanced safety guardrails for autonomous AI agent CLI & MCP invocations.
//!
//! Enforces:
//! 1. Optional canonical path jail (`--root <dir>` or `SUPERCOPY_AGENT_ROOT` env var) blocking
//!    `..`, foreign drives, and symlink escapes with exit code `5` (`PolicyBlocked`).
//! 2. Destructive-operation confirmation guard (`delete`, `move`, `sync --mirror`, `overwrite`,
//!    `dedupe`, `undo`): without `--yes`, transparently falls back to a safe `dry_run` preview so
//!    an autonomous agent never destroys user data accidentally.
//! 3. Automatic undo transaction log path allocation for mutating file operations.
//! 4. Bounded network listener timeout (`--timeout <secs>`, default 180s) for `share`/`mount-webdav`.

use std::path::{Component, Path, PathBuf};

/// Safety policy active for one CLI command or an entire MCP server session.
#[derive(Debug, Clone)]
pub struct AgentSafetyPolicy {
    /// Optional canonical root jail directory. When set, every filesystem path argument must
    /// resolve strictly inside this directory.
    pub root_jail: Option<PathBuf>,
    /// Explicit confirmation flag (`--yes`) required to execute destructive operations.
    pub yes: bool,
    /// Explicit dry-run preview request (`--dry-run`).
    pub dry_run: bool,
    /// Disable automatic undo log generation for mutating ops (`--no-undo`).
    pub no_undo: bool,
    /// Explicit `--undo-log <path>` override.
    pub undo_log_override: Option<PathBuf>,
    /// Auto-close timeout (seconds) for network listeners (`share`, `mount-webdav`).
    pub network_timeout_secs: u64,
}

impl Default for AgentSafetyPolicy {
    fn default() -> Self {
        let env_root = std::env::var_os("SUPERCOPY_AGENT_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            root_jail: env_root,
            yes: false,
            dry_run: false,
            no_undo: false,
            undo_log_override: None,
            network_timeout_secs: 180,
        }
    }
}

/// Decision returned by [`AgentSafetyPolicy::check_destructive`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestructiveDecision {
    Execute,
    DryRunPreview {
        requires_confirmation: bool,
        reason: String,
    },
}

impl AgentSafetyPolicy {
    /// Checks whether a potentially destructive operation (`delete`, `move`, `sync --mirror`,
    /// `copy --overwrite`, `dedupe`, `undo`) may mutate disk or must preview as `dry_run`.
    pub fn check_destructive(&self, op_name: &str) -> DestructiveDecision {
        if self.dry_run {
            return DestructiveDecision::DryRunPreview {
                requires_confirmation: false,
                reason: format!("Dry-run preview requested for '{op_name}'."),
            };
        }
        if !self.yes {
            return DestructiveDecision::DryRunPreview {
                requires_confirmation: true,
                reason: format!(
                    "Safety guard: '{op_name}' is destructive and requires --yes (or yes: true); returning dry-run preview."
                ),
            };
        }
        DestructiveDecision::Execute
    }

    /// Validates that `raw` stays strictly inside `self.root_jail` (if configured).
    /// Returns the normalized path, or `Err(reason)` (`PolicyBlocked`, exit code 5).
    pub fn validate_path(&self, raw: &Path) -> Result<PathBuf, String> {
        let Some(ref jail_raw) = self.root_jail else {
            return Ok(raw.to_path_buf());
        };
        let jail = canonicalize_best_effort(jail_raw)?;
        let candidate = if raw.is_absolute() {
            canonicalize_best_effort(raw)?
        } else {
            canonicalize_best_effort(&jail.join(raw))?
        };
        if !path_starts_with_ci(&candidate, &jail) {
            return Err(format!(
                "PolicyBlocked: path '{}' escapes agent root jail '{}'",
                raw.display(),
                jail.display()
            ));
        }
        Ok(candidate)
    }

    /// Allocates an automatic undo transaction log path for mutating operations (unless disabled).
    pub fn resolve_undo_log_path(&self, command: &str) -> Option<PathBuf> {
        if self.no_undo {
            return None;
        }
        if let Some(ref p) = self.undo_log_override {
            return Some(p.clone());
        }
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("SuperCopy")
            .join("agent_undo");
        let _ = std::fs::create_dir_all(&base);
        let ts = crate::platform::activation::unix_now();
        Some(base.join(format!("{command}_{ts}_{}.scundo", std::process::id())))
    }
}

/// Canonicalizes `path` even when leaf components do not exist yet by canonicalizing the nearest
/// existing ancestor and lexically normalizing the remaining components (blocking `..` escapes).
pub fn canonicalize_best_effort(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        return std::fs::canonicalize(path)
            .map(strip_verbatim_prefix)
            .map_err(|e| format!("Failed resolving path '{}': {e}", path.display()));
    }
    let abs = normalize_lexical(&if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Failed getting current dir: {e}"))?
            .join(path)
    });

    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = abs.as_path();
    while !probe.exists() {
        if let Some(name) = probe.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        match probe.parent() {
            Some(parent) => probe = parent,
            None => break,
        }
    }

    let mut base = if probe.exists() {
        std::fs::canonicalize(probe)
            .map(strip_verbatim_prefix)
            .map_err(|e| format!("Failed resolving ancestor '{}': {e}", probe.display()))?
    } else {
        probe.to_path_buf()
    };

    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(normalize_lexical(&base))
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_starts_with_ci(candidate: &Path, root: &Path) -> bool {
    let c = candidate
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let r = root
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if c == r {
        return true;
    }
    c.starts_with(&format!("{r}\\"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn root_jail_allows_descendants_and_blocks_escape_vectors() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let jail = std::env::temp_dir().join(format!(
            "supercopy_agent_jail_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(jail.join("sub")).unwrap();

        let policy = AgentSafetyPolicy {
            root_jail: Some(jail.clone()),
            ..AgentSafetyPolicy::default()
        };

        assert!(policy.validate_path(&jail.join("sub\\new_file.txt")).is_ok());
        assert!(policy.validate_path(Path::new("sub\\rel.txt")).is_ok());
        assert!(policy.validate_path(&jail.join("..\\outside.txt")).is_err());
        assert!(policy.validate_path(Path::new("C:\\Windows\\System32\\cmd.exe")).is_err());

        let _ = std::fs::remove_dir_all(&jail);
    }

    #[test]
    fn destructive_guard_defaults_to_dry_run_without_yes() {
        let mut policy = AgentSafetyPolicy::default();
        policy.yes = false;
        policy.dry_run = false;
        match policy.check_destructive("delete") {
            DestructiveDecision::DryRunPreview {
                requires_confirmation,
                ..
            } => assert!(requires_confirmation),
            other => panic!("Expected DryRunPreview, got {other:?}"),
        }

        policy.yes = true;
        assert_eq!(policy.check_destructive("delete"), DestructiveDecision::Execute);

        policy.dry_run = true;
        match policy.check_destructive("delete") {
            DestructiveDecision::DryRunPreview {
                requires_confirmation,
                ..
            } => assert!(!requires_confirmation),
            other => panic!("Expected DryRunPreview, got {other:?}"),
        }
    }
}
