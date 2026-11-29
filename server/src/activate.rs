//! Activation, refresh and deactivation rules. No HTTP types live here, so the
//! whole policy is unit-testable.
//!
//! Rules implemented (from the contract):
//! * activation by email or by sellable key, resolved to one licence row;
//! * idempotent for a device that already holds a seat (same `device_uuid`, or
//!   the same `machine_id` after a reinstall) — no extra seat is consumed;
//! * a new machine consumes a seat up to `max_devices`, beyond that `seat_limit`;
//! * revoked and expired licences are refused before any seat work;
//! * every accepted response is signed with that product's current key.

use crate::keystore::Signers;
use crate::sign::{sign_claims, validate_field, LicenseBlob, LicenseClaims};
use crate::store::{Activation, License, Store};
use crate::util::{hash_email, normalize_license_key, sha256_hex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    NotFound,
    Revoked,
    Expired,
    SeatLimit,
    ProductMismatch,
    BadRequest,
    RateLimited,
    EmailUnverified,
    ServerError,
}

impl RefusalReason {
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalReason::NotFound => "not_found",
            RefusalReason::Revoked => "revoked",
            RefusalReason::Expired => "expired",
            RefusalReason::SeatLimit => "seat_limit",
            RefusalReason::ProductMismatch => "product_mismatch",
            RefusalReason::BadRequest => "bad_request",
            RefusalReason::RateLimited => "rate_limited",
            RefusalReason::EmailUnverified => "email_unverified",
            RefusalReason::ServerError => "server_error",
        }
    }

    pub fn default_message(self) -> &'static str {
        match self {
            RefusalReason::NotFound => {
                "No licence found for this email or key. Check the address or purchase a licence."
            }
            RefusalReason::Revoked => {
                "This licence has been revoked. Contact support with your order number."
            }
            RefusalReason::Expired => {
                "This licence has expired. Renew to keep using the paid features and updates."
            }
            RefusalReason::SeatLimit => {
                "All device seats for this licence are in use. Deactivate another PC, or contact \
                 support to move the licence to this PC."
            }
            RefusalReason::ProductMismatch => {
                "This licence belongs to a different product and cannot activate this app."
            }
            RefusalReason::BadRequest => "The request is malformed.",
            RefusalReason::RateLimited => "Too many attempts. Wait a moment and try again.",
            RefusalReason::EmailUnverified => {
                "Verify your email address before activating this device."
            }
            RefusalReason::ServerError => {
                "The licence server could not complete the request. Try again later."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub reason: RefusalReason,
    pub message: String,
}

impl Refusal {
    pub fn new(reason: RefusalReason) -> Refusal {
        Refusal {
            reason,
            message: reason.default_message().to_string(),
        }
    }

    pub fn with_message(reason: RefusalReason, message: impl Into<String>) -> Refusal {
        Refusal {
            reason,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Refusal {
        Refusal::with_message(RefusalReason::BadRequest, message)
    }
}

#[derive(Clone, Debug)]
pub struct ActivateRequest {
    pub product: String,
    pub email: Option<String>,
    pub license_key: Option<String>,
    pub device_uuid: String,
    pub machine_id: String,
    pub app_version: String,
    pub nonce: String,
    pub os: String,
}

#[derive(Clone, Debug)]
pub struct RefreshRequest {
    pub product: String,
    pub license_uuid: String,
    pub device_uuid: String,
    pub machine_id: String,
    pub nonce: String,
    pub app_version: String,
}

#[derive(Clone, Debug)]
pub struct DeactivateRequest {
    pub product: String,
    pub license_uuid: String,
    pub device_uuid: String,
    pub machine_id: String,
}

#[derive(Clone, Debug)]
pub struct CallContext<'a> {
    pub now: i64,
    pub pepper: &'a str,
    pub ip: &'a str,
}

pub struct SignedLicense {
    pub blob: LicenseBlob,
    pub email_hash: String,
}

pub enum Outcome {
    Signed(Box<SignedLicense>),
    Refused(Refusal),
    /// Unknown product id: the app build is misconfigured, so this maps to 404.
    UnknownProduct(String),
    Fault(String),
}

pub enum DeactivateOutcome {
    Done { released: bool },
    Refused(Refusal),
    UnknownProduct(String),
    Fault(String),
}

fn validate_device_fields(device_uuid: &str, machine_id: &str, nonce: &str) -> Result<(), Refusal> {
    for (name, value) in [
        ("device_uuid", device_uuid),
        ("machine_id", machine_id),
        ("nonce", nonce),
    ] {
        validate_field(name, value).map_err(|e| Refusal::bad_request(e.to_string()))?;
    }
    Ok(())
}

fn validate_product_field(product: &str) -> Result<(), Refusal> {
    validate_field("product", product).map_err(|e| Refusal::bad_request(e.to_string()))?;
    if !crate::util::valid_product_id(product) {
        return Err(Refusal::bad_request(
            "field 'product' must be lowercase letters, digits, '.', '_' or '-'",
        ));
    }
    Ok(())
}

fn validate_email(email: &str) -> Result<(), Refusal> {
    if !crate::util::valid_email(email) {
        return Err(Refusal::bad_request(
            "field 'email' is not a usable email address",
        ));
    }
    Ok(())
}

/// Pick the licence row to use when activation is by email. Prefers a licence
/// that already has a seat for this device, then one with a free seat, then the
/// newest usable one; falls back to revoked/expired rows so the refusal reason
/// is accurate instead of a misleading `not_found`.
fn choose_license(
    store: &Store,
    mut candidates: Vec<License>,
    device_uuid: &str,
    machine_id: &str,
    now: i64,
) -> Option<License> {
    candidates.sort_by_key(|l| std::cmp::Reverse(l.created_at));
    let usable: Vec<License> = candidates
        .iter()
        .filter(|l| !l.is_revoked() && !l.is_expired(now))
        .cloned()
        .collect();
    if !usable.is_empty() {
        if let Some(owned) = usable.iter().find(|l| {
            store
                .active_activation(&l.license_uuid, device_uuid, machine_id)
                .is_some()
        }) {
            return Some(owned.clone());
        }
        if let Some(free) = usable
            .iter()
            .find(|l| store.active_seat_count(&l.license_uuid) < l.max_devices as usize)
        {
            return Some(free.clone());
        }
        return usable.first().cloned();
    }
    if let Some(expired) = candidates.iter().find(|l| !l.is_revoked()) {
        return Some(expired.clone());
    }
    candidates.first().cloned()
}

#[allow(clippy::too_many_arguments)]
fn sign_outcome(
    store: &mut Store,
    signers: &Signers,
    ctx: &CallContext<'_>,
    license: &License,
    device_uuid: &str,
    machine_id: &str,
    app_version: &str,
    os: &str,
    nonce: &str,
    ip_hash: String,
) -> Outcome {
    let Some(signer) = signers.get(&license.product_id) else {
        return Outcome::Fault(format!(
            "no signing key is loaded for product '{}'; check LICENSE_KEY_DIR",
            license.product_id
        ));
    };

    let existing = store.active_activation(&license.license_uuid, device_uuid, machine_id);
    let activation = match existing {
        Some(existing) => {
            let first_seen_at = existing.first_seen_at;
            if existing.device_uuid != device_uuid || existing.machine_id != machine_id {
                // The customer reinstalled or renamed the machine: move the seat
                // instead of consuming a second one.
                if let Err(e) =
                    store.release_activation(&license.license_uuid, &existing.device_uuid, ctx.now)
                {
                    return Outcome::Fault(format!("could not rebind seat: {}", e));
                }
            }
            Activation {
                license_uuid: license.license_uuid.clone(),
                device_uuid: device_uuid.to_string(),
                machine_id: machine_id.to_string(),
                app_version: app_version.to_string(),
                os: os.to_string(),
                first_seen_at,
                last_seen_at: ctx.now,
                released_at: 0,
                ip_hash,
            }
        }
        None => {
            if store.active_seat_count(&license.license_uuid) >= license.max_devices as usize {
                return Outcome::Refused(Refusal::new(RefusalReason::SeatLimit));
            }
            Activation {
                license_uuid: license.license_uuid.clone(),
                device_uuid: device_uuid.to_string(),
                machine_id: machine_id.to_string(),
                app_version: app_version.to_string(),
                os: os.to_string(),
                first_seen_at: ctx.now,
                last_seen_at: ctx.now,
                released_at: 0,
                ip_hash,
            }
        }
    };

    let claims = LicenseClaims {
        product: license.product_id.clone(),
        license_uuid: license.license_uuid.clone(),
        device_uuid: device_uuid.to_string(),
        machine_id: machine_id.to_string(),
        tier: license.tier.clone(),
        issued_at: ctx.now,
        expires_at: license.expires_at,
        grace_days: license.grace_days,
        nonce: nonce.to_string(),
    };

    let blob = match sign_claims(&claims, &signer.signing, &signer.key_id) {
        Ok(blob) => blob,
        Err(e) => return Outcome::Fault(format!("could not sign licence blob: {}", e)),
    };

    if let Err(e) = store.save_activation(activation) {
        return Outcome::Fault(format!("could not record activation: {}", e));
    }

    Outcome::Signed(Box::new(SignedLicense {
        blob,
        email_hash: license.email_hash.clone(),
    }))
}

pub fn activate(
    store: &mut Store,
    signers: &Signers,
    ctx: &CallContext<'_>,
    req: &ActivateRequest,
) -> Outcome {
    if let Err(refusal) = validate_product_field(&req.product) {
        return Outcome::Refused(refusal);
    }
    if let Err(refusal) = validate_device_fields(&req.device_uuid, &req.machine_id, &req.nonce) {
        return Outcome::Refused(refusal);
    }
    let app_version = req.app_version.trim();
    if app_version.len() > 64 || app_version.chars().any(|c| c.is_control()) {
        return Outcome::Refused(Refusal::bad_request("field 'app_version' is not usable"));
    }
    let os = req.os.trim();
    if os.len() > 128 || os.chars().any(|c| c.is_control()) {
        return Outcome::Refused(Refusal::bad_request("field 'os' is not usable"));
    }

    // Resolve the product first: an unknown product is a client bug (404).
    let Some(product) = store.product(&req.product) else {
        return Outcome::UnknownProduct(req.product.clone());
    };
    if product.retired_at != 0 {
        return Outcome::UnknownProduct(req.product.clone());
    }

    let email = req
        .email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());
    let license_key = req
        .license_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());

    if email.is_none() && license_key.is_none() {
        return Outcome::Refused(Refusal::bad_request(
            "either 'email' or 'license_key' is required",
        ));
    }

    let license = if let Some(key) = license_key {
        let Some(normalized) = normalize_license_key(key) else {
            return Outcome::Refused(Refusal::bad_request(
                "field 'license_key' is not a valid licence key",
            ));
        };
        let key_hash = sha256_hex(normalized.as_bytes());
        match store.license_for_key_hash(&req.product, &key_hash) {
            Some(license) => license,
            None => {
                // A key for another product is a mismatch, not "not found".
                let belongs_to_other = store
                    .licenses()
                    .iter()
                    .any(|l| !l.key_hash.is_empty() && l.key_hash == key_hash);
                if belongs_to_other {
                    return Outcome::Refused(Refusal::new(RefusalReason::ProductMismatch));
                }
                return Outcome::Refused(Refusal::new(RefusalReason::NotFound));
            }
        }
    } else {
        let email = email.unwrap_or_default();
        if let Err(refusal) = validate_email(email) {
            return Outcome::Refused(refusal);
        }
        let email_hash = hash_email(ctx.pepper, email);
        let candidates = store.licenses_for_email_hash(&req.product, &email_hash);
        if candidates.is_empty() {
            return Outcome::Refused(Refusal::new(RefusalReason::NotFound));
        }
        match choose_license(
            store,
            candidates,
            &req.device_uuid,
            &req.machine_id,
            ctx.now,
        ) {
            Some(license) => license,
            None => return Outcome::Refused(Refusal::new(RefusalReason::NotFound)),
        }
    };

    if license.product_id != req.product {
        return Outcome::Refused(Refusal::new(RefusalReason::ProductMismatch));
    }
    if license.is_revoked() {
        return Outcome::Refused(Refusal::with_message(
            RefusalReason::Revoked,
            if license.revoked_reason.is_empty() {
                RefusalReason::Revoked.default_message().to_string()
            } else {
                format!(
                    "This licence has been revoked ({}).",
                    license.revoked_reason
                )
            },
        ));
    }
    if license.is_expired(ctx.now) {
        return Outcome::Refused(Refusal::new(RefusalReason::Expired));
    }

    let ip_hash = sha256_hex(format!("{}:{}", ctx.ip, ctx.pepper).as_bytes());
    sign_outcome(
        store,
        signers,
        ctx,
        &license,
        &req.device_uuid,
        &req.machine_id,
        app_version,
        os,
        &req.nonce,
        ip_hash,
    )
}

pub fn refresh(
    store: &mut Store,
    signers: &Signers,
    ctx: &CallContext<'_>,
    req: &RefreshRequest,
) -> Outcome {
    if let Err(refusal) = validate_product_field(&req.product) {
        return Outcome::Refused(refusal);
    }
    if let Err(refusal) = validate_device_fields(&req.device_uuid, &req.machine_id, &req.nonce) {
        return Outcome::Refused(refusal);
    }
    if let Err(refusal) = validate_field("license_uuid", &req.license_uuid)
        .map_err(|e| Refusal::bad_request(e.to_string()))
    {
        return Outcome::Refused(refusal);
    }

    let Some(product) = store.product(&req.product) else {
        return Outcome::UnknownProduct(req.product.clone());
    };
    if product.retired_at != 0 {
        return Outcome::UnknownProduct(req.product.clone());
    }

    let Some(license) = store.license(&req.license_uuid) else {
        return Outcome::Refused(Refusal::new(RefusalReason::NotFound));
    };
    if license.product_id != req.product {
        return Outcome::Refused(Refusal::new(RefusalReason::ProductMismatch));
    }
    if license.is_revoked() {
        return Outcome::Refused(Refusal::new(RefusalReason::Revoked));
    }
    if license.is_expired(ctx.now) {
        return Outcome::Refused(Refusal::new(RefusalReason::Expired));
    }

    let ip_hash = sha256_hex(format!("{}:{}", ctx.ip, ctx.pepper).as_bytes());
    sign_outcome(
        store,
        signers,
        ctx,
        &license,
        &req.device_uuid,
        &req.machine_id,
        &req.app_version,
        "",
        &req.nonce,
        ip_hash,
    )
}

pub fn deactivate(
    store: &mut Store,
    ctx: &CallContext<'_>,
    req: &DeactivateRequest,
) -> DeactivateOutcome {
    if let Err(refusal) = validate_product_field(&req.product) {
        return DeactivateOutcome::Refused(refusal);
    }
    if let Err(e) = validate_field("device_uuid", &req.device_uuid) {
        return DeactivateOutcome::Refused(Refusal::bad_request(e.to_string()));
    }
    if let Err(e) = validate_field("license_uuid", &req.license_uuid) {
        return DeactivateOutcome::Refused(Refusal::bad_request(e.to_string()));
    }
    if !req.machine_id.is_empty() {
        if let Err(e) = validate_field("machine_id", &req.machine_id) {
            return DeactivateOutcome::Refused(Refusal::bad_request(e.to_string()));
        }
    }
    if store.product(&req.product).is_none() {
        return DeactivateOutcome::UnknownProduct(req.product.clone());
    }
    let Some(license) = store.license(&req.license_uuid) else {
        // Safe to call twice (and for an unknown id): nothing to release.
        return DeactivateOutcome::Done { released: false };
    };
    if license.product_id != req.product {
        return DeactivateOutcome::Done { released: false };
    }
    let Some(activation) =
        store.active_activation(&license.license_uuid, &req.device_uuid, &req.machine_id)
    else {
        return DeactivateOutcome::Done { released: false };
    };
    match store.release_activation(&license.license_uuid, &activation.device_uuid, ctx.now) {
        Ok(released) => DeactivateOutcome::Done { released },
        Err(e) => DeactivateOutcome::Fault(format!("could not release seat: {}", e)),
    }
}
