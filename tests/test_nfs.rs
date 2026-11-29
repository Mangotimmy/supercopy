//! NFSv3 / MOUNTv3 protocol tests against an in-memory mock server — **no live network**.
//!
//! The mock implements the ONC RPC procedures the client uses (MNT/UMNT, GETATTR, LOOKUP,
//! CREATE, MKDIR, READ, WRITE, REMOVE, RMDIR, RENAME, READDIRPLUS/READDIR), so the whole path —
//! request encoding, reply parsing, path walking, streaming and engine routing — is exercised
//! without a real NFS server.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod common;

use common::TestTempDir;
use supercopy::core::engine::{failure_details, CopyEngine};
use supercopy::core::path_utils::is_remote_url;
use supercopy::core::relay::{clear_injected_relay_legs, inject_relay_legs, RelayLegs};
use supercopy::core::remote::nfs::client::NfsSession;
use supercopy::core::remote::nfs::protocol::{
    nfs3_status_message, parse_mount_reply, reply_status, FileHandle, NFS3ERR_ACCESS,
    NFS3ERR_NOENT, NFS3ERR_NOTSUPP, NF3DIR, NF3REG, NFS_PROGRAM, NFS_VERSION, NFSPROC3_CREATE,
    NFSPROC3_GETATTR, NFSPROC3_LOOKUP, NFSPROC3_MKDIR, NFSPROC3_READ, NFSPROC3_READDIR,
    NFSPROC3_READDIRPLUS, NFSPROC3_REMOVE, NFSPROC3_RENAME, NFSPROC3_RMDIR, NFSPROC3_WRITE,
    MOUNT_PROGRAM, MOUNT_VERSION, MOUNTPROC3_MNT, MOUNTPROC3_UMNT, NFS3ERR_OK,
};
use supercopy::core::remote::nfs::rpc::{RpcTransport, AUTH_UNIX};
use supercopy::core::remote::nfs::xdr::{
    put_bool, put_fixed_opaque, put_opaque, put_string, put_u32, put_u64, Reader,
};
use supercopy::core::remote::{NfsClient, RemoteEndpoint};
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{CopyOptions, JobItem, JobKind};
use windows::Win32::Foundation::HANDLE;

// ---------------------------------------------------------------------------------------------
// In-memory NFSv3 server
// ---------------------------------------------------------------------------------------------

fn fattr_bytes(directory: bool, size: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    put_u32(&mut bytes, if directory { NF3DIR } else { NF3REG });
    put_u32(&mut bytes, if directory { 0o040755 } else { 0o100644 });
    put_u32(&mut bytes, 1);
    put_u32(&mut bytes, 0);
    put_u32(&mut bytes, 0);
    put_u64(&mut bytes, size);
    put_u64(&mut bytes, size);
    put_u32(&mut bytes, 0);
    put_u32(&mut bytes, 0);
    put_u64(&mut bytes, 1);
    put_u64(&mut bytes, 42);
    for _ in 0..3 {
        put_u32(&mut bytes, 1_700_000_000);
        put_u32(&mut bytes, 0);
    }
    bytes
}

fn push_post_op_attr(bytes: &mut Vec<u8>, directory: bool, size: u64) {
    put_bool(bytes, true);
    bytes.extend_from_slice(&fattr_bytes(directory, size));
}

fn push_wcc_data(bytes: &mut Vec<u8>) {
    put_bool(bytes, false); // no pre-op attributes
    put_bool(bytes, false); // no post-op attributes
}

struct FakeNfs {
    dirs: HashSet<String>,
    files: HashMap<String, Vec<u8>>,
    handles: HashMap<Vec<u8>, String>,
    next_handle: u32,
    calls: Vec<u32>,
    readdirplus_supported: bool,
    deny_access: bool,
}

impl FakeNfs {
    fn new() -> Self {
        let mut dirs = HashSet::new();
        dirs.insert("/".to_string());
        let mut handles = HashMap::new();
        handles.insert(b"root".to_vec(), "/".to_string());
        Self {
            dirs,
            files: HashMap::new(),
            handles,
            next_handle: 1,
            calls: Vec::new(),
            readdirplus_supported: true,
            deny_access: false,
        }
    }

    fn handle_for(&mut self, path: &str) -> Vec<u8> {
        if let Some((handle, _)) = self.handles.iter().find(|(_, known)| *known == path) {
            return handle.clone();
        }
        let mut handle = vec![0u8; 4];
        handle.copy_from_slice(&self.next_handle.to_be_bytes());
        self.next_handle += 1;
        self.handles.insert(handle.clone(), path.to_string());
        handle
    }

    fn path_for(&self, handle: &[u8]) -> Result<String, String> {
        self.handles
            .get(handle)
            .cloned()
            .ok_or_else(|| "NFS: stale file handle in the mock server".to_string())
    }

    fn join(parent: &str, name: &str) -> String {
        if parent == "/" {
            format!("/{name}")
        } else {
            format!("{parent}/{name}")
        }
    }

    fn metadata(&self, path: &str) -> Option<(bool, u64)> {
        if self.dirs.contains(path) {
            return Some((true, 4096));
        }
        self.files
            .get(path)
            .map(|content| (false, content.len() as u64))
    }

    fn children(&self, path: &str) -> Vec<(String, bool, u64)> {
        let prefix = if path == "/" {
            "/".to_string()
        } else {
            format!("{path}/")
        };
        let mut entries = Vec::new();
        for directory in &self.dirs {
            if directory == path || !directory.starts_with(&prefix) {
                continue;
            }
            let rest = &directory[prefix.len()..];
            if !rest.is_empty() && !rest.contains('/') {
                entries.push((rest.to_string(), true, 4096));
            }
        }
        for (file, content) in &self.files {
            if !file.starts_with(&prefix) {
                continue;
            }
            let rest = &file[prefix.len()..];
            if !rest.is_empty() && !rest.contains('/') {
                entries.push((rest.to_string(), false, content.len() as u64));
            }
        }
        entries
    }

    fn ok(bytes: &mut Vec<u8>) {
        put_u32(bytes, NFS3ERR_OK);
    }

    fn error(bytes: &mut Vec<u8>, status: u32, with_dir_attrs: bool) {
        put_u32(bytes, status);
        put_bool(bytes, with_dir_attrs);
        if with_dir_attrs {
            bytes.extend_from_slice(&fattr_bytes(true, 4096));
        }
    }

    fn skip_sattr(reader: &mut Reader<'_>) -> Result<(), String> {
        // sattr3: mode/set + value, uid/set, gid/set, size/set + value, atime, mtime.
        if reader.bool()? {
            reader.u32()?;
        }
        let _uid_is_set = reader.bool()?;
        let _gid_is_set = reader.bool()?;
        if reader.bool()? {
            reader.u64()?;
        }
        for _ in 0..2 {
            let set_it = reader.u32()?;
            if set_it == 2 {
                reader.u32()?;
                reader.u32()?;
            }
        }
        Ok(())
    }

    fn call(&mut self, procedure: u32, args: &[u8]) -> Result<Vec<u8>, String> {
        self.calls.push(procedure);
        let mut reader = Reader::new(args);
        let mut out = Vec::new();
        match procedure {
            NFSPROC3_GETATTR => {
                let path = self.path_for(&reader.opaque_owned()?)?;
                if self.deny_access {
                    Self::error(&mut out, NFS3ERR_ACCESS, false);
                    return Ok(out);
                }
                let Some((directory, size)) = self.metadata(&path) else {
                    Self::error(&mut out, NFS3ERR_NOENT, false);
                    return Ok(out);
                };
                Self::ok(&mut out);
                out.extend_from_slice(&fattr_bytes(directory, size));
            }
            NFSPROC3_LOOKUP => {
                let parent = self.path_for(&reader.opaque_owned()?)?;
                let name = reader.string()?;
                let child = Self::join(&parent, &name);
                let Some((directory, size)) = self.metadata(&child) else {
                    Self::error(&mut out, NFS3ERR_NOENT, true);
                    return Ok(out);
                };
                let handle = self.handle_for(&child);
                Self::ok(&mut out);
                put_bool(&mut out, true);
                put_opaque(&mut out, &handle);
                push_post_op_attr(&mut out, directory, size);
                push_post_op_attr(&mut out, true, 4096);
            }
            NFSPROC3_CREATE => {
                let parent = self.path_for(&reader.opaque_owned()?)?;
                let name = reader.string()?;
                let _mode = reader.u32()?;
                Self::skip_sattr(&mut reader)?;
                let path = Self::join(&parent, &name);
                self.files.entry(path.clone()).or_default();
                let handle = self.handle_for(&path);
                Self::ok(&mut out);
                put_bool(&mut out, true);
                put_opaque(&mut out, &handle);
                push_post_op_attr(&mut out, false, 0);
                push_wcc_data(&mut out);
            }
            NFSPROC3_MKDIR => {
                let parent = self.path_for(&reader.opaque_owned()?)?;
                let name = reader.string()?;
                Self::skip_sattr(&mut reader)?;
                let path = Self::join(&parent, &name);
                self.dirs.insert(path.clone());
                let handle = self.handle_for(&path);
                Self::ok(&mut out);
                put_bool(&mut out, true);
                put_opaque(&mut out, &handle);
                push_post_op_attr(&mut out, true, 4096);
                push_wcc_data(&mut out);
            }
            NFSPROC3_READ => {
                let path = self.path_for(&reader.opaque_owned()?)?;
                let offset = reader.u64()? as usize;
                let count = reader.u32()? as usize;
                if self.deny_access {
                    Self::error(&mut out, NFS3ERR_ACCESS, false);
                    return Ok(out);
                }
                let content = self.files.get(&path).cloned().unwrap_or_default();
                let start = offset.min(content.len());
                let end = (start + count).min(content.len());
                let chunk = &content[start..end];
                Self::ok(&mut out);
                push_post_op_attr(&mut out, false, content.len() as u64);
                put_u32(&mut out, chunk.len() as u32);
                put_bool(&mut out, end >= content.len());
                put_opaque(&mut out, chunk);
            }
            NFSPROC3_WRITE => {
                let path = self.path_for(&reader.opaque_owned()?)?;
                let offset = reader.u64()? as usize;
                let _count = reader.u32()?;
                let _stable = reader.u32()?;
                let data = reader.opaque()?.to_vec();
                let content = self.files.entry(path).or_default();
                if content.len() < offset {
                    content.resize(offset, 0);
                }
                if content.len() < offset + data.len() {
                    content.resize(offset + data.len(), 0);
                }
                content[offset..offset + data.len()].copy_from_slice(&data);
                Self::ok(&mut out);
                push_wcc_data(&mut out);
                put_u32(&mut out, data.len() as u32);
                put_u32(&mut out, 2); // FILE_SYNC
                put_fixed_opaque(&mut out, &[0u8; 8]);
            }
            NFSPROC3_REMOVE => {
                let parent = self.path_for(&reader.opaque_owned()?)?;
                let name = reader.string()?;
                self.files.remove(&Self::join(&parent, &name));
                Self::ok(&mut out);
                push_wcc_data(&mut out);
            }
            NFSPROC3_RMDIR => {
                let parent = self.path_for(&reader.opaque_owned()?)?;
                let name = reader.string()?;
                self.dirs.remove(&Self::join(&parent, &name));
                Self::ok(&mut out);
                push_wcc_data(&mut out);
            }
            NFSPROC3_RENAME => {
                let from_parent = self.path_for(&reader.opaque_owned()?)?;
                let from_name = reader.string()?;
                let to_parent = self.path_for(&reader.opaque_owned()?)?;
                let to_name = reader.string()?;
                let from = Self::join(&from_parent, &from_name);
                let to = Self::join(&to_parent, &to_name);
                if let Some(content) = self.files.remove(&from) {
                    self.files.insert(to, content);
                }
                Self::ok(&mut out);
                push_wcc_data(&mut out);
                push_wcc_data(&mut out);
            }
            NFSPROC3_READDIRPLUS | NFSPROC3_READDIR => {
                let path = self.path_for(&reader.opaque_owned()?)?;
                if procedure == NFSPROC3_READDIRPLUS && !self.readdirplus_supported {
                    Self::error(&mut out, NFS3ERR_NOTSUPP, false);
                    return Ok(out);
                }
                let children = self.children(&path);
                Self::ok(&mut out);
                push_post_op_attr(&mut out, true, 4096);
                put_fixed_opaque(&mut out, &[0u8; 8]); // cookieverf
                for (index, (name, directory, size)) in children.iter().enumerate() {
                    put_bool(&mut out, true);
                    put_u64(&mut out, index as u64 + 1);
                    put_string(&mut out, name);
                    put_u64(&mut out, index as u64 + 1);
                    if procedure == NFSPROC3_READDIRPLUS {
                        push_post_op_attr(&mut out, *directory, *size);
                        put_bool(&mut out, false); // no handle (the client does not need it)
                    }
                }
                put_bool(&mut out, false); // end of the entry list
                put_bool(&mut out, true); // eof
            }
            other => {
                return Err(format!("mock NFS server: unsupported procedure {}", other));
            }
        }
        Ok(out)
    }
}

struct MockMount {
    server: Arc<Mutex<FakeNfs>>,
    seen_export: Arc<Mutex<Option<String>>>,
}

impl RpcTransport for MockMount {
    fn call(
        &mut self,
        program: u32,
        version: u32,
        procedure: u32,
        args: &[u8],
    ) -> Result<Vec<u8>, String> {
        assert_eq!(program, MOUNT_PROGRAM);
        assert_eq!(version, MOUNT_VERSION);
        match procedure {
            MOUNTPROC3_MNT => {
                let mut reader = Reader::new(args);
                let export = reader.string()?;
                *self.seen_export.lock().unwrap() = Some(export);
                let root = self.server.lock().unwrap().handle_for("/");
                let mut out = Vec::new();
                put_u32(&mut out, 0);
                put_opaque(&mut out, &root);
                put_u32(&mut out, 1);
                put_u32(&mut out, AUTH_UNIX);
                Ok(out)
            }
            MOUNTPROC3_UMNT => Ok(Vec::new()),
            other => Err(format!("mock MOUNT server: unsupported procedure {}", other)),
        }
    }
}

struct MockNfs {
    server: Arc<Mutex<FakeNfs>>,
}

impl RpcTransport for MockNfs {
    fn call(
        &mut self,
        program: u32,
        version: u32,
        procedure: u32,
        args: &[u8],
    ) -> Result<Vec<u8>, String> {
        assert_eq!(program, NFS_PROGRAM);
        assert_eq!(version, NFS_VERSION);
        self.server.lock().unwrap().call(procedure, args)
    }
}

struct FailingTransport;

impl RpcTransport for FailingTransport {
    fn call(&mut self, _: u32, _: u32, _: u32, _: &[u8]) -> Result<Vec<u8>, String> {
        Err("the network connection was reset".to_string())
    }
}

fn mounted_session() -> (NfsSession, Arc<Mutex<FakeNfs>>, Arc<Mutex<Option<String>>>) {
    let server = Arc::new(Mutex::new(FakeNfs::new()));
    let seen_export = Arc::new(Mutex::new(None));
    let session = NfsSession::mount_with(
        Box::new(MockMount {
            server: Arc::clone(&server),
            seen_export: Arc::clone(&seen_export),
        }),
        Box::new(MockNfs {
            server: Arc::clone(&server),
        }),
        "/export",
    )
    .expect("mount");
    (session, server, seen_export)
}

// ---------------------------------------------------------------------------------------------
// URL parsing and routing invariants
// ---------------------------------------------------------------------------------------------

#[test]
fn nfs_urls_parse_into_a_remote_nfsv3_endpoint() {
    match RemoteEndpoint::parse("nfs://nas.example.com/export/incoming/a.bin") {
        RemoteEndpoint::Nfs3 {
            host,
            port,
            mount_port,
            export,
            path,
            uid,
            gid,
        } => {
            assert_eq!(host, "nas.example.com");
            assert_eq!(port, 0);
            assert_eq!(mount_port, 0);
            assert_eq!(export, "/export");
            assert_eq!(path, "/incoming/a.bin");
            assert_eq!((uid, gid), (0, 0));
        }
        other => panic!("unexpected endpoint {other:?}"),
    }
    match RemoteEndpoint::parse(
        "NFS://nas:2049/volume1/data/dir/a%20b.bin?export=/volume1/data&mountport=20048&uid=1000&gid=100",
    ) {
        RemoteEndpoint::Nfs3 {
            port,
            mount_port,
            export,
            path,
            uid,
            gid,
            ..
        } => {
            assert_eq!(port, 2049);
            assert_eq!(mount_port, 20048);
            assert_eq!(export, "/volume1/data");
            assert_eq!(path, "/dir/a%20b.bin");
            assert_eq!((uid, gid), (1000, 100));
        }
        other => panic!("unexpected endpoint {other:?}"),
    }
    assert!(RemoteEndpoint::parse("nfs://nas/export/a").is_remote());
    assert!(RemoteEndpoint::parse("nfs://nas/export/a").is_nfs());
    assert!(is_remote_url("nfs://nas/export/a"));
    // An UNC path stays a local OS path (Client for NFS / SMB), not an NFSv3 endpoint.
    assert!(!RemoteEndpoint::parse(r"\\nas\export\a").is_remote());
}

#[test]
fn nfs_urls_never_reach_the_local_path_helpers() {
    let url = "nfs://nas/export/a";
    assert_eq!(
        supercopy::core::path_utils::normalize_path(url, false),
        url,
        "a remote URL must be returned verbatim, never normalised as a local path"
    );
    assert!(is_remote_url("NFS://NAS/EXPORT/A"));
    assert!(!is_remote_url(r"\\nas\export\a"));
}

// ---------------------------------------------------------------------------------------------
// Protocol round trips against the mock server
// ---------------------------------------------------------------------------------------------

#[test]
fn mount_uses_mountv3_and_getattr_returns_attributes() {
    let (mut session, server, seen_export) = mounted_session();
    assert_eq!(session.export(), "/export");
    assert_eq!(seen_export.lock().unwrap().as_deref(), Some("/export"));

    let root = session.stat("/").expect("stat root");
    assert!(root.is_directory());
    assert_eq!(root.size, 4096);

    session
        .create_directory_all("/reports/2026")
        .expect("mkdir -p");
    let created = session.stat("/reports/2026").expect("stat created dir");
    assert!(created.is_directory());
    assert_eq!(server.lock().unwrap().dirs.contains("/reports/2026"), true);
    let calls = server.lock().unwrap().calls.clone();
    assert!(calls.contains(&NFSPROC3_LOOKUP));
    assert!(calls.contains(&NFSPROC3_MKDIR));
    session.disconnect("test complete");
}

#[test]
fn streaming_round_trip_listing_rename_and_removal() {
    let temp = TestTempDir::new("nfs_mock");
    let local_upload = temp.join("upload.bin");
    let payload: Vec<u8> = (0..40_000u32).map(|index| (index % 251) as u8).collect();
    std::fs::write(&local_upload, &payload).unwrap();

    let (mut session, server, _) = mounted_session();
    session.set_buffer_size_kb(8); // several READ/WRITE rounds

    let mut progress = Vec::new();
    let uploaded = session
        .upload_file_streaming(
            local_upload.to_str().unwrap(),
            "/incoming/upload.bin",
            &AtomicBool::new(false),
            None,
            |bytes| progress.push(bytes),
        )
        .expect("upload");
    assert_eq!(uploaded, payload.len() as u64);
    assert!(!progress.is_empty());
    assert!(progress.windows(2).all(|pair| pair[0] < pair[1]), "progress must increase");
    {
        let server = server.lock().unwrap();
        assert_eq!(server.files.get("/incoming/upload.bin"), Some(&payload));
    }

    let entries = session.list_directory("/incoming").expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "upload.bin");
    assert!(!entries[0].is_directory);
    assert_eq!(entries[0].size, payload.len() as u64);

    session
        .rename_file("/incoming/upload.bin", "/incoming/renamed.bin")
        .expect("rename");
    {
        let server = server.lock().unwrap();
        assert!(!server.files.contains_key("/incoming/upload.bin"));
        assert_eq!(server.files.get("/incoming/renamed.bin"), Some(&payload));
    }

    let local_download = temp.join("download.bin");
    let mut download_progress = Vec::new();
    let downloaded = session
        .download_file_streaming(
            "/incoming/renamed.bin",
            local_download.to_str().unwrap(),
            &AtomicBool::new(false),
            None,
            |bytes| download_progress.push(bytes),
        )
        .expect("download");
    assert_eq!(downloaded, payload.len() as u64);
    assert_eq!(std::fs::read(&local_download).unwrap(), payload);
    assert!(download_progress.windows(2).all(|pair| pair[0] < pair[1]));

    session
        .remove_file("/incoming/renamed.bin")
        .expect("remove file");
    session
        .remove_directory("/incoming")
        .expect("remove directory");
    {
        let server = server.lock().unwrap();
        assert!(!server.files.contains_key("/incoming/renamed.bin"));
        assert!(!server.dirs.contains("/incoming"));
    }
    session.disconnect("test complete");
}

#[test]
fn readdirplus_falls_back_to_readdir_when_the_server_lacks_it() {
    let temp = TestTempDir::new("nfs_readdir");
    let local = temp.join("a.bin");
    std::fs::write(&local, b"abc").unwrap();

    let (mut session, server, _) = mounted_session();
    server.lock().unwrap().readdirplus_supported = false;
    session.create_directory_all("/files").expect("mkdir");
    session
        .upload_file(
            local.to_str().unwrap(),
            "/files/a.bin",
            &AtomicBool::new(false),
        )
        .expect("upload");
    let entries = session.list_directory("/files").expect("fallback listing");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "a.bin");
    let calls = server.lock().unwrap().calls.clone();
    assert!(calls.contains(&NFSPROC3_READDIRPLUS));
    assert!(calls.contains(&NFSPROC3_READDIR));
    session.disconnect("test complete");
}

#[test]
fn errors_are_honest_and_paths_cannot_escape_the_export() {
    let temp = TestTempDir::new("nfs_denied");
    let local = temp.join("x.bin");
    std::fs::write(&local, b"denied payload").unwrap();
    let (mut session, server, _) = mounted_session();
    let missing = session.stat("/nope").unwrap_err();
    assert!(missing.contains("no such file"), "{missing}");
    assert!(!missing.to_lowercase().contains("password"));

    // The mock denies access on every READ; the file and directory must exist first.
    session.create_directory_all("/incoming").expect("mkdir");
    session
        .upload_file(
            local.to_str().unwrap(),
            "/incoming/x.bin",
            &AtomicBool::new(false),
        )
        .expect("seed file");
    server.lock().unwrap().deny_access = true;
    let denied = session
        .download_file(
            "/incoming/x.bin",
            local.to_str().unwrap(),
            &AtomicBool::new(false),
        )
        .unwrap_err();
    assert!(denied.contains("permission denied"), "{denied}");
    assert!(!denied.to_lowercase().contains("password"));

    assert!(session.stat("/../etc/passwd").is_err());
    assert!(session.stat("/a/../../b").is_err());

    let transport_error = NfsSession::mount_with(
        Box::new(MockMount {
            server: Arc::clone(&server),
            seen_export: Arc::new(Mutex::new(None)),
        }),
        Box::new(FailingTransport),
        "/export",
    );
    // The mount itself succeeds; the first NFS call reports the transport failure.
    if let Ok(mut session) = transport_error {
        let error = session.stat("/").unwrap_err();
        assert!(error.contains("network connection was reset"), "{error}");
    }
}

#[test]
fn cancel_during_a_download_removes_the_partial_file() {
    let temp = TestTempDir::new("nfs_cancel");
    let (mut session, _, _) = mounted_session();
    session.create_directory_all("/data").expect("mkdir");
    let source = temp.join("source.bin");
    std::fs::write(&source, vec![7u8; 64 * 1024]).unwrap();
    session
        .upload_file(source.to_str().unwrap(), "/data/source.bin", &AtomicBool::new(false))
        .expect("seed upload");
    session.set_buffer_size_kb(8);

    let local = temp.join("partial.bin");
    let cancel = AtomicBool::new(false);
    let error = session
        .download_file_streaming(
            "/data/source.bin",
            local.to_str().unwrap(),
            &cancel,
            None,
            |_| {
                cancel.store(true, Ordering::SeqCst);
            },
        )
        .unwrap_err();
    assert!(error.contains("cancelled"), "{error}");
    assert!(!local.exists(), "a cancelled download must not leave a partial file");
    session.disconnect("test complete");
}

#[test]
fn mnt_failure_is_reported_with_the_export_name() {
    struct RefusingMount;
    impl RpcTransport for RefusingMount {
        fn call(&mut self, program: u32, _: u32, procedure: u32, _: &[u8]) -> Result<Vec<u8>, String> {
            assert_eq!(program, MOUNT_PROGRAM);
            assert_eq!(procedure, MOUNTPROC3_MNT);
            let mut out = Vec::new();
            put_u32(&mut out, supercopy::core::remote::nfs::protocol::MNT3ERR_NOENT);
            Ok(out)
        }
    }
    let error = match NfsSession::mount_with(
        Box::new(RefusingMount),
        Box::new(FailingTransport),
        "/missing-export",
    ) {
        Ok(_) => panic!("the mount must fail"),
        Err(error) => error,
    };
    assert!(error.contains("/missing-export"), "{error}");
    assert!(error.contains("does not exist"), "{error}");
}

#[test]
fn mount_reply_parsing_rejects_hostile_shapes() {
    let mut body = Vec::new();
    put_u32(&mut body, NFS3ERR_OK);
    put_u32(&mut body, 65); // handle longer than NFS3_FHSIZE
    assert!(parse_mount_reply(&body).is_err());
    assert_eq!(reply_status(&body), Some(NFS3ERR_OK));
    assert_eq!(reply_status(&[]), None);
    assert!(FileHandle::new(Vec::new()).is_err());
    assert!(nfs3_status_message(NFS3ERR_NOENT).contains("no such file"));
}

// ---------------------------------------------------------------------------------------------
// Engine routing (relay is injected; no network)
// ---------------------------------------------------------------------------------------------

struct OkLegs {
    log: Arc<Mutex<Vec<String>>>,
}

impl RelayLegs for OkLegs {
    fn download(
        &mut self,
        staging_path: &str,
        _cancel: &AtomicBool,
        _pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        self.log.lock().unwrap().push("download".to_string());
        let payload = b"nfs relay payload";
        std::fs::write(staging_path, payload).map_err(|error| error.to_string())?;
        progress(payload.len() as u64);
        Ok(payload.len() as u64)
    }
    fn upload(
        &mut self,
        staging_path: &str,
        _cancel: &AtomicBool,
        _pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        self.log.lock().unwrap().push("upload".to_string());
        let bytes = std::fs::read(staging_path).map_err(|error| error.to_string())?;
        progress(bytes.len() as u64);
        Ok(bytes.len() as u64)
    }
    fn delete_source(&mut self) -> Result<(), String> {
        self.log.lock().unwrap().push("delete-source".to_string());
        Ok(())
    }
}

#[test]
fn engine_routes_nfs_remote_to_remote_through_the_relay() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let factory_log = Arc::clone(&log);
    inject_relay_legs(Arc::new(move || {
        Box::new(OkLegs {
            log: Arc::clone(&factory_log),
        })
    }));
    let pairs = [
        (
            "nfs://source.invalid/export/in/a.bin",
            "ftp://bob:hunter2@destination.invalid/out/b.bin",
        ),
        (
            "ftp://alice:secret@source.invalid/in/a.bin",
            "nfs://destination.invalid/export/out/b.bin",
        ),
        (
            "sftp://alice:secret@source.invalid/in/a.bin",
            "nfs://destination.invalid/export/out/b.bin",
        ),
        (
            "nfs://source.invalid/export/in/a.bin",
            "webdavs://bob:hunter2@destination.invalid/out/b.bin",
        ),
    ];
    for (index, (source, destination)) in pairs.into_iter().enumerate() {
        let mut engine = CopyEngine::new();
        let item = JobItem {
            id: index as u64 + 1,
            source: source.to_string(),
            destination: destination.to_string(),
            size: 19,
            kind: JobKind::Copy,
            ..Default::default()
        };
        assert!(engine.start(&[item], &CopyOptions::default()));
        engine.wait();
        assert_eq!(
            engine.state(),
            EngineState::Completed,
            "{source} -> {destination}: {:?}",
            failure_details()
        );
    }
    clear_injected_relay_legs();
    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["download", "upload", "download", "upload", "download", "upload", "download", "upload"]
    );
}

#[test]
fn directory_item_dispatches_without_touching_local_apis() {
    let source = RemoteEndpoint::parse("nfs://nas/export/remote/dir");
    let destination = RemoteEndpoint::parse("C:\\local\\dir");
    assert!(source.is_remote());
    assert!(!destination.is_remote());
    assert_eq!(
        supercopy::core::relay::remote_endpoint_path(&source),
        "/remote/dir"
    );
    let renamed = supercopy::core::relay::remote_endpoint_with_path(&source, "/remote/newdir");
    assert!(renamed.is_nfs());
    assert_eq!(
        supercopy::core::relay::remote_endpoint_path(&renamed),
        "/remote/newdir"
    );
    let url = supercopy::core::relay::remote_endpoint_url(&source).expect("URL form");
    // The URL round-trips through the parser with the same export and path.
    match RemoteEndpoint::parse(&url) {
        RemoteEndpoint::Nfs3 { export, path, .. } => {
            assert_eq!(export, "/export");
            assert_eq!(path, "/remote/dir");
        }
        other => panic!("unexpected endpoint {other:?}"),
    }
}

#[test]
fn nfs_client_and_session_types_stay_public_for_the_engine() {
    // The engine resolves its client through these public seams.
    let _ = NfsClient::new().expect("client");
    let (session, _, _) = mounted_session();
    assert_eq!(session.export(), "/export");
    assert!(!session.root_handle().as_bytes().is_empty());
}
