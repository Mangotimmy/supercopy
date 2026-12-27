//! Unified structured error classification and recovery hints for all remote protocols
//! (UNC/SMB, FTP, FTPS, SFTP, WebDAV/WebDAVS, and NFSv3).
//!
//! Every raw error string is scrubbed with [`crate::core::remote::mask_url_password`] so
//! credentials never leak into the UI, snackbars, or diagnostic logs.

use crate::core::remote::mask_url_password;

/// High-level semantic category of a remote protocol failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolErrorKind {
    /// Wrong username/password (HTTP 401, FTP 530, SSH userauth failure, Win32 1326/86/2202).
    AuthFailed,
    /// Missing credentials, empty login rejected, or Windows default login / guest blocked (Win32 1272/1327).
    AuthRequiredOrEmpty,
    /// Authenticated but forbidden on the target path (HTTP 403, FTP 550, Win32 5, NFS3ERR_ACCES).
    PermissionDenied,
    /// Remote share, export, or path does not exist (HTTP 404, Win32 67/2/3, NFS3ERR_NOENT).
    PathNotFound,
    /// TLS certificate untrusted / self-signed / CN mismatch (WinHTTP 12038/12044/12045/12175, Schannel).
    TlsCertUntrusted,
    /// SSH host key unknown or changed.
    HostKeyMismatch,
    /// DNS lookup failed, host unreachable, or TCP port refused (Winsock 10061, Win32 53/1231, WinHTTP 12007/12029).
    HostUnreachable,
    /// Connection or read timed out (Winsock 10060, WinHTTP 12002).
    Timeout,
    /// Windows SMB session credential conflict (Win32 1219).
    CredentialConflict,
    /// Server requires an unsupported auth flavor or TLS version outside policy.
    ProtocolUnsupported,
    /// Background worker thread panicked (caught by `catch_unwind`).
    InternalPanic,
    /// Any other failure.
    Other,
}

/// Actionable one-click recovery affordance surfaced by Remote Sites and File Browser error banners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryHint {
    /// Switch UNC site to custom username/password login and focus the username field.
    EnableCustomAuth,
    /// Focus/edit username & password fields (or switch to Remote Sites editor).
    EditCredentials,
    /// Enable "Accept untrusted TLS certificates" and retry.
    TrustCert,
    /// Simple retry action.
    Retry,
    /// No specific one-click fix beyond reading the diagnostic detail.
    None,
}

/// Classified, password-masked protocol error ready for UI display and recovery routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub kind: ProtocolErrorKind,
    pub protocol: String,
    pub headline_key: &'static str,
    pub detail: String,
    pub recovery: RecoveryHint,
}

impl ProtocolError {
    /// Builds a structured error from an explicit kind and detail (always password-masked).
    pub fn new(
        protocol: impl Into<String>,
        kind: ProtocolErrorKind,
        detail: impl Into<String>,
    ) -> Self {
        let proto = protocol.into();
        let masked = mask_url_password(&detail.into());
        let (headline_key, recovery) = defaults_for_kind(kind, &proto);
        Self {
            kind,
            protocol: proto,
            headline_key,
            detail: masked,
            recovery,
        }
    }

    /// Formats a panic payload caught by `std::panic::catch_unwind` into an `InternalPanic` error.
    pub fn from_panic(protocol: impl Into<String>, payload: Box<dyn std::any::Any + Send>) -> Self {
        let msg = if let Some(s) = payload.downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            "unexpected internal error".to_string()
        };
        Self::new(protocol, ProtocolErrorKind::InternalPanic, msg)
    }

    /// Produces a single readable status line combining localized headline and concise detail.
    pub fn format_with_headline(&self, headline: &str) -> String {
        let trimmed = self.detail.trim();
        if trimmed.is_empty() {
            headline.to_string()
        } else {
            format!("{headline}: {trimmed}")
        }
    }
}

fn defaults_for_kind(kind: ProtocolErrorKind, protocol: &str) -> (&'static str, RecoveryHint) {
    let is_unc = protocol.eq_ignore_ascii_case("unc") || protocol.eq_ignore_ascii_case("smb");
    match kind {
        ProtocolErrorKind::AuthFailed => ("remote.err.auth_failed", RecoveryHint::EditCredentials),
        ProtocolErrorKind::AuthRequiredOrEmpty => (
            "remote.err.auth_required",
            if is_unc {
                RecoveryHint::EnableCustomAuth
            } else {
                RecoveryHint::EditCredentials
            },
        ),
        ProtocolErrorKind::PermissionDenied => (
            "remote.err.permission_denied",
            if is_unc {
                RecoveryHint::EnableCustomAuth
            } else {
                RecoveryHint::EditCredentials
            },
        ),
        ProtocolErrorKind::PathNotFound => ("remote.err.path_not_found", RecoveryHint::Retry),
        ProtocolErrorKind::TlsCertUntrusted => ("remote.err.tls_untrusted", RecoveryHint::TrustCert),
        ProtocolErrorKind::HostKeyMismatch => ("remote.err.host_key", RecoveryHint::Retry),
        ProtocolErrorKind::HostUnreachable => ("remote.err.host_unreachable", RecoveryHint::Retry),
        ProtocolErrorKind::Timeout => ("remote.err.timeout", RecoveryHint::Retry),
        ProtocolErrorKind::CredentialConflict => {
            ("remote.err.cred_conflict", RecoveryHint::EditCredentials)
        }
        ProtocolErrorKind::ProtocolUnsupported => {
            ("remote.err.protocol_unsupported", RecoveryHint::None)
        }
        ProtocolErrorKind::InternalPanic => ("remote.err.internal_panic", RecoveryHint::Retry),
        ProtocolErrorKind::Other => ("remote.err.other", RecoveryHint::Retry),
    }
}

/// Classifies any raw protocol error string into a structured [`ProtocolError`].
pub fn classify_protocol_error(protocol: &str, raw_error: &str) -> ProtocolError {
    let masked = mask_url_password(raw_error);
    let lower = masked.to_ascii_lowercase();

    let kind = if lower.contains("1219") || lower.contains("credential conflict") {
        ProtocolErrorKind::CredentialConflict
    } else if lower.contains("1272")
        || lower.contains("1327")
        || lower.contains("guest")
        || lower.contains("empty username")
        || lower.contains("requires a user name")
        || lower.contains("尚未設定任何認證")
        || lower.contains("account restriction")
    {
        ProtocolErrorKind::AuthRequiredOrEmpty
    } else if lower.contains("1326")
        || lower.contains("os error 86")
        || lower.contains("error 86")
        || lower.contains("2202")
        || lower.contains("http 401")
        || lower.contains("401)")
        || lower.contains("530")
        || lower.contains("logon failure")
        || lower.contains("invalid password")
        || lower.contains("authentication failed")
        || lower.contains("ssh 認證失敗")
        || lower.contains("登入失敗")
        || lower.contains("wrong username")
        || lower.contains("密碼錯誤")
    {
        ProtocolErrorKind::AuthFailed
    } else if lower.contains("host key")
        || lower.contains("known_hosts")
        || lower.contains("主機金鑰")
        || lower.contains("fingerprint")
    {
        ProtocolErrorKind::HostKeyMismatch
    } else if lower.contains("12038")
        || lower.contains("12044")
        || lower.contains("12045")
        || lower.contains("12175")
        || lower.contains("certificate")
        || lower.contains("untrusted")
        || lower.contains("憑證")
        || lower.contains("0x80090325")
        || lower.contains("0x800b0109")
    {
        ProtocolErrorKind::TlsCertUntrusted
    } else if lower.contains("http 403")
        || lower.contains("403)")
        || lower.contains("550 permission")
        || lower.contains("access denied")
        || lower.contains("os error 5")
        || lower.contains("error 5)")
        || lower.contains("mnt3err_acces")
        || lower.contains("nfs3err_acces")
        || lower.contains("nfs3err_perm")
        || lower.contains("權限不足")
        || lower.contains("存取被拒")
    {
        ProtocolErrorKind::PermissionDenied
    } else if lower.contains("http 404")
        || lower.contains("404)")
        || lower.contains("os error 67")
        || lower.contains("error 67")
        || lower.contains("os error 2")
        || lower.contains("os error 3")
        || lower.contains("mnt3err_noent")
        || lower.contains("nfs3err_noent")
        || lower.contains("no such file")
        || lower.contains("not found")
        || lower.contains("找不到")
    {
        ProtocolErrorKind::PathNotFound
    } else if lower.contains("12002")
        || lower.contains("10060")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("逾時")
        || lower.contains("超時")
    {
        ProtocolErrorKind::Timeout
    } else if lower.contains("10061")
        || lower.contains("12007")
        || lower.contains("12029")
        || lower.contains("os error 53")
        || lower.contains("error 53")
        || lower.contains("1231")
        || lower.contains("connection refused")
        || lower.contains("cannot connect")
        || lower.contains("bad netpath")
        || lower.contains("unreachable")
        || lower.contains("連線被拒絕")
    {
        ProtocolErrorKind::HostUnreachable
    } else if lower.contains("tls version")
        || lower.contains("authentication flavor")
        || lower.contains("does not accept the configured method")
        || lower.contains("不接受可用的認證方式")
        || lower.contains("keyboard-interactive")
    {
        ProtocolErrorKind::ProtocolUnsupported
    } else {
        ProtocolErrorKind::Other
    };

    ProtocolError::new(protocol, kind, masked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_smb_win32_auth_and_conflict_codes() {
        let e1326 = classify_protocol_error("unc", "Windows error 1326: logon failure");
        assert_eq!(e1326.kind, ProtocolErrorKind::AuthFailed);
        assert_eq!(e1326.recovery, RecoveryHint::EditCredentials);

        let e1272 = classify_protocol_error("unc", "Windows error 1272: insecure guest blocked");
        assert_eq!(e1272.kind, ProtocolErrorKind::AuthRequiredOrEmpty);
        assert_eq!(e1272.recovery, RecoveryHint::EnableCustomAuth);

        let e1219 = classify_protocol_error("unc", "Windows error 1219: credential conflict");
        assert_eq!(e1219.kind, ProtocolErrorKind::CredentialConflict);

        let e5 = classify_protocol_error("unc", "Access denied (os error 5)");
        assert_eq!(e5.kind, ProtocolErrorKind::PermissionDenied);
        assert_eq!(e5.recovery, RecoveryHint::EnableCustomAuth);
    }

    #[test]
    fn classifies_webdav_ftp_sftp_nfs_and_masks_passwords() {
        let dav = classify_protocol_error(
            "webdavs",
            "WebDAV: https://alice:supersecret@nas.local/dav failed (HTTP 401)",
        );
        assert_eq!(dav.kind, ProtocolErrorKind::AuthFailed);
        assert!(!dav.detail.contains("supersecret"));
        assert!(dav.detail.contains("alice:***@"));

        let tls = classify_protocol_error("webdavs", "WinHTTP error 12045 invalid certificate");
        assert_eq!(tls.kind, ProtocolErrorKind::TlsCertUntrusted);
        assert_eq!(tls.recovery, RecoveryHint::TrustCert);

        let ftp = classify_protocol_error("ftp", "530 User cannot log in");
        assert_eq!(ftp.kind, ProtocolErrorKind::AuthFailed);

        let nfs = classify_protocol_error("nfs", "NFS mount failed: MNT3ERR_NOENT");
        assert_eq!(nfs.kind, ProtocolErrorKind::PathNotFound);

        let timeout = classify_protocol_error("sftp", "Connection timed out (10060)");
        assert_eq!(timeout.kind, ProtocolErrorKind::Timeout);
    }

    #[test]
    fn panic_payload_converts_to_internal_panic() {
        let err = ProtocolError::from_panic("sftp", Box::new("slice index out of bounds"));
        assert_eq!(err.kind, ProtocolErrorKind::InternalPanic);
        assert!(err.detail.contains("slice index out of bounds"));
    }
}
