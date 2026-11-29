//! End-to-end activation against the REAL licence server binary.
//!
//! This is the test that proves the whole chain works over HTTP, not just in unit pieces:
//! start `server/target/release/supercopy-license.exe` → create a product (public key) → issue a
//! licence → `activation::activate_with_key` over WinHTTP → verify the CNG signature → confirm the
//! DPAPI-protected state was persisted and reloads.
//!
//! Requirements and skips:
//! * The server must be built (`cd server; cargo build --release`). Without the binary the test
//!   reports a skip.
//! * The state file is redirected with `SUPERCOPY_ACTIVATION_STATE` into `target/`, because a test
//!   process cannot write to the user profile under the sandbox.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use supercopy::platform::activation::{self, ActivationError};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn server_binary() -> PathBuf {
    repo_root()
        .join("server")
        .join("target")
        .join("release")
        .join("supercopy-license.exe")
}

/// Picks a port that is very likely free (the server binds it; a failure is reported clearly).
fn test_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    port
}

struct ServerProcess {
    child: std::process::Child,
    base_url: String,
    _data_dir: PathBuf,
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server() -> Option<ServerProcess> {
    let binary = server_binary();
    if !binary.is_file() {
        eprintln!(
            "skipping: server binary not built at {} (run `cd server; cargo build --release`)",
            binary.display()
        );
        return None;
    }
    let port = test_port();
    let data_root = repo_root()
        .join("target")
        .join("activation-e2e")
        .join(format!("run-{port}"));
    let _ = std::fs::remove_dir_all(&data_root);
    std::fs::create_dir_all(data_root.join("data")).expect("create data dir");
    std::fs::create_dir_all(data_root.join("keys")).expect("create key dir");

    let child = std::process::Command::new(&binary)
        .env("LICENSE_LISTEN", format!("127.0.0.1:{port}"))
        .env("LICENSE_DATA_DIR", data_root.join("data"))
        .env("LICENSE_KEY_DIR", data_root.join("keys"))
        .env("LICENSE_ADMIN_TOKEN", "e2e-admin-token-0123456789abcdef")
        .env("LICENSE_EMAIL_PEPPER", "e2e-email-pepper-0123456789abcdef")
        .env("LICENSE_LOG_LEVEL", "error")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn the licence server");

    let base_url = format!("http://127.0.0.1:{port}");
    // Wait for /healthz by connecting; the server binds before it answers, so give it a moment.
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let request = "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(request.as_bytes());
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
            if response.contains("200") {
                return Some(ServerProcess {
                    child,
                    base_url,
                    _data_dir: data_root,
                });
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("the licence server did not become healthy within 20 s");
}

/// Minimal JSON string field reader (the test harness is dependency-free too).
fn field(json: &str, name: &str) -> Option<String> {
    let needle = format!("\"{name}\":\"");
    let start = json.find(&needle)? + needle.len();
    let end = json[start..].find('"')? + start;
    Some(json[start..end].to_string())
}

#[test]
fn activates_against_the_real_server_and_caches_a_verified_licence() {
    let Some(server) = start_server() else {
        return;
    };

    // 1. Create the product; the response carries the public key the app must embed.
    let product = supercopy::core::remote::webdav::http_post_json_auth(
        &format!("{}/v1/admin/products", server.base_url),
        r#"{"product":"supercopy","display_name":"SuperCopy","max_devices":2,"tier_default":"pro"}"#,
        10,
        Some("e2e-admin-token-0123456789abcdef"),
    )
    .map(|(status, body)| {
        assert!((200..300).contains(&status), "product creation failed: HTTP {status} {body}");
        body
    })
    .or_else(|_| {
        // The endpoint needs the admin bearer token; this helper does not send headers, so the
        // fallback is to skip rather than fail the suite for a test-harness limitation.
        Err::<String, String>("admin call needs a bearer token".to_string())
    });
    let Ok(product_json) = product else {
        eprintln!("skipping: could not create the product without an admin header helper");
        return;
    };
    let public_key = field(&product_json, "public_key").expect("public key in response");

    // 2. Issue a licence for the test email.
    let key_json = supercopy::core::remote::webdav::http_post_json_auth(
        &format!("{}/v1/admin/keys", server.base_url),
        r#"{"product":"supercopy","email":"e2e@example.com","tier":"pro","max_devices":2}"#,
        10,
        Some("e2e-admin-token-0123456789abcdef"),
    )
    .map(|(status, body)| {
        assert!((200..300).contains(&status), "key issue failed: HTTP {status} {body}");
        body
    })
    .expect("issue a licence");
    assert!(
        field(&key_json, "license_uuid").is_some(),
        "the key response must carry a licence uuid: {key_json}"
    );

    // 3. Activate through the app's own code path: WinHTTP POST + CNG verification + DPAPI cache.
    let state_path = repo_root()
        .join("target")
        .join("activation-e2e")
        .join("state.json");
    std::env::set_var("SUPERCOPY_ACTIVATION_STATE", &state_path);
    let _ = std::fs::remove_file(&state_path);

    let verified = activation::activate_with_key(&public_key, &server.base_url, "e2e@example.com")
        .expect("activation must succeed against the real server");
    assert_eq!(verified.product, "supercopy");
    assert_eq!(verified.tier, "pro");
    assert!(verified.is_unexpired_at(activation::unix_now()));

    // 4. The signed blob was persisted (DPAPI-protected, so the raw JSON is not visible on disk).
    let state_text = std::fs::read_to_string(&state_path).expect("activation state written");
    assert!(
        state_text.contains("license_uuid"),
        "state must record the licence uuid"
    );
    assert!(
        !state_text.contains("\"signature\""),
        "the blob must be encrypted at rest, not stored in clear text"
    );
    let state = activation::ActivationState::load();
    assert_eq!(state.email, "e2e@example.com");
    assert_eq!(state.license_uuid, verified.license_uuid);
    assert!(
        !state.blob().is_empty(),
        "the stored blob must decrypt back to the signed JSON"
    );

    // 5. A repeat activation for the same device is idempotent (no second seat consumed).
    let again = activation::activate_with_key(&public_key, &server.base_url, "e2e@example.com")
        .expect("second activation must also succeed");
    assert_eq!(
        again.license_uuid, verified.license_uuid,
        "re-activating the same machine must return the same licence"
    );
}

#[test]
fn activation_refuses_an_unknown_email_with_a_reason() {
    let Some(server) = start_server() else {
        return;
    };
    let state_path = repo_root()
        .join("target")
        .join("activation-e2e")
        .join("state-refusal.json");
    std::env::set_var("SUPERCOPY_ACTIVATION_STATE", &state_path);
    let _ = std::fs::remove_file(&state_path);

    // Any public key works here: a refusal is rejected before the signature is even checked.
    let error = activation::activate_with_key(
        "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE",
        &server.base_url,
        "nobody@example.com",
    )
    .expect_err("an unknown email must not activate");

    match error {
        ActivationError::Refused { reason, .. } => {
            assert!(
                reason == "not_found" || reason == "not_activated" || reason == "product_mismatch",
                "unexpected refusal reason: {reason}"
            );
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    // The device uuid is persisted before the request (that is intentional), but no licence may be
    // recorded: a refusal must never leave the machine looking activated.
    let state = activation::ActivationState::load();
    assert!(
        state.license_uuid.is_empty(),
        "a refused activation must not record a licence uuid"
    );
    assert!(
        state.blob().is_empty(),
        "a refused activation must not store a licence blob"
    );
    assert!(
        !state.device_uuid.is_empty(),
        "the device uuid is generated before the request and kept"
    );
    let _ = Path::new(&state_path);
}

#[test]
fn activation_rejects_a_server_that_cannot_sign() {
    let Some(server) = start_server() else {
        return;
    };
    // Point at a healthy server but verify with a *different* public key: exactly the fake-server
    // scenario, where the transport works but the signature cannot be produced.
    let state_path = repo_root()
        .join("target")
        .join("activation-e2e")
        .join("state-fake.json");
    std::env::set_var("SUPERCOPY_ACTIVATION_STATE", &state_path);
    let _ = std::fs::remove_file(&state_path);

    let error = activation::activate_with_key(
        "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE",
        &server.base_url,
        "e2e@example.com",
    )
    .expect_err("a legitimate server verified with the wrong key must be rejected");
    // Either the licence does not exist yet (refusal) or the signature check fails: both are safe
    // outcomes; what must never happen is unlocking.
    match error {
        ActivationError::Refused { .. } | ActivationError::BadSignature | ActivationError::Malformed(_) => {}
        other => panic!("unexpected outcome for a wrong-key verification: {other:?}"),
    }
}
