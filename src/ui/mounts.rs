//! Sidebar mount list & browser source model (saved sites + session-only transient mounts).

use crate::core::remote::browse::pro_required_reason;
use crate::core::remote::credentials::{load_sites, FtpSite};

#[derive(Debug, Clone, PartialEq)]
pub enum BrowserSource {
    Local {
        label: String,
        root: String,
        letter: Option<char>,
    },
    Mount {
        site: FtpSite,
        transient: bool,
    },
}

impl BrowserSource {
    pub fn display_name(&self) -> String {
        match self {
            BrowserSource::Local { label, .. } => label.clone(),
            BrowserSource::Mount { site, .. } => {
                if !site.name.trim().is_empty() {
                    site.name.clone()
                } else if site.protocol.eq_ignore_ascii_case("unc") {
                    site.remote_path.clone()
                } else {
                    format!("{} ({})", site.host, site_badge(&site.protocol))
                }
            }
        }
    }

    pub fn initial_path(&self) -> String {
        match self {
            BrowserSource::Local { root, .. } => root.clone(),
            BrowserSource::Mount { site, .. } => {
                if site.protocol.eq_ignore_ascii_case("unc") {
                    site.remote_path.clone()
                } else if site.remote_path.trim().is_empty() {
                    "/".to_string()
                } else {
                    site.remote_path.clone()
                }
            }
        }
    }
}

pub fn site_badge(protocol: &str) -> &'static str {
    match protocol.to_ascii_lowercase().as_str() {
        "ftps_explicit" | "ftps_implicit" => "FTPS",
        "sftp" => "SFTP",
        "webdav" | "webdavs" => "DAV",
        "nfs" => "NFS",
        "unc" => "UNC",
        _ => "FTP",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MountStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FluentMount {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub selected: bool,
    pub disabled_reason: Option<String>,
    pub transient: bool,
    pub status: MountStatus,
}

/// Loads saved sites from `sites.json` and appends session-only transient mounts.
pub fn collect_mounts(transient: &[FtpSite]) -> Vec<(FtpSite, bool)> {
    let mut out: Vec<(FtpSite, bool)> = load_sites().into_iter().map(|s| (s, false)).collect();
    for t in transient {
        out.push((t.clone(), true));
    }
    out
}

pub fn build_fluent_mounts(
    mounts: &[(FtpSite, bool)],
    active_mount_key: Option<&str>,
    is_pro: bool,
) -> Vec<FluentMount> {
    let empty = std::collections::HashMap::new();
    build_fluent_mounts_with_status(mounts, active_mount_key, is_pro, &empty)
}

pub fn build_fluent_mounts_with_status(
    mounts: &[(FtpSite, bool)],
    active_mount_key: Option<&str>,
    is_pro: bool,
    statuses: &std::collections::HashMap<String, MountStatus>,
) -> Vec<FluentMount> {
    mounts
        .iter()
        .map(|(site, transient)| {
            let badge = site_badge(&site.protocol).to_string();
            let title = if !site.name.trim().is_empty() {
                site.name.clone()
            } else if site.protocol.eq_ignore_ascii_case("unc") {
                site.remote_path.clone()
            } else {
                site.host.clone()
            };
            let subtitle = if site.protocol.eq_ignore_ascii_case("unc") {
                site.remote_path.clone()
            } else {
                format!("{} · {}", badge, site.host)
            };
            let key = mount_identity(site);
            let selected = active_mount_key == Some(key.as_str());
            let disabled_reason = pro_required_reason(site, is_pro)
                .map(|k| crate::ui::i18n::tf(k).to_string());
            let status = statuses
                .get(&key)
                .copied()
                .unwrap_or(MountStatus::Disconnected);
            FluentMount {
                key,
                title,
                subtitle,
                badge,
                selected,
                disabled_reason,
                transient: *transient,
                status,
            }
        })
        .collect()
}

pub fn mount_identity(site: &FtpSite) -> String {
    format!(
        "{}:{}:{}:{}",
        site.protocol.to_ascii_lowercase(),
        site.host.to_ascii_lowercase(),
        site.port,
        site.remote_path
    )
}
