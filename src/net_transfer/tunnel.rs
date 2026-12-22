//! Native `bore` tunnel client (no external executable).
//!
//! The share-code sender normally asks the router for a port mapping. When that is impossible
//! (mobile-hotspot CGNAT, locked-down router), it can expose the single listening port through the
//! public `bore` relay. This module speaks the relay protocol directly, so the shipped exe has
//! zero external `.exe` dependencies and nothing to install:
//!
//! * the client opens a control TCP connection to `<server>:7835` and sends `{"Hello":0}`,
//! * the relay replies `{"Hello":<assigned_port>}`, which becomes `server:<assigned_port>`,
//! * every `{"Connection":"<uuid>"}` asks for a fresh TCP connection carrying `{"Accept":"<uuid>"}`,
//!   after which the relay splices bytes to `127.0.0.1:<local_port>`.
//!
//! Frames are null-terminated JSON, as in bore 0.6's [`shared`] module. The relay is
//! configurable with `SUPERCOPY_BORE_SERVER` (default `bore.pub`); `SUPERCOPY_TUNNEL=0` or
//! `SUPERCOPY_TUNNEL_DISABLE=1` turns the fallback off. Cancellation is a
//! [`tokio_util::sync::CancellationToken`]: dropping the handle closes the control socket and the
//! relay frees the port immediately (there is no child process to leak on Windows).

use std::io::{self, BufRead, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener as StdTcpListener};
use std::os::windows::io::{AsRawHandle, AsRawSocket};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::net_transfer::discovery::is_public_ipv4;

/// 256 KB proxy splice buffer for high-throughput Bore forwarding.
const PROXY_COPY_BUF_SIZE: usize = 256 * 1024;
/// 8 MB WinSock send/recv buffer for high-BDP WAN tunnels.
const TUNNEL_SOCKET_BUF_BYTES: i32 = 8 * 1024 * 1024;
/// Win32 `CREATE_NO_WINDOW` process creation flag.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Official Cloudflare Tunnel release download URL (downloaded ONLY on explicit user click).
pub const CLOUDFLARED_DOWNLOAD_URL: &str =
    "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe";

/// TCP port of the bore relay control protocol (bore 0.6).
pub const BORE_CONTROL_PORT: u16 = 7835;
/// Default public relay used when no override is configured.
pub const DEFAULT_BORE_SERVER: &str = "bore.pub";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_FRAME: usize = 512;

/// Relay configuration for one listening port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoreConfig {
    pub server: String,
    pub local_port: u16,
}

impl BoreConfig {
    /// Reads the opt-out / relay override from the environment, with an optional user-configured
    /// server from Settings (`lan_relay_server`).
    pub fn from_env_or_server(local_port: u16, custom_server: Option<&str>) -> Option<Self> {
        let mut cfg = Self::from_env(local_port)?;
        if std::env::var("SUPERCOPY_BORE_SERVER").is_err() {
            if let Some(s) = custom_server.map(str::trim).filter(|s| !s.is_empty()) {
                cfg.server = s.to_owned();
            }
        }
        Some(cfg)
    }

    /// Reads the opt-out / relay override from the environment. The fallback is enabled by
    /// default; `SUPERCOPY_TUNNEL=0` or `SUPERCOPY_TUNNEL_DISABLE=1` disables it.
    pub fn from_env(local_port: u16) -> Option<Self> {
        let disabled = std::env::var("SUPERCOPY_TUNNEL_DISABLE")
            .ok()
            .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false)
            || std::env::var("SUPERCOPY_TUNNEL")
                .ok()
                .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
                .unwrap_or(false);
        if disabled {
            return None;
        }
        let server = std::env::var("SUPERCOPY_BORE_SERVER")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_BORE_SERVER.to_string());
        Some(Self { server, local_port })
    }
}

/// A running relay client. Dropping it cancels the forwarding task and closes the control socket.
pub struct TunnelHandle {
    cancel: CancellationToken,
}

impl TunnelHandle {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Starts the relay client on the current tokio runtime.
///
/// Returns immediately; the public endpoint is delivered through `ready` as soon as the relay
/// assigns one (and again if a reconnect changes it). The caller must keep the handle alive for
/// as long as the tunnel should be available.
pub fn start(config: BoreConfig, ready: Sender<SocketAddrV4>) -> TunnelHandle {
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    tokio::spawn(async move {
        supervise(config, token, ready).await;
    });
    TunnelHandle { cancel }
}

async fn supervise(
    config: BoreConfig,
    cancel: CancellationToken,
    ready: Sender<SocketAddrV4>,
) {
    let mut announced: Option<SocketAddrV4> = None;
    loop {
        if cancel.is_cancelled() {
            return;
        }
        match connect_once(&config).await {
            Ok((endpoint, reader)) => {
                crate::platform::console::log_event(
                    "P2P-TUNNEL",
                    &format!(
                        "bore relay {} assigned {}:{}",
                        config.server,
                        endpoint.ip(),
                        endpoint.port()
                    ),
                );
                if announced != Some(endpoint) {
                    announced = Some(endpoint);
                    let _ = ready.send(endpoint);
                }
                if let Err(error) = forward_loop(reader, &config, &cancel).await {
                    crate::platform::console::log_event(
                        "P2P-TUNNEL",
                        &format!("bore forwarding stopped: {error}"),
                    );
                }
            }
            Err(error) => {
                crate::platform::console::log_event(
                    "P2P-TUNNEL",
                    &format!("bore relay {} unreachable: {error}", config.server),
                );
            }
        }
        if cancel.is_cancelled() {
            return;
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(RETRY_DELAY) => {}
        }
    }
}

async fn connect_once(
    config: &BoreConfig,
) -> Result<(SocketAddrV4, BufReader<TcpStream>), String> {
    let stream = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((config.server.as_str(), BORE_CONTROL_PORT)),
    )
    .await
    .map_err(|_| "connect timed out".to_string())?
    .map_err(|error| format!("connect failed: {error}"))?;
    let _ = stream.set_nodelay(true);
    let mut stream = stream;
    send_frame(&mut stream, "{\"Hello\":0}")
        .await
        .map_err(|error| format!("hello send failed: {error}"))?;
    let mut reader = BufReader::new(stream);
    let frame = tokio::time::timeout(HELLO_TIMEOUT, read_frame(&mut reader))
        .await
        .map_err(|_| "hello timed out".to_string())?
        .map_err(|error| format!("hello read failed: {error}"))?
        .ok_or_else(|| "relay closed before hello".to_string())?;
    let remote_port = parse_hello_port(&frame)
        .ok_or_else(|| format!("unexpected relay hello: {frame}"))?;
    let endpoint = resolve_public_endpoint(&config.server, remote_port)
        .await
        .ok_or_else(|| format!("no public IPv4 address for relay {}", config.server))?;
    Ok((endpoint, reader))
}

async fn forward_loop(
    mut reader: BufReader<TcpStream>,
    config: &BoreConfig,
    cancel: &CancellationToken,
) -> io::Result<()> {
    let mut connections: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                connections.abort_all();
                return Ok(());
            }
            frame = read_frame(&mut reader) => {
                // Reap finished proxy tasks without holding a second borrow of `connections`
                // across the select (a `join_next()` branch would conflict with `spawn`).
                while connections.try_join_next().is_some() {}
                let Some(frame) = frame? else { return Ok(()) };
                if let Some(id) = parse_connection(&frame) {
                    let server = config.server.clone();
                    let local_port = config.local_port;
                    connections.spawn(async move {
                        if let Err(error) = accept_connection(&server, &id, local_port).await {
                            crate::platform::console::log_event(
                                "P2P-TUNNEL",
                                &format!("bore proxy {id} failed: {error}"),
                            );
                        }
                    });
                } else if let Some(error) = parse_error(&frame) {
                    return Err(io::Error::other(error));
                }
                // `Heartbeat` and unexpected `Hello` frames are harmless keep-alives.
            }
        }
    }
}

fn configure_tokio_tcp(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    unsafe {
        use windows::Win32::Networking::WinSock::{
            setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF,
        };
        let raw = SOCKET(stream.as_raw_socket() as usize);
        let bytes = std::slice::from_raw_parts(
            &TUNNEL_SOCKET_BUF_BYTES as *const i32 as *const u8,
            std::mem::size_of::<i32>(),
        );
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(bytes));
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(bytes));
    }
}

async fn accept_connection(server: &str, id: &str, local_port: u16) -> io::Result<()> {
    let mut remote = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((server, BORE_CONTROL_PORT)),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "relay connect timed out"))??;
    configure_tokio_tcp(&remote);
    send_frame(&mut remote, &format!("{{\"Accept\":\"{id}\"}}")).await?;
    let mut local = TcpStream::connect(("127.0.0.1", local_port)).await?;
    configure_tokio_tcp(&local);
    tokio::io::copy_bidirectional_with_sizes(
        &mut local,
        &mut remote,
        PROXY_COPY_BUF_SIZE,
        PROXY_COPY_BUF_SIZE,
    )
    .await?;
    Ok(())
}

async fn send_frame(stream: &mut TcpStream, message: &str) -> io::Result<()> {
    stream.write_all(message.as_bytes()).await?;
    stream.write_all(b"\0").await?;
    stream.flush().await
}

async fn read_frame(reader: &mut BufReader<TcpStream>) -> io::Result<Option<String>> {
    let mut buffer = Vec::new();
    let read = reader
        .take((MAX_FRAME + 1) as u64)
        .read_until(b'\0', &mut buffer)
        .await?;
    if read == 0 {
        return Ok(None);
    }
    if buffer.last() == Some(&0) {
        buffer.pop();
    }
    if buffer.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "relay frame too large"));
    }
    Ok(Some(String::from_utf8_lossy(&buffer).into_owned()))
}

async fn resolve_public_endpoint(server: &str, port: u16) -> Option<SocketAddrV4> {
    if let Ok(ip) = server.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) if is_public_ipv4(v4) => Some(SocketAddrV4::new(v4, port)),
            _ => None,
        };
    }
    let addresses = tokio::net::lookup_host((server, port)).await.ok()?;
    addresses
        .filter_map(|address| match address {
            SocketAddr::V4(v4) => Some(*v4.ip()),
            SocketAddr::V6(_) => None,
        })
        .find(|ip| is_public_ipv4(*ip))
        .map(|ip| SocketAddrV4::new(ip, port))
}

fn parse_hello_port(frame: &str) -> Option<u16> {
    let rest = frame.trim().strip_prefix("{\"Hello\":")?;
    let port = rest.strip_suffix('}')?.trim().parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

fn parse_connection(frame: &str) -> Option<String> {
    let rest = frame.trim().strip_prefix("{\"Connection\":\"")?;
    let id = rest.strip_suffix("\"}")?;
    (!id.is_empty()).then(|| id.to_string())
}

fn parse_error(frame: &str) -> Option<String> {
    let rest = frame.trim().strip_prefix("{\"Error\":\"")?;
    Some(rest.strip_suffix("\"}")?.to_string())
}

// =============================================================================================
// Cloudflare Tunnel (`cloudflared`) Optional High-Speed Relay Wrapper
// =============================================================================================
// AV-Hygiene Design:
//   - NEVER embeds `cloudflared.exe` (no `include_bytes!`).
//   - NEVER spawns PowerShell, cmd.exe, curl.exe, or bitsadmin.
//   - Downloads strictly on explicit user click in Settings via native WinHTTP HTTPS,
//     verifies Cloudflare's Windows Authenticode signature via `wintrust.dll!WinVerifyTrust`,
//     and binds spawned children to a Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).

/// Managed install location for optional `cloudflared.exe`: `%LOCALAPPDATA%\SuperCopy\bin\cloudflared.exe`.
pub fn cloudflared_install_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join("SuperCopy").join("bin").join("cloudflared.exe"))
}

/// Locates `cloudflared.exe` in `%LOCALAPPDATA%\SuperCopy\bin\` or on `PATH` (no subprocess spawned).
pub fn find_cloudflared_binary() -> Option<PathBuf> {
    if let Some(managed) = cloudflared_install_path() {
        if managed.is_file() {
            return Some(managed);
        }
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join("cloudflared.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Parses a `cloudflared` stderr line for `https://<slug>.trycloudflare.com` and returns `<slug>`.
pub fn parse_trycloudflare_slug(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let idx = lower.find("https://")?;
    let rest = &lower[idx + 8..];
    let end = rest.find(".trycloudflare.com")?;
    let slug = &rest[..end];
    if slug.is_empty() || slug.len() > 63 {
        return None;
    }
    if slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        Some(slug.to_owned())
    } else {
        None
    }
}

/// Verifies the Windows Authenticode digital signature of `path` using `wintrust.dll!WinVerifyTrust`.
pub fn verify_authenticode_signature(path: &Path) -> Result<(), String> {
    use windows::core::{s, w, GUID, PCWSTR};
    use windows::Win32::Foundation::{FreeLibrary, HWND};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    #[repr(C)]
    struct WinTrustFileInfo {
        cb_struct: u32,
        pcwsz_file_path: *const u16,
        h_file: *mut core::ffi::c_void,
        pg_known_subject: *const GUID,
    }

    #[repr(C)]
    struct WinTrustData {
        cb_struct: u32,
        p_policy_callback_data: *mut core::ffi::c_void,
        p_sip_client_data: *mut core::ffi::c_void,
        dw_ui_choice: u32,
        fdw_revocation_checks: u32,
        dw_union_choice: u32,
        p_file: *mut WinTrustFileInfo,
        dw_state_action: u32,
        h_wvt_state_data: *mut core::ffi::c_void,
        pwsz_url_reference: *const u16,
        dw_prov_flags: u32,
        dw_ui_context: u32,
        p_signature_settings: *mut core::ffi::c_void,
    }

    type WinVerifyTrustFn = unsafe extern "system" fn(
        HWND,
        *const GUID,
        *mut core::ffi::c_void,
    ) -> i32;

    // WINTRUST_ACTION_GENERIC_VERIFY_V2 = {00AAC56B-CD44-11d0-8CC2-00C04FC295EE}
    const ACTION_VERIFY_V2: GUID = GUID::from_values(
        0x00AA_C56B,
        0xCD44,
        0x11D0,
        [0x8C, 0xC2, 0x00, 0xC0, 0x4F, 0xC2, 0x95, 0xEE],
    );
    const WTD_UI_NONE: u32 = 2;
    const WTD_REVOKE_NONE: u32 = 0;
    const WTD_CHOICE_FILE: u32 = 1;
    const WTD_STATEACTION_VERIFY: u32 = 1;
    const WTD_STATEACTION_CLOSE: u32 = 2;

    let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide.push(0);

    unsafe {
        let module = LoadLibraryW(w!("wintrust.dll"))
            .map_err(|e| format!("Failed to load wintrust.dll: {e}"))?;
        let proc = GetProcAddress(module, s!("WinVerifyTrust"));
        let Some(proc_fn) = proc else {
            let _ = FreeLibrary(module);
            return Err("WinVerifyTrust export not found".to_owned());
        };
        let verify_fn: WinVerifyTrustFn = std::mem::transmute(proc_fn);

        let mut file_info = WinTrustFileInfo {
            cb_struct: std::mem::size_of::<WinTrustFileInfo>() as u32,
            pcwsz_file_path: PCWSTR::from_raw(wide.as_ptr()).as_ptr(),
            h_file: std::ptr::null_mut(),
            pg_known_subject: std::ptr::null(),
        };
        let mut data = WinTrustData {
            cb_struct: std::mem::size_of::<WinTrustData>() as u32,
            p_policy_callback_data: std::ptr::null_mut(),
            p_sip_client_data: std::ptr::null_mut(),
            dw_ui_choice: WTD_UI_NONE,
            fdw_revocation_checks: WTD_REVOKE_NONE,
            dw_union_choice: WTD_CHOICE_FILE,
            p_file: &mut file_info,
            dw_state_action: WTD_STATEACTION_VERIFY,
            h_wvt_state_data: std::ptr::null_mut(),
            pwsz_url_reference: std::ptr::null(),
            dw_prov_flags: 0,
            dw_ui_context: 0,
            p_signature_settings: std::ptr::null_mut(),
        };
        let status = verify_fn(
            HWND::default(),
            &ACTION_VERIFY_V2,
            &mut data as *mut WinTrustData as *mut core::ffi::c_void,
        );
        data.dw_state_action = WTD_STATEACTION_CLOSE;
        let _ = verify_fn(
            HWND::default(),
            &ACTION_VERIFY_V2,
            &mut data as *mut WinTrustData as *mut core::ffi::c_void,
        );
        let _ = FreeLibrary(module);
        if status == 0 {
            Ok(())
        } else {
            Err(format!("Authenticode signature verification failed (status 0x{:08X})", status as u32))
        }
    }
}

/// Downloads the official `cloudflared-windows-amd64.exe` over HTTPS via native WinHTTP (ONLY on
/// explicit user click), verifies its Authenticode signature, and installs it to
/// `%LOCALAPPDATA%\SuperCopy\bin\cloudflared.exe`.
pub fn download_cloudflared_via_winhttp(
    on_progress: impl Fn(u64, u64),
) -> Result<PathBuf, String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    };

    let dest = cloudflared_install_path()
        .ok_or_else(|| "LOCALAPPDATA is not set".to_owned())?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating bin folder: {e}"))?;
    }
    let tmp_path = dest.with_extension("exe.tmp");

    unsafe {
        let session = WinHttpOpen(
            w!("SuperCopy/1.0"),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen failed".to_owned());
        }
        let connect = WinHttpConnect(session, w!("github.com"), 443, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpConnect failed".to_owned());
        }
        let request = WinHttpOpenRequest(
            connect,
            w!("GET"),
            w!("/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe"),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpOpenRequest failed".to_owned());
        }

        let send_ok = WinHttpSendRequest(request, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(request, std::ptr::null_mut()).is_ok();
        if !send_ok {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err("Failed downloading cloudflared from GitHub".to_owned());
        }

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut core::ffi::c_void),
            &mut status_len,
            std::ptr::null_mut(),
        );
        if status_code != 200 {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(format!("GitHub returned HTTP {status_code}"));
        }

        let mut total_bytes: u32 = 0;
        let mut total_len = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut total_bytes as *mut u32 as *mut core::ffi::c_void),
            &mut total_len,
            std::ptr::null_mut(),
        );

        let mut file = std::fs::File::create(&tmp_path)
            .map_err(|e| format!("Failed creating temp file: {e}"))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut downloaded: u64 = 0;
        loop {
            let mut read: u32 = 0;
            if WinHttpReadData(
                request,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                buf.len() as u32,
                &mut read,
            )
            .is_err()
            {
                let _ = WinHttpCloseHandle(request);
                let _ = WinHttpCloseHandle(connect);
                let _ = WinHttpCloseHandle(session);
                let _ = std::fs::remove_file(&tmp_path);
                return Err("WinHttpReadData failed".to_owned());
            }
            if read == 0 {
                break;
            }
            if let Err(e) = file.write_all(&buf[..read as usize]) {
                let _ = WinHttpCloseHandle(request);
                let _ = WinHttpCloseHandle(connect);
                let _ = WinHttpCloseHandle(session);
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("Failed writing cloudflared: {e}"));
            }
            downloaded += read as u64;
            on_progress(downloaded, total_bytes as u64);
        }
        let _ = file.flush();
        drop(file);
        let _ = WinHttpCloseHandle(request);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
    }

    if let Err(err) = verify_authenticode_signature(&tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&tmp_path, &dest)
        .map_err(|e| format!("Failed installing cloudflared.exe: {e}"))?;
    Ok(dest)
}

/// A managed `cloudflared.exe` child process bound to a Windows Job Object with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so it can never leak as an orphan.
pub struct CloudflaredProcess {
    child: Child,
    job: windows::Win32::Foundation::HANDLE,
}

unsafe impl Send for CloudflaredProcess {}

impl CloudflaredProcess {
    fn spawn(bin: &Path, args: &[&str], pipe_stderr: bool) -> Result<Self, String> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        verify_authenticode_signature(bin)?;
        let child = Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(if pipe_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed starting cloudflared: {e}"))?;

        let job = unsafe {
            let job = CreateJobObjectW(None, None).unwrap_or(HANDLE::default());
            if !job.is_invalid() {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let _ = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                let proc_handle = HANDLE(child.as_raw_handle() as *mut core::ffi::c_void);
                if AssignProcessToJobObject(job, proc_handle).is_err() {
                    let _ = CloseHandle(job);
                    HANDLE::default()
                } else {
                    job
                }
            } else {
                HANDLE::default()
            }
        };

        Ok(Self { child, job })
    }
}

impl Drop for CloudflaredProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.job.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.job);
            }
            self.job = windows::Win32::Foundation::HANDLE::default();
        }
    }
}

/// Builds CLI arguments for `cloudflared tunnel` with an explicit origin scheme, edge protocol,
/// `--no-autoupdate`, and `--loglevel info`.
///
/// `--loglevel error` MUST NOT be used: the Cloudflare Quick Tunnel hostname is only printed in
/// the banner at INF level (`INF |  https://<slug>.trycloudflare.com  |`). With `error` stderr is
/// silent, the readiness probe always times out and every share silently fell back to Bore while
/// the UI claimed Cloudflare was "not installed" even though it was.
///
/// `scheme` is `"tcp"` for the app's E2EE share-code stream (peers arrive through
/// `cloudflared access tcp`) or `"http"` for the browser download page served by the same-port
/// HTTP fallback.
pub fn build_cloudflared_tunnel_args(local_port: u16, protocol: &str, scheme: &str) -> Vec<String> {
    let proto = match protocol.trim().to_ascii_lowercase().as_str() {
        "http2" => "http2",
        _ => "quic",
    };
    let origin_scheme = if scheme.trim().eq_ignore_ascii_case("http") {
        "http"
    } else {
        "tcp"
    };
    vec![
        "tunnel".to_owned(),
        "--url".to_owned(),
        format!("{origin_scheme}://127.0.0.1:{local_port}"),
        "--protocol".to_owned(),
        proto.to_owned(),
        "--no-autoupdate".to_owned(),
        "--loglevel".to_owned(),
        "info".to_owned(),
    ]
}

/// Maximum stderr lines retained for a failed tunnel start (diagnostics / user-facing reason).
const CLOUDFLARED_STDERR_TAIL_LINES: usize = 8;

fn try_start_cloudflare_tunnel_with_protocol(
    bin: &Path,
    local_port: u16,
    protocol: &str,
    scheme: &str,
    wait_timeout: Duration,
) -> Result<(CloudflaredProcess, String), String> {
    let args = build_cloudflared_tunnel_args(local_port, protocol, scheme);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut proc = CloudflaredProcess::spawn(bin, &arg_refs, true)?;
    let stderr = proc
        .child
        .stderr
        .take()
        .ok_or_else(|| "Failed to capture cloudflared stderr".to_owned())?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let tail = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let tail_bg = std::sync::Arc::clone(&tail);
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stderr);
        let mut line = String::new();
        let mut sent = false;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(mut log) = tail_bg.lock() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            if log.len() >= CLOUDFLARED_STDERR_TAIL_LINES {
                                log.remove(0);
                            }
                            log.push(trimmed.to_owned());
                        }
                    }
                    if !sent {
                        if let Some(slug) = parse_trycloudflare_slug(&line) {
                            let _ = tx.send(slug);
                            sent = true;
                        }
                    }
                }
            }
        }
    });
    match rx.recv_timeout(wait_timeout) {
        Ok(slug) => Ok((proc, slug)),
        Err(_) => {
            let detail = tail
                .lock()
                .map(|lines| lines.join(" | "))
                .unwrap_or_default();
            let detail = if detail.is_empty() {
                "no cloudflared output".to_owned()
            } else {
                detail
            };
            Err(format!(
                "Timed out waiting for Cloudflare Quick Tunnel hostname ({scheme}/{protocol}): {detail}"
            ))
        }
    }
}

/// Starts a cloudflared Quick Tunnel for `scheme` (`quic` first, then `http2` when UDP/QUIC is
/// blocked by the ISP or firewall).
fn start_cloudflare_tunnel_with_scheme(
    local_port: u16,
    scheme: &str,
) -> Result<(CloudflaredProcess, String), String> {
    let bin = find_cloudflared_binary()
        .ok_or_else(|| "cloudflared.exe not found (install in Settings → LAN P2P)".to_owned())?;
    let pref = crate::platform::settings::Settings::load()
        .map(|s| s.wan_transport_pref)
        .unwrap_or_else(|_| "auto".to_owned());
    if pref.eq_ignore_ascii_case("http2_443") {
        crate::platform::console::log_event(
            "P2P-CF",
            "Restricted network mode (http2_443): starting Cloudflare Tunnel directly over HTTP/2 (TCP 443)",
        );
        return try_start_cloudflare_tunnel_with_protocol(
            &bin,
            local_port,
            "http2",
            scheme,
            Duration::from_secs(15),
        );
    }
    match try_start_cloudflare_tunnel_with_protocol(
        &bin,
        local_port,
        "quic",
        scheme,
        Duration::from_secs(12),
    ) {
        Ok(ready) => Ok(ready),
        Err(quic_err) => {
            crate::platform::console::log_event(
                "P2P-CF",
                &format!("QUIC tunnel failed ({quic_err}); falling back to HTTP/2"),
            );
            try_start_cloudflare_tunnel_with_protocol(
                &bin,
                local_port,
                "http2",
                scheme,
                Duration::from_secs(15),
            )
        }
    }
}


/// Starts the **TCP** Quick Tunnel used by the app's E2EE share-code peers
/// (`cloudflared tunnel --url tcp://127.0.0.1:<local_port> --protocol quic|http2 --loglevel info`).
pub fn start_cloudflare_sender(local_port: u16) -> Result<(CloudflaredProcess, String), String> {
    start_cloudflare_tunnel_with_scheme(local_port, "tcp")
}

/// Starts an **HTTP** Quick Tunnel for the browser download QR.
///
/// The share-code tunnel is a raw TCP service: peer apps reach it through
/// `cloudflared access tcp`, but a phone browser cannot use a `https://…trycloudflare.com`
/// hostname backed by a TCP origin. This second, dedicated HTTP tunnel points at the same
/// share-code port so the same-port HTTP fallback (index + `/download/<id>`) is what Cloudflare
/// forwards. Failure here is non-fatal: the QR falls back to the relay / verified WAN / LAN URL.
pub fn start_cloudflare_http_sender(local_port: u16) -> Result<(CloudflaredProcess, String), String> {
    start_cloudflare_tunnel_with_scheme(local_port, "http")
}

/// Starts a local loopback bridge (`cloudflared access tcp --hostname <slug>.trycloudflare.com
/// --url 127.0.0.1:<free_port>`) and returns the process guard + local loopback `SocketAddrV4`.
pub fn start_cloudflare_receiver_bridge(
    slug: &str,
) -> Result<(CloudflaredProcess, SocketAddrV4), String> {
    let bin = find_cloudflared_binary()
        .ok_or_else(|| "cloudflared.exe is required to receive Cloudflare Tunnel codes (install in Settings → LAN P2P)".to_owned())?;
    let probe = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|e| format!("Failed picking local loopback port: {e}"))?;
    let local_port = probe
        .local_addr()
        .map_err(|e| format!("Failed reading loopback port: {e}"))?
        .port();
    drop(probe);

    let hostname = format!("{slug}.trycloudflare.com");
    let local_url = format!("127.0.0.1:{local_port}");
    let proc = CloudflaredProcess::spawn(
        &bin,
        &["access", "tcp", "--hostname", &hostname, "--url", &local_url],
        false,
    )?;
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, local_port);
    let mut ready = false;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if std::net::TcpStream::connect_timeout(&SocketAddr::V4(addr), Duration::from_millis(120))
            .is_ok()
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !ready {
        return Err(format!(
            "cloudflared access bridge for {hostname} did not become ready within 6s"
        ));
    }
    Ok((proc, addr))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the Quick Tunnel banner with the assigned hostname is logged at INF level.
    /// `--loglevel error` hid it, so every tunnel start timed out and the app silently fell back
    /// to Bore while reporting Cloudflare as "not installed". The builder must request INFO.
    #[test]
    fn cloudflared_arg_builder_keeps_info_level_for_slug_detection_and_supports_http_origin() {
        let tcp = build_cloudflared_tunnel_args(53319, "quic", "tcp");
        assert_eq!(
            tcp,
            vec![
                "tunnel".to_owned(),
                "--url".to_owned(),
                "tcp://127.0.0.1:53319".to_owned(),
                "--protocol".to_owned(),
                "quic".to_owned(),
                "--no-autoupdate".to_owned(),
                "--loglevel".to_owned(),
                "info".to_owned(),
            ]
        );
        assert!(
            !tcp.iter().any(|arg| arg == "error"),
            "error level hides the trycloudflare banner"
        );
        let http2 = build_cloudflared_tunnel_args(53319, "http2", "http");
        assert!(http2.contains(&"http2".to_string()));
        assert!(http2.contains(&"http://127.0.0.1:53319".to_string()));
        assert!(http2.contains(&"--no-autoupdate".to_string()));
        assert_eq!(
            http2.get(http2.len() - 1).map(String::as_str),
            Some("info")
        );
        // Unknown protocols/schemes degrade safely instead of producing an invalid URL.
        let weird = build_cloudflared_tunnel_args(1024, "bogus", "bogus");
        assert!(weird.contains(&"quic".to_string()));
        assert!(weird.contains(&"tcp://127.0.0.1:1024".to_string()));
    }

    #[test]
    fn parses_trycloudflare_slug_from_stderr_banner() {
        let line = "2026-11-25T05:00:00Z INF |  https://alpha-bravo-charlie-42.trycloudflare.com  |";
        assert_eq!(
            parse_trycloudflare_slug(line),
            Some("alpha-bravo-charlie-42".to_string())
        );
        assert_eq!(parse_trycloudflare_slug("no url here"), None);
    }

    #[test]
    fn relay_frames_parse_without_a_json_dependency() {
        assert_eq!(parse_hello_port("{\"Hello\":44321}"), Some(44321));
        assert_eq!(parse_hello_port("{\"Hello\":0}"), None);
        assert_eq!(parse_hello_port("Heartbeat"), None);
        assert_eq!(
            parse_connection("{\"Connection\":\"6f5a1f0e-2b0c-4f52-9c2b-6a1a3e6f0d11\"}"),
            Some("6f5a1f0e-2b0c-4f52-9c2b-6a1a3e6f0d11".to_string())
        );
        assert_eq!(parse_connection("Heartbeat"), None);
        assert_eq!(parse_error("{\"Error\":\"port in use\"}"), Some("port in use".to_string()));
    }

    #[test]
    fn tunnel_is_enabled_by_default_and_has_a_server_override() {
        // The default is decided by the absence of the opt-out variables; this process normally
        // has neither, so the config must be present.
        if std::env::var_os("SUPERCOPY_TUNNEL").is_none()
            && std::env::var_os("SUPERCOPY_TUNNEL_DISABLE").is_none()
        {
            let config = BoreConfig::from_env(53319).expect("tunnel enabled by default");
            assert_eq!(config.local_port, 53319);
            assert!(!config.server.is_empty());
        }
    }
}
