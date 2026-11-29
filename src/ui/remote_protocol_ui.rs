//! Canonical remote protocol metadata and field visibility rules shared by Quick Mount,
//! the integrated Direct2D Remote Sites workspace, and legacy modal fallbacks.

use crate::ui::i18n::t;

/// Full canonical protocol list supported across Quick Mount & Site Manager (parity order).
pub const ALL_PROTOCOLS: &[&str] = &[
    "ftp",
    "ftps_explicit",
    "ftps_implicit",
    "sftp",
    "webdav",
    "webdavs",
    "nfs",
    "unc",
];

/// Returns the localized dropdown label for `proto`.
pub fn protocol_label(proto: &str) -> &'static str {
    match proto {
        "ftp" => t("ftp.proto.ftp"),
        "ftps_explicit" => t("ftp.proto.ftps_explicit"),
        "ftps_implicit" | "ftps" => t("ftp.proto.ftps_implicit"),
        "sftp" => t("ftp.proto.sftp"),
        "webdav" => t("ftp.proto.webdav"),
        "webdavs" => t("ftp.proto.webdavs"),
        "nfs" => t("ftp.proto.nfs"),
        "unc" => t("mount.dialog.proto_unc"),
        _ => t("ftp.proto.ftp"),
    }
}

/// Maps a stored protocol string to its index in [`ALL_PROTOCOLS`].
pub fn protocol_to_index(proto: &str) -> usize {
    match proto.trim().to_ascii_lowercase().as_str() {
        "ftps_explicit" => 1,
        "ftps_implicit" | "ftps" => 2,
        "sftp" => 3,
        "webdav" => 4,
        "webdavs" => 5,
        "nfs" => 6,
        "unc" => 7,
        _ => 0,
    }
}

/// Maps a dropdown index back into [`ALL_PROTOCOLS`].
pub fn index_to_protocol(idx: usize) -> &'static str {
    ALL_PROTOCOLS.get(idx).copied().unwrap_or("ftp")
}

/// Standard default TCP port for `proto` (`0` for UNC shares).
pub fn default_port_for(proto: &str) -> u16 {
    match proto {
        "ftps_implicit" | "ftps" => 990,
        "sftp" => 22,
        "webdav" => 80,
        "webdavs" => 443,
        "nfs" => crate::core::remote::nfs::client::DEFAULT_NFS_PORT,
        "unc" => 0,
        _ => 21,
    }
}

/// True when `port_text` is empty or matches one of the built-in protocol default ports.
pub fn is_default_or_empty_port(port_text: &str) -> bool {
    let trimmed = port_text.trim();
    trimmed.is_empty()
        || matches!(
            trimmed,
            "0" | "21" | "22" | "80" | "443" | "990" | "2049"
        )
}

/// Effective SSL/TLS flag implied by `proto` (no separate conflicting checkbox needed).
pub fn protocol_uses_tls(proto: &str) -> bool {
    matches!(proto, "ftps" | "ftps_explicit" | "ftps_implicit" | "webdavs")
}

/// Protocol-driven visibility flags shared by Quick Mount, Site Manager, and Advanced Options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolFieldVisibility {
    pub show_host_port: bool,
    pub show_credentials: bool,
    pub show_passive: bool,
    pub show_tls: bool,
    pub show_untrusted_cert: bool,
    pub show_ssh_host_key: bool,
    pub requires_pro: bool,
}

impl ProtocolFieldVisibility {
    pub fn for_protocol(proto: &str) -> Self {
        let is_unc = proto == "unc";
        let is_nfs = proto == "nfs";
        let ftp_like = matches!(proto, "ftp" | "ftps" | "ftps_explicit" | "ftps_implicit");
        let tls_like = protocol_uses_tls(proto);
        Self {
            show_host_port: !is_unc,
            show_credentials: !is_unc && !is_nfs,
            show_passive: ftp_like,
            show_tls: tls_like,
            show_untrusted_cert: tls_like,
            show_ssh_host_key: proto == "sftp",
            requires_pro: matches!(proto, "sftp" | "webdav" | "webdavs"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_hides_irrelevant_fields_per_protocol() {
        let ftp = ProtocolFieldVisibility::for_protocol("ftp");
        assert!(ftp.show_host_port);
        assert!(ftp.show_credentials);
        assert!(ftp.show_passive);
        assert!(!ftp.show_tls);
        assert!(!ftp.show_untrusted_cert);
        assert!(!ftp.show_ssh_host_key);

        let ftps = ProtocolFieldVisibility::for_protocol("ftps_explicit");
        assert!(ftps.show_passive);
        assert!(ftps.show_tls);
        assert!(ftps.show_untrusted_cert);
        assert!(!ftps.show_ssh_host_key);

        let sftp = ProtocolFieldVisibility::for_protocol("sftp");
        assert!(sftp.show_credentials);
        assert!(!sftp.show_passive);
        assert!(!sftp.show_tls);
        assert!(!sftp.show_untrusted_cert);
        assert!(sftp.show_ssh_host_key);

        let dav = ProtocolFieldVisibility::for_protocol("webdav");
        assert!(!dav.show_passive);
        assert!(!dav.show_untrusted_cert);

        let davs = ProtocolFieldVisibility::for_protocol("webdavs");
        assert!(!davs.show_passive);
        assert!(davs.show_tls);
        assert!(davs.show_untrusted_cert);

        let nfs = ProtocolFieldVisibility::for_protocol("nfs");
        assert!(nfs.show_host_port);
        assert!(!nfs.show_credentials);
        assert!(!nfs.show_passive);
        assert!(!nfs.show_ssh_host_key);

        let unc = ProtocolFieldVisibility::for_protocol("unc");
        assert!(!unc.show_host_port);
        assert!(!unc.show_credentials);
        assert!(!unc.show_passive);
        assert!(!unc.show_tls);
    }

    #[test]
    fn default_ports_match_standards() {
        assert_eq!(default_port_for("ftp"), 21);
        assert_eq!(default_port_for("ftps_explicit"), 21);
        assert_eq!(default_port_for("ftps_implicit"), 990);
        assert_eq!(default_port_for("sftp"), 22);
        assert_eq!(default_port_for("webdav"), 80);
        assert_eq!(default_port_for("webdavs"), 443);
        assert_eq!(default_port_for("nfs"), 2049);
        assert_eq!(default_port_for("unc"), 0);
    }
}
