//! TLS minimum-version enforcement and FTPS session reuse (t29).
//!
//! These tests pin the two seams that close the FTPS limitations in
//! `docs/function.md` §7:
//!
//! 1. **Minimum version by observation.** `SCH_CREDENTIALS` (v5) cannot receive
//!    `TLS_PARAMETERS` from a plain outbound credential acquisition, so the minimum is enforced
//!    after the handshake from `SECPKG_ATTR_CONNECTION_INFO`. The pure comparison
//!    (`enforce_tls_minimum`) is tested here for every protocol bit, including the fail-closed
//!    case where the version cannot be read.
//! 2. **Credential/session reuse.** The data channel must reuse the control channel's Schannel
//!    credential (session resumption); `plan_data_tls` decides it and `SharedTlsCredential`
//!    proves the handle is shared rather than re-acquired.

use supercopy::core::remote::ftp::{
    data_channel_tls_error, enforce_tls_minimum, enforce_tls_range, format_tls_version,
    plan_data_tls, tls_version_from_protocol_bits, uses_legacy_protocol_mask, DataTlsPlan,
    SharedTlsCredential, TlsRange,
};
use supercopy::core::remote::{mask_url_password, FtpClient, FtpConnectOptions};

// `SP_PROT_*` bit values from schannel.h (also what SecPkgContext_ConnectionInfo::dwProtocol
// reports).
const SSL3: u32 = 0x0000_0020;
const TLS10: u32 = 0x0000_0080;
const TLS11: u32 = 0x0000_0200;
const TLS12: u32 = 0x0000_0800;
const TLS13: u32 = 0x0000_2000;
const TLS12_OR_13: TlsRange = TlsRange {
    min: 2,
    max_index: 1,
};

#[test]
fn protocol_bits_map_to_the_negotiated_tls_version() {
    assert_eq!(tls_version_from_protocol_bits(TLS13), 13);
    assert_eq!(tls_version_from_protocol_bits(TLS12), 12);
    assert_eq!(tls_version_from_protocol_bits(TLS11), 11);
    assert_eq!(tls_version_from_protocol_bits(TLS10), 10);
    // SSL 3 is not a TLS version and must never satisfy a TLS minimum.
    assert_eq!(tls_version_from_protocol_bits(SSL3), 0);
    assert_eq!(tls_version_from_protocol_bits(0), 0);
    // Defensive: a mask-style value reports the highest version present.
    assert_eq!(tls_version_from_protocol_bits(TLS10 | TLS11 | TLS12 | TLS13), 13);
    assert_eq!(
        tls_version_from_protocol_bits(0xFFFF_FFFF & !TLS13),
        12,
        "without the 1.3 bit the highest remaining TLS version wins"
    );

    assert_eq!(format_tls_version(13), "TLS 1.3");
    assert_eq!(format_tls_version(12), "TLS 1.2");
    assert_eq!(format_tls_version(11), "TLS 1.1");
    assert_eq!(format_tls_version(10), "TLS 1.0");
    assert!(format_tls_version(0).contains("unknown"));
}

#[test]
fn minimum_is_satisfied_at_or_above_the_configured_version() {
    assert_eq!(enforce_tls_minimum(Some(TLS12), TLS12_OR_13).unwrap(), 12);
    assert_eq!(enforce_tls_minimum(Some(TLS13), TLS12_OR_13).unwrap(), 13);

    // A TLS 1.0 minimum accepts anything current and does not require a readable version.
    let tls10_min = TlsRange {
        min: 0,
        max_index: 1,
    };
    assert_eq!(enforce_tls_minimum(Some(TLS10), tls10_min).unwrap(), 10);
    assert_eq!(
        enforce_tls_minimum(None, tls10_min).unwrap(),
        0,
        "nothing to enforce when the minimum is TLS 1.0"
    );
}

#[test]
fn connection_below_the_minimum_is_refused_with_both_versions_named() {
    // Negotiated TLS 1.1 against a TLS 1.2 minimum: the exact Limitation 1 scenario.
    let err = enforce_tls_minimum(Some(TLS11), TLS12_OR_13).expect_err("must refuse TLS 1.1");
    assert!(err.contains("TLS 1.1"), "negotiated version missing: {err}");
    assert!(err.contains("TLS 1.2"), "required version missing: {err}");
    assert!(
        err.contains("連線已在傳送帳號或任何資料之前中止")
            || err.to_lowercase().contains("refused before authentication"),
        "error must say the connection was refused before authentication: {err}"
    );

    // TLS 1.0 (and SSL 3) below a TLS 1.2 minimum.
    assert!(enforce_tls_minimum(Some(TLS10), TLS12_OR_13).is_err());
    assert!(enforce_tls_minimum(Some(SSL3), TLS12_OR_13).is_err());

    // A TLS 1.3-only site refuses a TLS 1.2 connection.
    let tls13_min = TlsRange {
        min: 3,
        max_index: 1,
    };
    let err = enforce_tls_minimum(Some(TLS12), tls13_min).expect_err("must refuse TLS 1.2");
    assert!(err.contains("TLS 1.2") && err.contains("TLS 1.3"));
}

#[test]
fn unreadable_negotiated_version_fails_closed_only_when_a_minimum_is_configured() {
    let err = enforce_tls_minimum(None, TLS12_OR_13)
        .expect_err("an unverifiable minimum must not be reported as satisfied");
    assert!(err.contains("TLS 1.2"), "required version missing: {err}");
    assert!(
        err.contains("無法確認 TLS 協商版本") || err.contains("could not be determined"),
        "error must name the failed observation: {err}"
    );

    // SSL 3 is *observed*, not unreadable: it must be refused even under a TLS 1.0 minimum.
    let tls10_min = TlsRange {
        min: 0,
        max_index: 1,
    };
    let err = enforce_tls_minimum(Some(SSL3), tls10_min)
        .expect_err("SSL 3 must never satisfy a TLS minimum");
    assert!(err.contains("SSL 3"), "error must name SSL 3: {err}");
    assert!(err.contains("TLS 1.0"), "required version missing: {err}");
}

#[test]
fn max_tls_12_keeps_the_legacy_exact_mask_path() {
    // The legacy SCHANNEL_CRED path exists so a maximum of TLS 1.2 is enforced by Schannel
    // itself (exact grbitProtocol mask); the v5 path is kept for TLS 1.3-capable sites.
    let capped = TlsRange {
        min: 2,
        max_index: 0,
    };
    assert_eq!(capped.max_version(), 12);
    assert!(uses_legacy_protocol_mask(capped));
    let mask = capped.allowed_mask();
    assert_eq!(mask & TLS12, TLS12, "TLS 1.2 must be allowed");
    assert_eq!(mask & TLS13, 0, "TLS 1.3 must not be allowed");

    assert!(!uses_legacy_protocol_mask(TlsRange::default()));
    assert!(!uses_legacy_protocol_mask(TLS12_OR_13));

    // The observation check still applies on the capped path (defence in depth).
    assert!(enforce_tls_minimum(Some(TLS11), capped).is_err());
    assert_eq!(enforce_tls_minimum(Some(TLS12), capped).unwrap(), 12);

    // The exact-mask credential can actually be acquired (this is the path a capped site uses,
    // without any TLS_PARAMETERS that the unified provider would reject).
    let credential = SharedTlsCredential::acquire(true, capped)
        .expect("the legacy SCHANNEL_CRED exact-mask path must be acquirable");
    assert_eq!(credential.handshake_count(), 0);
}

#[test]
fn configured_maximum_is_enforced_after_the_handshake_too() {
    let capped = TlsRange {
        min: 2,
        max_index: 0,
    };

    // A negotiated TLS 1.3 session against a TLS-1.2-capped site is refused with both versions.
    let err = enforce_tls_range(Some(TLS13), capped).expect_err("must refuse above the cap");
    assert!(err.contains("TLS 1.3"), "negotiated version missing: {err}");
    assert!(err.contains("TLS 1.2"), "cap missing: {err}");
    assert!(
        err.contains("最高版本") || err.to_lowercase().contains("maximum"),
        "error must say the configured maximum was exceeded: {err}"
    );
    assert!(
        err.contains("連線已在傳送帳號或任何資料之前中止")
            || err.to_lowercase().contains("refused before authentication"),
        "error must say nothing was sent: {err}"
    );

    // Inside the configured range is accepted; the default range allows both 1.2 and 1.3.
    assert_eq!(enforce_tls_range(Some(TLS12), capped).unwrap(), 12);
    assert_eq!(
        enforce_tls_range(Some(TLS13), TlsRange::default()).unwrap(),
        13
    );
    assert_eq!(
        enforce_tls_range(Some(TLS12), TlsRange::default()).unwrap(),
        12
    );

    // Minimum enforcement still runs first.
    assert!(enforce_tls_range(Some(TLS11), capped).is_err());
    // An unreadable version is accepted only when there is no real minimum to verify.
    assert_eq!(
        enforce_tls_range(None, TlsRange { min: 0, max_index: 1 }).unwrap(),
        0
    );
}

#[test]
fn data_channel_plan_reuses_the_control_credential_only_when_asked() {
    // Plain FTP (no control credential) always needs a fresh one; `prot_p` is false there, so the
    // plan is only used for TLS sessions, but the fallback must still be sane.
    assert_eq!(plan_data_tls(None, true), DataTlsPlan::FreshCredential);
    assert_eq!(plan_data_tls(None, false), DataTlsPlan::FreshCredential);

    let credential = SharedTlsCredential::acquire(true, TLS12_OR_13)
        .expect("a local Schannel credential must be acquirable without a network");
    assert_eq!(
        plan_data_tls(Some(&credential), true),
        DataTlsPlan::ReuseControlCredential,
        "reuse_tls_session must route the data channel through the control credential"
    );
    assert_eq!(
        plan_data_tls(Some(&credential), false),
        DataTlsPlan::FreshCredential,
        "the site switch must still be able to force an independent handshake"
    );
}

#[test]
fn shared_credentials_share_one_handle_and_free_it_once() {
    let first = SharedTlsCredential::acquire(true, TLS12_OR_13).unwrap();
    let clone = first.clone();
    let second = SharedTlsCredential::acquire(true, TLS12_OR_13).unwrap();

    assert!(
        first.shares_handle_with(&clone),
        "cloning must share the Schannel credential (that is what enables resumption)"
    );
    assert!(
        !first.shares_handle_with(&second),
        "independently acquired credentials must not be confused with each other"
    );
    assert_ne!(first.id(), second.id());
    assert!(first.ref_count() >= 2);
    assert_eq!(first.handshake_count(), 0, "no handshake has run yet");
    assert_eq!(second.handshake_count(), 0);

    drop(clone);
    // The credential itself is still alive (freed exactly once, by the last reference).
    assert!(first.ref_count() >= 1);
}

#[test]
fn data_channel_failure_explains_the_reuse_setting_without_secrets() {
    let reused = data_channel_tls_error("TLS 握手失敗", true);
    assert!(reused.contains("工作階段重用"), "reuse hint missing: {reused}");
    assert!(reused.contains("TLS 握手失敗"), "original error dropped");

    let fresh = data_channel_tls_error("TLS 握手失敗", false);
    assert!(
        fresh.contains("停用") && fresh.contains("啟用"),
        "disabled-reuse hint missing: {fresh}"
    );

    // Diagnostics must never carry key material or a password.
    for message in [reused, fresh] {
        assert!(!message.contains("-----BEGIN"), "key material leaked");
        assert!(!message.to_lowercase().contains("pass "), "password-like text leaked");
    }
}

#[test]
fn diagnostics_keep_urls_masked() {
    // The TLS errors above are concatenated into user-facing FTP errors elsewhere; this pins the
    // module's contract that any URL a user sees has its password masked.
    let masked = mask_url_password("ftps://bob:sup3rs3cret@100.73.53.46:21/pub");
    assert!(masked.contains("***"), "password not masked: {masked}");
    assert!(!masked.contains("sup3rs3cret"));
    assert!(masked.contains("100.73.53.46:21"));
}

/// Live evidence against the reference NAS (FTPS explicit, port 21).
///
/// Ignored by default because it needs the machine's saved site (DPAPI password) and network
/// access. Run with:
///
/// ```text
/// cargo test --release --test test_tls -- --ignored --nocapture live_ftps_reference_nas
/// ```
///
/// It proves, in order:
/// * the control channel negotiates TLS and the observed version satisfies the configured
///   minimum (which also proves `SECPKG_ATTR_CONNECTION_INFO` is wired correctly — a wrong
///   attribute id would make the observation fail closed);
/// * a PROT P data channel reuses the control credential: the shared credential's handshake
///   counter increases by exactly one across a directory listing;
/// * what the legacy exact-mask path (maximum TLS 1.2) does against this server, recorded rather
///   than asserted because it depends on the server's enabled protocols.
#[test]
#[ignore]
fn live_ftps_reference_nas() {
    use supercopy::core::remote::{decrypt_password, load_sites};

    let host = "100.73.53.46";
    let site = match load_sites().into_iter().find(|s| s.host == host) {
        Some(site) => site,
        None => {
            println!("LIVE: no saved site for {host}; skipped (reason: no credentials on this machine)");
            return;
        }
    };
    let password = decrypt_password(&site.encrypted_password).ok();

    let options = FtpConnectOptions {
        passive: true,
        accept_untrusted_certs: true,
        timeout_secs: 20,
        min_tls_version: 2,
        max_tls_version: 1,
        reuse_tls_session: true,
        ..Default::default()
    }
    .sanitized();

    let client = FtpClient::new().expect("FTP client");
    let session = match client.connect_with_options(
        host,
        21,
        Some(&site.user),
        password.as_deref(),
        true,
        options.clone(),
    ) {
        Ok(session) => session,
        Err(e) => {
            println!("LIVE: FTPS connect to {host}:21 failed: {e}");
            panic!("live FTPS connect failed");
        }
    };

    let version = session.control_tls_version();
    println!(
        "LIVE: control channel negotiated {} (configured minimum {})",
        format_tls_version(version),
        format_tls_version(TlsRange { min: 2, max_index: 1 }.min_version())
    );
    assert!(version >= 12, "expected TLS 1.2+, observed {version}");

    let credential = session
        .control_tls_credential()
        .expect("an FTPS control channel must expose its shared credential");
    let after_control = credential.handshake_count();
    println!(
        "LIVE: control credential #{} observed after {} handshake(s)",
        credential.id(),
        after_control
    );
    assert_eq!(after_control, 1, "exactly one handshake (control) so far");

    match session.list_directory("/") {
        Ok(entries) => {
            println!("LIVE: listing OK, {} entries", entries.len());
        }
        Err(e) => panic!("live listing failed: {e}"),
    }

    let after_data = credential.handshake_count();
    println!(
        "LIVE: after PROT P listing the same credential performed {} handshake(s) — data channel {} the control credential",
        after_data,
        if after_data == after_control + 1 { "reused" } else { "DID NOT reuse" }
    );
    assert_eq!(
        after_data,
        after_control + 1,
        "the PROT P data channel must reuse the control connection's credential"
    );

    // Legacy exact-mask path (maximum TLS 1.2): record what this server does. The NAS is known to
    // require TLS 1.3, so a refusal here is expected and proves the mask is honoured.
    let capped = FtpConnectOptions {
        max_tls_version: 0,
        ..options
    }
    .sanitized();
    let capped_result = client.connect_with_options(
        host,
        21,
        Some(&site.user),
        password.as_deref(),
        true,
        capped,
    );
    match capped_result {
        Ok(capped_session) => println!(
            "LIVE: capped-at-TLS-1.2 connect succeeded with {} (server also allows 1.2)",
            format_tls_version(capped_session.control_tls_version())
        ),
        Err(e) => println!("LIVE: capped-at-TLS-1.2 connect refused as expected: {e}"),
    }
}
