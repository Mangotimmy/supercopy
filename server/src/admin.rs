//! Admin operations: products, licence issuing, revocation, re-seat, key
//! rotation, GDPR erasure and release publishing. Like `activate`, this module
//! is free of HTTP types and works directly on the store.

use serde::Serialize;

use crate::keystore::{Keystore, Signers};
use crate::sign::{self, ALGORITHM};
use crate::store::{License, Product, ProductKey, Release, Store};
use crate::update::{valid_version, Channel};
use crate::util::{
    hash_email, normalize_license_key, random_uuid_v4, sha256_hex, valid_email, valid_product_id,
};

#[derive(Debug, PartialEq, Eq)]
pub enum AdminError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    Fault(String),
}

impl AdminError {
    pub fn message(&self) -> String {
        match self {
            AdminError::BadRequest(m)
            | AdminError::NotFound(m)
            | AdminError::Conflict(m)
            | AdminError::Fault(m) => m.clone(),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            AdminError::BadRequest(_) => "bad_request",
            AdminError::NotFound(_) => "not_found",
            AdminError::Conflict(_) => "conflict",
            AdminError::Fault(_) => "server_error",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CreateProductRequest {
    pub product: String,
    pub display_name: Option<String>,
    pub max_devices: Option<u32>,
    pub tier_default: Option<String>,
    pub grace_days: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct IssueLicenseRequest {
    pub product: String,
    pub email: String,
    pub tier: Option<String>,
    pub max_devices: Option<u32>,
    pub expires_at: Option<i64>,
    pub grace_days: Option<u32>,
    pub note: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RevokeRequest {
    pub product: String,
    pub license_uuid: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ReseatRequest {
    pub product: String,
    pub license_uuid: String,
    pub device_uuid: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RotateKeyRequest {
    pub product: String,
    pub grace_days: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct EraseRequest {
    pub product: String,
    pub license_uuid: String,
}

#[derive(Clone, Debug)]
pub struct PublishReleaseRequest {
    pub product: String,
    pub version: String,
    pub channel: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub min_version: Option<String>,
    pub notes_url: Option<String>,
    pub yanked: bool,
}

#[derive(Debug, Serialize)]
pub struct KeyView {
    pub key_id: String,
    pub public_key: String,
    pub public_key_pem: String,
    pub created_at: i64,
    pub valid_until: i64,
}

#[derive(Debug, Serialize)]
pub struct ProductView {
    pub product: String,
    pub display_name: String,
    pub algorithm: String,
    pub max_devices: u32,
    pub tier_default: String,
    pub grace_days: u32,
    pub created_at: i64,
    pub retired_at: i64,
    /// base64url (no padding) of the DER SubjectPublicKeyInfo. This is what an
    /// app build embeds (or the PEM form, which is equivalent).
    pub public_key: String,
    pub public_key_pem: String,
    pub key_id: String,
    pub keys: Vec<KeyView>,
}

#[derive(Debug, Serialize)]
pub struct IssuedLicense {
    pub license_uuid: String,
    /// Shown once; only `sha256(normalized key)` is persisted.
    pub license_key: String,
    pub product: String,
    pub email: String,
    pub email_hash: String,
    pub tier: String,
    pub max_devices: u32,
    pub grace_days: u32,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Serialize)]
pub struct RevokeView {
    pub ok: bool,
    pub license_uuid: String,
    pub revoked_at: i64,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct ReseatView {
    pub ok: bool,
    pub license_uuid: String,
    pub released: usize,
}

#[derive(Debug, Serialize)]
pub struct EraseView {
    pub ok: bool,
    pub license_uuid: String,
    pub erased_activations: usize,
}

#[derive(Debug, Serialize)]
pub struct LicenseSummary {
    pub license_uuid: String,
    pub product: String,
    pub email: String,
    pub email_hash: String,
    pub tier: String,
    pub max_devices: u32,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked_at: i64,
    pub revoked_reason: String,
    pub active_devices: usize,
    pub seats_remaining: u32,
    pub devices: Vec<DeviceView>,
}

#[derive(Debug, Serialize)]
pub struct DeviceView {
    pub device_uuid: String,
    pub machine_id: String,
    pub app_version: String,
    pub os: String,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
}

#[derive(Debug, Serialize)]
pub struct ReleaseView {
    pub product: String,
    pub version: String,
    pub channel: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub min_version: String,
    pub notes_url: String,
    pub published_at: i64,
    pub yanked: bool,
}

const MAX_DEVICES_LIMIT: u32 = 1000;
const MAX_GRACE_DAYS: u32 = 3650;

fn product_view(product: &Product) -> ProductView {
    let current = product.current_key();
    let mut keys: Vec<KeyView> = product
        .keys
        .iter()
        .map(|k| KeyView {
            key_id: k.key_id.clone(),
            public_key: k.public_key.clone(),
            public_key_pem: k.public_key_pem.clone(),
            created_at: k.created_at,
            valid_until: k.valid_until,
        })
        .collect();
    keys.sort_by_key(|k| k.created_at);
    ProductView {
        product: product.product_id.clone(),
        display_name: product.display_name.clone(),
        algorithm: product.algorithm.clone(),
        max_devices: product.max_devices,
        tier_default: product.tier_default.clone(),
        grace_days: product.grace_days,
        created_at: product.created_at,
        retired_at: product.retired_at,
        public_key: current.map(|k| k.public_key.clone()).unwrap_or_default(),
        public_key_pem: current
            .map(|k| k.public_key_pem.clone())
            .unwrap_or_default(),
        key_id: current.map(|k| k.key_id.clone()).unwrap_or_default(),
        keys,
    }
}

fn require_product(store: &Store, product_id: &str) -> Result<Product, AdminError> {
    if !valid_product_id(product_id) {
        return Err(AdminError::BadRequest(
            "product must be 1-64 chars of lowercase letters, digits, '.', '_' or '-'".to_string(),
        ));
    }
    store
        .product(product_id)
        .ok_or_else(|| AdminError::NotFound(format!("product '{}' does not exist", product_id)))
}

fn require_license(
    store: &Store,
    product_id: &str,
    license_uuid: &str,
) -> Result<License, AdminError> {
    let license = store.license(license_uuid).ok_or_else(|| {
        AdminError::NotFound(format!("licence '{}' does not exist", license_uuid))
    })?;
    if license.product_id != product_id {
        return Err(AdminError::NotFound(format!(
            "licence '{}' does not belong to product '{}'",
            license_uuid, product_id
        )));
    }
    Ok(license)
}

fn validate_device_limit(max_devices: u32) -> Result<u32, AdminError> {
    if max_devices == 0 || max_devices > MAX_DEVICES_LIMIT {
        return Err(AdminError::BadRequest(format!(
            "max_devices must be between 1 and {}",
            MAX_DEVICES_LIMIT
        )));
    }
    Ok(max_devices)
}

fn validate_grace_days(grace_days: u32) -> Result<u32, AdminError> {
    if grace_days > MAX_GRACE_DAYS {
        return Err(AdminError::BadRequest(format!(
            "grace_days must be between 0 and {}",
            MAX_GRACE_DAYS
        )));
    }
    Ok(grace_days)
}

const KEY_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Human-typable sellable key: `SC-XXXXX-XXXXX-XXXXX-XXXXX` (100 random bits,
/// ambiguous characters `I`, `O`, `0`, `1` removed).
pub fn generate_license_key() -> String {
    let bytes = crate::util::random_bytes(20);
    let raw: String = bytes
        .iter()
        .map(|b| KEY_ALPHABET[(*b as usize) & 31] as char)
        .collect();
    format!(
        "SC-{}-{}-{}-{}",
        &raw[0..5],
        &raw[5..10],
        &raw[10..15],
        &raw[15..20]
    )
}

/// Hash of the normalized key. Returns `None` for a malformed key.
pub fn hash_license_key(key: &str) -> Option<String> {
    normalize_license_key(key).map(|normalized| sha256_hex(normalized.as_bytes()))
}

pub fn create_product(
    store: &mut Store,
    keystore: &Keystore,
    signers: &mut Signers,
    req: &CreateProductRequest,
    now: i64,
) -> Result<ProductView, AdminError> {
    if !valid_product_id(&req.product) {
        return Err(AdminError::BadRequest(
            "product must be 1-64 chars of lowercase letters, digits, '.', '_' or '-'".to_string(),
        ));
    }
    if store.product(&req.product).is_some() {
        return Err(AdminError::Conflict(format!(
            "product '{}' already exists",
            req.product
        )));
    }
    let max_devices = validate_device_limit(req.max_devices.unwrap_or(1))?;
    let grace_days = validate_grace_days(req.grace_days.unwrap_or(14))?;
    let display_name = req
        .display_name
        .clone()
        .unwrap_or_else(|| req.product.clone());
    if display_name.len() > 128 || display_name.chars().any(|c| c.is_control()) {
        return Err(AdminError::BadRequest(
            "display_name is not usable".to_string(),
        ));
    }

    let generated = sign::generate_key()
        .map_err(|e| AdminError::Fault(format!("could not generate signing key: {}", e)))?;
    keystore
        .write_key(&req.product, &generated)
        .map_err(|e| AdminError::Fault(format!("could not store signing key: {}", e)))?;

    let product = Product {
        product_id: req.product.clone(),
        display_name,
        algorithm: ALGORITHM.to_string(),
        tier_default: req
            .tier_default
            .clone()
            .unwrap_or_else(|| "pro".to_string()),
        max_devices,
        grace_days,
        created_at: now,
        retired_at: 0,
        keys: vec![ProductKey {
            key_id: generated.key_id.clone(),
            algorithm: ALGORITHM.to_string(),
            public_key: generated.public_key_b64.clone(),
            public_key_pem: generated.public_pem.clone(),
            created_at: now,
            valid_until: 0,
        }],
    };
    store
        .create_product(product.clone())
        .map_err(|e| AdminError::Fault(e.to_string()))?;
    let signing = sign::parse_signing_key(&generated.secret_pem)
        .map_err(|e| AdminError::Fault(e.to_string()))?;
    signers.insert(&req.product, generated.key_id.clone(), signing);
    Ok(product_view(&product))
}

pub fn list_products(store: &Store) -> Vec<ProductView> {
    store.products().iter().map(product_view).collect()
}

pub fn issue_license(
    store: &mut Store,
    req: &IssueLicenseRequest,
    pepper: &str,
    now: i64,
) -> Result<IssuedLicense, AdminError> {
    let product = require_product(store, &req.product)?;
    let email = req.email.trim();
    if !valid_email(email) {
        return Err(AdminError::BadRequest(
            "email is not a usable address".to_string(),
        ));
    }
    let max_devices = validate_device_limit(req.max_devices.unwrap_or(product.max_devices))?;
    let grace_days = validate_grace_days(req.grace_days.unwrap_or(product.grace_days))?;
    let expires_at = req.expires_at.unwrap_or(0);
    if expires_at < 0 {
        return Err(AdminError::BadRequest(
            "expires_at must be a UNIX timestamp or 0 for perpetual".to_string(),
        ));
    }
    let tier = req
        .tier
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| product.tier_default.clone());
    if tier.len() > 64 || tier.contains('|') || tier.chars().any(|c| c.is_control()) {
        return Err(AdminError::BadRequest("tier is not usable".to_string()));
    }
    let license_uuid = random_uuid_v4();
    let license_key = generate_license_key();
    let key_hash = hash_license_key(&license_key)
        .ok_or_else(|| AdminError::Fault("generated licence key failed validation".to_string()))?;

    let license = License {
        license_uuid: license_uuid.clone(),
        product_id: req.product.clone(),
        email: email.to_string(),
        email_hash: hash_email(pepper, email),
        key_hash,
        tier: tier.clone(),
        max_devices,
        grace_days,
        created_at: now,
        expires_at,
        revoked_at: 0,
        revoked_reason: String::new(),
        note: req.note.clone().unwrap_or_default(),
    };
    let email_hash = license.email_hash.clone();
    store
        .insert_license(license)
        .map_err(|e| AdminError::Fault(e.to_string()))?;
    Ok(IssuedLicense {
        license_uuid,
        license_key,
        product: req.product.clone(),
        email: email.to_string(),
        email_hash,
        tier,
        max_devices,
        grace_days,
        created_at: now,
        expires_at,
    })
}

pub fn revoke_license(
    store: &mut Store,
    req: &RevokeRequest,
    now: i64,
) -> Result<RevokeView, AdminError> {
    require_product(store, &req.product)?;
    let mut license = require_license(store, &req.product, &req.license_uuid)?;
    if license.revoked_at == 0 {
        license.revoked_at = now;
        license.revoked_reason = req
            .reason
            .clone()
            .filter(|r| !r.trim().is_empty())
            .unwrap_or_else(|| "revoked by admin".to_string());
        if license.revoked_reason.len() > 200 {
            license.revoked_reason.truncate(200);
        }
        store
            .save_license(license.clone())
            .map_err(|e| AdminError::Fault(e.to_string()))?;
    }
    Ok(RevokeView {
        ok: true,
        license_uuid: license.license_uuid,
        revoked_at: license.revoked_at,
        reason: license.revoked_reason,
    })
}

pub fn reseat(store: &mut Store, req: &ReseatRequest, now: i64) -> Result<ReseatView, AdminError> {
    require_product(store, &req.product)?;
    let license = require_license(store, &req.product, &req.license_uuid)?;
    let released = match req
        .device_uuid
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        Some(device_uuid) => {
            let found = store
                .activations_for(&license.license_uuid)
                .into_iter()
                .find(|a| a.is_active() && a.device_uuid == device_uuid);
            match found {
                Some(activation) => store
                    .release_activation(&license.license_uuid, &activation.device_uuid, now)
                    .map_err(|e| AdminError::Fault(e.to_string()))?
                    as usize,
                None => 0,
            }
        }
        None => store
            .release_all_activations(&license.license_uuid, now)
            .map_err(|e| AdminError::Fault(e.to_string()))?,
    };
    Ok(ReseatView {
        ok: true,
        license_uuid: license.license_uuid,
        released,
    })
}

pub fn erase_license(store: &mut Store, req: &EraseRequest) -> Result<EraseView, AdminError> {
    require_product(store, &req.product)?;
    let erased = store
        .erase_license(&req.product, &req.license_uuid)
        .map_err(|e| match e {
            crate::store::StoreError::LicenseNotFound(_) => {
                AdminError::NotFound(format!("licence '{}' does not exist", req.license_uuid))
            }
            other => AdminError::Fault(other.to_string()),
        })?;
    Ok(EraseView {
        ok: true,
        license_uuid: req.license_uuid.clone(),
        erased_activations: erased,
    })
}

pub fn rotate_key(
    store: &mut Store,
    keystore: &Keystore,
    signers: &mut Signers,
    req: &RotateKeyRequest,
    now: i64,
) -> Result<ProductView, AdminError> {
    let mut product = require_product(store, &req.product)?;
    let grace_days = validate_grace_days(req.grace_days.unwrap_or(product.grace_days))?;
    let generated = sign::generate_key()
        .map_err(|e| AdminError::Fault(format!("could not generate signing key: {}", e)))?;
    keystore
        .write_key(&req.product, &generated)
        .map_err(|e| AdminError::Fault(format!("could not store signing key: {}", e)))?;

    let cutoff = now.saturating_add((grace_days as i64).saturating_mul(86_400));
    for key in product.keys.iter_mut() {
        if key.valid_until == 0 {
            key.valid_until = cutoff;
        }
    }
    product.keys.push(ProductKey {
        key_id: generated.key_id.clone(),
        algorithm: ALGORITHM.to_string(),
        public_key: generated.public_key_b64.clone(),
        public_key_pem: generated.public_pem.clone(),
        created_at: now,
        valid_until: 0,
    });
    store
        .save_product(product.clone())
        .map_err(|e| AdminError::Fault(e.to_string()))?;
    let signing = sign::parse_signing_key(&generated.secret_pem)
        .map_err(|e| AdminError::Fault(e.to_string()))?;
    signers.insert(&req.product, generated.key_id, signing);
    Ok(product_view(&product))
}

pub fn list_licenses(
    store: &Store,
    product: Option<&str>,
    email: Option<&str>,
    pepper: &str,
) -> Result<Vec<LicenseSummary>, AdminError> {
    if let Some(product_id) = product.filter(|p| !p.is_empty()) {
        require_product(store, product_id)?;
    }
    let email_hash = email
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|e| hash_email(pepper, e));

    let mut licenses: Vec<License> = store
        .licenses()
        .into_iter()
        .filter(|l| product.map(|p| l.product_id == p).unwrap_or(true))
        .filter(|l| {
            email_hash
                .as_ref()
                .map(|h| &l.email_hash == h)
                .unwrap_or(true)
        })
        .collect();
    licenses.sort_by_key(|l| std::cmp::Reverse(l.created_at));

    Ok(licenses
        .into_iter()
        .map(|license| {
            let seats = store.active_seats(&license.license_uuid);
            let active_devices = seats.len();
            LicenseSummary {
                license_uuid: license.license_uuid.clone(),
                product: license.product_id.clone(),
                email: license.email.clone(),
                email_hash: license.email_hash.clone(),
                tier: license.tier.clone(),
                max_devices: license.max_devices,
                created_at: license.created_at,
                expires_at: license.expires_at,
                revoked_at: license.revoked_at,
                revoked_reason: license.revoked_reason.clone(),
                active_devices,
                seats_remaining: license.max_devices.saturating_sub(active_devices as u32),
                devices: seats
                    .into_iter()
                    .map(|a| DeviceView {
                        device_uuid: a.device_uuid,
                        machine_id: a.machine_id,
                        app_version: a.app_version,
                        os: a.os,
                        first_seen_at: a.first_seen_at,
                        last_seen_at: a.last_seen_at,
                    })
                    .collect(),
            }
        })
        .collect())
}

pub fn publish_release(
    store: &mut Store,
    req: &PublishReleaseRequest,
    now: i64,
) -> Result<ReleaseView, AdminError> {
    require_product(store, &req.product)?;
    let version = req.version.trim().to_string();
    if !valid_version(&version) {
        return Err(AdminError::BadRequest(
            "version must be a dotted version number such as 1.0.8".to_string(),
        ));
    }
    let channel = Channel::parse(&req.channel)
        .ok_or_else(|| AdminError::BadRequest("channel must be 'stable' or 'beta'".to_string()))?;
    if !req.url.trim().starts_with("https://") {
        return Err(AdminError::BadRequest(
            "url must be an https:// URL (release downloads are never served over plain HTTP)"
                .to_string(),
        ));
    }
    let sha256 = req.sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AdminError::BadRequest(
            "sha256 must be exactly 64 hex characters".to_string(),
        ));
    }
    if req.size == 0 {
        return Err(AdminError::BadRequest(
            "size must be the installer size in bytes".to_string(),
        ));
    }
    let min_version = req.min_version.clone().unwrap_or_default();
    if !min_version.is_empty() && !valid_version(&min_version) {
        return Err(AdminError::BadRequest(
            "min_version must be a dotted version number or empty".to_string(),
        ));
    }
    let notes_url = req.notes_url.clone().unwrap_or_default();
    if !notes_url.is_empty() && !notes_url.starts_with("https://") {
        return Err(AdminError::BadRequest(
            "notes_url must be an https:// URL or empty".to_string(),
        ));
    }

    let release = Release {
        product_id: req.product.clone(),
        version: version.clone(),
        channel: channel.as_str().to_string(),
        url: req.url.trim().to_string(),
        sha256,
        size: req.size,
        min_version,
        notes_url,
        published_at: now,
        yanked: req.yanked,
    };
    store
        .save_release(release.clone())
        .map_err(|e| AdminError::Fault(e.to_string()))?;
    Ok(ReleaseView {
        product: release.product_id,
        version: release.version,
        channel: release.channel,
        url: release.url,
        sha256: release.sha256,
        size: release.size,
        min_version: release.min_version,
        notes_url: release.notes_url,
        published_at: release.published_at,
        yanked: release.yanked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keystore::Keystore;
    use crate::testing::TempDir;

    fn setup() -> (TempDir, Store, Keystore, Signers) {
        let temp = TempDir::new("admin");
        let store = Store::open(&temp.path().join("data")).unwrap();
        let keystore = Keystore::new(temp.path().join("keys")).unwrap();
        (temp, store, keystore, Signers::new())
    }

    #[test]
    fn generated_keys_have_the_documented_shape() {
        let key = generate_license_key();
        assert!(key.starts_with("SC-"));
        assert_eq!(key.len(), 3 + 5 + 5 + 5 + 5 + 3);
        assert_eq!(key.matches('-').count(), 4);
        assert!(normalize_license_key(&key).is_some());
        assert_ne!(generate_license_key(), key);
    }

    #[test]
    fn creates_products_and_keys_then_lists_them() {
        let (_temp, mut store, keystore, mut signers) = setup();
        let view = create_product(
            &mut store,
            &keystore,
            &mut signers,
            &CreateProductRequest {
                product: "supercopy".into(),
                display_name: Some("SuperCopy".into()),
                max_devices: Some(2),
                tier_default: None,
                grace_days: None,
            },
            1_700_000_000,
        )
        .unwrap();
        assert!(view.public_key.len() > 40);
        assert!(view.public_key_pem.contains("BEGIN PUBLIC KEY"));
        assert_eq!(view.keys.len(), 1);
        assert!(signers.get("supercopy").is_some());

        // Duplicate product is refused.
        let err = create_product(
            &mut store,
            &keystore,
            &mut signers,
            &CreateProductRequest {
                product: "supercopy".into(),
                ..Default::default()
            },
            1_700_000_001,
        )
        .unwrap_err();
        assert_eq!(err.code(), "conflict");

        let issued = issue_license(
            &mut store,
            &IssueLicenseRequest {
                product: "supercopy".into(),
                email: "User@Example.com".into(),
                tier: None,
                max_devices: None,
                expires_at: Some(0),
                grace_days: None,
                note: None,
            },
            "pepper",
            1_700_000_002,
        )
        .unwrap();
        assert_eq!(issued.tier, "pro");
        assert_eq!(issued.max_devices, 2);
        assert_eq!(issued.email_hash, hash_email("pepper", "user@example.com"));
        assert!(store.license(&issued.license_uuid).unwrap().key_hash.len() == 64);

        let listed = list_licenses(
            &store,
            Some("supercopy"),
            Some("user@example.com"),
            "pepper",
        )
        .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].email, "User@Example.com");
    }

    #[test]
    fn revoke_reseat_erase_and_rotate_work() {
        let (_temp, mut store, keystore, mut signers) = setup();
        create_product(
            &mut store,
            &keystore,
            &mut signers,
            &CreateProductRequest {
                product: "supercopy".into(),
                ..Default::default()
            },
            100,
        )
        .unwrap();
        let issued = issue_license(
            &mut store,
            &IssueLicenseRequest {
                product: "supercopy".into(),
                email: "user@example.com".into(),
                tier: None,
                max_devices: None,
                expires_at: None,
                grace_days: None,
                note: None,
            },
            "pepper",
            101,
        )
        .unwrap();

        let revoked = revoke_license(
            &mut store,
            &RevokeRequest {
                product: "supercopy".into(),
                license_uuid: issued.license_uuid.clone(),
                reason: Some("chargeback".into()),
            },
            102,
        )
        .unwrap();
        assert_eq!(revoked.revoked_at, 102);
        assert_eq!(revoked.reason, "chargeback");
        // Revoking twice does not move the timestamp.
        let again = revoke_license(
            &mut store,
            &RevokeRequest {
                product: "supercopy".into(),
                license_uuid: issued.license_uuid.clone(),
                reason: None,
            },
            103,
        )
        .unwrap();
        assert_eq!(again.revoked_at, 102);

        let rotated = rotate_key(
            &mut store,
            &keystore,
            &mut signers,
            &RotateKeyRequest {
                product: "supercopy".into(),
                grace_days: Some(30),
            },
            104,
        )
        .unwrap();
        assert_eq!(rotated.keys.len(), 2);
        let old = rotated.keys.iter().find(|k| k.valid_until != 0).unwrap();
        assert_eq!(old.valid_until, 104 + 30 * 86_400);
        assert_ne!(rotated.key_id, old.key_id);

        let erased = erase_license(
            &mut store,
            &EraseRequest {
                product: "supercopy".into(),
                license_uuid: issued.license_uuid.clone(),
            },
        )
        .unwrap();
        assert_eq!(erased.erased_activations, 0);
        assert!(store.license(&issued.license_uuid).is_none());
    }

    #[test]
    fn release_validation_rejects_unsafe_manifests() {
        let (_temp, mut store, keystore, mut signers) = setup();
        create_product(
            &mut store,
            &keystore,
            &mut signers,
            &CreateProductRequest {
                product: "supercopy".into(),
                ..Default::default()
            },
            100,
        )
        .unwrap();
        let good = PublishReleaseRequest {
            product: "supercopy".into(),
            version: "1.0.8".into(),
            channel: "stable".into(),
            url: "https://cdn.example.com/supercopy-1.0.8.exe".into(),
            sha256: "a".repeat(64),
            size: 1024,
            min_version: Some("1.0.0".into()),
            notes_url: Some("https://example.com/notes".into()),
            yanked: false,
        };
        publish_release(&mut store, &good, 200).unwrap();

        for bad in [
            PublishReleaseRequest {
                url: "http://cdn.example.com/a.exe".into(),
                ..good.clone()
            },
            PublishReleaseRequest {
                sha256: "xyz".into(),
                ..good.clone()
            },
            PublishReleaseRequest {
                version: "latest".into(),
                ..good.clone()
            },
            PublishReleaseRequest {
                channel: "nightly".into(),
                ..good.clone()
            },
            PublishReleaseRequest {
                size: 0,
                ..good.clone()
            },
        ] {
            assert!(publish_release(&mut store, &bad, 200).is_err());
        }
    }
}
