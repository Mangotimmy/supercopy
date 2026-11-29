//! S3-compatible (AWS / MinIO / R2 / Backblaze B2) and Azure Blob Storage targets (Feature #6).
//!
//! Pure Rust + WinHTTP + Windows CNG (`crate::core::remote::ssh::cng`). Supports:
//! - URL parsing (`s3://bucket/key`, `azblob://account/container/blob`)
//! - AWS Signature Version 4 (`AWS4-HMAC-SHA256`) request signing
//! - Azure Storage Shared Key (`SharedKey`) & SAS token authentication
//! - WinHTTP `PUT`, `GET`, `HEAD`, and `DELETE` object transfers

use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::core::path_utils::to_wide;
use crate::core::remote::ssh::cng::{hmac_sha256, sha256};

/// S3-compatible endpoint configuration.
#[derive(Debug, Clone)]
pub struct S3Config {
    /// Hostname (e.g. `s3.us-east-1.amazonaws.com` or `127.0.0.1`).
    pub endpoint_host: String,
    pub port: u16,
    pub use_https: bool,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// Optional path-style addressing (true for MinIO/custom endpoints).
    pub path_style: bool,
}

/// Azure Blob Storage endpoint configuration.
#[derive(Debug, Clone)]
pub struct AzureBlobConfig {
    pub account_name: String,
    pub container: String,
    /// Base64-encoded storage account key (optional if `sas_token` is provided).
    pub account_key_b64: String,
    /// Optional SAS query string (e.g. `sv=2022-11-02&ss=b&...`).
    pub sas_token: String,
    /// Override host (default: `{account_name}.blob.core.windows.net`).
    pub custom_host: Option<String>,
    pub port: u16,
    pub use_https: bool,
}

/// Parsed cloud object URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudTarget {
    S3 { bucket: String, key: String },
    AzureBlob { account: String, container: String, blob: String },
}

/// Parses `s3://bucket/key` or `azblob://account/container/blob`.
pub fn parse_cloud_url(url: &str) -> Result<CloudTarget, String> {
    if let Some(rest) = url.strip_prefix("s3://") {
        let (bucket, key) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i + 1..].trim_start_matches('/')),
            None => (rest, ""),
        };
        if bucket.is_empty() {
            return Err("s3:// URL missing bucket name".to_string());
        }
        return Ok(CloudTarget::S3 {
            bucket: bucket.to_string(),
            key: key.to_string(),
        });
    }
    if let Some(rest) = url.strip_prefix("azblob://") {
        let mut parts = rest.splitn(3, '/');
        let account = parts.next().unwrap_or("");
        let container = parts.next().unwrap_or("");
        let blob = parts.next().unwrap_or("").trim_start_matches('/');
        if account.is_empty() || container.is_empty() {
            return Err("azblob:// URL requires account and container".to_string());
        }
        return Ok(CloudTarget::AzureBlob {
            account: account.to_string(),
            container: container.to_string(),
            blob: blob.to_string(),
        });
    }
    Err(format!("unsupported cloud URL scheme: {url}"))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Computes AWS Signature Version 4 headers (`Authorization`, `x-amz-date`, `x-amz-content-sha256`).
///
/// `amz_date` must be formatted as `YYYYMMDDTHHMMSSZ` (e.g. `20261119T120000Z`).
pub fn sign_s3_request(
    config: &S3Config,
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    payload: &[u8],
    amz_date: &str,
) -> Result<Vec<(String, String)>, String> {
    if amz_date.len() < 8 || !amz_date.is_char_boundary(8) {
        return Err("amz_date must be at least YYYYMMDD ASCII".to_string());
    }
    let date_stamp = &amz_date[..8];
    let payload_hash = hex_lower(&sha256(&[payload])?);
    let host_header = if (config.use_https && config.port == 443)
        || (!config.use_https && config.port == 80)
    {
        config.endpoint_host.clone()
    } else {
        format!("{}:{}", config.endpoint_host, config.port)
    };

    let canonical_headers = format!(
        "host:{host_header}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
    );
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let canonical_req_hash = hex_lower(&sha256(&[canonical_request.as_bytes()])?);
    let scope = format!("{date_stamp}/{}/s3/aws4_request", config.region);
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{canonical_req_hash}");

    let k_secret = format!("AWS4{}", config.secret_access_key);
    let k_date = hmac_sha256(k_secret.as_bytes(), &[date_stamp.as_bytes()])?;
    let k_region = hmac_sha256(&k_date, &[config.region.as_bytes()])?;
    let k_service = hmac_sha256(&k_region, &[b"s3"])?;
    let k_signing = hmac_sha256(&k_service, &[b"aws4_request"])?;
    let sig = hex_lower(&hmac_sha256(&k_signing, &[string_to_sign.as_bytes()])?);

    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}",
        config.access_key_id
    );
    Ok(vec![
        ("Authorization".to_string(), auth),
        ("x-amz-date".to_string(), amz_date.to_string()),
        ("x-amz-content-sha256".to_string(), payload_hash),
    ])
}

/// Computes an Azure Blob Storage Shared Key `Authorization` header (or returns SAS query headers).
pub fn sign_azure_request(
    config: &AzureBlobConfig,
    method: &str,
    blob_path: &str,
    content_length: usize,
    x_ms_date: &str,
    x_ms_version: &str,
) -> Result<Vec<(String, String)>, String> {
    let mut headers = vec![
        ("x-ms-date".to_string(), x_ms_date.to_string()),
        ("x-ms-version".to_string(), x_ms_version.to_string()),
    ];
    if method == "PUT" {
        headers.push(("x-ms-blob-type".to_string(), "BlockBlob".to_string()));
    }
    if !config.sas_token.is_empty() {
        return Ok(headers);
    }
    let key_bytes = base64_decode(&config.account_key_b64)?;
    let len_str = if content_length == 0 {
        String::new()
    } else {
        content_length.to_string()
    };
    let canonical_headers = if method == "PUT" {
        format!("x-ms-blob-type:BlockBlob\nx-ms-date:{x_ms_date}\nx-ms-version:{x_ms_version}\n")
    } else {
        format!("x-ms-date:{x_ms_date}\nx-ms-version:{x_ms_version}\n")
    };
    let canonical_resource = format!(
        "/{}/{}/{}",
        config.account_name,
        config.container,
        blob_path.trim_start_matches('/')
    );
    let string_to_sign = format!(
        "{method}\n\n\n{len_str}\n\n\n\n\n\n\n\n\n{canonical_headers}{canonical_resource}"
    );
    let mac = hmac_sha256(&key_bytes, &[string_to_sign.as_bytes()])?;
    let sig_b64 = base64_encode(&mac);
    headers.push((
        "Authorization".to_string(),
        format!("SharedKey {}:{sig_b64}", config.account_name),
    ));
    Ok(headers)
}

/// Executes a WinHTTP request against a cloud endpoint and returns `(status_code, response_body)`.
pub fn cloud_http_request(
    host: &str,
    port: u16,
    use_https: bool,
    method: &str,
    path_and_query: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<(u32, Vec<u8>), String> {
    struct WinHttpHandle(*mut c_void);
    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle was returned by WinHttpOpen/Connect/OpenRequest.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let agent_w = to_wide("SuperCopy/1.0");
    // SAFETY: valid wide agent string.
    let session_raw = unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(agent_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session_raw.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    let session = WinHttpHandle(session_raw);

    let host_w = to_wide(host);
    // SAFETY: session handle is valid and host_w is NUL-terminated.
    let conn_raw = unsafe { WinHttpConnect(session.0, PCWSTR::from_raw(host_w.as_ptr()), port, 0) };
    if conn_raw.is_null() {
        return Err(format!("WinHttpConnect({host}:{port}) failed"));
    }
    let conn = WinHttpHandle(conn_raw);

    let verb_w = to_wide(method);
    let obj_w = to_wide(path_and_query);
    let flags = if use_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    // SAFETY: conn is valid; verb_w and obj_w are NUL-terminated.
    let req_raw = unsafe {
        WinHttpOpenRequest(
            conn.0,
            PCWSTR::from_raw(verb_w.as_ptr()),
            PCWSTR::from_raw(obj_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        return Err("WinHttpOpenRequest failed".to_string());
    }
    let req = WinHttpHandle(req_raw);

    for (k, v) in headers {
        let line = format!("{k}: {v}\r\n");
        let w = to_wide(&line);
        // SAFETY: req is valid and `w` is NUL-terminated.
        let _ = unsafe {
            WinHttpAddRequestHeaders(
                req.0,
                &w[..w.len() - 1],
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
        };
    }

    let body_ptr = if body.is_empty() {
        None
    } else {
        Some(body.as_ptr() as *const c_void)
    };
    // SAFETY: req is valid; body_ptr points to `body.len()` valid bytes if Some.
    unsafe {
        WinHttpSendRequest(
            req.0,
            None,
            body_ptr,
            body.len() as u32,
            body.len() as u32,
            0,
        )
    }
    .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;

    // SAFETY: request was sent successfully.
    unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
        .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;

    let mut status_code = 0u32;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    // SAFETY: querying numeric HTTP status code into `status_code`.
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
    }
    .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;

    let mut response = Vec::new();
    const MAX_RESP: usize = 64 * 1024 * 1024;
    loop {
        let mut avail = 0u32;
        // SAFETY: req is valid.
        unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) }
            .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
        if avail == 0 {
            break;
        }
        if response.len().saturating_add(avail as usize) > MAX_RESP {
            return Err("cloud HTTP response exceeded 64 MiB safety cap".to_string());
        }
        let mut chunk = vec![0u8; avail as usize];
        let mut read = 0u32;
        // SAFETY: chunk has capacity `avail`.
        unsafe { WinHttpReadData(req.0, chunk.as_mut_ptr() as *mut c_void, avail, &mut read) }
            .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
        if read == 0 {
            break;
        }
        response.extend_from_slice(&chunk[..read as usize]);
    }
    Ok((status_code, response))
}

/// Uploads an object to an S3-compatible bucket.
pub fn s3_put_object(config: &S3Config, key: &str, data: &[u8], amz_date: &str) -> Result<u32, String> {
    let uri = if config.path_style {
        format!("/{}/{}", config.bucket, key.trim_start_matches('/'))
    } else {
        format!("/{}", key.trim_start_matches('/'))
    };
    let headers = sign_s3_request(config, "PUT", &uri, "", data, amz_date)?;
    let (status, _) = cloud_http_request(
        &config.endpoint_host,
        config.port,
        config.use_https,
        "PUT",
        &uri,
        &headers,
        data,
    )?;
    Ok(status)
}

/// Downloads an object from an S3-compatible bucket.
pub fn s3_get_object(config: &S3Config, key: &str, amz_date: &str) -> Result<(u32, Vec<u8>), String> {
    let uri = if config.path_style {
        format!("/{}/{}", config.bucket, key.trim_start_matches('/'))
    } else {
        format!("/{}", key.trim_start_matches('/'))
    };
    let headers = sign_s3_request(config, "GET", &uri, "", &[], amz_date)?;
    cloud_http_request(
        &config.endpoint_host,
        config.port,
        config.use_https,
        "GET",
        &uri,
        &headers,
        &[],
    )
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.len() % 4 != 0 {
        return Err("invalid base64 length".to_string());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte 0x{b:02X}")),
        }
    };
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks_exact(4) {
        let c0 = val(chunk[0])? as u32;
        let c1 = val(chunk[1])? as u32;
        let c2 = if chunk[2] == b'=' { 0 } else { val(chunk[2])? as u32 };
        let c3 = if chunk[3] == b'=' { 0 } else { val(chunk[3])? as u32 };
        let n = (c0 << 18) | (c1 << 12) | (c2 << 6) | c3;
        out.push(((n >> 16) & 0xFF) as u8);
        if chunk[2] != b'=' {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if chunk[3] != b'=' {
            out.push((n & 0xFF) as u8);
        }
    }
    Ok(out)
}
