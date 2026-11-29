//! Update entitlement: decide whether this licence may see a release, and only
//! then reveal its URL. The not-entitled response never contains a URL.

use std::cmp::Ordering;

use crate::store::Store;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Beta,
}

impl Channel {
    pub fn parse(value: &str) -> Option<Channel> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stable" => Some(Channel::Stable),
            "beta" => Some(Channel::Beta),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
        }
    }
}

#[derive(Clone, Debug)]
pub struct UpdateQuery {
    pub product: String,
    pub license_uuid: String,
    pub device_uuid: String,
    pub machine_id: String,
    pub version: String,
    pub channel: Channel,
}

#[derive(Clone, Debug)]
pub struct UpdateOffer {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub notes_url: String,
    pub min_version: String,
    pub update_available: bool,
}

#[derive(Clone, Debug)]
pub enum UpdateOutcome {
    Entitled(UpdateOffer),
    NotEntitled(&'static str),
    UnknownProduct(String),
    BadRequest(String),
    Fault(String),
}

/// Compare dotted version strings. `1.0.7` == `v1.0.7`, `1.0.10` > `1.0.9`,
/// `1.0.7-beta` < `1.0.7`. Non-numeric components count as zero; this is
/// deliberately lenient because the server is not the source of truth for the
/// app's version scheme.
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    let (lv, lp) = parse_version(left);
    let (rv, rp) = parse_version(right);
    let len = lv.len().max(rv.len());
    for i in 0..len {
        let a = lv.get(i).copied().unwrap_or(0);
        let b = rv.get(i).copied().unwrap_or(0);
        match a.cmp(&b) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    match (lp.is_empty(), rp.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => lp.cmp(&rp),
    }
}

fn parse_version(version: &str) -> (Vec<u64>, String) {
    let trimmed = version.trim();
    let trimmed = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let (core, pre) = match trimmed.split_once('-') {
        Some((core, pre)) => (core, pre.to_string()),
        None => (trimmed, String::new()),
    };
    let numbers = core
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect();
    (numbers, pre)
}

pub fn valid_version(version: &str) -> bool {
    let trimmed = version.trim();
    let core = trimmed.split_once('-').map(|(c, _)| c).unwrap_or(trimmed);
    !core.is_empty()
        && core.split('.').all(|part| {
            !part.is_empty() && part.len() <= 6 && part.chars().all(|c| c.is_ascii_digit())
        })
}

pub fn check_update(store: &Store, now: i64, query: &UpdateQuery) -> UpdateOutcome {
    if query.product.is_empty()
        || query.license_uuid.is_empty()
        || query.device_uuid.is_empty()
        || query.version.is_empty()
    {
        return UpdateOutcome::BadRequest(
            "product, license_uuid, device_uuid and version are required query parameters"
                .to_string(),
        );
    }
    if !valid_version(&query.version) {
        return UpdateOutcome::BadRequest("version is not a dotted version number".to_string());
    }
    let Some(product) = store.product(&query.product) else {
        return UpdateOutcome::UnknownProduct(query.product.clone());
    };
    if product.retired_at != 0 {
        return UpdateOutcome::UnknownProduct(query.product.clone());
    }

    // Entitlement gate. Every early return here is a reason with no URL.
    let Some(license) = store.license(&query.license_uuid) else {
        return UpdateOutcome::NotEntitled("no_license");
    };
    if license.product_id != query.product {
        return UpdateOutcome::NotEntitled("no_license");
    }
    if license.is_revoked() {
        return UpdateOutcome::NotEntitled("revoked");
    }
    if license.is_expired(now) {
        return UpdateOutcome::NotEntitled("expired");
    }
    if store
        .active_activation(&license.license_uuid, &query.device_uuid, &query.machine_id)
        .is_none()
    {
        // The device does not hold a seat for this licence.
        return UpdateOutcome::NotEntitled("not_activated");
    }

    let channel = query.channel.as_str();
    let mut releases: Vec<_> = store
        .releases()
        .into_iter()
        .filter(|r| r.product_id == query.product && r.channel == channel && !r.yanked)
        .collect();
    releases.sort_by(|a, b| compare_versions(&a.version, &b.version));
    let latest = releases.last().cloned();

    let Some(latest) = latest else {
        // Entitled, but the publisher has not published for this channel yet.
        return UpdateOutcome::Entitled(UpdateOffer {
            version: query.version.clone(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
            notes_url: String::new(),
            min_version: String::new(),
            update_available: false,
        });
    };

    let newer = compare_versions(&latest.version, &query.version) == Ordering::Greater;
    if !newer {
        return UpdateOutcome::Entitled(UpdateOffer {
            version: query.version.clone(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
            notes_url: String::new(),
            min_version: latest.min_version.clone(),
            update_available: false,
        });
    }

    UpdateOutcome::Entitled(UpdateOffer {
        version: latest.version.clone(),
        url: latest.url.clone(),
        sha256: latest.sha256.clone(),
        size: latest.size,
        notes_url: latest.notes_url.clone(),
        min_version: latest.min_version.clone(),
        update_available: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering() {
        assert_eq!(compare_versions("1.0.7", "1.0.7"), Ordering::Equal);
        assert_eq!(compare_versions("v1.0.7", "1.0.7"), Ordering::Equal);
        assert_eq!(compare_versions("1.0.10", "1.0.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0.7-beta", "1.0.7"), Ordering::Less);
        assert_eq!(compare_versions("2.0.0", "1.99.99"), Ordering::Greater);
        assert!(valid_version("1.0.7"));
        assert!(valid_version("1.0.7-beta.2"));
        assert!(!valid_version("latest"));
        assert!(!valid_version("1..2"));
        assert!(!valid_version(""));
    }

    #[test]
    fn channel_parsing() {
        assert_eq!(Channel::parse("stable"), Some(Channel::Stable));
        assert_eq!(Channel::parse(" BETA "), Some(Channel::Beta));
        assert_eq!(Channel::parse("nightly"), None);
    }
}
