use std::ffi::c_void;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_FLAG_SECURE,
};

use super::{auth, run_gh};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiPollState {
    Idle,
    Building(String),
    Passed(String),
    Failed(String),
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Lightweight native WinHTTP HTTPS GET client (zero OpenSSL/reqwest bloat).
pub fn winhttp_get(host: &str, path: &str, token: Option<&str>) -> Result<Vec<u8>, String> {
    unsafe {
        let agent = to_wide("GitPushGUI/2.0");
        let h_session = WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_session.is_null() {
            return Err("WinHttpOpen failed".to_owned());
        }
        let _ = WinHttpSetTimeouts(h_session, 8000, 8000, 8000, 15000);
        let host_w = to_wide(host);
        let h_connect = WinHttpConnect(h_session, PCWSTR::from_raw(host_w.as_ptr()), 443, 0);
        if h_connect.is_null() {
            let _ = WinHttpCloseHandle(h_session);
            return Err("WinHttpConnect failed".to_owned());
        }
        let verb = to_wide("GET");
        let path_w = to_wide(path);
        let h_req = WinHttpOpenRequest(
            h_connect,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if h_req.is_null() {
            let _ = WinHttpCloseHandle(h_connect);
            let _ = WinHttpCloseHandle(h_session);
            return Err("WinHttpOpenRequest failed".to_owned());
        }
        let mut hdrs = String::from(
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
        );
        if let Some(tok) = token {
            if !tok.trim().is_empty() {
                hdrs.push_str(&format!("Authorization: Bearer {}\r\n", tok.trim()));
            }
        }
        let hdrs_w = to_wide(&hdrs);
        let _ = WinHttpAddRequestHeaders(h_req, &hdrs_w[..hdrs_w.len() - 1], WINHTTP_ADDREQ_FLAG_ADD);

        let sent = WinHttpSendRequest(h_req, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(h_req, std::ptr::null_mut()).is_ok();
        let mut body = Vec::new();
        if sent {
            loop {
                let mut avail = 0u32;
                if WinHttpQueryDataAvailable(h_req, &mut avail).is_err() || avail == 0 {
                    break;
                }
                let mut chunk = vec![0u8; avail as usize];
                let mut read = 0u32;
                if WinHttpReadData(h_req, chunk.as_mut_ptr() as *mut c_void, avail, &mut read)
                    .is_err()
                    || read == 0
                {
                    break;
                }
                body.extend_from_slice(&chunk[..read as usize]);
                if body.len() > 2 * 1024 * 1024 {
                    break;
                }
            }
        }
        let _ = WinHttpCloseHandle(h_req);
        let _ = WinHttpCloseHandle(h_connect);
        let _ = WinHttpCloseHandle(h_session);
        if !sent {
            return Err("HTTPS request failed (check network/TLS).".to_owned());
        }
        Ok(body)
    }
}

pub fn query_workflow_runs_text(owner_repo: &str, token: Option<&str>) -> String {
    let path = format!("/repos/{owner_repo}/actions/runs?per_page=15");
    match winhttp_get("api.github.com", &path, token) {
        Ok(bytes) => {
            let raw = String::from_utf8_lossy(&bytes);
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
                return format!("Invalid JSON from GitHub API:\r\n{}", &raw[..raw.len().min(400)]);
            };
            if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
                if v.get("workflow_runs").is_none() {
                    return format!(
                        "GitHub API: {msg}\r\n(For private repos, save a PAT Token or login via `gh auth login`.)"
                    );
                }
            }
            let Some(runs) = v.get("workflow_runs").and_then(|r| r.as_array()) else {
                return "No workflow runs found.".to_owned();
            };
            if runs.is_empty() {
                return "No GitHub Actions workflow runs found yet.".to_owned();
            }
            runs.iter()
                .map(|r| {
                    let name = r["name"].as_str().unwrap_or("Workflow");
                    let title = r["display_title"].as_str().unwrap_or("");
                    let branch = r["head_branch"].as_str().unwrap_or("");
                    let status = r["status"].as_str().unwrap_or("");
                    let concl = r["conclusion"].as_str().unwrap_or("");
                    let sha = r["head_sha"].as_str().unwrap_or("");
                    let sha7 = &sha[..sha.len().min(7)];
                    let created = r["created_at"].as_str().unwrap_or("");
                    let icon = match (status, concl) {
                        ("completed", "success") => "[OK]",
                        ("completed", "failure") => "[FAIL]",
                        ("completed", "cancelled") => "[CANCEL]",
                        ("in_progress", _) => "[RUN]",
                        ("queued", _) => "[QUEUE]",
                        _ => "[...]",
                    };
                    let state_lbl = if concl.is_empty() { status } else { concl };
                    format!(
                        "{icon:<8} {name}  |  {branch} ({sha7})  |  {state_lbl}  |  {created}\r\n         {title}"
                    )
                })
                .collect::<Vec<_>>()
                .join("\r\n\r\n")
        }
        Err(e) => e,
    }
}

/// Checks the latest CI/CD run status via `gh run list --limit 1 --json status,conclusion`
/// with automatic native WinHTTP fallback.
pub fn poll_latest_ci_status(repo_dir: &Path, owner_repo: Option<&str>) -> CiPollState {
    if let Ok(raw) = run_gh(
        repo_dir,
        &["run", "list", "--limit", "1", "--json", "status,conclusion,name"],
    ) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(first) = v.as_array().and_then(|a| a.first()) {
                return classify_run(first);
            }
        }
    }
    if let Some(or) = owner_repo {
        let tok = auth::resolve_github_token();
        let path = format!("/repos/{or}/actions/runs?per_page=1");
        if let Ok(bytes) = winhttp_get("api.github.com", &path, tok.as_deref()) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if let Some(first) = v["workflow_runs"].as_array().and_then(|a| a.first()) {
                    return classify_run(first);
                }
            }
        }
    }
    CiPollState::Idle
}

fn classify_run(run: &serde_json::Value) -> CiPollState {
    let name = run["name"].as_str().unwrap_or("Workflow").to_owned();
    let status = run["status"].as_str().unwrap_or("");
    let concl = run["conclusion"].as_str().unwrap_or("");
    match (status, concl) {
        ("completed", "success") => CiPollState::Passed(name),
        ("completed", c) if !c.is_empty() => CiPollState::Failed(format!("{name} ({c})")),
        ("in_progress" | "queued" | "waiting" | "pending", _) => CiPollState::Building(name),
        _ => CiPollState::Idle,
    }
}
