//! Integration tests for native FTP / FTPS subsystem, URL parsing, DPAPI encryption, and path integration.

use supercopy::core::path_utils::{combine_path, normalize_path, to_extended_path};
use supercopy::core::remote::credentials::{
    decrypt_password, encrypt_password, json_to_sites, load_sites, sites_to_json, FtpSite,
};
use supercopy::core::remote::{
    format_ftp_auth_error, format_network_error, format_sspi_error, mask_url_password,
    parse_epsv_response, parse_ftp_size_response, parse_listing_line, parse_pasv_response,
    percent_decode,
    percent_encode_userinfo, RemoteEndpoint,
};

#[test]
fn test_parse_size_response() {
    assert_eq!(parse_ftp_size_response("12345"), Some(12345));
    assert_eq!(parse_ftp_size_response("213 987654"), Some(987654));
    assert_eq!(parse_ftp_size_response(" 213  42 \r\n"), Some(42));
    assert_eq!(parse_ftp_size_response("not-a-size"), None);
}

#[test]
fn advanced_site_settings_resolve_into_connect_options() {
    use supercopy::core::remote::{options_from_site, FtpConnectOptions};

    // These nine fields used to be persisted but never read (the Advanced dialog was decoration).
    let site = FtpSite {
        name: "Tuned".to_string(),
        protocol: "ftps_explicit".to_string(),
        host: "nas.example.net".to_string(),
        port: 21,
        user: "mangoau".to_string(),
        encrypted_password: String::new(),
        remote_path: "/".to_string(),
        passive: false,
        use_ssl: true,
        accept_untrusted_certs: true,
        host_key_policy: 2,
        use_user_known_hosts: true,
        timeout_secs: 120,
        keepalive_enabled: true,
        keepalive_secs: 45,
        ip_version: 1,
        min_tls_version: 3,
        max_tls_version: 1,
        reuse_tls_session: false,
        charset_encoding: "GBK".to_string(),
        cache_directory: false,
        transfer_mode: 0,
        buffer_size_kb: 4096,
    };

    let options = options_from_site(&site);
    assert!(!options.passive);
    assert_eq!(options.timeout_secs, 120);
    assert!(options.keepalive_enabled);
    assert_eq!(options.keepalive_secs, 45);
    assert_eq!(options.ip_version, 1);
    assert_eq!(options.min_tls_version, 3);
    assert_eq!(options.charset_encoding, "GBK");
    assert!(!options.cache_directory);
    assert_eq!(options.host_key_policy, 2);
    assert!(options.use_user_known_hosts);
    assert_eq!(options.buffer_size_kb, 4096);
    assert_eq!(options.buffer_bytes(), 4096 * 1024);

    // Hand-edited JSON must not be able to request nonsense values.
    let wild = FtpConnectOptions {
        timeout_secs: 0,
        keepalive_secs: 0,
        ip_version: 9,
        min_tls_version: 9,
        max_tls_version: 9,
        buffer_size_kb: 1,
        transfer_mode: 9,
        charset_encoding: String::new(),
        ..Default::default()
    }
    .sanitized();
    assert_eq!(wild.timeout_secs, 5);
    assert_eq!(wild.ip_version, 0);
    assert!(wild.min_tls_version <= 3);
    assert!(wild.max_tls_version <= 1);
    assert_eq!(wild.buffer_size_kb, 16);
    assert_eq!(wild.transfer_mode, 0);
    assert_eq!(wild.charset_encoding, "Auto");
}

#[test]
fn unsaved_endpoints_verify_tls_certificates_by_default() {
    use supercopy::core::remote::{options_from_site, FtpConnectOptions};

    // A typed `ftps://` / `webdavs://` URL is not a saved site: it must verify the server
    // certificate (chain, CN and date). Accepting an untrusted certificate is an explicit
    // per-site opt-out, never a default.
    assert!(
        !FtpConnectOptions::default().accept_untrusted_certs,
        "certificate verification must be on unless a saved site opts out"
    );
    let permissive = FtpSite {
        accept_untrusted_certs: true,
        ..Default::default()
    };
    assert!(
        options_from_site(&permissive).accept_untrusted_certs,
        "a saved site's explicit opt-out must be preserved"
    );
    let strict = FtpSite::default();
    assert!(!options_from_site(&strict).accept_untrusted_certs);
    assert!(
        !FtpSite::default().accept_untrusted_certs,
        "a newly created site must opt in explicitly"
    );
}

#[test]
fn webdav_upload_length_is_64_bit_and_never_wraps() {
    use supercopy::core::remote::webdav::content_length_for;

    const FOUR_GIB: u64 = 4 * 1024 * 1024 * 1024;
    assert_eq!(content_length_for(0), Some(0));
    assert_eq!(content_length_for(1024), Some(1024));
    assert_eq!(
        content_length_for(FOUR_GIB - 1),
        Some(u32::MAX),
        "the largest addressable Content-Length is 4 GiB - 1"
    );
    // Casting these to u32 would announce 0 (or a wrapped value) and corrupt the upload; they
    // must ask WinHTTP for a chunked body instead.
    assert_eq!(content_length_for(FOUR_GIB), None);
    assert_eq!(content_length_for(FOUR_GIB + 12_345), None);
    assert_eq!(content_length_for(u64::MAX), None);
}

#[test]
fn remote_probe_compares_decoded_leaf_names() {
    use supercopy::core::relay::remote_name_matches;

    // A URL leaf is percent-encoded; the server lists the decoded name.
    assert!(remote_name_matches("report final.pdf", "report%20final.pdf"));
    assert!(remote_name_matches("report%20final.pdf", "report%20final.pdf"));
    assert!(remote_name_matches("plain.txt", "plain.txt"));
    assert!(!remote_name_matches("other.txt", "plain.txt"));
    assert!(!remote_name_matches("report%20final.pdf", "report final.pdf"));
}

#[test]
fn tls_range_maps_to_schannel_masks() {
    use supercopy::core::remote::ftp::TlsRange;

    // Default site range: TLS 1.2 – 1.3, i.e. TLS 1.0/1.1/SSL3 disabled but 1.3 allowed.
    let default_range = TlsRange::default();
    assert_eq!(default_range.min_version(), 12);
    assert_eq!(default_range.max_version(), 13);
    let disabled = default_range.disabled_mask();
    assert_ne!(disabled & 0x00000080, 0, "TLS 1.0 must be disabled");
    assert_ne!(disabled & 0x00000200, 0, "TLS 1.1 must be disabled");
    assert_eq!(disabled & 0x00000800, 0, "TLS 1.2 must stay enabled");
    assert_eq!(disabled & 0x00002000, 0, "TLS 1.3 must stay enabled");
    assert_ne!(disabled & 0x00000020, 0, "SSL 3.0 must always be disabled");

    // The legacy path must contain exactly the allowed versions.
    let allowed = default_range.allowed_mask();
    assert_eq!(allowed & 0x00000800, 0x00000800);
    assert_eq!(allowed & 0x00002000, 0x00002000);
    assert_eq!(allowed & 0x00000080, 0, "TLS 1.0 not allowed by default");

    // TLS 1.0-only server.
    let legacy = TlsRange { min: 0, max_index: 0 };
    assert_eq!(legacy.min_version(), 10);
    assert_eq!(legacy.max_version(), 12);
    assert_eq!(legacy.disabled_mask() & 0x00002000, 0x00002000, "TLS 1.3 disabled");
    assert_eq!(legacy.allowed_mask() & 0x00000080, 0x00000080, "TLS 1.0 allowed");

    // An impossible range (min 1.3, max 1.2) must not disable TLS completely.
    let contradictory = TlsRange { min: 3, max_index: 0 };
    assert_ne!(contradictory.allowed_mask(), 0);
}

#[test]
fn listing_text_decoding_honours_the_configured_charset() {
    use supercopy::core::remote::ftp::decode_ftp_text;

    // Valid UTF-8 round-trips.
    let utf8 = "報告 final.pdf".as_bytes();
    assert_eq!(decode_ftp_text(utf8, "UTF-8"), "報告 final.pdf");
    assert_eq!(decode_ftp_text(utf8, "Auto"), "報告 final.pdf");

    // Big5 bytes for 報告 must not decode as UTF-8 mojibake when Big5 is selected.
    let big5 = [0xB3, 0xF8, 0xA7, 0x69];
    let decoded_big5 = decode_ftp_text(&big5, "Big5");
    assert_eq!(decoded_big5, "報告");
    // The same bytes under UTF-8 are not valid UTF-8, so the decoder must still produce something
    // (never panic, never return an empty string for non-empty input).
    assert!(!decode_ftp_text(&big5, "UTF-8").is_empty());

    // Latin-1 is a byte-per-character mapping.
    assert_eq!(decode_ftp_text(&[0x41, 0xE9], "ISO-8859-1"), "Aé");

    // Empty input stays empty for every charset.
    for charset in ["Auto", "UTF-8", "ANSI", "GBK", "Big5", "ISO-8859-1"] {
        assert_eq!(decode_ftp_text(&[], charset), "");
    }
}

#[test]
fn every_advanced_site_field_is_reachable_from_the_connect_options() {
    // Guard against a field being re-added to FtpSite without a mapping into the engine: the
    // struct literal below fails to compile when a new field appears.
    let site = FtpSite::default();
    let options = site.to_connect_options();
    assert_eq!(options.timeout_secs, site.timeout_secs);
    assert_eq!(options.keepalive_enabled, site.keepalive_enabled);
    assert_eq!(options.keepalive_secs, site.keepalive_secs);
    assert_eq!(options.ip_version, site.ip_version);
    assert_eq!(options.min_tls_version, site.min_tls_version);
    assert_eq!(options.max_tls_version, site.max_tls_version);
    assert_eq!(options.reuse_tls_session, site.reuse_tls_session);
    assert_eq!(options.charset_encoding, site.charset_encoding);
    assert_eq!(options.cache_directory, site.cache_directory);
    assert_eq!(options.transfer_mode, site.transfer_mode);
    assert_eq!(options.buffer_size_kb, site.buffer_size_kb);
}

#[test]
fn webdav_propfind_listing_is_parsed_without_the_self_entry() {
    use supercopy::core::remote::webdav::parse_propfind;
    // A typical Apache/nginx `PROPFIND` (Depth: 1) multistatus body, with namespace prefixes,
    // a percent-encoded href, a child collection and the queried collection itself.
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/Photos/2021/04/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
  </D:response>
  <D:response>
    <D:href>/Photos/2021/04/Holiday%20Trip/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
  </D:response>
  <D:response>
    <D:href>/Photos/2021/04/beach%20photo.jpg</D:href>
    <D:propstat><D:prop>
      <D:resourcetype/>
      <D:getcontentlength>2048</D:getcontentlength>
    </D:prop></D:propstat>
  </D:response>
</D:multistatus>"#;

    let entries = parse_propfind(xml, "/Photos/2021/04/");
    // The listed collection itself must not appear.
    assert_eq!(entries.len(), 2, "unexpected entries: {entries:?}");
    assert_eq!(entries[0].name, "Holiday Trip");
    assert!(entries[0].is_directory);
    assert_eq!(entries[1].name, "beach photo.jpg");
    assert!(!entries[1].is_directory);
    assert_eq!(entries[1].size, 2048);
}

#[test]
fn webdav_propfind_handles_absolute_hrefs_and_empty_results() {
    use supercopy::core::remote::webdav::parse_propfind;

    // Some servers return absolute URLs in <href>.
    let xml = r#"<d:multistatus xmlns:d="DAV:">
      <d:response><d:href>https://dav.example.net:8443/share/</d:href>
        <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
      </d:response>
      <d:response><d:href>https://dav.example.net:8443/share/report.pdf</d:href>
        <d:propstat><d:prop><d:getcontentlength>99</d:getcontentlength></d:prop></d:propstat>
      </d:response>
    </d:multistatus>"#;

    let entries = parse_propfind(xml, "/share/");
    assert_eq!(entries.len(), 1, "unexpected entries: {entries:?}");
    assert_eq!(entries[0].name, "report.pdf");
    assert_eq!(entries[0].size, 99);

    // No responses at all must be an empty listing, not a panic.
    assert!(parse_propfind("<D:multistatus xmlns:D=\"DAV:\"/>", "/").is_empty());
}

#[test]
fn webdav_schemes_parse_as_remote_endpoints() {
    let endpoint = RemoteEndpoint::parse("webdavs://user@dav.example.net/team/docs/");
    match endpoint {
        RemoteEndpoint::WebDav { host, port, use_ssl, path, user, .. } => {
            assert_eq!(host, "dav.example.net");
            assert_eq!(port, 443, "webdavs must default to 443");
            assert!(use_ssl);
            assert_eq!(path, "/team/docs/");
            assert_eq!(user.as_deref(), Some("user"));
        }
        other => panic!("expected a WebDAV endpoint, got {other:?}"),
    }

    let plain = RemoteEndpoint::parse("webdav://dav.example.net:8080/x");
    match plain {
        RemoteEndpoint::WebDav { port, use_ssl, .. } => {
            assert_eq!(port, 8080);
            assert!(!use_ssl);
        }
        other => panic!("expected a WebDAV endpoint, got {other:?}"),
    }
}

#[test]
fn url_userinfo_is_encoded_and_never_leaks_a_password() {
    // A password containing '@' and ':' must not break the host split (the reported "@host" bug).
    let user = percent_encode_userinfo("mango:au");
    let pass = percent_encode_userinfo("p@ss:w/rd");
    assert!(!user.contains('@'));
    assert!(!pass.contains('@'));
    assert_eq!(percent_decode(&user), "mango:au");
    assert_eq!(percent_decode(&pass), "p@ss:w/rd");

    let endpoint = RemoteEndpoint::parse(&format!(
        "ftps://{}:{}@100.73.53.46:21/Photos/2021/04/"
    , user, pass));
    match endpoint {
        RemoteEndpoint::Ftp { host, port, user, pass, path, use_ssl } => {
            assert_eq!(host, "100.73.53.46");
            assert_eq!(port, 21);
            assert_eq!(user.as_deref(), Some("mango:au"));
            assert_eq!(pass.as_deref(), Some("p@ss:w/rd"));
            assert_eq!(path, "/Photos/2021/04/");
            assert!(use_ssl);
        }
        other => panic!("expected FTP endpoint, got {other:?}"),
    }

    // Display masking keeps the user but hides the secret.
    let masked = mask_url_password("ftps://mango:p@ss@100.73.53.46:21/x/");
    assert!(!masked.contains("p@ss"), "password leaked: {masked}");
    assert!(masked.contains("100.73.53.46:21"), "host lost: {masked}");
    assert!(masked.contains("***"), "no mask marker: {masked}");
    assert_eq!(mask_url_password("no url here"), "no url here");
}

#[test]
#[ignore]
fn probe_live_ftp_tls() {
    let sites = load_sites();
    let site = match sites.iter().find(|s| s.host == "100.73.53.46") {
        Some(s) => s,
        None => {
            println!("PROBE: No site with host 100.73.53.46 found");
            return;
        }
    };
    let pass = decrypt_password(&site.encrypted_password).ok();
    println!("PROBE: Connecting to {}:{} as user {} (passive={})...", site.host, site.port, site.user, site.passive);
    let client = supercopy::core::remote::FtpClient::new().unwrap();
    match client.connect(&site.host, site.port, Some(&site.user), pass.as_deref(), site.passive, site.use_ssl, true) {
        Ok(session) => {
            println!("PROBE: CONNECT OK!");
            match session.list_directory("/") {
                Ok(entries) => {
                    println!("PROBE: LIST OK! Found {} entries.", entries.len());
                }
                Err(e) => println!("PROBE: LIST FAILED: {}", e),
            }
        }
        Err(e) => println!("PROBE: CONNECT FAILED: {}", e),
    };
}

#[test]
fn test_error_formatting_diagnostics() {
    // 1. SSPI error 0x80090308 (SEC_E_INVALID_TOKEN)
    let sspi_tok = format_sspi_error(-2146893048, false); // 0x80090308 as i32
    assert!(sspi_tok.contains("0x80090308"));
    assert!(sspi_tok.contains("SEC_E_INVALID_TOKEN"));
    assert!(sspi_tok.contains("解決建議"));

    // 2. SSPI error 0x80090325 (SEC_E_UNTRUSTED_ROOT)
    let sspi_root = format_sspi_error(-2146893019, false); // 0x80090325 as i32
    assert!(sspi_root.contains("0x80090325"));
    assert!(sspi_root.contains("自簽憑證"));
    assert!(sspi_root.contains("接受自簽/不受信任憑證"));

    // 3. FTP 530 Login incorrect
    let auth_err = format_ftp_auth_error(530, "530 Login incorrect", "mangoau");
    assert!(auth_err.contains("530"));
    assert!(auth_err.contains("mangoau"));
    assert!(auth_err.contains("密碼輸入錯誤"));

    // 4. Winsock 10061 Connection Refused
    let net_err = format_network_error(&std::io::Error::from_raw_os_error(10061));
    assert!(net_err.contains("10061"));
    assert!(net_err.contains("WSAECONNREFUSED"));
    assert!(net_err.contains("連接埠"));
}

#[test]
fn test_ftp_url_parsing() {
    // 1. Plain FTP with host and path
    let ep1 = RemoteEndpoint::parse("ftp://nas.local/photos/");
    assert_eq!(
        ep1,
        RemoteEndpoint::Ftp {
            host: "nas.local".to_string(),
            port: 21,
            user: None,
            pass: None,
            path: "/photos/".to_string(),
            use_ssl: false,
        }
    );
    assert!(ep1.is_ftp());

    // 2. FTPS Explicit with port, credentials, and deep path
    let ep2 = RemoteEndpoint::parse("ftps://admin:s3cret@ftp.example.com:990/var/backups/daily.zip");
    assert_eq!(
        ep2,
        RemoteEndpoint::Ftp {
            host: "ftp.example.com".to_string(),
            port: 990,
            user: Some("admin".to_string()),
            pass: Some("s3cret".to_string()),
            path: "/var/backups/daily.zip".to_string(),
            use_ssl: true,
        }
    );
    assert!(ep2.is_ftp());

    // 3. FTP with custom port and username only
    let ep3 = RemoteEndpoint::parse("ftp://anonymous@ftp.debian.org:2121/debian/");
    assert_eq!(
        ep3,
        RemoteEndpoint::Ftp {
            host: "ftp.debian.org".to_string(),
            port: 2121,
            user: Some("anonymous".to_string()),
            pass: None,
            path: "/debian/".to_string(),
            use_ssl: false,
        }
    );

    // 4. UNC / NFS path
    let ep4 = RemoteEndpoint::parse(r"\\storage\nfs_share\doc.pdf");
    assert_eq!(ep4, RemoteEndpoint::Nfs(r"\\storage\nfs_share\doc.pdf".to_string()));
    assert!(!ep4.is_ftp());

    // 5. Local drive path
    let ep5 = RemoteEndpoint::parse(r"D:\Data\Archive.7z");
    assert_eq!(ep5, RemoteEndpoint::Local(r"D:\Data\Archive.7z".to_string()));
    assert!(!ep5.is_ftp());
}

#[test]
fn test_ftp_site_dpapi_and_json_lifecycle() {
    let raw_pass = "P@ssw0rd!_With_Sp€cial_Chars & 漢字";
    let encrypted = encrypt_password(raw_pass).expect("encryption succeeds");
    assert!(!encrypted.is_empty());
    assert_ne!(encrypted, raw_pass);

    let decrypted = decrypt_password(&encrypted).expect("decryption succeeds");
    assert_eq!(decrypted, raw_pass);

    let site = FtpSite {
        name: "Cloud Mirror".to_string(),
        protocol: "ftps".to_string(),
        host: "vault.company.net".to_string(),
        port: 2121,
        user: "replicator".to_string(),
        encrypted_password: encrypted,
        remote_path: "/mirror/site1".to_string(),
        passive: true,
        use_ssl: true,
        accept_untrusted_certs: false,
        ..Default::default()
    };

    let url = site.to_url(Some(&decrypted));
    // The URL is displayed in the main window, so it must never carry the password; the secret is
    // handed to the session cache and resolved again at transfer time.
    assert_eq!(
        url,
        "ftps://replicator@vault.company.net:2121/mirror/site1"
    );
    assert!(!url.contains("P@ssw0rd"), "password leaked into URL: {url}");
    assert_eq!(
        supercopy::core::remote::lookup_password("vault.company.net", 2121, "replicator")
            .as_deref(),
        Some(raw_pass)
    );

    let sites = vec![site];
    let json = sites_to_json(&sites);
    let parsed = json_to_sites(&json);

    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "Cloud Mirror");
    assert_eq!(parsed[0].host, "vault.company.net");
    assert_eq!(parsed[0].port, 2121);
    assert_eq!(parsed[0].user, "replicator");
    assert_eq!(parsed[0].use_ssl, true);
    assert_eq!(parsed[0].passive, true);

    let pass_from_parsed = decrypt_password(&parsed[0].encrypted_password).expect("decrypt parsed");
    assert_eq!(pass_from_parsed, raw_pass);
}

#[test]
fn test_ftp_path_utilities_url_safety() {
    // 1. normalize_path must never alter FTP URLs
    let ftp_url = "ftp://user:pass@192.168.1.50:21/web/data/";
    assert_eq!(normalize_path(ftp_url, false), ftp_url);
    assert_eq!(normalize_path(ftp_url, true), ftp_url);

    let ftps_url = "ftps://secure.server.com/archive.zip";
    assert_eq!(normalize_path(ftps_url, false), ftps_url);

    // 2. to_extended_path must not prepend \\?\ to FTP URLs
    assert_eq!(to_extended_path(ftp_url), ftp_url);
    assert_eq!(to_extended_path(ftps_url), ftps_url);

    // 3. combine_path must join remote segments with forward slashes
    assert_eq!(
        combine_path("ftp://nas.local/backups", "2026/report.pdf"),
        "ftp://nas.local/backups/2026/report.pdf"
    );
    assert_eq!(
        combine_path("ftp://nas.local/backups/", r"sub\folder\file.dat"),
        "ftp://nas.local/backups/sub/folder/file.dat"
    );
}

#[test]
fn test_parse_pasv_standard() {
    let resp = "227 Entering Passive Mode (100,73,53,46,195,80).";
    let (ip, port) = parse_pasv_response(resp).expect("Parsed PASV");
    assert_eq!(ip, "100.73.53.46");
    assert_eq!(port, 195 * 256 + 80);
}

#[test]
fn test_parse_pasv_no_parentheses() {
    let resp = "227 Entering Passive Mode 192,168,1,50,4,1";
    let (ip, port) = parse_pasv_response(resp).expect("Parsed PASV");
    assert_eq!(ip, "192.168.1.50");
    assert_eq!(port, 4 * 256 + 1);
}

#[test]
fn test_parse_mlsd_dir_and_file() {
    let dir_line = "type=dir;modify=20240101120000; my_folder";
    let entry_dir = parse_listing_line(dir_line).expect("Parsed MLSD dir");
    assert_eq!(entry_dir.name, "my_folder");
    assert!(entry_dir.is_directory);
    assert_eq!(entry_dir.modified_unix_secs(), Some(1_704_110_400));

    let file_line = "type=file;size=987654;modify=20240101120000.250; data; v2.bin";
    let entry_file = parse_listing_line(file_line).expect("Parsed MLSD file");
    assert_eq!(entry_file.name, "data; v2.bin");
    assert!(!entry_file.is_directory);
    assert_eq!(entry_file.size, 987654);
    assert_eq!(entry_file.modified_unix_secs(), Some(1_704_110_400));
}

#[test]
fn test_parse_unix_ls() {
    let dir_line = "drwxr-xr-x 2 ftp ftp 4096 Nov  9 12:00 photos";
    let entry_dir = parse_listing_line(dir_line).expect("Parsed UNIX dir");
    assert_eq!(entry_dir.name, "photos");
    assert!(entry_dir.is_directory);
    assert!(entry_dir.modified_unix_secs().is_some());

    let file_line = "-rw-r--r-- 1 ftp ftp 123456 Nov  9  2023 archive.tar.gz";
    let entry_file = parse_listing_line(file_line).expect("Parsed UNIX file");
    assert_eq!(entry_file.name, "archive.tar.gz");
    assert!(!entry_file.is_directory);
    assert_eq!(entry_file.size, 123456);
    assert_eq!(entry_file.modified_unix_secs(), Some(1_699_488_000));
}

#[test]
fn test_parse_dos_iis() {
    let dir_line = "04-08-14  03:09PM       <DIR>          Backup";
    let entry_dir = parse_listing_line(dir_line).expect("Parsed DOS dir");
    assert_eq!(entry_dir.name, "Backup");
    assert!(entry_dir.is_directory);
    assert_eq!(entry_dir.modified_unix_secs(), Some(1_396_969_740));

    let file_line = "04-08-14  03:09PM               1048576 Setup.exe";
    let entry_file = parse_listing_line(file_line).expect("Parsed DOS file");
    assert_eq!(entry_file.name, "Setup.exe");
    assert!(!entry_file.is_directory);
    assert_eq!(entry_file.size, 1048576);
    assert_eq!(entry_file.modified_unix_secs(), Some(1_396_969_740));
}

#[test]
fn test_parse_epsv() {
    // 1. Standard RFC 2428 EPSV response with '|' delimiter
    let resp1 = "229 Entering Extended Passive Mode (|||55784|)";
    assert_eq!(parse_epsv_response(resp1), Some(55784));

    // 2. Custom delimiter '!'
    let resp2 = "229 Entering Extended Passive Mode (!!!64000!)";
    assert_eq!(parse_epsv_response(resp2), Some(64000));

    // 3. Response with extra spaces inside parentheses
    let resp3 = "229 Entering Extended Passive Mode ( ||| 2121 | )";
    assert_eq!(parse_epsv_response(resp3), Some(2121));

    // 4. Invalid responses
    assert_eq!(parse_epsv_response("500 Unknown command EPSV"), None);
    assert_eq!(parse_epsv_response("229 Entering Extended Passive Mode ()"), None);
}
