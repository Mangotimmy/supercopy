use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const KEYRING_SERVICE: &str = "GitPushGUI";
const KEYRING_USER: &str = "github_pat";

/// Stores a GitHub Personal Access Token securely in Windows Credential Manager.
pub fn save_pat(token: &str) -> Result<(), String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return clear_pat();
    }
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|e| format!("Keyring init failed: {e}"))?;
    entry
        .set_password(trimmed)
        .map_err(|e| format!("Failed to store PAT in Windows Credential Manager: {e}"))
}

/// Loads the stored GitHub PAT from Windows Credential Manager (never plaintext).
pub fn load_pat() -> Option<String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).ok()?;
    let pw = entry.get_password().ok()?;
    let trimmed = pw.trim().to_owned();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Removes the stored GitHub PAT from Windows Credential Manager.
pub fn clear_pat() -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|e| format!("Keyring init failed: {e}"))?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Failed to clear PAT: {e}")),
    }
}

/// Resolves the best available GitHub token: Keyring PAT -> GITHUB_TOKEN env -> `gh auth token`.
pub fn resolve_github_token() -> Option<String> {
    if let Some(pat) = load_pat() {
        return Some(pat);
    }
    if let Ok(env_tok) = std::env::var("GITHUB_TOKEN") {
        if !env_tok.trim().is_empty() {
            return Some(env_tok.trim().to_owned());
        }
    }
    try_gh_auth_token()
}

pub fn try_gh_auth_token() -> Option<String> {
    let out = Command::new("gh")
        .args(["auth", "token"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if out.status.success() {
        let tok = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

pub fn is_gh_authenticated() -> bool {
    Command::new("gh")
        .args(["auth", "status"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Launches `gh auth login --web` in a visible console window so the user can complete OAuth.
pub fn launch_gh_web_login() -> Result<(), String> {
    Command::new("cmd")
        .args(["/C", "start", "GitHub CLI Login", "cmd", "/K", "gh auth login --web"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch gh auth login: {e}"))
}

/// RAII temporary `GIT_ASKPASS` script that injects a PAT from Windows Credential Manager
/// for HTTPS git operations without ever writing the token into `.git/config` or `config.json`.
pub struct TempAskPass {
    path: Option<PathBuf>,
}

impl TempAskPass {
    pub fn prepare(cmd: &mut Command) -> Self {
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");

        if let Some(pat) = load_pat() {
            let mut p = std::env::temp_dir();
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            p.push(format!("gpgui_askpass_{}_{nonce}.cmd", std::process::id()));
            // Safe batch helper: answers username with x-access-token, password with PAT
            let escaped = pat.replace('%', "%%");
            let script = format!(
                "@echo off\r\necho %~1 | findstr /i \"username\" >nul\r\nif %errorlevel%==0 (\r\n  echo x-access-token\r\n) else (\r\n  echo {escaped}\r\n)\r\n"
            );
            if fs::write(&p, script).is_ok() {
                cmd.env("GIT_ASKPASS", &p);
                cmd.env("GCM_INTERACTIVE", "never");
                return Self { path: Some(p) };
            }
        }
        Self { path: None }
    }
}

impl Drop for TempAskPass {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(p);
        }
    }
}
