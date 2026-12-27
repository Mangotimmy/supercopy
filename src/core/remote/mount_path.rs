//! UI-free mount path autocorrect, URL decomposition, and smart suggestion ranking shared by
//! the Remote Sites workspace, Quick Mount modal, and legacy Mount dialog.

use std::collections::HashSet;

/// Result of normalizing and autocorrecting a user-entered mount path or pasted URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountPathCorrection {
    pub corrected_path: String,
    pub detected_protocol: Option<String>,
    pub detected_host: Option<String>,
    pub detected_port: Option<u16>,
    pub detected_user: Option<String>,
    pub changed: bool,
    pub reason_key: &'static str,
}

/// Source tag shown alongside each suggestion row in the Fluent dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionSource {
    SmbShare,
    Subdirectory,
    NfsExport,
    Recent,
    Common,
}

impl SuggestionSource {
    pub const fn badge_i18n_key(self) -> &'static str {
        match self {
            Self::SmbShare => "mount.suggest.badge_smb",
            Self::Subdirectory => "mount.suggest.badge_subdir",
            Self::NfsExport => "mount.suggest.badge_nfs",
            Self::Recent => "mount.suggest.badge_recent",
            Self::Common => "mount.suggest.badge_common",
        }
    }
}

/// One ranked mount path suggestion item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSuggestion {
    pub path: String,
    pub source: SuggestionSource,
}

fn strip_surrounding_quotes(raw: &str) -> &str {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].trim()
    } else {
        t
    }
}

fn looks_like_host_token(token: &str) -> bool {
    if token.is_empty() || token.contains(' ') {
        return false;
    }
    // IPv4 (e.g. 100.73.53.46), hostname with dot (nas.local), or single NetBIOS name when
    // followed by a share segment.
    token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
}

fn collapse_unc(raw: &str) -> String {
    let replaced = raw.replace('/', "\\");
    let trimmed = replaced.trim_start_matches('\\');
    let parts: Vec<&str> = trimmed.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    format!(r"\\{}", parts.join(r"\"))
}

fn parse_scheme_url(input: &str) -> Option<(String, String, Option<u16>, Option<String>, String)> {
    let lower = input.to_ascii_lowercase();
    let (proto, rest) = if let Some(r) = lower.strip_prefix("smb://") {
        ("unc", &input[input.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("cifs://") {
        ("unc", &input[input.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("sftp://") {
        ("sftp", &input[input.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("ftps://") {
        ("ftps_explicit", &input[input.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("ftp://") {
        ("ftp", &input[input.len() - r.len()..])
    } else if let Some(r) = lower
        .strip_prefix("webdavs://")
        .or_else(|| lower.strip_prefix("https://"))
    {
        ("webdavs", &input[input.len() - r.len()..])
    } else if let Some(r) = lower
        .strip_prefix("webdav://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        ("webdav", &input[input.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("nfs://") {
        ("nfs", &input[input.len() - r.len()..])
    } else {
        return None;
    };

    let (authority, path_part) = match rest.find(|c| c == '/' || c == '\\') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (user_opt, hostport) = match authority.rfind('@') {
        Some(at) => {
            let u = authority[..at].split(':').next().unwrap_or("").trim();
            let u_opt = if u.is_empty() {
                None
            } else {
                Some(crate::core::remote::percent_decode(u))
            };
            (u_opt, &authority[at + 1..])
        }
        None => (None, authority),
    };
    let (host, port_opt) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (h.trim().to_string(), p.parse::<u16>().ok())
        }
        _ => (hostport.trim().to_string(), None),
    };
    if host.is_empty() {
        return None;
    }
    let clean_path = if proto == "unc" {
        let sub = path_part.replace('/', "\\");
        let sub_trimmed = sub.trim_matches('\\');
        if sub_trimmed.is_empty() {
            format!(r"\\{}\", host)
        } else {
            collapse_unc(&format!(r"\\{host}\{sub_trimmed}"))
        }
    } else {
        crate::core::remote::browse::normalize_remote_path(path_part)
    };
    Some((proto.to_string(), host, port_opt, user_opt, clean_path))
}

/// Autocorrects a mount path or pasted remote URL for `protocol`.
///
/// Handles:
/// - Full URL pasting (`smb://`, `sftp://`, `ftps://`, `ftp://`, `webdavs://`, `nfs://`)
/// - UNC slash & prefix repair (`100.73.53.46/home`, `//host/share`, `\host\share`, quotes, duplicate slashes)
/// - POSIX remote path normalization (`\dir\sub` → `/dir/sub`, missing leading `/`, accidental `/<host>/` prefix)
pub fn autocorrect_mount_input(
    protocol: &str,
    raw_path: &str,
    current_host: &str,
) -> MountPathCorrection {
    let original = raw_path.trim();
    let unquoted = strip_surrounding_quotes(original);
    if unquoted.is_empty() {
        return MountPathCorrection {
            corrected_path: String::new(),
            detected_protocol: None,
            detected_host: None,
            detected_port: None,
            detected_user: None,
            changed: !original.is_empty(),
            reason_key: "",
        };
    }

    if let Some((proto, host, port, user, clean_path)) = parse_scheme_url(unquoted) {
        let same_proto = protocol.eq_ignore_ascii_case(&proto);
        return MountPathCorrection {
            corrected_path: clean_path.clone(),
            detected_protocol: if same_proto { None } else { Some(proto) },
            detected_host: Some(host),
            detected_port: port,
            detected_user: user,
            changed: clean_path != original || !same_proto,
            reason_key: "mount.autocorrect.url_parsed",
        };
    }

    let proto_lower = protocol.trim().to_ascii_lowercase();
    if proto_lower == "unc" || proto_lower == "smb" {
        let replaced = unquoted.replace('/', "\\");
        let trimmed_lead = replaced.trim_start_matches('\\');
        let host_part = trimmed_lead.split('\\').next().unwrap_or("");
        let has_share = trimmed_lead.contains('\\');

        let corrected = if replaced.starts_with(r"\\")
            || replaced.starts_with('\\')
            || (has_share && looks_like_host_token(host_part))
            || (!has_share && (host_part.contains('.') || host_part.eq_ignore_ascii_case("localhost")))
        {
            let collapsed = collapse_unc(&replaced);
            // Preserve trailing backslash when only a server name was given (`\\100.73.53.46\`)
            // so the user can immediately continue typing a share name.
            if !collapsed.is_empty() && collapsed[2..].find('\\').is_none() {
                format!(r"{collapsed}\")
            } else {
                collapsed
            }
        } else if !current_host.trim().is_empty() {
            collapse_unc(&format!(r"\\{}\{}", current_host.trim(), trimmed_lead))
        } else {
            replaced
        };
        let detected_host = corrected
            .strip_prefix(r"\\")
            .and_then(|r| r.split('\\').next())
            .filter(|h| !h.is_empty())
            .map(str::to_string);
        let changed = corrected != original;
        return MountPathCorrection {
            corrected_path: corrected,
            detected_protocol: None,
            detected_host,
            detected_port: None,
            detected_user: None,
            changed,
            reason_key: if changed {
                "mount.autocorrect.unc_fixed"
            } else {
                ""
            },
        };
    }

    // FTP / FTPS / SFTP / WebDAV / NFS
    let corrected = crate::core::remote::browse::normalize_remote_path_for_host(
        unquoted,
        current_host,
    );
    let changed = corrected != original;
    MountPathCorrection {
        corrected_path: corrected,
        detected_protocol: None,
        detected_host: None,
        detected_port: None,
        detected_user: None,
        changed,
        reason_key: if changed {
            "mount.autocorrect.path_fixed"
        } else {
            ""
        },
    }
}

/// Extracts the UNC host (`100.73.53.46`) and optional share (`home`) from a partial user input.
pub fn parse_partial_unc_target(input: &str) -> Option<(String, Option<String>)> {
    let unquoted = strip_surrounding_quotes(input);
    let stripped = unquoted
        .strip_prefix("smb://")
        .or_else(|| unquoted.strip_prefix("SMB://"))
        .unwrap_or(unquoted)
        .replace('/', "\\");
    let rest = stripped.trim_start_matches('\\');
    if rest.is_empty() {
        return None;
    }
    let mut parts = rest.split('\\').filter(|p| !p.is_empty());
    let host = parts.next()?.trim();
    if !looks_like_host_token(host) {
        return None;
    }
    let share = parts.next().map(|s| s.trim().to_string());
    Some((host.to_string(), share))
}

/// Ranks up to `limit` mount path suggestions for the active protocol and current typed query.
#[allow(clippy::too_many_arguments)]
pub fn rank_mount_path_suggestions(
    protocol: &str,
    query: &str,
    host: &str,
    discovered_shares: &[String],
    discovered_subdirs: &[String],
    nfs_exports: &[String],
    recent_paths: &[String],
    limit: usize,
) -> Vec<PathSuggestion> {
    if limit == 0 {
        return Vec::new();
    }
    let proto = protocol.trim().to_ascii_lowercase();
    let q_norm = query.trim().replace('/', if proto == "unc" { "\\" } else { "/" });
    let q_lower = q_norm.to_ascii_lowercase();

    let mut candidates: Vec<(u8, String, SuggestionSource)> = Vec::new();

    if proto == "unc" || proto == "smb" {
        let effective_host = parse_partial_unc_target(query)
            .map(|(h, _)| h)
            .unwrap_or_else(|| host.trim().to_string());
        if !effective_host.is_empty() {
            for sub in discovered_subdirs {
                candidates.push((0, sub.clone(), SuggestionSource::Subdirectory));
            }
            for share in discovered_shares {
                candidates.push((
                    1,
                    format!(r"\\{}\{}", effective_host, share),
                    SuggestionSource::SmbShare,
                ));
            }
        }
        for recent in recent_paths {
            if recent.starts_with(r"\\") {
                candidates.push((2, recent.clone(), SuggestionSource::Recent));
            }
        }
        if !effective_host.is_empty() && discovered_shares.is_empty() {
            for common in ["Public", "Shared", "home", "data"] {
                candidates.push((
                    3,
                    format!(r"\\{}\{}", effective_host, common),
                    SuggestionSource::Common,
                ));
            }
        }
    } else if proto == "nfs" {
        for exp in nfs_exports {
            let norm = crate::core::remote::browse::normalize_remote_path(exp);
            candidates.push((0, norm, SuggestionSource::NfsExport));
        }
        for recent in recent_paths {
            if recent.starts_with('/') {
                candidates.push((1, recent.clone(), SuggestionSource::Recent));
            }
        }
        for common in ["/export", "/volume1", "/srv/nfs", "/mnt/data", "/"] {
            candidates.push((3, common.to_string(), SuggestionSource::Common));
        }
    } else {
        for recent in recent_paths {
            if recent.starts_with('/') {
                candidates.push((1, recent.clone(), SuggestionSource::Recent));
            }
        }
        let defaults: &[&str] = match proto.as_str() {
            "webdav" | "webdavs" => &["/", "/dav", "/remote.php/dav/files", "/public", "/uploads"],
            "sftp" => &["/", "/home", "/srv", "/var/www", "/tmp"],
            _ => &["/", "/pub", "/uploads", "/home", "/backup"],
        };
        for d in defaults {
            candidates.push((3, (*d).to_string(), SuggestionSource::Common));
        }
    }

    let mut scored: Vec<(u8, u8, String, SuggestionSource)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (base_prio, path, source) in candidates {
        let p_lower = path.to_ascii_lowercase();
        if !seen.insert(p_lower.clone()) {
            continue;
        }
        let match_tier = if q_lower.is_empty() {
            0
        } else if p_lower == q_lower {
            // Skip exact duplicates if the user already finished typing it, unless it has no children.
            if discovered_subdirs.is_empty() {
                continue;
            }
            3
        } else if p_lower.starts_with(&q_lower) {
            0
        } else if p_lower.contains(&q_lower) {
            1
        } else {
            continue;
        };
        scored.push((match_tier, base_prio, path, source));
    }

    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.to_ascii_lowercase().cmp(&b.2.to_ascii_lowercase()))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, path, source)| PathSuggestion { path, source })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autocorrects_common_unc_typos_and_smb_urls() {
        let a = autocorrect_mount_input("unc", "100.73.53.46/home", "");
        assert_eq!(a.corrected_path, r"\\100.73.53.46\home");
        assert!(a.changed);

        let b = autocorrect_mount_input("unc", "smb://100.73.53.46/photo/2026", "");
        assert_eq!(b.corrected_path, r"\\100.73.53.46\photo\2026");
        assert_eq!(b.detected_host.as_deref(), Some("100.73.53.46"));

        let c = autocorrect_mount_input("unc", r#""//100.73.53.46//home/""#, "");
        assert_eq!(c.corrected_path, r"\\100.73.53.46\home");

        let d = autocorrect_mount_input("unc", r"\\100.73.53.46\home", "");
        assert!(!d.changed);
    }

    #[test]
    fn decomposes_pasted_sftp_and_nfs_urls() {
        let res = autocorrect_mount_input("ftp", "sftp://alice@10.0.0.5:2222/srv/data", "");
        assert_eq!(res.detected_protocol.as_deref(), Some("sftp"));
        assert_eq!(res.detected_host.as_deref(), Some("10.0.0.5"));
        assert_eq!(res.detected_port, Some(2222));
        assert_eq!(res.detected_user.as_deref(), Some("alice"));
        assert_eq!(res.corrected_path, "/srv/data");
        assert!(res.changed);
    }

    #[test]
    fn normalizes_posix_remote_paths() {
        let res = autocorrect_mount_input("sftp", r"\10.0.0.5\data\backup", "10.0.0.5");
        assert_eq!(res.corrected_path, "/data/backup");
        assert!(res.changed);
    }

    #[test]
    fn ranks_smb_shares_and_subdirectories_above_fallbacks() {
        let shares = vec!["home".to_string(), "photo".to_string()];
        let subdirs = vec![r"\\100.73.53.46\home\docs".to_string()];
        let out = rank_mount_path_suggestions(
            "unc",
            r"\\100.73.53.46\ho",
            "100.73.53.46",
            &shares,
            &subdirs,
            &[],
            &[r"\\100.73.53.46\archive".to_string()],
            8,
        );
        assert_eq!(out[0].path, r"\\100.73.53.46\home\docs");
        assert_eq!(out[0].source, SuggestionSource::Subdirectory);
        assert_eq!(out[1].path, r"\\100.73.53.46\home");
        assert_eq!(out[1].source, SuggestionSource::SmbShare);
    }
}
