//! Remote storage subsystem: Windows NFS UNC and FTP/FTPS client.

pub mod browse;
pub mod browser_pool;
pub mod cloud;
pub mod credentials;
pub mod error;
pub mod ftp;
pub mod mount_path;
pub mod nfs;
pub mod session_pool;
pub mod ssh;
pub mod webdav;

pub use credentials::{
    decrypt_password, encrypt_password, get_sites_path, json_to_sites, load_sites, save_sites,
    sites_to_json, FtpSite,
};
pub use ftp::{
    format_ftp_auth_error, format_network_error, format_sspi_error, parse_epsv_response,
    parse_ftp_size_response, parse_listing_line, parse_pasv_response, FtpClient, FtpRemoteEntry,
    FtpSession,
};
pub use nfs::{
    is_nfs_or_unc, normalize_nfs_path, NfsAttrs, NfsClient, NfsEntry, NfsFileType, NfsSession,
};
pub use ssh::sftp::{SftpClient, SftpEntry, SftpSession};

/// Percent-encodes a URL userinfo component (user or password) so `@`, `:`, `/` etc. survive.
pub fn percent_encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Decodes `%XX` sequences leniently (invalid sequences are kept verbatim).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

/// Returns `text` with any `user:password@` credentials inside URLs replaced by `user:***@`.
/// Use for every place a URL is shown to the user (lists, errors, logs).
pub fn mask_url_password(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("://") {
        let (head, tail) = rest.split_at(pos + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(tail.len());
        let token = &tail[..end];
        let auth_end = token.find('/').unwrap_or(token.len());
        let auth = &token[..auth_end];
        match auth.rfind('@') {
            Some(at) => {
                let userinfo = &auth[..at];
                match userinfo.find(':') {
                    Some(c) => {
                        out.push_str(&userinfo[..c]);
                        out.push_str(":***");
                    }
                    None => out.push_str(userinfo),
                }
                out.push_str(&token[at..]);
            }
            None => out.push_str(token),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

static SESSION_PASSWORDS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn credential_key(host: &str, port: u16, user: &str) -> String {
    format!("{}|{}|{}", host.to_ascii_lowercase(), port, user)
}

/// Remembers a password for this session so URLs shown in the UI never need to carry it.
pub fn remember_session_password(host: &str, port: u16, user: &str, pass: &str) {
    if let Ok(mut cache) = SESSION_PASSWORDS.lock() {
        let key = credential_key(host, port, user);
        cache.retain(|(k, _)| *k != key);
        cache.push((key, pass.to_string()));
    }
}

/// Looks up a password from the session cache, then from the saved (DPAPI) sites.
pub fn lookup_password(host: &str, port: u16, user: &str) -> Option<String> {
    let key = credential_key(host, port, user);
    if let Ok(cache) = SESSION_PASSWORDS.lock() {
        if let Some((_, p)) = cache.iter().find(|(k, _)| *k == key) {
            return Some(p.clone());
        }
    }
    load_sites()
        .into_iter()
        .find(|s| {
            s.host.eq_ignore_ascii_case(host) && s.port == port && s.user == user
        })
        .and_then(|s| decrypt_password(&s.encrypted_password).ok())
        .filter(|p| !p.is_empty())
}

/// Returns `(passive, accept_untrusted_certs)` for a server: the values saved with the matching
/// site, or the defaults `(true, false)` when the endpoint is not a saved site.
///
/// Certificate verification is ON by default: an unsaved `ftps://` / `webdavs://` endpoint is
/// checked like any other TLS client. Accepting an untrusted certificate always requires an
/// explicit per-site opt-out (`accept_untrusted_certs` in the saved site), never a default.
pub fn site_connect_flags(host: &str, port: u16, user: Option<&str>) -> (bool, bool) {
    let opts = site_connect_options(host, port, user);
    (opts.passive, opts.accept_untrusted_certs)
}

/// Every connect-time setting the FTP engine honours, resolved from the saved site.
///
/// These used to live only in the site manager's Advanced dialog and were never read, so the dialog
/// was decoration. Each field maps to a real client behaviour:
///
/// | field | applied as |
/// |---|---|
/// | `timeout_secs` | connect / read / write socket timeouts |
/// | `keepalive_enabled` + `keepalive_secs` | `NOOP` on the control connection when idle |
/// | `ip_version` | IPv4-only / IPv6-only / both when resolving the host |
/// | `min_tls_version` + `max_tls_version` | Schannel protocol mask (exact below TLS 1.3) plus the post-handshake `SECPKG_ATTR_CONNECTION_INFO` check |
/// | `reuse_tls_session` | the control connection's shared Schannel credential on PROT P data channels (TLS session reuse) |
/// | `charset_encoding` | decoding of `MLSD` / `LIST` text |
/// | `buffer_size_kb` | transfer buffer size |
/// | `cache_directory` | skip redundant `CWD` commands |
/// | `host_key_policy` + `use_user_known_hosts` | SFTP host-key verification (ask / accept-new / strict) |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtpConnectOptions {
    pub passive: bool,
    /// Accept a certificate whose chain/CN/date cannot be validated. **Default off**: an unsaved
    /// endpoint (typed `ftps://` / `webdavs://` URL) always verifies the server certificate; only
    /// a saved site may opt out explicitly.
    pub accept_untrusted_certs: bool,
    /// SSH host-key policy for SFTP: 0 = ask (TOFU prompt), 1 = accept-new, 2 = strict.
    /// Honoured only by the SFTP transport; FTP/TLS sites ignore it.
    pub host_key_policy: u8,
    /// Also read `%USERPROFILE%\.ssh\known_hosts` when an SFTP session verifies a host key.
    pub use_user_known_hosts: bool,
    pub timeout_secs: u32,
    pub keepalive_enabled: bool,
    pub keepalive_secs: u32,
    /// 0 = auto, 1 = IPv4 only, 2 = IPv6 only.
    pub ip_version: u8,
    /// 0 = TLS 1.0 … 3 = TLS 1.3.
    pub min_tls_version: u8,
    /// 0 = TLS 1.2, 1 = TLS 1.3.
    pub max_tls_version: u8,
    /// Reuse the control connection's Schannel credential/session on the data channel. Required by
    /// servers that enforce TLS session reuse (e.g. vsftpd `require_ssl_reuse=YES`); disabling it
    /// forces an independent full handshake.
    pub reuse_tls_session: bool,
    pub charset_encoding: String,
    pub cache_directory: bool,
    /// 0 = binary, 1 = ASCII.
    pub transfer_mode: u8,
    pub buffer_size_kb: u32,
}

impl Default for FtpConnectOptions {
    fn default() -> Self {
        Self {
            passive: true,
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
            charset_encoding: "Auto".to_string(),
            cache_directory: true,
            transfer_mode: 0,
            buffer_size_kb: 1024,
        }
    }
}

impl FtpConnectOptions {
    /// Clamps the values into ranges the client can honour (guards hand-edited JSON).
    pub fn sanitized(mut self) -> Self {
        self.timeout_secs = self.timeout_secs.clamp(5, 3600);
        self.keepalive_secs = self.keepalive_secs.clamp(5, 3600);
        if self.ip_version > 2 {
            self.ip_version = 0;
        }
        if self.min_tls_version > 3 {
            self.min_tls_version = 2;
        }
        if self.max_tls_version > 1 {
            self.max_tls_version = 1;
        }
        self.buffer_size_kb = self.buffer_size_kb.clamp(16, 16 * 1024);
        if self.transfer_mode > 1 {
            self.transfer_mode = 0;
        }
        if self.host_key_policy > 2 {
            self.host_key_policy = 0;
        }
        if self.charset_encoding.trim().is_empty() {
            self.charset_encoding = "Auto".to_string();
        }
        self
    }

    /// Transfer buffer in bytes, as used by the upload/download loops.
    pub fn buffer_bytes(&self) -> usize {
        (self.buffer_size_kb as usize).saturating_mul(1024).max(4096)
    }
}

/// Maps a saved site onto the connect options the FTP client honours.
pub fn options_from_site(s: &crate::core::remote::credentials::FtpSite) -> FtpConnectOptions {
    FtpConnectOptions {
        passive: s.passive,
        accept_untrusted_certs: s.accept_untrusted_certs,
        host_key_policy: s.host_key_policy,
        use_user_known_hosts: s.use_user_known_hosts,
        timeout_secs: s.timeout_secs,
        keepalive_enabled: s.keepalive_enabled,
        keepalive_secs: s.keepalive_secs,
        ip_version: s.ip_version,
        min_tls_version: s.min_tls_version,
        max_tls_version: s.max_tls_version,
        reuse_tls_session: s.reuse_tls_session,
        charset_encoding: s.charset_encoding.clone(),
        cache_directory: s.cache_directory,
        transfer_mode: s.transfer_mode,
        buffer_size_kb: s.buffer_size_kb,
    }
    .sanitized()
}

/// Resolves the connect options for a server from its saved site (or the defaults).
pub fn site_connect_options(host: &str, port: u16, user: Option<&str>) -> FtpConnectOptions {
    let user = user.unwrap_or("");
    load_sites()
        .into_iter()
        .find(|s| s.host.eq_ignore_ascii_case(host) && s.port == port && s.user == user)
        .map(|s| options_from_site(&s))
        .unwrap_or_default()
}

/// Splits `[user[:password]@]host[:port][/path]` into its parts.
///
/// The `@` that separates userinfo from the host is the **last** one, so a password containing
/// `@` (e.g. `p@ss`) no longer yields a host like `@example.com`. User and password are
/// percent-decoded; the path is returned verbatim (already percent-encoded for the wire).
fn parse_authority(
    rest: &str,
    default_port: u16,
) -> (String, u16, Option<String>, Option<String>, String) {
    let (auth_host, remote_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };

    let (user_pass, host_port) = match auth_host.rfind('@') {
        Some(idx) => (Some(&auth_host[..idx]), &auth_host[idx + 1..]),
        None => (None, auth_host),
    };

    let (user, pass) = if let Some(up) = user_pass {
        match up.find(':') {
            Some(idx) => (
                Some(percent_decode(&up[..idx])),
                Some(percent_decode(&up[idx + 1..])),
            ),
            None => (Some(percent_decode(up)), None),
        }
    } else {
        (None, None)
    };

    let (host, port) = match host_port.rfind(':') {
        Some(idx) => {
            let port = host_port[idx + 1..]
                .parse::<u16>()
                .unwrap_or(default_port);
            (host_port[..idx].to_string(), port)
        }
        None => (host_port.to_string(), default_port),
    };

    (host, port, user, pass, remote_path)
}

/// Kind of remote storage endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteEndpoint {
    /// Local or mapped drive filesystem path.
    Local(String),
    /// Windows UNC path (e.g. `\\server\nfs_share\...`).
    Nfs(String),
    /// FTP or FTPS endpoint.
    Ftp {
        host: String,
        port: u16,
        user: Option<String>,
        pass: Option<String>,
        path: String,
        use_ssl: bool,
    },
    /// WebDAV (`http`) or WebDAVS (`https`) endpoint.
    WebDav {
        host: String,
        port: u16,
        user: Option<String>,
        pass: Option<String>,
        path: String,
        use_ssl: bool,
    },
    /// SFTP (SSH2 subsystem) endpoint.
    Sftp {
        host: String,
        port: u16,
        user: Option<String>,
        pass: Option<String>,
        path: String,
    },
    /// Native NFSv3 endpoint (`nfs://host[:port]/export/path`).
    ///
    /// Distinguished from [`RemoteEndpoint::Nfs`], which is a Windows UNC path served by the OS
    /// redirector (Client for NFS / SMB). `nfs://` never reaches a Win32 file API.
    Nfs3 {
        host: String,
        /// NFS service port; `0` asks the portmapper (fallback 2049).
        port: u16,
        /// MOUNT service port; `0` asks the portmapper (fallback 20048).
        mount_port: u16,
        /// Export path passed to `MOUNTPROC3_MNT` (e.g. `/export`).
        export: String,
        /// Path inside the export, starting with `/`.
        path: String,
        uid: u32,
        gid: u32,
    },
}

impl RemoteEndpoint {
    /// Checks whether this endpoint is an FTP or FTPS location.
    pub fn is_ftp(&self) -> bool {
        matches!(self, RemoteEndpoint::Ftp { .. })
    }

    /// True for an SFTP endpoint.
    pub fn is_sftp(&self) -> bool {
        matches!(self, RemoteEndpoint::Sftp { .. })
    }

    /// True for a native NFSv3 endpoint (`nfs://`).
    pub fn is_nfs(&self) -> bool {
        matches!(self, RemoteEndpoint::Nfs3 { .. })
    }

    /// True for any remote endpoint with a transfer engine (FTP/FTPS, WebDAV/WebDAVS, SFTP,
    /// NFSv3). A Windows UNC path ([`RemoteEndpoint::Nfs`]) is *not* included: the OS redirector
    /// serves it through the ordinary file APIs.
    pub fn is_remote(&self) -> bool {
        matches!(
            self,
            RemoteEndpoint::Ftp { .. }
                | RemoteEndpoint::WebDav { .. }
                | RemoteEndpoint::Sftp { .. }
                | RemoteEndpoint::Nfs3 { .. }
        )
    }

    /// Parses an input path into an endpoint.
    pub fn parse(path: &str) -> Self {
        let trimmed = path.trim();
        // Scheme detection is ASCII case-insensitive so `SFTP://` cannot fall through to a local
        // path (where a Win32 file API would receive the URL).
        let lower = trimmed.to_ascii_lowercase();

        // Native NFSv3. The scheme must be caught here so an `nfs://` URL never falls through to
        // the UNC branch below (which is a *local* OS path, not an ONC RPC endpoint).
        if lower.starts_with("nfs://") {
            return Self::parse_nfs(trimmed);
        }

        // SFTP shares the authority/path grammar with FTP; default port 22. When the URL has no
        // user, fall back to the saved SFTP site for this host (never to another protocol's site).
        if lower.starts_with("sftp://") {
            let (host, port, user, pass, remote_path) = parse_authority(&trimmed[7..], 22);
            let mut user = user;
            let mut pass = pass;
            if user.is_none() {
                if let Some(site) = load_sites().into_iter().find(|site| {
                    site.protocol == "sftp"
                        && site.host.eq_ignore_ascii_case(&host)
                        && site.port == port
                }) {
                    user = Some(site.user);
                    if pass.is_none() {
                        pass = decrypt_password(&site.encrypted_password).ok();
                    }
                }
            }
            if let (Some(u), None) = (&user, &pass) {
                pass = lookup_password(&host, port, u);
            }
            return Self::Sftp {
                host,
                port,
                user,
                pass,
                path: remote_path,
            };
        }

        // WebDAV/WebDAVS share the authority/path grammar with FTP.
        if lower.starts_with("webdavs://") || lower.starts_with("webdav://") {
            let rest = if lower.starts_with("webdavs://") {
                &trimmed[10..]
            } else {
                &trimmed[9..]
            };
            let use_ssl = lower.starts_with("webdavs://");
            let (host, port, user, pass, remote_path) =
                parse_authority(rest, if use_ssl { 443 } else { 80 });
            let pass = match (&user, pass) {
                (Some(u), None) => lookup_password(&host, port, u),
                (_, p) => p,
            };
            return Self::WebDav {
                host,
                port,
                user,
                pass,
                path: remote_path,
                use_ssl,
            };
        }

        if lower.starts_with("ftp://") || lower.starts_with("ftps://") {
            let use_ssl = lower.starts_with("ftps://");
            let without_scheme = if use_ssl {
                &trimmed[7..]
            } else {
                &trimmed[6..]
            };

            let (host, port, user, pass, remote_path) =
                parse_authority(without_scheme, if use_ssl { 990 } else { 21 });

            let pass = match (&user, pass) {
                (Some(u), None) => lookup_password(&host, port, u),
                (_, p) => p,
            };

            Self::Ftp {
                host,
                port,
                user,
                pass,
                path: remote_path,
                use_ssl,
            }
        } else if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
            Self::Nfs(trimmed.replace('/', "\\"))
        } else {
            Self::Local(trimmed.to_string())
        }
    }

    /// Parses `nfs://[host][:port]/export/path[?mountport=&uid=&gid=&export=]`.
    ///
    /// The first path component names the export (the classic `host:/export` convention). Nested
    /// exports use the `export` query parameter, which is also stripped from the path when it is a
    /// prefix: `nfs://nas/volume1/data/report.pdf?export=/volume1/data`.
    fn parse_nfs(url: &str) -> Self {
        let body = &url[6..];
        let (without_query, query) = match body.find('?') {
            Some(index) => (&body[..index], &body[index + 1..]),
            None => (body, ""),
        };
        let (host, port, _user, _pass, remote_path) = parse_authority(without_query, 0);

        let env_u32 = |name: &str| -> Option<u32> {
            std::env::var(name).ok().and_then(|value| value.trim().parse().ok())
        };
        let mut uid = env_u32("SUPERCOPY_NFS_UID").unwrap_or(0);
        let mut gid = env_u32("SUPERCOPY_NFS_GID").unwrap_or(0);
        let mut mount_port = 0u16;
        let mut explicit_export: Option<String> = None;
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = match pair.split_once('=') {
                Some((key, value)) => (key, value),
                None => (pair, ""),
            };
            let value = percent_decode(value);
            match key.to_ascii_lowercase().as_str() {
                "mountport" | "mount_port" => mount_port = value.parse().unwrap_or(0),
                "uid" => uid = value.parse().unwrap_or(uid),
                "gid" => gid = value.parse().unwrap_or(gid),
                "export" if !value.is_empty() => explicit_export = Some(value),
                _ => {}
            }
        }

        let remote_path = if remote_path.is_empty() {
            "/".to_string()
        } else {
            remote_path
        };
        let (export, path) = split_nfs_export_path(&remote_path, explicit_export.as_deref());
        Self::Nfs3 {
            host,
            port,
            mount_port,
            export,
            path,
            uid,
            gid,
        }
    }
}

/// Splits an NFS URL path into `(export, path-inside-the-export)`.
fn split_nfs_export_path(remote_path: &str, explicit_export: Option<&str>) -> (String, String) {
    if let Some(export) = explicit_export {
        let mut export = export.trim_end_matches('/').to_string();
        if export.is_empty() {
            export.push('/');
        } else if !export.starts_with('/') {
            export.insert(0, '/');
        }
        let path = remote_path.trim_end_matches('/');
        let relative = if path.is_empty() || path == export {
            "/".to_string()
        } else if let Some(rest) = path.strip_prefix(&export) {
            if rest.starts_with('/') {
                rest.to_string()
            } else {
                format!("/{}", rest)
            }
        } else {
            path.to_string()
        };
        return (export, if relative.is_empty() { "/".to_string() } else { relative });
    }

    let trimmed = remote_path.trim_matches('/');
    if trimmed.is_empty() {
        return ("/".to_string(), "/".to_string());
    }
    match trimmed.find('/') {
        Some(index) => (
            format!("/{}", &trimmed[..index]),
            format!("/{}", &trimmed[index + 1..]),
        ),
        None => (format!("/{}", trimmed), "/".to_string()),
    }
}

#[cfg(test)]
mod url_tests {
    use super::*;

    #[test]
    fn password_with_at_and_colon_round_trips() {
        let url = format!(
            "ftp://{}:{}@10.0.0.1:2121/a/",
            percent_encode_userinfo("us@er"),
            percent_encode_userinfo("p@ss:w/rd%41")
        );
        match RemoteEndpoint::parse(&url) {
            RemoteEndpoint::Ftp { host, port, user, pass, path, .. } => {
                assert_eq!(host, "10.0.0.1");
                assert_eq!(port, 2121);
                assert_eq!(user.as_deref(), Some("us@er"));
                assert_eq!(pass.as_deref(), Some("p@ss:w/rd%41"));
                assert_eq!(path, "/a/");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn unencoded_at_in_password_uses_last_at_as_host_separator() {
        match RemoteEndpoint::parse("ftp://u:pa@ss@host/x") {
            RemoteEndpoint::Ftp { host, pass, .. } => {
                assert_eq!(host, "host");
                assert_eq!(pass.as_deref(), Some("pa@ss"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn mask_hides_password() {
        assert_eq!(
            mask_url_password("copy ftp://bob:secret@h:21/p to x"),
            "copy ftp://bob:***@h:21/p to x"
        );
        assert_eq!(mask_url_password("ftp://h/p"), "ftp://h/p");
    }

    #[test]
    fn nfs_urls_split_the_export_from_the_path() {
        match RemoteEndpoint::parse("nfs://nas.example.com/export/incoming/a.bin") {
            RemoteEndpoint::Nfs3 {
                host,
                port,
                mount_port,
                export,
                path,
                uid,
                gid,
            } => {
                assert_eq!(host, "nas.example.com");
                assert_eq!(port, 0, "the URL does not pin the NFS port");
                assert_eq!(mount_port, 0, "the URL does not pin the MOUNT port");
                assert_eq!(export, "/export");
                assert_eq!(path, "/incoming/a.bin");
                assert_eq!((uid, gid), (0, 0));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            RemoteEndpoint::parse("NFS://nas/export/"),
            RemoteEndpoint::Nfs3 {
                host: "nas".to_string(),
                port: 0,
                mount_port: 0,
                export: "/export".to_string(),
                path: "/".to_string(),
                uid: 0,
                gid: 0,
            }
        );
        match RemoteEndpoint::parse("nfs://nas:2049/export/file.bin") {
            RemoteEndpoint::Nfs3 { port, path, .. } => {
                assert_eq!(port, 2049);
                assert_eq!(path, "/file.bin");
            }
            other => panic!("unexpected {other:?}"),
        }
        // A nested export and the identity used for AUTH_UNIX come from the query.
        match RemoteEndpoint::parse(
            "nfs://nas:2049/volume1/data/dir/report.pdf?export=/volume1/data&mountport=20048&uid=1000&gid=100",
        ) {
            RemoteEndpoint::Nfs3 {
                port,
                mount_port,
                export,
                path,
                uid,
                gid,
                ..
            } => {
                assert_eq!(port, 2049);
                assert_eq!(mount_port, 20048);
                assert_eq!(export, "/volume1/data");
                assert_eq!(path, "/dir/report.pdf");
                assert_eq!((uid, gid), (1000, 100));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(RemoteEndpoint::parse("nfs://nas/export/a").is_remote());
        assert!(RemoteEndpoint::parse("nfs://nas/export/a").is_nfs());
        assert!(!RemoteEndpoint::parse("nfs://nas/export/a").is_sftp());
        assert!(!RemoteEndpoint::parse("nfs://nas/export/a").is_ftp());
        // A UNC path is still a local OS path, not an NFSv3 endpoint.
        assert_eq!(
            RemoteEndpoint::parse(r"\\nas\export\a"),
            RemoteEndpoint::Nfs(r"\\nas\export\a".to_string())
        );
        assert!(!RemoteEndpoint::parse(r"\\nas\export\a").is_remote());
    }

    #[test]
    fn sanitize_host_strips_decorations() {
        let mut port = 21;
        assert_eq!(super::ftp::sanitize_host("@100.73.53.46:2121", &mut port), "100.73.53.46");
        assert_eq!(port, 2121);
        let mut port = 21;
        assert_eq!(super::ftp::sanitize_host("ftp://u:p@host/dir", &mut port), "host");
        assert_eq!(port, 21);
    }
}
