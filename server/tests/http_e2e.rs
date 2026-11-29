//! End-to-end HTTP tests: a real `TcpListener` on port 0, real request bytes
//! through a client socket, and full admin -> activate -> refresh -> update
//! flows. No external network is used.

use serde_json::{json, Value};
use supercopy_license::client_verify::{verify_blob_json, VerifyContext};
use supercopy_license::sign;
use supercopy_license::testing::{nonce, TempDir, TestServer};
use supercopy_license::util::now_ts;

const PRODUCT: &str = "supercopy";

fn product_with_license(tag: &str, max_devices: u32) -> (TestServer, Value) {
    let server = TestServer::boot(tag);
    let created = server.create_product(PRODUCT, max_devices);
    assert!(created["public_key"].as_str().unwrap().len() > 40);
    assert!(created["public_key_pem"]
        .as_str()
        .unwrap()
        .contains("BEGIN PUBLIC KEY"));
    let issued = server.issue_license(PRODUCT, "user@example.com", None, None);
    (server, issued)
}

fn license_uuid(issued: &Value) -> String {
    issued["license_uuid"].as_str().unwrap().to_string()
}

fn deactivate(server: &TestServer, uuid: &str, device: &str, machine: &str) -> Value {
    let response = server.post_json(
        "/v1/deactivate",
        json!({
            "product": PRODUCT,
            "license_uuid": uuid,
            "device_uuid": device,
            "machine_id": machine,
        }),
    );
    assert_eq!(response.status, 200, "deactivate: {}", response.text());
    response.json()
}

#[test]
fn healthz_unknown_route_and_transport_errors() {
    let server = TestServer::boot("e2e-transport");

    let health = server.get("/healthz");
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["status"], "ok");
    assert_eq!(health.json()["products"], 0);
    assert_eq!(health.json()["signing_keys"], 0);

    let unknown = server.get("/not-a-route");
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.json()["error"], "not_found");

    // Admin auth: missing and wrong bearer token both 401 with the challenge.
    let missing = server.post_json("/v1/admin/products", json!({"product": "x"}));
    assert_eq!(missing.status, 401);
    assert_eq!(missing.header("WWW-Authenticate"), Some("Bearer"));
    let wrong = server.request(
        "POST",
        "/v1/admin/products",
        Some(b"{}"),
        &[("Authorization", "Bearer not-the-token")],
    );
    assert_eq!(wrong.status, 401);

    // Malformed JSON on an API endpoint is a 400 bad_request.
    let malformed = server.request("POST", "/v1/activate", Some(b"{not json"), &[]);
    assert_eq!(malformed.status, 400);
    assert_eq!(malformed.json()["valid"], false);
    assert_eq!(malformed.json()["reason"], "bad_request");

    // Oversized body is refused before it is read (413, connection closed).
    let raw = format!(
        "POST /v1/activate HTTP/1.1\r\nHost: license.test\r\nContent-Length: {}\r\n\r\n",
        2 * 1024 * 1024
    );
    let oversized = server.request_raw(raw.as_bytes());
    assert_eq!(oversized.status, 413);
    assert_eq!(oversized.json()["error"], "payload_too_large");

    // A pipe in a signed field is rejected by the contract as bad_request.
    server.create_product(PRODUCT, 1);
    server.issue_license(PRODUCT, "user@example.com", None, None);
    let injected = server.post_json(
        "/v1/activate",
        json!({
            "product": PRODUCT,
            "email": "user@example.com",
            "device_uuid": "dev-1",
            "machine_id": "A|B",
            "nonce": nonce(),
        }),
    );
    assert_eq!(injected.status, 400);
    assert_eq!(injected.json()["reason"], "bad_request");
}

#[test]
fn activate_is_signed_verified_and_idempotent() {
    let (server, issued) = product_with_license("e2e-activate", 1);
    let uuid = license_uuid(&issued);
    let nonce_value = nonce();

    let first = server.activate(
        PRODUCT,
        "user@example.com",
        "dev-1",
        "MACHINE-1",
        &nonce_value,
    );
    assert_eq!(first.status, 200, "{}", first.text());
    let body = first.json();
    assert_eq!(body["valid"], true);
    assert_eq!(body["schema"], 1);
    assert_eq!(body["license_uuid"], uuid);
    assert_eq!(body["product"], PRODUCT);
    assert_eq!(body["device_uuid"], "dev-1");
    assert_eq!(body["machine_id"], "MACHINE-1");
    assert_eq!(body["tier"], "pro");
    assert_eq!(body["grace_days"], 14);
    assert_eq!(body["nonce"], nonce_value);
    assert_eq!(body["expires_at"], 0);

    // The app verifies with the public key compiled into it (fetched here from
    // the admin API only because this test is the publisher).
    let public_pem = server.public_key_pem(PRODUCT);
    let context = VerifyContext::new(PRODUCT, "dev-1", "MACHINE-1", &nonce_value, now_ts());
    verify_blob_json(&context, &public_pem, &body).expect("client verification");

    // Second activation for the same device: same licence, same seat.
    let second = server.activate(PRODUCT, "user@example.com", "dev-1", "MACHINE-1", &nonce());
    assert_eq!(second.status, 200);
    assert_eq!(second.json()["license_uuid"], uuid);
    assert_eq!(seats(&server, PRODUCT, &uuid), 1);

    // Reinstall: new device uuid on the same machine id still occupies one seat.
    let third = server.activate(
        PRODUCT,
        "user@example.com",
        "dev-1-reinstalled",
        "MACHINE-1",
        &nonce(),
    );
    assert_eq!(third.status, 200);
    assert_eq!(third.json()["license_uuid"], uuid);
    assert_eq!(third.json()["device_uuid"], "dev-1-reinstalled");
    assert_eq!(seats(&server, PRODUCT, &uuid), 1);
}

#[test]
fn seat_limit_then_deactivate_then_activate_again() {
    let (server, issued) = product_with_license("e2e-seats", 1);
    let uuid = license_uuid(&issued);

    let first = server.activate(PRODUCT, "user@example.com", "dev-1", "MACHINE-1", &nonce());
    assert_eq!(first.status, 200);
    assert_eq!(seats(&server, PRODUCT, &uuid), 1);

    let blocked = server.activate(PRODUCT, "user@example.com", "dev-2", "MACHINE-2", &nonce());
    assert_eq!(blocked.status, 200, "seat_limit is a normal 200 refusal");
    assert_eq!(blocked.json()["valid"], false);
    assert_eq!(blocked.json()["reason"], "seat_limit");
    assert_eq!(seats(&server, PRODUCT, &uuid), 1);

    // Releasing the seat lets the second machine in.
    let released = deactivate(&server, &uuid, "dev-1", "MACHINE-1");
    assert_eq!(released["ok"], true);
    assert_eq!(released["released"], true);
    assert_eq!(seats(&server, PRODUCT, &uuid), 0);

    // Calling deactivate twice is safe and reports no second release.
    let again = deactivate(&server, &uuid, "dev-1", "MACHINE-1");
    assert_eq!(again["ok"], true);
    assert_eq!(again["released"], false);

    let moved = server.activate(PRODUCT, "user@example.com", "dev-2", "MACHINE-2", &nonce());
    assert_eq!(moved.status, 200);
    assert_eq!(moved.json()["valid"], true);
    assert_eq!(seats(&server, PRODUCT, &uuid), 1);
}

#[test]
fn refusals_carry_specific_reasons() {
    let server = TestServer::boot("e2e-refusals");
    server.create_product(PRODUCT, 1);
    let expired = server.issue_license(PRODUCT, "expired@example.com", None, Some(now_ts() - 60));
    assert!(expired["expires_at"].as_i64().unwrap() < now_ts());

    // Unknown email: not_found (200, since it is a licence refusal, not a fault).
    let unknown = server.activate(PRODUCT, "nobody@example.com", "dev", "MACHINE", &nonce());
    assert_eq!(unknown.status, 200);
    assert_eq!(unknown.json()["valid"], false);
    assert_eq!(unknown.json()["reason"], "not_found");

    // Unknown product: 404, the app build is configured for something the
    // server does not host.
    let unknown_product = server.activate(
        "does-not-exist",
        "nobody@example.com",
        "dev",
        "MACHINE",
        &nonce(),
    );
    assert_eq!(unknown_product.status, 404);
    assert_eq!(unknown_product.json()["reason"], "product_mismatch");

    // Expired licence.
    let expired_attempt =
        server.activate(PRODUCT, "expired@example.com", "dev", "MACHINE", &nonce());
    assert_eq!(expired_attempt.status, 200);
    assert_eq!(expired_attempt.json()["valid"], false);
    assert_eq!(expired_attempt.json()["reason"], "expired");

    // Revoked licence, for activate and refresh.
    let revoked = server.issue_license(PRODUCT, "revoked@example.com", None, None);
    let uuid = license_uuid(&revoked);
    let revoke = server.admin_post(
        "/v1/admin/keys/revoke",
        json!({"product": PRODUCT, "license_uuid": uuid, "reason": "chargeback"}),
    );
    assert_eq!(revoke.status, 200, "{}", revoke.text());
    assert_eq!(revoke.json()["ok"], true);
    let revoked_attempt =
        server.activate(PRODUCT, "revoked@example.com", "dev", "MACHINE", &nonce());
    assert_eq!(revoked_attempt.status, 200);
    assert_eq!(revoked_attempt.json()["reason"], "revoked");
    assert!(revoked_attempt.json().get("signature").is_none());
    let revoked_refresh = server.refresh(PRODUCT, &uuid, "dev", "MACHINE", &nonce());
    assert_eq!(revoked_refresh.status, 200);
    assert_eq!(revoked_refresh.json()["valid"], false);
    assert_eq!(revoked_refresh.json()["reason"], "revoked");
}

#[test]
fn refresh_returns_a_fresh_signed_blob_and_refuses_unknown_licences() {
    let (server, issued) = product_with_license("e2e-refresh", 1);
    let uuid = license_uuid(&issued);

    let activated = server.activate(PRODUCT, "user@example.com", "dev-1", "MACHINE-1", &nonce());
    assert_eq!(activated.status, 200);

    let fresh_nonce = nonce();
    let refreshed = server.refresh(PRODUCT, &uuid, "dev-1", "MACHINE-1", &fresh_nonce);
    assert_eq!(refreshed.status, 200, "{}", refreshed.text());
    let body = refreshed.json();
    assert_eq!(body["valid"], true);
    assert_eq!(body["license_uuid"], uuid);
    assert_eq!(body["nonce"], fresh_nonce);
    let pem = server.public_key_pem(PRODUCT);
    verify_blob_json(
        &VerifyContext::new(PRODUCT, "dev-1", "MACHINE-1", &fresh_nonce, now_ts()),
        &pem,
        &body,
    )
    .expect("refreshed blob verifies");

    let missing = server.refresh(
        PRODUCT,
        "00000000-0000-4000-8000-000000000000",
        "dev-1",
        "MACHINE-1",
        &nonce(),
    );
    assert_eq!(missing.status, 200);
    assert_eq!(missing.json()["reason"], "not_found");
}

#[test]
fn update_entitlement_is_gated_and_never_leaks_a_url_when_refused() {
    let (server, issued) = product_with_license("e2e-update", 1);
    let uuid = license_uuid(&issued);
    let device = "dev-1";
    let machine = "MACHINE-1";
    let activated = server.activate(PRODUCT, "user@example.com", device, machine, &nonce());
    assert_eq!(activated.status, 200);

    // Entitled, but nothing published yet: no URL, no update.
    let nothing = server.update_check(PRODUCT, &uuid, device, machine, "1.0.7", "stable");
    assert_eq!(nothing.status, 200);
    assert_eq!(nothing.json()["entitled"], true);
    assert_eq!(nothing.json()["update_available"], false);

    let published = server.admin_post(
        "/v1/admin/releases",
        json!({
            "product": PRODUCT,
            "version": "1.0.8",
            "channel": "stable",
            "url": "https://cdn.example.com/supercopy-1.0.8.exe",
            "sha256": "b".repeat(64),
            "size": 1_504_256,
            "min_version": "1.0.0",
            "notes_url": "https://example.com/notes/1.0.8",
        }),
    );
    assert_eq!(published.status, 200, "{}", published.text());

    let entitled = server.update_check(PRODUCT, &uuid, device, machine, "1.0.7", "stable");
    assert_eq!(entitled.status, 200);
    let body = entitled.json();
    assert_eq!(body["entitled"], true);
    assert_eq!(body["update_available"], true);
    assert_eq!(body["version"], "1.0.8");
    assert_eq!(body["url"], "https://cdn.example.com/supercopy-1.0.8.exe");
    assert_eq!(body["sha256"], "b".repeat(64));
    assert_eq!(body["size"], 1_504_256_u64);
    assert_eq!(body["notes_url"], "https://example.com/notes/1.0.8");
    assert_eq!(body["min_version"], "1.0.0");

    // Already current: entitled, no download.
    let current = server.update_check(PRODUCT, &uuid, device, machine, "1.0.8", "stable");
    assert_eq!(current.status, 200);
    assert_eq!(current.json()["entitled"], true);
    assert_eq!(current.json()["update_available"], false);
    assert_eq!(current.json()["url"], "");

    // Unknown licence: 200, entitled false, and crucially no URL key at all.
    let unknown = server.update_check(
        PRODUCT,
        "00000000-0000-4000-8000-000000000000",
        device,
        machine,
        "1.0.7",
        "stable",
    );
    assert_eq!(unknown.status, 200);
    assert_eq!(unknown.json()["entitled"], false);
    assert_eq!(unknown.json()["reason"], "no_license");
    assert!(unknown.json().get("url").is_none());

    // Device that does not hold a seat: same non-leak.
    let other_device = server.update_check(PRODUCT, &uuid, "dev-other", "OTHER", "1.0.7", "stable");
    assert_eq!(other_device.status, 200);
    assert_eq!(other_device.json()["entitled"], false);
    assert_eq!(other_device.json()["reason"], "not_activated");
    assert!(other_device.json().get("url").is_none());

    // Revoked licence: no URL.
    server.admin_post(
        "/v1/admin/keys/revoke",
        json!({"product": PRODUCT, "license_uuid": uuid, "reason": "refund"}),
    );
    let revoked = server.update_check(PRODUCT, &uuid, device, machine, "1.0.7", "stable");
    assert_eq!(revoked.status, 200);
    assert_eq!(revoked.json()["entitled"], false);
    assert_eq!(revoked.json()["reason"], "revoked");
    assert!(revoked.json().get("url").is_none());

    // Unknown product is a 404.
    let unknown_product = server.update_check("nope", &uuid, device, machine, "1.0.7", "stable");
    assert_eq!(unknown_product.status, 404);
}

#[test]
fn rate_limit_returns_429_with_retry_after() {
    let server = TestServer::boot_with("e2e-rate", |cfg| {
        cfg.rate_ip_per_min = 2;
        cfg.rate_email_per_hour = 1000;
    });
    server.create_product(PRODUCT, 5);
    server.issue_license(PRODUCT, "user@example.com", None, None);

    // Two requests are allowed, the third within the same minute is refused.
    assert_eq!(
        server
            .activate(PRODUCT, "user@example.com", "dev-1", "M1", &nonce())
            .status,
        200
    );
    assert_eq!(
        server
            .activate(PRODUCT, "user@example.com", "dev-2", "M2", &nonce())
            .status,
        200
    );
    let limited = server.activate(PRODUCT, "user@example.com", "dev-3", "M3", &nonce());
    assert_eq!(limited.status, 429);
    assert_eq!(limited.json()["valid"], false);
    assert_eq!(limited.json()["reason"], "rate_limited");
    let retry_after: u64 = limited
        .header("Retry-After")
        .expect("Retry-After header")
        .parse()
        .expect("retry-after is seconds");
    assert!((1..=60).contains(&retry_after));
    // The two accepted activations consumed two seats; the rate-limited request
    // did not reach the licence logic at all.
    assert_eq!(seats(&server, PRODUCT, "any"), 2);
}

#[test]
fn admin_can_be_restricted_to_an_ip_allowlist() {
    let server = TestServer::boot_with("e2e-allowlist", |cfg| {
        cfg.admin_ip_allowlist = vec!["192.0.2.10".parse().unwrap()];
    });
    let forbidden = server.admin_get("/v1/admin/products");
    assert_eq!(forbidden.status, 403);
    // Public endpoints stay reachable.
    assert_eq!(server.get("/healthz").status, 200);
}

#[test]
fn key_based_activation_and_gdpr_erasure() {
    let (server, issued) = product_with_license("e2e-erase", 2);
    let uuid = license_uuid(&issued);
    let key = issued["license_key"].as_str().unwrap().to_string();
    assert!(key.starts_with("SC-"));

    // A customer can activate with the key instead of the email, and casing or
    // separators do not matter.
    let lowered = key.to_lowercase().replace('-', " ");
    let by_key = server.post_json(
        "/v1/activate",
        json!({
            "product": PRODUCT,
            "license_key": lowered,
            "device_uuid": "dev-key",
            "machine_id": "MACHINE-KEY",
            "nonce": nonce(),
        }),
    );
    assert_eq!(by_key.status, 200, "{}", by_key.text());
    assert_eq!(by_key.json()["valid"], true);
    assert_eq!(by_key.json()["license_uuid"], uuid);

    // GDPR erasure removes the licence and every activation row.
    let erased = server.admin_post(
        "/v1/admin/keys/erase",
        json!({"product": PRODUCT, "license_uuid": uuid}),
    );
    assert_eq!(erased.status, 200, "{}", erased.text());
    assert_eq!(erased.json()["ok"], true);
    assert_eq!(erased.json()["erased_activations"], 1);

    let by_key_again = server.post_json(
        "/v1/activate",
        json!({
            "product": PRODUCT,
            "license_key": key,
            "device_uuid": "dev-key",
            "machine_id": "MACHINE-KEY",
            "nonce": nonce(),
        }),
    );
    assert_eq!(by_key_again.status, 200);
    assert_eq!(by_key_again.json()["reason"], "not_found");

    let list = server.admin_get(&format!("/v1/admin/keys?product={}", PRODUCT));
    assert_eq!(list.status, 200);
    assert_eq!(list.json()["keys"].as_array().unwrap().len(), 0);
}

#[test]
fn key_rotation_signs_with_the_new_key_and_keeps_old_blobs_valid() {
    let (server, issued) = product_with_license("e2e-rotate", 2);
    assert_eq!(issued["tier"], "pro");
    let old_pem = server.public_key_pem(PRODUCT);

    let before = server.activate(PRODUCT, "user@example.com", "dev-1", "M1", &nonce());
    assert_eq!(before.status, 200);
    let before_body = before.json();
    verify_blob_json(
        &VerifyContext::new(
            PRODUCT,
            "dev-1",
            "M1",
            before_body["nonce"].as_str().unwrap(),
            now_ts(),
        ),
        &old_pem,
        &before_body,
    )
    .expect("blob signed with the old key");

    let rotated = server.admin_post(
        "/v1/admin/products/rotate-key",
        json!({"product": PRODUCT, "grace_days": 30}),
    );
    assert_eq!(rotated.status, 200, "{}", rotated.text());
    let rotation = rotated.json();
    let new_pem = rotation["public_key_pem"].as_str().unwrap().to_string();
    assert_ne!(rotation["key_id"], json!(""));
    assert_ne!(new_pem, old_pem);
    assert_eq!(rotation["keys"].as_array().unwrap().len(), 2);

    let after = server.activate(PRODUCT, "user@example.com", "dev-2", "M2", &nonce());
    assert_eq!(after.status, 200);
    let after_body = after.json();
    let context = VerifyContext::new(
        PRODUCT,
        "dev-2",
        "M2",
        after_body["nonce"].as_str().unwrap(),
        now_ts(),
    );
    verify_blob_json(&context, &new_pem, &after_body)
        .expect("new blob verifies with the rotated key");

    // The old public key still verifies previously issued blobs (rotation grace).
    let old_blob: sign::LicenseBlob = serde_json::from_value(before_body).unwrap();
    verify_blob_json(
        &VerifyContext::new(PRODUCT, "dev-1", "M1", &old_blob.nonce, now_ts()),
        &old_pem,
        &serde_json::to_value(&old_blob).unwrap(),
    )
    .expect("old blob still verifies with the old key");
}

#[test]
fn store_survives_a_restart_and_healthz_reports_missing_signing_keys() {
    let temp = TempDir::new("e2e-restart");
    let data_dir = temp.path().join("data");
    let key_dir = temp.path().join("keys");
    let mut server = TestServer::boot_in(temp, data_dir, key_dir.clone(), |_| {});

    server.create_product(PRODUCT, 1);
    let issued = server.issue_license(PRODUCT, "user@example.com", None, None);
    let uuid = license_uuid(&issued);
    let activated = server.activate(PRODUCT, "user@example.com", "dev-1", "M1", &nonce());
    assert_eq!(activated.status, 200);

    // Restart over the same data directory: the licence and its seat reload.
    server.stop();
    server.start();
    assert_eq!(server.get("/healthz").status, 200);
    let after_restart = server.activate(PRODUCT, "user@example.com", "dev-1", "M1", &nonce());
    assert_eq!(after_restart.status, 200);
    assert_eq!(after_restart.json()["license_uuid"], uuid);
    assert_eq!(seats(&server, PRODUCT, &uuid), 1);

    // Moving the store to a directory whose signing key is gone makes the
    // server report degraded rather than answer with unsigned licences.
    server.stop();
    let key_files: Vec<_> = std::fs::read_dir(&key_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".key.pem"))
        .collect();
    assert_eq!(key_files.len(), 1);
    for path in key_files {
        std::fs::remove_file(path).unwrap();
    }
    server.start();
    let degraded = server.get("/healthz");
    assert_eq!(degraded.status, 503);
    assert_eq!(degraded.json()["status"], "degraded");
    assert_eq!(degraded.json()["reason"], "signing_key_missing");

    // And activation fails closed (500 server_error), not with a fake licence.
    let failed = server.activate(PRODUCT, "user@example.com", "dev-1", "M1", &nonce());
    assert_eq!(failed.status, 500);
    assert_eq!(failed.json()["reason"], "server_error");
}

#[test]
fn admin_key_list_reports_seats_and_devices() {
    let (server, issued) = product_with_license("e2e-list", 2);
    let uuid = license_uuid(&issued);
    let activated = server.activate(PRODUCT, "user@example.com", "dev-1", "M1", &nonce());
    assert_eq!(activated.status, 200);

    let list = server.admin_get(&format!(
        "/v1/admin/keys?product={}&email={}",
        PRODUCT, "user@example.com"
    ));
    assert_eq!(list.status, 200);
    let keys = list.json()["keys"].clone();
    let keys = keys.as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["license_uuid"], uuid);
    assert_eq!(keys[0]["email"], "user@example.com");
    assert_eq!(keys[0]["active_devices"], 1);
    assert_eq!(keys[0]["seats_remaining"], 1);
    assert_eq!(keys[0]["devices"][0]["device_uuid"], "dev-1");
    assert_eq!(keys[0]["devices"][0]["machine_id"], "M1");

    // Re-seat releases the seat without touching the licence.
    let reseated = server.admin_post(
        "/v1/admin/keys/reseat",
        json!({"product": PRODUCT, "license_uuid": uuid}),
    );
    assert_eq!(reseated.status, 200);
    assert_eq!(reseated.json()["released"], 1);
    assert_eq!(seats(&server, PRODUCT, &uuid), 0);
}

#[test]
fn two_products_share_one_server_but_not_their_licences() {
    let server = TestServer::boot("e2e-two-products");
    server.create_product("supercopy", 1);
    server.create_product("othertool", 1);
    let supercopy_license = server.issue_license("supercopy", "shared@example.com", None, None);
    let other_license = server.issue_license("othertool", "shared@example.com", None, None);
    let supercopy_uuid = license_uuid(&supercopy_license);
    let other_uuid = license_uuid(&other_license);
    assert_ne!(supercopy_uuid, other_uuid);

    let supercopy_activation = server.activate(
        "supercopy",
        "shared@example.com",
        "dev-a",
        "MACHINE-A",
        &nonce(),
    );
    assert_eq!(supercopy_activation.json()["valid"], true);
    assert_eq!(supercopy_activation.json()["license_uuid"], supercopy_uuid);

    let other_activation = server.activate(
        "othertool",
        "shared@example.com",
        "dev-b",
        "MACHINE-B",
        &nonce(),
    );
    assert_eq!(other_activation.json()["valid"], true);
    assert_eq!(other_activation.json()["license_uuid"], other_uuid);

    // A key issued for one product cannot activate another, even though both
    // licences belong to the same buyer.
    let other_key = other_license["license_key"].as_str().unwrap();
    let mismatch = server.post_json(
        "/v1/activate",
        json!({
            "product": "supercopy",
            "license_key": other_key,
            "device_uuid": "dev-x",
            "machine_id": "MACHINE-X",
            "nonce": nonce(),
        }),
    );
    assert_eq!(mismatch.status, 200);
    assert_eq!(mismatch.json()["valid"], false);
    assert_eq!(mismatch.json()["reason"], "product_mismatch");

    // Admin listing is scoped per product.
    let listed = server.admin_get("/v1/admin/keys?product=supercopy");
    let keys = listed.json()["keys"].clone();
    let keys = keys.as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["license_uuid"], supercopy_uuid);

    // Health reports both products and both signing keys.
    let health = server.get("/healthz");
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["products"], 2);
    assert_eq!(health.json()["signing_keys"], 2);
}

#[test]
fn healthcheck_subcommand_probes_healthz() {
    let server = TestServer::boot("e2e-healthcheck");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_supercopy-license"))
        .arg("healthcheck")
        .env(
            "LICENSE_LISTEN",
            format!("127.0.0.1:{}", server.addr.port()),
        )
        .output()
        .expect("run healthcheck subcommand");
    assert!(
        output.status.success(),
        "healthcheck failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Live seat count for a licence, read through the admin API. `uuid == "any"`
/// sums every licence's active devices.
fn seats(server: &TestServer, product: &str, uuid: &str) -> usize {
    let list = server.admin_get(&format!("/v1/admin/keys?product={}", product));
    assert_eq!(list.status, 200, "{}", list.text());
    let keys = list.json()["keys"].as_array().cloned().unwrap_or_default();
    if uuid == "any" {
        return keys
            .iter()
            .map(|key| key["active_devices"].as_u64().unwrap_or(0) as usize)
            .sum();
    }
    keys.iter()
        .find(|key| key["license_uuid"] == json!(uuid))
        .and_then(|key| key["active_devices"].as_u64())
        .unwrap_or(0) as usize
}
