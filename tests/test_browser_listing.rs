//! Integration tests for Phase 3 device/mount browser listing & remote path/URL helpers.

mod common;

use common::TestTempDir;
use supercopy::core::browser::{format_bytes, list_local_dir, parent_dir, DEFAULT_BROWSER_LIMIT};
use supercopy::core::remote::browse::{
    build_site_url, build_transfer_url, join_remote_path, list_remote, normalize_remote_path,
    parent_remote_path, pro_required_reason,
};
use supercopy::core::remote::credentials::{encrypt_password, FtpSite};
use supercopy::core::remote::{lookup_password, RemoteEndpoint};
use supercopy::ui::mounts::{build_fluent_mounts, mount_identity, site_badge, BrowserSource};
use supercopy::ui::search::{
    default_commands, search, SearchAction, SearchFileItem, SearchHitKind,
};

fn sample_site(proto: &str) -> FtpSite {
    FtpSite {
        name: "Test Site".to_string(),
        protocol: proto.to_string(),
        host: "files.example.test".to_string(),
        port: 21,
        user: "deploy".to_string(),
        encrypted_password: String::new(),
        remote_path: "/pub".to_string(),
        passive: true,
        use_ssl: proto.starts_with("ftps") || proto == "webdavs",
        accept_untrusted_certs: false,
        host_key_policy: 0,
        use_user_known_hosts: true,
        ..FtpSite::default()
    }
}

#[test]
fn local_listing_sorts_dirs_first_case_insensitively_and_caps_limit() {
    let dir = TestTempDir::new("browser_listing");
    std::fs::create_dir_all(dir.join("zeta_folder")).unwrap();
    std::fs::create_dir_all(dir.join("Alpha_folder")).unwrap();
    std::fs::write(dir.join("b_file.txt"), b"12345").unwrap();
    std::fs::write(dir.join("A_file.txt"), b"12").unwrap();

    let (entries, truncated) = list_local_dir(&dir.path_str(), DEFAULT_BROWSER_LIMIT).unwrap();
    assert!(!truncated);
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["Alpha_folder", "zeta_folder", "A_file.txt", "b_file.txt"]);
    assert!(entries[0].is_dir);
    assert!(entries[1].is_dir);
    assert!(!entries[2].is_dir);
    assert_eq!(entries[2].size, 2);
    assert_eq!(entries[3].size, 5);

    let (capped, truncated_cap) = list_local_dir(&dir.path_str(), 2).unwrap();
    assert!(truncated_cap);
    assert_eq!(capped.len(), 2);

    // UNC-protocol site delegates cleanly through list_remote -> list_local_dir.
    let mut unc_site = sample_site("unc");
    unc_site.remote_path = dir.path_str();
    let (unc_entries, unc_trunc) = list_remote(&unc_site, "", DEFAULT_BROWSER_LIMIT, None).unwrap();
    assert!(!unc_trunc);
    assert_eq!(unc_entries.len(), 4);
}

#[test]
fn parent_dir_and_format_bytes_cover_edge_cases() {
    assert_eq!(parent_dir("C:\\"), None);
    assert_eq!(parent_dir("C:\\Users\\Demo"), Some("C:\\Users".to_string()));
    assert_eq!(parent_dir("C:\\Users"), Some("C:\\".to_string()));
    assert_eq!(parent_dir("\\\\server\\share"), None);
    assert_eq!(
        parent_dir("\\\\server\\share\\dir\\leaf"),
        Some("\\\\server\\share\\dir".to_string())
    );
    assert_eq!(
        parent_dir("\\\\server\\share\\dir"),
        Some("\\\\server\\share".to_string())
    );

    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1024), "1.0 KB");
    assert_eq!(format_bytes(1024 * 1024 * 3 / 2), "1.5 MB");
    assert_eq!(format_bytes(1024u64 * 1024 * 1024 * 2), "2.0 GB");
}

#[test]
fn remote_browse_helpers_and_password_safety() {
    assert_eq!(pro_required_reason(&sample_site("ftp"), false), None);
    assert_eq!(pro_required_reason(&sample_site("ftps_explicit"), false), None);
    assert_eq!(pro_required_reason(&sample_site("nfs"), false), None);
    assert_eq!(pro_required_reason(&sample_site("unc"), false), None);
    assert_eq!(
        pro_required_reason(&sample_site("sftp"), false),
        Some("ftp.status.pro_required")
    );
    assert_eq!(
        pro_required_reason(&sample_site("webdav"), false),
        Some("ftp.status.pro_required")
    );
    assert_eq!(
        pro_required_reason(&sample_site("webdavs"), false),
        Some("ftp.status.pro_required")
    );
    assert_eq!(pro_required_reason(&sample_site("sftp"), true), None);

    assert_eq!(normalize_remote_path(""), "/");
    assert_eq!(normalize_remote_path("pub\\nested\\"), "/pub/nested");
    assert_eq!(join_remote_path("/", "sub"), "/sub");
    assert_eq!(join_remote_path("/pub", "/file.bin/"), "/pub/file.bin");
    assert_eq!(parent_remote_path("/"), None);
    assert_eq!(parent_remote_path("/pub"), Some("/".to_string()));
    assert_eq!(parent_remote_path("/pub/nested"), Some("/pub".to_string()));

    let mut ftps_explicit = sample_site("ftps_explicit");
    ftps_explicit.port = 21;
    ftps_explicit.encrypted_password = encrypt_password("s3cr3t!").expect("DPAPI encrypt");

    let display_url = build_site_url(&ftps_explicit, "/pub/archive.zip");
    assert!(!display_url.contains("s3cr3t!"));
    assert!(display_url.contains(":***@"));
    assert!(display_url.contains("files.example.test:21/pub/archive.zip"));

    let transfer_url = build_transfer_url(&ftps_explicit, "/pub/archive.zip");
    assert!(!transfer_url.contains("s3cr3t!"));
    assert_eq!(
        transfer_url,
        "ftps://deploy@files.example.test:21/pub/archive.zip"
    );
    assert_eq!(
        lookup_password("files.example.test", 21, "deploy").as_deref(),
        Some("s3cr3t!")
    );
    match RemoteEndpoint::parse(&transfer_url) {
        RemoteEndpoint::Ftp {
            host,
            port,
            user,
            pass,
            path,
            use_ssl,
        } => {
            assert_eq!(host, "files.example.test");
            assert_eq!(port, 21);
            assert!(use_ssl);
            assert_eq!(user.as_deref(), Some("deploy"));
            assert_eq!(pass.as_deref(), Some("s3cr3t!"));
            assert_eq!(path, "/pub/archive.zip");
        }
        other => panic!("expected Ftp endpoint, got {other:?}"),
    }
}

#[test]
fn search_palette_and_mounts_model_work_end_to_end() {
    let cmds = default_commands();
    assert!(!cmds.is_empty());
    let has_accelerator = |s: &str| {
        s.as_bytes()
            .windows(2)
            .any(|w| w[0] == b'&' && w[1].is_ascii_alphanumeric())
    };
    for cmd in &cmds {
        assert!(!cmd.label.trim().is_empty());
        assert!(!cmd.detail.trim().is_empty());
        assert!(!has_accelerator(&cmd.label), "mnemonic leaked in {}", cmd.label);
        assert!(!has_accelerator(&cmd.detail), "mnemonic leaked in {}", cmd.detail);
        if let SearchAction::OpenSettingsPage { page, .. } = cmd.action {
            assert!((0..=6).contains(&page));
        }
    }

    let files = vec![
        SearchFileItem {
            name: "ftp_backup.tar.gz".to_string(),
            path: "D:\\Archives\\ftp_backup.tar.gz".to_string(),
            in_composer: true,
            index: 0,
            browser_entry: None,
        },
        SearchFileItem {
            name: "readme.md".to_string(),
            path: "D:\\Docs\\readme.md".to_string(),
            in_composer: false,
            index: 1,
            browser_entry: Some((0, false)),
        },
    ];
    let hits = search("ftp", &files, &cmds, 8);
    assert!(hits.iter().any(|h| h.kind == SearchHitKind::Function));
    assert!(hits.iter().any(|h| h.kind == SearchHitKind::File && h.label == "ftp_backup.tar.gz"));

    let browser_hits = search("readme", &files, &cmds, 8);
    assert!(browser_hits.iter().any(|h| {
        h.action
            == SearchAction::SelectBrowserEntry {
                pane: 0,
                index: 1,
                is_dir: false,
            }
    }));

    let ts_hits = search("時間戳", &[], &cmds, 8);
    assert!(ts_hits.iter().any(|h| {
        h.action
            == SearchAction::OpenSettingsPage {
                page: 3,
                control_id: 1006,
            }
    }));

    assert_eq!(site_badge("ftp"), "FTP");
    assert_eq!(site_badge("ftps_explicit"), "FTPS");
    assert_eq!(site_badge("sftp"), "SFTP");
    assert_eq!(site_badge("webdavs"), "DAV");
    assert_eq!(site_badge("nfs"), "NFS");
    assert_eq!(site_badge("unc"), "UNC");

    let ftp_site = sample_site("ftp");
    let sftp_site = sample_site("sftp");
    let webdavs_site = sample_site("webdavs");
    let ftp_key = mount_identity(&ftp_site);
    let list = vec![
        (ftp_site.clone(), false),
        (sftp_site, true),
        (webdavs_site, false),
    ];

    let free_mounts = build_fluent_mounts(&list, Some(ftp_key.as_str()), false);
    assert_eq!(free_mounts.len(), 3);
    assert!(free_mounts[0].selected);
    assert_eq!(free_mounts[0].disabled_reason, None);
    assert!(!free_mounts[1].selected);
    assert!(free_mounts[1].disabled_reason.is_some());
    assert!(free_mounts[2].disabled_reason.is_some());

    let pro_mounts = build_fluent_mounts(&list, None, true);
    assert!(pro_mounts.iter().all(|m| m.disabled_reason.is_none()));

    let src = BrowserSource::Local {
        label: "C: (OS)".to_string(),
        root: "C:\\".to_string(),
        letter: Some('C'),
    };
    assert_eq!(src.display_name(), "C: (OS)");
    assert_eq!(src.initial_path(), "C:\\");
}
