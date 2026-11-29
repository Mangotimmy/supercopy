//! Native WinHTTP completion WebHook client (M10).
//!
//! Posts JSON payloads directly via Windows WinHTTP (`winhttp.dll`) with zero external
//! subprocesses, explicit connect/send/receive timeouts, and clear HTTP status reporting.

use std::ffi::c_void;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_win32_err(context: &str) -> String {
    let code = unsafe { GetLastError().0 };
    format!("{context} (WinHttp error {code})")
}

/// Posts a JSON `payload` to an `http://` or `https://` `url` via native WinHTTP.
///
/// Blocking; call from a worker thread. Returns `Ok(status_code)` for `200..=299`, or an
/// actionable error string for `4xx`/`5xx`, invalid URLs, or network/timeout failures.
pub fn post_json(url: &str, payload: &str, timeout_ms: i32) -> Result<u16, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("WebHook URL must start with http:// or https://".to_string());
    }
    let timeout_ms = timeout_ms.max(500);

    let url_w = to_wide(url);
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 2048];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR::from_raw(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR::from_raw(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&url_w[..url_w.len() - 1], 0, &mut comps)
            .map_err(|_| last_win32_err("Invalid WebHook URL"))?;
    }
    if comps.dwHostNameLength == 0 {
        return Err("WebHook URL has an empty host".to_string());
    }
    let host_len = comps.dwHostNameLength as usize;
    host_buf.truncate(host_len);
    host_buf.push(0);

    let path_len = comps.dwUrlPathLength as usize;
    let mut path_w = if path_len == 0 {
        to_wide("/")
    } else {
        path_buf.truncate(path_len);
        path_buf.push(0);
        path_buf
    };
    if path_w.is_empty() {
        path_w = to_wide("/");
    }

    let is_https = comps.nScheme.0 == 2 || url.starts_with("https://");
    let port = comps.nPort;

    let agent = to_wide("SuperCopy/1.0");
    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err(last_win32_err("WinHttpOpen failed"));
    }

    unsafe {
        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    let connect = WinHttpHandle(unsafe {
        WinHttpConnect(session.0, PCWSTR::from_raw(host_buf.as_ptr()), port, 0)
    });
    if connect.0.is_null() {
        return Err(last_win32_err("WinHttpConnect failed"));
    }

    let verb = to_wide("POST");
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            connect.0,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    });
    if request.0.is_null() {
        return Err(last_win32_err("WinHttpOpenRequest failed"));
    }

    let header = to_wide("Content-Type: application/json\r\n");
    unsafe {
        WinHttpAddRequestHeaders(
            request.0,
            &header[..header.len() - 1],
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        )
        .map_err(|_| last_win32_err("WinHttpAddRequestHeaders failed"))?;
    }

    let body = payload.as_bytes();
    unsafe {
        WinHttpSendRequest(
            request.0,
            None,
            Some(body.as_ptr() as *const c_void),
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(|_| last_win32_err("WinHttpSendRequest failed"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|_| last_win32_err("WinHttpReceiveResponse failed"))?;
    }

    let mut status_code: u32 = 0;
    let mut status_size = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|_| last_win32_err("WinHttpQueryHeaders failed"))?;
    }

    if (200..=299).contains(&status_code) {
        Ok(status_code as u16)
    } else {
        Err(format!("WebHook HTTP {status_code}"))
    }
}

/// Sends a test payload to `url`. Blocking; call from a worker thread.
pub fn test(url: &str) -> Result<(), String> {
    let payload = r#"{"event":"test","source":"SuperCopy"}"#;
    post_json(url, payload, 10_000).map(|_| ())
}

/// Escapes a payload for single-quoted PowerShell usage (kept for backwards-compatibility).
pub fn escape_powershell_single_quoted(value: &str) -> String {
    value.replace('\'', "''")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_one_shot_http(response: &'static str, delay_ms: u64) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                if delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
                if !response.is_empty() {
                    let _ = stream.write_all(response.as_bytes());
                }
            }
        });
        port
    }

    #[test]
    fn rejects_non_http_urls_before_network() {
        assert!(test("").is_err());
        assert!(test("ftp://example.com/hook").is_err());
    }

    #[test]
    fn escapes_single_quotes_for_powershell() {
        assert_eq!(escape_powershell_single_quoted("a'b"), "a''b");
    }

    #[test]
    fn winhttp_handles_200_4xx_5xx_and_timeout() {
        let p200 = spawn_one_shot_http("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok", 0);
        let res = post_json(&format!("http://127.0.0.1:{p200}/hook"), r#"{"ok":true}"#, 3000);
        assert_eq!(res, Ok(200));

        let p400 = spawn_one_shot_http(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 3\r\n\r\nbad",
            0,
        );
        let err400 = post_json(&format!("http://127.0.0.1:{p400}/hook"), "{}", 3000).unwrap_err();
        assert!(err400.contains("400"), "unexpected error: {err400}");

        let p500 = spawn_one_shot_http(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 3\r\n\r\nerr",
            0,
        );
        let err500 = post_json(&format!("http://127.0.0.1:{p500}/hook"), "{}", 3000).unwrap_err();
        assert!(err500.contains("500"), "unexpected error: {err500}");

        let ptmo = spawn_one_shot_http("", 1500);
        let err_tmo = post_json(&format!("http://127.0.0.1:{ptmo}/hook"), "{}", 500);
        assert!(err_tmo.is_err(), "expected timeout error");
    }
}
