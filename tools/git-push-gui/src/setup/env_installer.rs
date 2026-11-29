use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

use crate::git::actions::winhttp_get;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Default)]
pub struct GitEnvStatus {
    pub git_version: Option<String>,
    pub lfs_version: Option<String>,
    #[allow(dead_code)]
    pub winget_available: bool,
}

impl GitEnvStatus {
    pub fn is_ready(&self) -> bool {
        self.git_version.is_some() && self.lfs_version.is_some()
    }
}

#[derive(Debug, Clone)]
pub enum InstallStage {
    RunningWinget(String),
    QueryingRelease(String),
    Downloading {
        name: String,
        done: u64,
        total: u64,
    },
    Installing(String),
    RefreshingPath,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn run_silent(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        None
    }
}

fn inject_dir_into_path(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    let dir_str = dir.to_string_lossy().to_string();
    let cur = std::env::var("PATH").unwrap_or_default();
    if !cur
        .split(';')
        .any(|p| p.trim().eq_ignore_ascii_case(&dir_str))
    {
        let next = if cur.is_empty() {
            dir_str
        } else {
            format!("{dir_str};{cur}")
        };
        std::env::set_var("PATH", next);
    }
}

/// Checks if `git`, `git-lfs`, and `winget` are installed.
/// Falls back to common Windows Git installation folders and auto-initializes LFS filters.
pub fn check_git_environment() -> GitEnvStatus {
    let mut git_version = run_silent("git", &["--version"]);
    if git_version.is_none() {
        let mut candidates = vec![
            PathBuf::from(r"C:\Program Files\Git\cmd"),
            PathBuf::from(r"C:\Program Files (x86)\Git\cmd"),
        ];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local).join(r"Programs\Git\cmd"));
        }
        for dir in candidates {
            if dir.join("git.exe").is_file() {
                inject_dir_into_path(&dir);
                git_version = run_silent("git", &["--version"]);
                if git_version.is_some() {
                    break;
                }
            }
        }
    }

    let mut lfs_version = if git_version.is_some() {
        run_silent("git", &["lfs", "version"])
    } else {
        None
    };

    if lfs_version.is_none() {
        let lfs_dir = PathBuf::from(r"C:\Program Files\Git LFS");
        if lfs_dir.join("git-lfs.exe").is_file() {
            inject_dir_into_path(&lfs_dir);
            if git_version.is_some() {
                lfs_version = run_silent("git", &["lfs", "version"]);
            }
        }
    }

    if lfs_version.is_some() {
        let filter_cfg = run_silent("git", &["config", "--global", "filter.lfs.process"]);
        if filter_cfg.as_deref().unwrap_or("").is_empty() {
            let _ = run_silent("git", &["lfs", "install", "--skip-repo"]);
        }
    }

    let winget_available = run_silent("winget", &["--version"]).is_some();

    GitEnvStatus {
        git_version,
        lfs_version,
        winget_available,
    }
}

/// Hot-reloads the Windows System & User `PATH` from Registry into the current process.
pub fn refresh_path_from_registry() {
    let mut parts: Vec<String> = Vec::new();
    let mut push_unique = |raw: &str| {
        for seg in raw.split(';') {
            let t = seg.trim();
            if !t.is_empty() && !parts.iter().any(|p| p.eq_ignore_ascii_case(t)) {
                parts.push(t.to_owned());
            }
        }
    };

    if let Ok(hklm) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment")
    {
        if let Ok(val) = hklm.get_value::<String, _>("Path") {
            push_unique(&val);
        }
    }
    if let Ok(hkcu) = RegKey::predef(HKEY_CURRENT_USER).open_subkey("Environment") {
        if let Ok(val) = hkcu.get_value::<String, _>("Path") {
            push_unique(&val);
        }
    }
    if let Ok(cur) = std::env::var("PATH") {
        push_unique(&cur);
    }
    for extra in [r"C:\Program Files\Git\cmd", r"C:\Program Files\Git LFS"] {
        if Path::new(extra).is_dir() {
            push_unique(extra);
        }
    }
    if !parts.is_empty() {
        std::env::set_var("PATH", parts.join(";"));
    }
}

fn parse_https_url(url: &str) -> Result<(String, String), String> {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| format!("Unsupported URL scheme: {url}"))?;
    let (host, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/"),
    };
    Ok((host.to_owned(), path.to_owned()))
}

/// Streams a remote HTTPS file to disk using native Windows WinHTTP (follows redirects automatically).
pub fn download_file_winhttp(
    url: &str,
    dest: &Path,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let (host, path) = parse_https_url(url)?;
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
        let _ = WinHttpSetTimeouts(h_session, 15_000, 15_000, 30_000, 120_000);
        let host_w = to_wide(&host);
        let h_connect = WinHttpConnect(h_session, PCWSTR::from_raw(host_w.as_ptr()), 443, 0);
        if h_connect.is_null() {
            let _ = WinHttpCloseHandle(h_session);
            return Err(format!("WinHttpConnect failed for {host}"));
        }
        let verb = to_wide("GET");
        let path_w = to_wide(&path);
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

        let res = (|| -> Result<(), String> {
            WinHttpSendRequest(h_req, None, None, 0, 0, 0)
                .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
            WinHttpReceiveResponse(h_req, std::ptr::null_mut())
                .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;

            let mut total_u32: u32 = 0;
            let mut len = std::mem::size_of::<u32>() as u32;
            let mut idx = 0u32;
            let total: u64 = if WinHttpQueryHeaders(
                h_req,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut total_u32 as *mut u32 as *mut c_void),
                &mut len,
                &mut idx as *mut u32,
            )
            .is_ok()
            {
                total_u32 as u64
            } else {
                0
            };

            let mut file =
                File::create(dest).map_err(|e| format!("Failed to create installer file: {e}"))?;
            let mut downloaded: u64 = 0;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut avail = 0u32;
                if WinHttpQueryDataAvailable(h_req, &mut avail).is_err() || avail == 0 {
                    break;
                }
                let to_read = (avail as usize).min(buf.len()) as u32;
                let mut read = 0u32;
                WinHttpReadData(h_req, buf.as_mut_ptr() as *mut c_void, to_read, &mut read)
                    .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
                if read == 0 {
                    break;
                }
                file.write_all(&buf[..read as usize])
                    .map_err(|e| format!("Write failed: {e}"))?;
                downloaded += read as u64;
                on_progress(downloaded, total);
            }
            file.flush().map_err(|e| format!("Flush failed: {e}"))?;
            if downloaded == 0 {
                return Err("Downloaded 0 bytes from server.".to_owned());
            }
            Ok(())
        })();

        let _ = WinHttpCloseHandle(h_req);
        let _ = WinHttpCloseHandle(h_connect);
        let _ = WinHttpCloseHandle(h_session);
        res
    }
}

fn fetch_release_asset_url(api_path: &str, matcher: impl Fn(&str) -> bool) -> Result<(String, String), String> {
    let bytes = winhttp_get("api.github.com", api_path, None)?;
    let v: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid GitHub Releases JSON: {e}"))?;
    let assets = v["assets"]
        .as_array()
        .ok_or_else(|| "No release assets found.".to_owned())?;
    for a in assets {
        let name = a["name"].as_str().unwrap_or("");
        let url = a["browser_download_url"].as_str().unwrap_or("");
        if !url.is_empty() && matcher(name) {
            return Ok((name.to_owned(), url.to_owned()));
        }
    }
    Err("Matching Windows installer asset not found in latest release.".to_owned())
}

fn try_winget_install(pkg_id: &str) -> bool {
    Command::new("winget")
        .args([
            "install",
            "--id",
            pkg_id,
            "-e",
            "--source",
            "winget",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Automatically installs missing Git for Windows and/or Git LFS (winget primary, WinHTTP + silent Inno Setup fallback),
/// then hot-reloads PATH from the Windows Registry.
pub fn install_git_and_lfs(
    missing_git: bool,
    missing_lfs: bool,
    mut on_progress: impl FnMut(InstallStage),
) -> Result<GitEnvStatus, String> {
    let winget_ok = run_silent("winget", &["--version"]).is_some();

    if missing_git {
        let mut installed = false;
        if winget_ok {
            on_progress(InstallStage::RunningWinget("Git.Git".to_owned()));
            installed = try_winget_install("Git.Git");
        }
        if !installed {
            on_progress(InstallStage::QueryingRelease("Git for Windows".to_owned()));
            let (name, url) = fetch_release_asset_url(
                "/repos/git-for-windows/git/releases/latest",
                |n| n.starts_with("Git-") && n.ends_with("-64-bit.exe"),
            )?;
            let dest = std::env::temp_dir().join(&name);
            download_file_winhttp(&url, &dest, |done, total| {
                on_progress(InstallStage::Downloading {
                    name: name.clone(),
                    done,
                    total,
                });
            })?;
            on_progress(InstallStage::Installing(name.clone()));
            let status = Command::new(&dest)
                .args([
                    "/VERYSILENT",
                    "/NORESTART",
                    "/NOCANCEL",
                    "/SP-",
                    "/COMPONENTS=gitlfs",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| format!("Failed to launch Git installer: {e}"))?;
            let _ = std::fs::remove_file(&dest);
            if !status.success() {
                return Err(format!("Git installer exited with code {:?}", status.code()));
            }
        }
    }

    // Refresh PATH right after Git install so we can see if Git already bundled git-lfs
    on_progress(InstallStage::RefreshingPath);
    refresh_path_from_registry();
    let mid = check_git_environment();

    if missing_lfs && mid.lfs_version.is_none() {
        let mut installed = false;
        if winget_ok {
            on_progress(InstallStage::RunningWinget("GitHub.GitLFS".to_owned()));
            installed = try_winget_install("GitHub.GitLFS");
        }
        if !installed {
            on_progress(InstallStage::QueryingRelease("Git LFS".to_owned()));
            let (name, url) = fetch_release_asset_url(
                "/repos/git-lfs/git-lfs/releases/latest",
                |n| n.starts_with("git-lfs-windows") && n.ends_with(".exe"),
            )?;
            let dest = std::env::temp_dir().join(&name);
            download_file_winhttp(&url, &dest, |done, total| {
                on_progress(InstallStage::Downloading {
                    name: name.clone(),
                    done,
                    total,
                });
            })?;
            on_progress(InstallStage::Installing(name.clone()));
            let status = Command::new(&dest)
                .args(["/VERYSILENT", "/NORESTART", "/NOCANCEL", "/SP-"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| format!("Failed to launch Git LFS installer: {e}"))?;
            let _ = std::fs::remove_file(&dest);
            if !status.success() {
                return Err(format!(
                    "Git LFS installer exited with code {:?}",
                    status.code()
                ));
            }
        }
        on_progress(InstallStage::RefreshingPath);
        refresh_path_from_registry();
    }

    let final_status = check_git_environment();
    if final_status.git_version.is_none() {
        return Err("Git installation finished, but `git` is still not found in PATH.".to_owned());
    }
    Ok(final_status)
}

/// Runs `git lfs install`, tracks each large file path, and stages `.gitattributes`.
pub fn track_large_files_with_lfs(repo_dir: &Path, paths: &[String]) -> Result<Vec<String>, String> {
    let mut log = Vec::new();
    let init = Command::new("git")
        .current_dir(repo_dir)
        .args(["lfs", "install"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to run git lfs install: {e}"))?;
    if !init.status.success() {
        return Err(String::from_utf8_lossy(&init.stderr).trim().to_owned());
    }
    log.push("$ git lfs install -> OK".to_owned());

    for p in paths {
        let out = Command::new("git")
            .current_dir(repo_dir)
            .args(["lfs", "track", p])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to track {p}: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        log.push(format!("$ git lfs track \"{p}\" -> OK"));
    }

    let _ = Command::new("git")
        .current_dir(repo_dir)
        .args(["add", ".gitattributes"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    log.push("$ git add .gitattributes -> OK".to_owned());
    Ok(log)
}
