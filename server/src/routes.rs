//! HTTP routing and request/response mapping. All business rules live in
//! `activate`, `admin`, `update` and `store`; this module only validates the
//! wire shape and translates outcomes to status codes.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::activate::{
    self, ActivateRequest, CallContext, DeactivateOutcome, DeactivateRequest, Outcome,
    RefreshRequest, Refusal, RefusalReason,
};
use crate::admin::{
    self, AdminError, CreateProductRequest, EraseRequest, IssueLicenseRequest,
    PublishReleaseRequest, ReseatRequest, RevokeRequest, RotateKeyRequest,
};
use crate::audit::LogFields;
use crate::http::{error_response, Request, Response};
use crate::update::{self, Channel, UpdateOutcome, UpdateQuery};
use crate::util::{self, now_ts};
use crate::{AppState, VERSION};

pub fn handle(state: &Arc<AppState>, request: &Request) -> (Response, LogFields) {
    let mut fields = LogFields::new();
    let response = route(state, request, &mut fields);
    (response, fields)
}

fn route(state: &Arc<AppState>, request: &Request, fields: &mut LogFields) -> Response {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") | ("GET", "/admin") => Response::html(200, include_str!("web_ui.html")),
        ("GET", "/healthz") => healthz(state),
        ("POST", "/v1/activate") => activate_route(state, request, fields),
        ("POST", "/v1/refresh") => refresh_route(state, request, fields),
        ("POST", "/v1/deactivate") => deactivate_route(state, request, fields),
        ("GET", "/v1/update/check") => update_route(state, request, fields),
        (_, path) if path.starts_with("/v1/admin/") => admin_route(state, request),
        _ => error_response(404, "not_found", "unknown route"),
    }
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

fn parse_object(request: &Request) -> Result<Value, String> {
    let value = request.json()?;
    if !value.is_object() {
        return Err("request body must be a JSON object".to_string());
    }
    Ok(value)
}

fn field_string(body: &Value, name: &str) -> Result<String, String> {
    match body.get(name) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(format!("field '{}' must be a string", name)),
        None => Err(format!("field '{}' is required", name)),
    }
}

fn field_opt_string(body: &Value, name: &str) -> Result<Option<String>, String> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("field '{}' must be a string", name)),
    }
}

fn field_opt_u32(body: &Value, name: &str) -> Result<Option<u32>, String> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("field '{}' must be a non-negative integer", name)),
        Some(_) => Err(format!("field '{}' must be a number", name)),
    }
}

fn field_opt_i64(body: &Value, name: &str) -> Result<Option<i64>, String> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("field '{}' must be an integer", name)),
        Some(_) => Err(format!("field '{}' must be a number", name)),
    }
}

fn field_u64(body: &Value, name: &str) -> Result<u64, String> {
    match body.get(name) {
        None | Some(Value::Null) => Err(format!("field '{}' is required", name)),
        Some(Value::Number(number)) => number
            .as_u64()
            .ok_or_else(|| format!("field '{}' must be a non-negative integer", name)),
        Some(_) => Err(format!("field '{}' must be a number", name)),
    }
}

fn field_opt_bool(body: &Value, name: &str) -> Result<Option<bool>, String> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("field '{}' must be a boolean", name)),
    }
}

fn json_value<T: serde::Serialize>(value: T) -> Response {
    match serde_json::to_value(value) {
        Ok(value) => Response::json(200, value),
        Err(_) => error_response(500, "server_error", "could not serialise the response"),
    }
}

// ---------------------------------------------------------------------------
// Public endpoints
// ---------------------------------------------------------------------------

fn refusal_response(refusal: Refusal) -> Response {
    let status = match refusal.reason {
        RefusalReason::BadRequest => 400,
        RefusalReason::RateLimited => 429,
        _ => 200,
    };
    Response::json(
        status,
        json!({
            "valid": false,
            "reason": refusal.reason.as_str(),
            "message": refusal.message,
        }),
    )
}

fn rate_limited_response(retry_after: u64) -> Response {
    Response::json(
        429,
        json!({
            "valid": false,
            "reason": RefusalReason::RateLimited.as_str(),
            "message": RefusalReason::RateLimited.default_message(),
            "retry_after": retry_after,
        }),
    )
    .with_header("Retry-After", retry_after.to_string())
}

/// Rate-limit key for activate/refresh: the email hash when present, otherwise
/// the hash of the presented licence key, otherwise only the IP bucket.
fn limit_key(state: &AppState, body: &Value) -> Option<String> {
    if let Some(email) = body.get("email").and_then(Value::as_str) {
        let email = email.trim();
        if !email.is_empty() {
            return Some(util::hash_email(&state.cfg.email_pepper, email));
        }
    }
    if let Some(key) = body.get("license_key").and_then(Value::as_str) {
        if let Some(hash) = admin::hash_license_key(key) {
            return Some(hash);
        }
    }
    if let Some(uuid) = body.get("license_uuid").and_then(Value::as_str) {
        if !uuid.is_empty() {
            // Refresh is looked up by licence, so the email bucket follows the
            // licence's stored email hash.
            let store = state.lock_store();
            return store.license(uuid).map(|license| license.email_hash);
        }
    }
    None
}

fn check_rate_limit(
    state: &AppState,
    request: &Request,
    body: Option<&Value>,
) -> Result<(), Response> {
    let ip = request.client_ip(state.cfg.trust_proxy);
    let email_hash = body.and_then(|body| limit_key(state, body));
    let mut limiter = state.lock_limiter();
    match limiter.check(&ip, email_hash.as_deref()) {
        Ok(()) => Ok(()),
        Err(retry_after) => Err(rate_limited_response(retry_after)),
    }
}

fn activate_route(state: &Arc<AppState>, request: &Request, fields: &mut LogFields) -> Response {
    let parsed = serde_json::from_slice::<Value>(&request.body);
    let body_option = parsed.as_ref().ok();
    if let Err(response) = check_rate_limit(state, request, body_option) {
        fields.reason = "rate_limited".to_string();
        return response;
    }
    let body = match parsed {
        Ok(body) => body,
        Err(e) => {
            fields.reason = "bad_request".to_string();
            return refusal_response(Refusal::bad_request(format!(
                "request body is not valid JSON: {}",
                e
            )));
        }
    };
    if !body.is_object() {
        fields.reason = "bad_request".to_string();
        return refusal_response(Refusal::bad_request(
            "request body must be a JSON object".to_string(),
        ));
    }

    let parsed_fields = (|| -> Result<ActivateRequest, String> {
        Ok(ActivateRequest {
            product: field_string(&body, "product")?,
            email: field_opt_string(&body, "email")?,
            license_key: field_opt_string(&body, "license_key")?,
            device_uuid: field_string(&body, "device_uuid")?,
            machine_id: field_string(&body, "machine_id")?,
            nonce: field_string(&body, "nonce")?,
            app_version: field_opt_string(&body, "app_version")?.unwrap_or_default(),
            os: field_opt_string(&body, "os")?.unwrap_or_default(),
        })
    })();
    let activate_request = match parsed_fields {
        Ok(request) => request,
        Err(error) => {
            fields.reason = "bad_request".to_string();
            return refusal_response(Refusal::bad_request(error));
        }
    };

    let ip = request.client_ip(state.cfg.trust_proxy);
    let now = now_ts();
    let ctx = CallContext {
        now,
        pepper: &state.cfg.email_pepper,
        ip: &ip,
    };

    let mut store = state.lock_store();
    let signers = state.lock_signers();
    let outcome = activate::activate(&mut store, &signers, &ctx, &activate_request);
    drop(signers);
    drop(store);

    match outcome {
        Outcome::Signed(signed) => {
            fields.email_hash = signed.email_hash.clone();
            fields.license_uuid = signed.blob.license_uuid.clone();
            match serde_json::to_value(&signed.blob) {
                Ok(value) => Response::json(200, value),
                Err(_) => error_response(500, "server_error", "could not serialise licence blob"),
            }
        }
        Outcome::Refused(refusal) => {
            fields.reason = refusal.reason.as_str().to_string();
            refusal_response(refusal)
        }
        Outcome::UnknownProduct(product) => {
            fields.reason = "product_mismatch".to_string();
            Response::json(
                404,
                json!({
                    "valid": false,
                    "reason": RefusalReason::ProductMismatch.as_str(),
                    "message": format!(
                        "Unknown product '{}'. This app build is configured for a product the server does not know.",
                        product
                    ),
                }),
            )
        }
        Outcome::Fault(detail) => {
            state.log.error(&format!("activate failed: {}", detail));
            fields.reason = "server_error".to_string();
            Response::json(
                500,
                json!({
                    "valid": false,
                    "reason": RefusalReason::ServerError.as_str(),
                    "message": RefusalReason::ServerError.default_message(),
                }),
            )
        }
    }
}

fn refresh_route(state: &Arc<AppState>, request: &Request, fields: &mut LogFields) -> Response {
    let parsed = serde_json::from_slice::<Value>(&request.body);
    let body_option = parsed.as_ref().ok();
    if let Err(response) = check_rate_limit(state, request, body_option) {
        fields.reason = "rate_limited".to_string();
        return response;
    }
    let body = match parsed {
        Ok(body) => body,
        Err(e) => {
            fields.reason = "bad_request".to_string();
            return refusal_response(Refusal::bad_request(format!(
                "request body is not valid JSON: {}",
                e
            )));
        }
    };
    if !body.is_object() {
        fields.reason = "bad_request".to_string();
        return refusal_response(Refusal::bad_request(
            "request body must be a JSON object".to_string(),
        ));
    }
    let parsed_fields = (|| -> Result<RefreshRequest, String> {
        Ok(RefreshRequest {
            product: field_string(&body, "product")?,
            license_uuid: field_string(&body, "license_uuid")?,
            device_uuid: field_string(&body, "device_uuid")?,
            machine_id: field_string(&body, "machine_id")?,
            nonce: field_string(&body, "nonce")?,
            app_version: field_opt_string(&body, "app_version")?.unwrap_or_default(),
        })
    })();
    let refresh_request = match parsed_fields {
        Ok(request) => request,
        Err(error) => {
            fields.reason = "bad_request".to_string();
            return refusal_response(Refusal::bad_request(error));
        }
    };
    fields.license_uuid = refresh_request.license_uuid.clone();

    let ip = request.client_ip(state.cfg.trust_proxy);
    let now = now_ts();
    let ctx = CallContext {
        now,
        pepper: &state.cfg.email_pepper,
        ip: &ip,
    };
    let mut store = state.lock_store();
    let signers = state.lock_signers();
    let outcome = activate::refresh(&mut store, &signers, &ctx, &refresh_request);
    drop(signers);
    drop(store);

    match outcome {
        Outcome::Signed(signed) => {
            fields.email_hash = signed.email_hash.clone();
            fields.license_uuid = signed.blob.license_uuid.clone();
            match serde_json::to_value(&signed.blob) {
                Ok(value) => Response::json(200, value),
                Err(_) => error_response(500, "server_error", "could not serialise licence blob"),
            }
        }
        Outcome::Refused(refusal) => {
            fields.reason = refusal.reason.as_str().to_string();
            refusal_response(refusal)
        }
        Outcome::UnknownProduct(product) => {
            fields.reason = "product_mismatch".to_string();
            Response::json(
                404,
                json!({
                    "valid": false,
                    "reason": RefusalReason::ProductMismatch.as_str(),
                    "message": format!("Unknown product '{}'.", product),
                }),
            )
        }
        Outcome::Fault(detail) => {
            state.log.error(&format!("refresh failed: {}", detail));
            fields.reason = "server_error".to_string();
            Response::json(
                500,
                json!({
                    "valid": false,
                    "reason": RefusalReason::ServerError.as_str(),
                    "message": RefusalReason::ServerError.default_message(),
                }),
            )
        }
    }
}

fn deactivate_route(state: &Arc<AppState>, request: &Request, fields: &mut LogFields) -> Response {
    let body = match parse_object(request) {
        Ok(body) => body,
        Err(error) => {
            fields.reason = "bad_request".to_string();
            return Response::json(
                400,
                json!({"ok": false, "error": "bad_request", "message": error}),
            );
        }
    };
    let parsed_fields = (|| -> Result<(String, String, String, String), String> {
        Ok((
            field_string(&body, "product")?,
            field_string(&body, "license_uuid")?,
            field_string(&body, "device_uuid")?,
            field_opt_string(&body, "machine_id")?.unwrap_or_default(),
        ))
    })();
    let (product, license_uuid, device_uuid, machine_id) = match parsed_fields {
        Ok(fields) => fields,
        Err(error) => {
            fields.reason = "bad_request".to_string();
            return Response::json(
                400,
                json!({"ok": false, "error": "bad_request", "message": error}),
            );
        }
    };
    fields.license_uuid = license_uuid.clone();

    let deactivate_request = DeactivateRequest {
        product,
        license_uuid,
        device_uuid,
        machine_id,
    };
    let ip = request.client_ip(state.cfg.trust_proxy);
    let ctx = CallContext {
        now: now_ts(),
        pepper: &state.cfg.email_pepper,
        ip: &ip,
    };
    let mut store = state.lock_store();
    let outcome = activate::deactivate(&mut store, &ctx, &deactivate_request);
    drop(store);

    match outcome {
        DeactivateOutcome::Done { released } => {
            Response::json(200, json!({"ok": true, "released": released}))
        }
        DeactivateOutcome::Refused(refusal) => {
            fields.reason = refusal.reason.as_str().to_string();
            Response::json(
                400,
                json!({"ok": false, "error": refusal.reason.as_str(), "message": refusal.message}),
            )
        }
        DeactivateOutcome::UnknownProduct(product) => {
            fields.reason = "product_mismatch".to_string();
            Response::json(
                404,
                json!({
                    "ok": false,
                    "error": "product_mismatch",
                    "message": format!("Unknown product '{}'.", product),
                }),
            )
        }
        DeactivateOutcome::Fault(detail) => {
            state.log.error(&format!("deactivate failed: {}", detail));
            fields.reason = "server_error".to_string();
            Response::json(
                500,
                json!({"ok": false, "error": "server_error", "message": "The seat could not be released; retry later."}),
            )
        }
    }
}

fn update_route(state: &Arc<AppState>, request: &Request, fields: &mut LogFields) -> Response {
    let required = |name: &str| {
        request
            .query_param(name)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (Some(product), Some(license_uuid), Some(device_uuid), Some(version)) = (
        required("product"),
        required("license_uuid"),
        required("device_uuid"),
        required("version"),
    ) else {
        fields.reason = "bad_request".to_string();
        return Response::json(
            400,
            json!({
                "entitled": false,
                "reason": "bad_request",
                "message": "product, license_uuid, device_uuid and version are required query parameters",
            }),
        );
    };
    let channel_text = required("channel").unwrap_or_else(|| "stable".to_string());
    let Some(channel) = Channel::parse(&channel_text) else {
        fields.reason = "bad_request".to_string();
        return Response::json(
            400,
            json!({
                "entitled": false,
                "reason": "bad_request",
                "message": "channel must be 'stable' or 'beta'",
            }),
        );
    };
    let machine_id = required("machine_id").unwrap_or_default();
    fields.license_uuid = license_uuid.clone();
    let query = UpdateQuery {
        product,
        license_uuid,
        device_uuid,
        machine_id,
        version,
        channel,
    };
    let store = state.lock_store();
    let outcome = update::check_update(&store, now_ts(), &query);
    drop(store);

    match outcome {
        UpdateOutcome::Entitled(offer) => Response::json(
            200,
            json!({
                "entitled": true,
                "update_available": offer.update_available,
                "version": offer.version,
                "url": offer.url,
                "sha256": offer.sha256,
                "size": offer.size,
                "notes_url": offer.notes_url,
                "min_version": offer.min_version,
            }),
        ),
        UpdateOutcome::NotEntitled(reason) => {
            fields.reason = reason.to_string();
            // No URL anywhere in this response, by construction.
            Response::json(200, json!({"entitled": false, "reason": reason}))
        }
        UpdateOutcome::UnknownProduct(product) => {
            fields.reason = "product_mismatch".to_string();
            Response::json(
                404,
                json!({
                    "entitled": false,
                    "reason": "product_mismatch",
                    "message": format!("Unknown product '{}'.", product),
                }),
            )
        }
        UpdateOutcome::BadRequest(message) => {
            fields.reason = "bad_request".to_string();
            Response::json(
                400,
                json!({"entitled": false, "reason": "bad_request", "message": message}),
            )
        }
        UpdateOutcome::Fault(detail) => {
            state.log.error(&format!("update check failed: {}", detail));
            fields.reason = "server_error".to_string();
            Response::json(
                500,
                json!({"entitled": false, "reason": "server_error", "message": "Update check failed; retry later."}),
            )
        }
    }
}

fn healthz(state: &Arc<AppState>) -> Response {
    let store = state.lock_store();
    let signers = state.lock_signers();
    let mut missing = Vec::new();
    let mut active_products = 0usize;
    for product in store.products() {
        if product.retired_at != 0 {
            continue;
        }
        active_products += 1;
        if signers.get(&product.product_id).is_none() {
            missing.push(product.product_id.clone());
        }
    }
    let counts = store.counts();
    if !missing.is_empty() {
        // A server that runs but cannot sign is worse than one that is down.
        return Response::json(
            503,
            json!({
                "status": "degraded",
                "reason": "signing_key_missing",
                "products_missing_keys": missing,
                "version": VERSION,
            }),
        );
    }
    Response::json(
        200,
        json!({
            "status": "ok",
            "version": VERSION,
            "products": active_products,
            "licenses": counts.licenses,
            "active_seats": counts.activations_active,
            "releases": counts.releases,
            "signing_keys": signers.len(),
            "uptime_secs": now_ts().saturating_sub(state.started_at),
        }),
    )
}

// ---------------------------------------------------------------------------
// Admin endpoints
// ---------------------------------------------------------------------------

fn check_admin_auth(state: &AppState, request: &Request) -> Result<(), Response> {
    if !state.cfg.admin_ip_allowlist.is_empty()
        && !state.cfg.admin_ip_allowlist.contains(&request.peer.ip())
    {
        return Err(Response::json(
            403,
            json!({
                "error": "forbidden",
                "message": "the admin API is not reachable from this address",
            }),
        ));
    }
    let header = request.header("authorization").unwrap_or_default();
    let token = header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("bearer "))
        .unwrap_or_default();
    if !util::constant_time_eq(token.as_bytes(), state.cfg.admin_token.as_bytes()) {
        return Err(Response::json(
            401,
            json!({
                "error": "unauthorized",
                "message": "missing or invalid admin bearer token",
            }),
        )
        .with_header("WWW-Authenticate", "Bearer"));
    }
    Ok(())
}

fn admin_error(state: &AppState, error: AdminError) -> Response {
    let status = match error {
        AdminError::BadRequest(_) | AdminError::Conflict(_) => 400,
        AdminError::NotFound(_) => 404,
        AdminError::Fault(_) => 500,
    };
    if matches!(error, AdminError::Fault(_)) {
        state
            .log
            .error(&format!("admin fault: {}", error.message()));
    }
    Response::json(
        status,
        json!({"error": error.code(), "message": error.message()}),
    )
}

fn admin_route(state: &Arc<AppState>, request: &Request) -> Response {
    if let Err(response) = check_admin_auth(state, request) {
        return response;
    }
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/v1/admin/dashboard") => {
            let counts = state.lock_store().counts();
            let users = state.lock_user_db().user_count();
            Response::json(
                200,
                json!({
                    "products": counts.products,
                    "licenses": counts.licenses,
                    "activations_active": counts.activations_active,
                    "releases": counts.releases,
                    "users": users,
                    "tls_enabled": state.cfg.tls_cert_path.is_some() && state.cfg.tls_key_path.is_some(),
                }),
            )
        }
        ("GET", "/v1/admin/users") => {
            let q = request.query_param("q");
            match state.lock_user_db().list_users(q) {
                Ok(users) => Response::json(200, json!({"users": users})),
                Err(e) => error_response(500, "db_error", &e),
            }
        }
        ("POST", "/v1/admin/users") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let email = match field_string(&body, "email") {
                Ok(v) => v,
                Err(e) => return error_response(400, "bad_request", &e),
            };
            let display_name = field_opt_string(&body, "display_name")
                .ok()
                .flatten()
                .unwrap_or_default();
            let notes = field_opt_string(&body, "notes")
                .ok()
                .flatten()
                .unwrap_or_default();
            match state
                .lock_user_db()
                .upsert_user(&email, &display_name, &notes, now_ts())
            {
                Ok(user) => Response::json(200, json!({"user": user})),
                Err(e) => error_response(400, "bad_request", &e),
            }
        }
        ("DELETE", path) if path.starts_with("/v1/admin/users/") => {
            let id = path.trim_start_matches("/v1/admin/users/");
            match state.lock_user_db().delete_user(id) {
                Ok(deleted) => Response::json(200, json!({"deleted": deleted})),
                Err(e) => error_response(500, "db_error", &e),
            }
        }
        ("GET", "/v1/admin/products") => {
            let store = state.lock_store();
            Response::json(200, json!({"products": admin::list_products(&store)}))
        }
        ("POST", "/v1/admin/products") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let create = CreateProductRequest {
                product: match field_string(&body, "product") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                display_name: match field_opt_string(&body, "display_name") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                max_devices: match field_opt_u32(&body, "max_devices") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                tier_default: match field_opt_string(&body, "tier_default") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                grace_days: match field_opt_u32(&body, "grace_days") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
            };
            let mut store = state.lock_store();
            let mut signers = state.lock_signers_mut();
            match admin::create_product(
                &mut store,
                &state.keystore,
                &mut signers,
                &create,
                now_ts(),
            ) {
                Ok(view) => json_value(view),
                Err(error) => admin_error(state, error),
            }
        }
        ("GET", "/v1/admin/keys") => {
            let product = request
                .query_param("product")
                .map(str::trim)
                .filter(|p| !p.is_empty());
            let email = request
                .query_param("email")
                .map(str::trim)
                .filter(|e| !e.is_empty());
            let store = state.lock_store();
            match admin::list_licenses(&store, product, email, &state.cfg.email_pepper) {
                Ok(keys) => Response::json(200, json!({"keys": keys})),
                Err(error) => admin_error(state, error),
            }
        }
        ("POST", "/v1/admin/keys") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let issue = IssueLicenseRequest {
                product: match field_string(&body, "product") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                email: match field_string(&body, "email") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                tier: match field_opt_string(&body, "tier") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                max_devices: match field_opt_u32(&body, "max_devices") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                expires_at: match field_opt_i64(&body, "expires_at") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                grace_days: match field_opt_u32(&body, "grace_days") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                note: match field_opt_string(&body, "note") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
            };
            let mut store = state.lock_store();
            match admin::issue_license(&mut store, &issue, &state.cfg.email_pepper, now_ts()) {
                Ok(issued) => {
                    let _ = state.lock_user_db().record_license_link(
                        &issued.license_uuid,
                        &issue.email,
                        &issued.product,
                        &issued.tier,
                        now_ts(),
                    );
                    json_value(issued)
                }
                Err(error) => admin_error(state, error),
            }
        }
        ("POST", "/v1/admin/keys/revoke") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let revoke = RevokeRequest {
                product: match field_string(&body, "product") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                license_uuid: match field_string(&body, "license_uuid") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                reason: match field_opt_string(&body, "reason") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
            };
            let mut store = state.lock_store();
            match admin::revoke_license(&mut store, &revoke, now_ts()) {
                Ok(view) => json_value(view),
                Err(error) => admin_error(state, error),
            }
        }
        ("POST", "/v1/admin/keys/reseat") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let reseat = ReseatRequest {
                product: match field_string(&body, "product") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                license_uuid: match field_string(&body, "license_uuid") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                device_uuid: match field_opt_string(&body, "device_uuid") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
            };
            let mut store = state.lock_store();
            match admin::reseat(&mut store, &reseat, now_ts()) {
                Ok(view) => json_value(view),
                Err(error) => admin_error(state, error),
            }
        }
        ("POST", "/v1/admin/keys/erase") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let erase = EraseRequest {
                product: match field_string(&body, "product") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                license_uuid: match field_string(&body, "license_uuid") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
            };
            let mut store = state.lock_store();
            match admin::erase_license(&mut store, &erase) {
                Ok(view) => json_value(view),
                Err(error) => admin_error(state, error),
            }
        }
        ("POST", "/v1/admin/products/rotate-key") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let rotate = RotateKeyRequest {
                product: match field_string(&body, "product") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                grace_days: match field_opt_u32(&body, "grace_days") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
            };
            let mut store = state.lock_store();
            let mut signers = state.lock_signers_mut();
            match admin::rotate_key(&mut store, &state.keystore, &mut signers, &rotate, now_ts()) {
                Ok(view) => json_value(view),
                Err(error) => admin_error(state, error),
            }
        }
        ("POST", "/v1/admin/releases") => {
            let body = match parse_object(request) {
                Ok(body) => body,
                Err(error) => return error_response(400, "bad_request", &error),
            };
            let publish = PublishReleaseRequest {
                product: match field_string(&body, "product") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                version: match field_string(&body, "version") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                channel: match field_string(&body, "channel") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                url: match field_string(&body, "url") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                sha256: match field_string(&body, "sha256") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                size: match field_u64(&body, "size") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                min_version: match field_opt_string(&body, "min_version") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                notes_url: match field_opt_string(&body, "notes_url") {
                    Ok(value) => value,
                    Err(error) => return error_response(400, "bad_request", &error),
                },
                yanked: match field_opt_bool(&body, "yanked") {
                    Ok(value) => value.unwrap_or(false),
                    Err(error) => return error_response(400, "bad_request", &error),
                },
            };
            let mut store = state.lock_store();
            match admin::publish_release(&mut store, &publish, now_ts()) {
                Ok(view) => json_value(view),
                Err(error) => admin_error(state, error),
            }
        }
        _ => error_response(404, "not_found", "unknown admin route"),
    }
}
