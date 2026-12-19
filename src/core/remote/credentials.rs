//! Windows DPAPI-secured credential storage for FTP endpoints.
//!
//! Encrypts and decrypts passwords using the Windows Data Protection API (`CryptProtectData`
//! / `CryptUnprotectData` in `crypt32.dll`). Data is tied to the current Windows user login.
//! Meets the zero-runtime, zero-external-crate invariant.

#![allow(non_snake_case, dead_code)]

use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::core::path_utils::to_wide;

#[repr(C)]
struct DATA_BLOB {
    cbData: u32,
    pbData: *mut u8,
}

type FnCryptProtectData = unsafe extern "system" fn(
    pDataIn: *const DATA_BLOB,
    szDataDescr: PCWSTR,
    pOptionalEntropy: *const DATA_BLOB,
    pvReserved: *mut core::ffi::c_void,
    pPromptStruct: *mut core::ffi::c_void,
    dwFlags: u32,
    pDataOut: *mut DATA_BLOB,
) -> i32;

type FnCryptUnprotectData = unsafe extern "system" fn(
    pDataIn: *const DATA_BLOB,
    ppszDataDescr: *mut PCWSTR,
    pOptionalEntropy: *const DATA_BLOB,
    pvReserved: *mut core::ffi::c_void,
    pPromptStruct: *mut core::ffi::c_void,
    dwFlags: u32,
    pDataOut: *mut DATA_BLOB,
) -> i32;

const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

struct DpapiFns {
    protect: FnCryptProtectData,
    unprotect: FnCryptUnprotectData,
}

/// Loads `crypt32.dll` once per process and caches the DPAPI entry points so repeated
/// encrypt/decrypt calls never leak DLL refcounts via unfreed `LoadLibraryW`.
fn dpapi_fns() -> Result<&'static DpapiFns, String> {
    static CACHE: OnceLock<Result<DpapiFns, String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let crypt32_name = to_wide("crypt32.dll");
            let module = unsafe { LoadLibraryW(PCWSTR::from_raw(crypt32_name.as_ptr())) }
                .map_err(|e| format!("Failed to load crypt32.dll: {}", e))?;
            let protect = match unsafe {
                GetProcAddress(module, windows::core::s!("CryptProtectData"))
            } {
                Some(f) => unsafe { core::mem::transmute::<_, FnCryptProtectData>(f) },
                None => return Err("CryptProtectData entry point missing".to_string()),
            };
            let unprotect = match unsafe {
                GetProcAddress(module, windows::core::s!("CryptUnprotectData"))
            } {
                Some(f) => unsafe { core::mem::transmute::<_, FnCryptUnprotectData>(f) },
                None => return Err("CryptUnprotectData entry point missing".to_string()),
            };
            Ok(DpapiFns { protect, unprotect })
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// RAII guard for a `LocalAlloc`-allocated DPAPI output buffer. Zeroes sensitive bytes (when
/// requested) and frees via `LocalFree` on every exit path, including early `Err` returns.
struct LocalBlobGuard {
    ptr: *mut u8,
    len: usize,
    zero_on_drop: bool,
}

impl Drop for LocalBlobGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                if self.zero_on_drop && self.len > 0 {
                    for i in 0..self.len {
                        core::ptr::write_volatile(self.ptr.add(i), 0);
                    }
                }
                let _ = LocalFree(HLOCAL(self.ptr as *mut core::ffi::c_void));
            }
        }
    }
}

fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe { core::ptr::write_volatile(b as *mut u8, 0) };
    }
}

/// Encrypts a plaintext string using Windows DPAPI, returning a hex-encoded string.
pub fn encrypt_password(plaintext: &str) -> Result<String, String> {
    if plaintext.is_empty() {
        return Ok(String::new());
    }

    let fns = dpapi_fns()?;
    let mut in_bytes = plaintext.as_bytes().to_vec();
    let in_blob = DATA_BLOB {
        cbData: u32::try_from(in_bytes.len()).map_err(|_| "Password too long".to_string())?,
        pbData: in_bytes.as_mut_ptr(),
    };
    let mut out_blob = DATA_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let descr = to_wide("SuperCopy FTP Password");
    let ok = unsafe {
        (fns.protect)(
            &in_blob,
            PCWSTR::from_raw(descr.as_ptr()),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    zeroize_bytes(&mut in_bytes);

    if ok == 0 || out_blob.pbData.is_null() {
        return Err("CryptProtectData failed".to_string());
    }

    let _guard = LocalBlobGuard {
        ptr: out_blob.pbData,
        len: out_blob.cbData as usize,
        zero_on_drop: false,
    };
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let hex = slice.iter().map(|b| format!("{:02x}", b)).collect::<String>();
    Ok(hex)
}

/// Decrypts a hex-encoded DPAPI ciphertext back to plaintext.
pub fn decrypt_password(hex_cipher: &str) -> Result<String, String> {
    let trimmed = hex_cipher.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    if !trimmed.is_ascii() || trimmed.len() % 2 != 0 {
        return Err("Invalid hex string".to_string());
    }

    let mut cipher_bytes = Vec::with_capacity(trimmed.len() / 2);
    for i in (0..trimmed.len()).step_by(2) {
        let byte = u8::from_str_radix(&trimmed[i..i + 2], 16)
            .map_err(|e| format!("Invalid hex byte at position {}: {}", i, e))?;
        cipher_bytes.push(byte);
    }

    let fns = dpapi_fns()?;
    let in_blob = DATA_BLOB {
        cbData: u32::try_from(cipher_bytes.len())
            .map_err(|_| "Ciphertext too long".to_string())?,
        pbData: cipher_bytes.as_mut_ptr(),
    };
    let mut out_blob = DATA_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        (fns.unprotect)(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if ok == 0 || out_blob.pbData.is_null() {
        return Err("CryptUnprotectData failed".to_string());
    }

    // RAII guard ensures `out_blob.pbData` is zeroed and freed via `LocalFree` even if UTF-8
    // validation fails below.
    let _guard = LocalBlobGuard {
        ptr: out_blob.pbData,
        len: out_blob.cbData as usize,
        zero_on_drop: true,
    };
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let plain_bytes = slice.to_vec();
    match String::from_utf8(plain_bytes) {
        Ok(text) => Ok(text),
        Err(e) => {
            let mut raw = e.into_bytes();
            zeroize_bytes(&mut raw);
            Err("Decrypted bytes not valid UTF-8".to_string())
        }
    }
}

/// A saved FTP bookmark profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtpSite {
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub encrypted_password: String,
    pub remote_path: String,
    pub passive: bool,
    pub use_ssl: bool,
    pub accept_untrusted_certs: bool,

    // SSH/SFTP host-key verification (WinSCP-style TOFU). Ignored by FTP/WebDAV/NFS.
    /// 0 = ask (prompt on an unknown key; recommended), 1 = accept-new (store silently),
    /// 2 = strict (only keys already in `known_hosts` connect).
    pub host_key_policy: u8,
    /// Also read `%USERPROFILE%\.ssh\known_hosts` when verifying (opt-in).
    pub use_user_known_hosts: bool,

    // WinSCP Advanced Site Settings
    pub timeout_secs: u32,
    pub keepalive_enabled: bool,
    pub keepalive_secs: u32,
    pub ip_version: u8,          // 0: Auto, 1: IPv4, 2: IPv6
    pub min_tls_version: u8,     // 0: TLS 1.0, 1: TLS 1.1, 2: TLS 1.2, 3: TLS 1.3
    pub max_tls_version: u8,     // 0: TLS 1.2, 1: TLS 1.3
    pub reuse_tls_session: bool, // TLS Session Resumption for data channels
    pub charset_encoding: String,// "Auto", "UTF-8", "ANSI", etc.
    pub cache_directory: bool,
    pub transfer_mode: u8,       // 0: Auto/Binary, 1: ASCII
    pub buffer_size_kb: u32,     // 64, 256, 1024, 4096, etc.
}

impl Default for FtpSite {
    fn default() -> Self {
        Self {
            name: String::new(),
            protocol: "ftp".to_string(),
            host: String::new(),
            port: 21,
            user: String::new(),
            encrypted_password: String::new(),
            remote_path: "/".to_string(),
            passive: true,
            use_ssl: false,
            accept_untrusted_certs: false,
            host_key_policy: 0,
            use_user_known_hosts: false,
            timeout_secs: 30,
            keepalive_enabled: false,
            keepalive_secs: 30,
            ip_version: 0,
            min_tls_version: 2,
            max_tls_version: 1,
            reuse_tls_session: true,
            charset_encoding: "UTF-8".to_string(),
            cache_directory: true,
            transfer_mode: 0,
            buffer_size_kb: 1024,
        }
    }
}

impl FtpSite {
    /// Creates a new `FtpSite` initialized from the user's global Remote Sites Settings defaults.
    #[allow(clippy::too_many_arguments)]
    pub fn with_global_defaults(
        timeout_secs: u32,
        keepalive_enabled: bool,
        keepalive_secs: u32,
        ip_version: u8,
        min_tls_version: u8,
        max_tls_version: u8,
        reuse_tls_session: bool,
        host_key_policy: u8,
        use_user_known_hosts: bool,
        passive: bool,
        transfer_mode: u8,
        buffer_size_kb: u32,
        cache_directory: bool,
    ) -> Self {
        Self {
            timeout_secs: timeout_secs.clamp(5, 600),
            keepalive_enabled,
            keepalive_secs: keepalive_secs.clamp(5, 300),
            ip_version: ip_version.min(2),
            min_tls_version: min_tls_version.min(3),
            max_tls_version: max_tls_version.min(1),
            reuse_tls_session,
            host_key_policy: host_key_policy.min(2),
            use_user_known_hosts,
            passive,
            transfer_mode: transfer_mode.min(1),
            buffer_size_kb: buffer_size_kb.clamp(64, 4096),
            cache_directory,
            ..Self::default()
        }
    }

    /// Connect options for this site, so the transfer engine honours every Advanced-dialog field.
    pub fn to_connect_options(&self) -> super::FtpConnectOptions {
        super::options_from_site(self)
    }

    /// Constructs the URL representation of this site.
    ///
    /// The password is **never** embedded: the URL is rendered in the main window's source and
    /// destination fields, so any secret in it would be visible on screen and in logs. Instead the
    /// password is cached for the session and re-resolved by `RemoteEndpoint::parse` when the
    /// transfer starts. `decrypted_pass` is therefore only used to prime that cache.
    pub fn to_url(&self, decrypted_pass: Option<&str>) -> String {
        let scheme = match self.protocol.as_str() {
            "sftp" => "sftp",
            "webdav" => "webdav",
            "webdavs" => "webdavs",
            "nfs" => "nfs",
            _ => if self.use_ssl { "ftps" } else { "ftp" },
        };
        let mut auth = String::new();
        if self.protocol != "nfs" && !self.user.is_empty() {
            auth.push_str(&super::percent_encode_userinfo(&self.user));
            if let Some(pass) = decrypted_pass {
                if !pass.is_empty() {
                    super::remember_session_password(&self.host, self.port, &self.user, pass);
                }
            }
            auth.push('@');
        }

        let port_part = if (self.use_ssl && self.port == 990)
            || (!self.use_ssl && self.port == 21)
            || (self.protocol == "sftp" && self.port == 22)
            || (self.protocol == "nfs" && self.port == 2049)
            || (self.protocol == "webdav" && self.port == 80)
            || (self.protocol == "webdavs" && self.port == 443)
        {
            String::new()
        } else {
            format!(":{}", self.port)
        };

        let path = if self.remote_path.starts_with('/') {
            self.remote_path.clone()
        } else {
            format!("/{}", self.remote_path)
        };

        format!("{}://{}{}{}{}", scheme, auth, self.host, port_part, path)
    }
}

/// Escapes a string for JSON output.
fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Hand-written serializer for FTP sites (zero serde dependency).
pub fn sites_to_json(sites: &[FtpSite]) -> String {
    let mut s = String::from("[\n");
    for (i, site) in sites.iter().enumerate() {
        s.push_str("  {\n");
        s.push_str(&format!("    \"name\": \"{}\",\n", escape_json(&site.name)));
        s.push_str(&format!("    \"protocol\": \"{}\",\n", escape_json(&site.protocol)));
        s.push_str(&format!("    \"host\": \"{}\",\n", escape_json(&site.host)));
        s.push_str(&format!("    \"port\": {},\n", site.port));
        s.push_str(&format!("    \"user\": \"{}\",\n", escape_json(&site.user)));
        s.push_str(&format!("    \"encrypted_password\": \"{}\",\n", escape_json(&site.encrypted_password)));
        s.push_str(&format!("    \"remote_path\": \"{}\",\n", escape_json(&site.remote_path)));
        s.push_str(&format!("    \"passive\": {},\n", site.passive));
        s.push_str(&format!("    \"use_ssl\": {},\n", site.use_ssl));
        s.push_str(&format!("    \"accept_untrusted_certs\": {},\n", site.accept_untrusted_certs));
        s.push_str(&format!("    \"host_key_policy\": {},\n", site.host_key_policy));
        s.push_str(&format!("    \"use_user_known_hosts\": {},\n", site.use_user_known_hosts));
        s.push_str(&format!("    \"timeout_secs\": {},\n", site.timeout_secs));
        s.push_str(&format!("    \"keepalive_enabled\": {},\n", site.keepalive_enabled));
        s.push_str(&format!("    \"keepalive_secs\": {},\n", site.keepalive_secs));
        s.push_str(&format!("    \"ip_version\": {},\n", site.ip_version));
        s.push_str(&format!("    \"min_tls_version\": {},\n", site.min_tls_version));
        s.push_str(&format!("    \"max_tls_version\": {},\n", site.max_tls_version));
        s.push_str(&format!("    \"reuse_tls_session\": {},\n", site.reuse_tls_session));
        s.push_str(&format!("    \"charset_encoding\": \"{}\",\n", escape_json(&site.charset_encoding)));
        s.push_str(&format!("    \"cache_directory\": {},\n", site.cache_directory));
        s.push_str(&format!("    \"transfer_mode\": {},\n", site.transfer_mode));
        s.push_str(&format!("    \"buffer_size_kb\": {}\n", site.buffer_size_kb));
        if i + 1 < sites.len() {
            s.push_str("  },\n");
        } else {
            s.push_str("  }\n");
        }
    }
    s.push_str("]\n");
    s
}

/// Hand-written parser for FTP sites (zero serde dependency).
pub fn json_to_sites(json: &str) -> Vec<FtpSite> {
    let mut sites = Vec::new();
    let trimmed = json.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return sites;
    }

    // Split into objects by finding balanced braces `{ ... }`
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut depth = 0;
    let mut start = 0;
    let mut in_string = false;
    let mut escape = false;

    for (i, c) in inner.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if c == '\\' {
            escape = true;
            continue;
        }
        if c == '"' {
            in_string = !in_string;
            continue;
        }
        if in_string {
            continue;
        }

        if c == '{' {
            if depth == 0 {
                start = i;
            }
            depth += 1;
        } else if c == '}' {
            depth -= 1;
            if depth == 0 {
                let obj = &inner[start + 1..i];
                let mut site = FtpSite::default();

                for line in obj.lines() {
                    let line = line.trim().trim_end_matches(',');
                    if let Some(colon) = line.find(':') {
                        let key = line[..colon].trim().trim_matches('"');
                        let val = line[colon + 1..].trim();
                        match key {
                            "name" => site.name = unquote_json(val),
                            "protocol" => site.protocol = unquote_json(val),
                            "host" => site.host = unquote_json(val),
                            "port" => site.port = val.parse::<u16>().unwrap_or(21),
                            "user" => site.user = unquote_json(val),
                            "encrypted_password" => site.encrypted_password = unquote_json(val),
                            "remote_path" => site.remote_path = unquote_json(val),
                            "passive" => site.passive = val == "true",
                            "use_ssl" => site.use_ssl = val == "true",
                            "accept_untrusted_certs" => site.accept_untrusted_certs = val == "true",
                            "host_key_policy" => site.host_key_policy = val.parse().unwrap_or(0),
                            "use_user_known_hosts" => site.use_user_known_hosts = val == "true",
                            "timeout_secs" => site.timeout_secs = val.parse().unwrap_or(30),
                            "keepalive_enabled" => site.keepalive_enabled = val == "true",
                            "keepalive_secs" => site.keepalive_secs = val.parse().unwrap_or(30),
                            "ip_version" => site.ip_version = val.parse().unwrap_or(0),
                            "min_tls_version" => site.min_tls_version = val.parse().unwrap_or(2),
                            "max_tls_version" => site.max_tls_version = val.parse().unwrap_or(1),
                            "reuse_tls_session" => site.reuse_tls_session = val != "false",
                            "charset_encoding" => site.charset_encoding = unquote_json(val),
                            "cache_directory" => site.cache_directory = val != "false",
                            "transfer_mode" => site.transfer_mode = val.parse().unwrap_or(0),
                            "buffer_size_kb" => site.buffer_size_kb = val.parse().unwrap_or(1024),
                            _ => {}
                        }
                    }
                }

                if !site.name.is_empty() || !site.host.is_empty() {
                    sites.push(site);
                }
            }
        }
    }

    sites
}

fn unquote_json(s: &str) -> String {
    let trimmed = s.trim().trim_matches('"');
    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Returns the configuration file path for saved FTP sites.
pub fn get_sites_path() -> std::path::PathBuf {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let dir = std::path::PathBuf::from(local_app_data).join("SuperCopy");
        let _ = std::fs::create_dir_all(&dir);
        dir.join("ftp_sites.json")
    } else {
        std::path::PathBuf::from("ftp_sites.json")
    }
}

/// Loads all saved FTP site configurations.
pub fn load_sites() -> Vec<FtpSite> {
    let path = get_sites_path();
    if let Ok(content) = std::fs::read_to_string(&path) {
        json_to_sites(&content)
    } else {
        Vec::new()
    }
}

/// Saves FTP site configurations to disk.
pub fn save_sites(sites: &[FtpSite]) -> Result<(), String> {
    let path = get_sites_path();
    let json = sites_to_json(sites);
    std::fs::write(&path, json).map_err(|e| format!("Failed to save ftp_sites.json: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dpapi_encryption_roundtrip() {
        let plaintext = "MySecretPassw0rd!#$";
        let encrypted = encrypt_password(plaintext).expect("encrypt should succeed");
        assert!(!encrypted.is_empty());
        assert_ne!(encrypted, plaintext);

        let decrypted = decrypt_password(&encrypted).expect("decrypt should succeed");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_sites_json_roundtrip() {
        let sites = vec![
            FtpSite {
                name: "Home NAS".to_string(),
                protocol: "ftp".to_string(),
                host: "192.168.1.10".to_string(),
                port: 21,
                user: "admin".to_string(),
                encrypted_password: "abcdef0123456789".to_string(),
                remote_path: "/shares/backup".to_string(),
                passive: true,
                use_ssl: false,
                accept_untrusted_certs: false,
                ..Default::default()
            },
            FtpSite {
                name: "Corporate FTPS".to_string(),
                protocol: "ftps_implicit".to_string(),
                host: "ftps.corp.com".to_string(),
                port: 990,
                user: "backup_bot".to_string(),
                encrypted_password: "9876543210fedcba".to_string(),
                remote_path: "/archive".to_string(),
                passive: true,
                use_ssl: true,
                accept_untrusted_certs: true,
                ..Default::default()
            },
        ];

        let json = sites_to_json(&sites);
        let restored = json_to_sites(&json);

        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].name, "Home NAS");
        assert_eq!(restored[0].host, "192.168.1.10");
        assert_eq!(restored[0].port, 21);
        assert_eq!(restored[1].name, "Corporate FTPS");
        assert_eq!(restored[1].use_ssl, true);
    }

    #[test]
    fn host_key_policy_and_user_known_hosts_roundtrip_and_default_for_old_files() {
        let site = FtpSite {
            name: "NAS".to_string(),
            protocol: "sftp".to_string(),
            host: "nas.example.com".to_string(),
            port: 22,
            user: "backup".to_string(),
            host_key_policy: 1,
            use_user_known_hosts: true,
            ..Default::default()
        };
        let json = sites_to_json(&[site]);
        assert!(json.contains("\"host_key_policy\": 1"), "{json}");
        assert!(json.contains("\"use_user_known_hosts\": true"), "{json}");
        let restored = json_to_sites(&json);
        assert_eq!(restored[0].host_key_policy, 1);
        assert!(restored[0].use_user_known_hosts);

        // Older files have neither key: they must keep loading with the safe defaults (ask,
        // user known_hosts not read), not silently become strict or accept-new.
        let legacy = "[{\n  \"name\": \"Old\",\n  \"protocol\": \"sftp\",\n  \"host\": \"old.example.com\",\n  \"port\": 22,\n  \"user\": \"u\"\n}]";
        let old = json_to_sites(legacy);
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].host_key_policy, 0);
        assert!(!old[0].use_user_known_hosts);
    }
}
