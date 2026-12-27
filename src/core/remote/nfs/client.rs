//! NFSv3 client over ONC RPC (MOUNTv3 root lookup + NFSv3 procedures).
//!
//! A session is bound to one export: [`NfsSession::connect`] asks `mountd` for the export's root
//! file handle, then resolves paths *inside* the export by walking components with LOOKUP. The
//! public API mirrors [`crate::core::remote::ftp::FtpSession`] and
//! [`crate::core::remote::ssh::sftp::SftpSession`] so the engine can treat every remote protocol
//! the same way: streaming download/upload with progress + pause + cancel, listing, mkdir/rmdir,
//! remove and rename.
//!
//! Notes:
//! - Only TCP transport is implemented. NFSv3 over UDP exists but is not offered here.
//! - `AUTH_UNIX` is used for both `mountd` and `nfsd`; the uid/gid come from the `nfs://` URL
//!   query (`?uid=&gid=`), the environment (`SUPERCOPY_NFS_UID` / `SUPERCOPY_NFS_GID`) or 0.
//! - Writes are `FILE_SYNC`, so no separate COMMIT round trip is needed.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::WaitForSingleObject;

use super::protocol::{
    encode_create_args, encode_dirop_args, encode_getattr_args, encode_mkdir_args,
    encode_mount_args, encode_read_args, encode_readdir_args, encode_readdirplus_args,
    encode_rename_args, encode_umount_args, encode_write_args, parse_create_reply,
    parse_export_reply, parse_getattr_reply, parse_lookup_reply, parse_mount_reply,
    parse_read_reply, parse_readdir_reply, parse_readdirplus_reply, parse_remove_reply,
    parse_rename_reply, parse_write_reply, reply_status, FileHandle, MountResult, NfsAttrs,
    NfsEntry, ReadResult, WriteResult, FILE_SYNC, MOUNT_PROGRAM, MOUNT_VERSION, MOUNTPROC3_EXPORT,
    MOUNTPROC3_MNT, MOUNTPROC3_UMNT, NFSPROC3_CREATE, NFSPROC3_GETATTR, NFSPROC3_LOOKUP,
    NFSPROC3_MKDIR, NFSPROC3_READ, NFSPROC3_READDIR, NFSPROC3_READDIRPLUS, NFSPROC3_REMOVE,
    NFSPROC3_RENAME, NFSPROC3_RMDIR, NFSPROC3_WRITE, NFS3ERR_NOTSUPP, NFS_PROGRAM, NFS_VERSION,
};
use super::rpc::{resolve_port, RpcAuth, RpcTransport, TcpTransport};

/// NFS server port used when `rpcbind` cannot be reached.
pub const DEFAULT_NFS_PORT: u16 = 2049;
/// `mountd` port used when `rpcbind` cannot be reached (the Linux/BSD default for MOUNTv3).
pub const DEFAULT_MOUNT_PORT: u16 = 20_048;
/// Per-RPC timeout.
pub const NFS_TIMEOUT_SECS: u64 = 30;
/// Largest READ/WRITE payload this client asks for.
pub const MAX_TRANSFER_CHUNK: usize = 1024 * 1024;
/// Smallest READ/WRITE payload.
pub const MIN_TRANSFER_CHUNK: usize = 8 * 1024;
/// Maximum number of directory entries accepted from one listing.
const MAX_LISTING_ENTRIES: usize = 1_000_000;

/// NFSv3 client factory, mirroring [`crate::core::remote::ftp::FtpClient`].
#[derive(Default)]
pub struct NfsClient;

impl NfsClient {
    /// Creates the (stateless) client.
    pub fn new() -> Result<Self, String> {
        Ok(Self)
    }

    /// Mounts `export` on `host` and returns a session rooted at that export.
    ///
    /// `port`/`mount_port` are `0` when the URL does not pin them; the portmapper is consulted and
    /// [`DEFAULT_NFS_PORT`] / [`DEFAULT_MOUNT_PORT`] are the fallbacks.
    pub fn connect(
        &self,
        host: &str,
        port: u16,
        mount_port: u16,
        export: &str,
        uid: u32,
        gid: u32,
    ) -> Result<NfsSession, String> {
        NfsSession::connect(host, port, mount_port, export, uid, gid)
    }

    /// Mounts `export` on `host` honoring a custom per-RPC timeout in seconds.
    pub fn connect_with_timeout(
        &self,
        host: &str,
        port: u16,
        mount_port: u16,
        export: &str,
        uid: u32,
        gid: u32,
        timeout_secs: u64,
    ) -> Result<NfsSession, String> {
        NfsSession::connect_with_timeout(host, port, mount_port, export, uid, gid, timeout_secs)
    }

    /// Queries `MOUNTPROC3_EXPORT` (RFC 1813) on `host` to list exported directories for UI suggestions.
    pub fn list_exports(&self, host: &str, timeout_secs: u64) -> Result<Vec<String>, String> {
        let timeout = Duration::from_secs(timeout_secs.clamp(2, 30));
        let mount_port = resolve_port(
            host,
            0,
            MOUNT_PROGRAM,
            MOUNT_VERSION,
            DEFAULT_MOUNT_PORT,
            timeout,
        );
        let mut mount = TcpTransport::connect(host, mount_port, timeout, RpcAuth::unix(0, 0))
            .map_err(|e| format!("NFS MOUNT service connection to {host}:{mount_port} failed: {e}"))?;
        let body = mount
            .call(MOUNT_PROGRAM, MOUNT_VERSION, MOUNTPROC3_EXPORT, &[])
            .map_err(|e| format!("NFS MOUNTPROC3_EXPORT failed: {e}"))?;
        parse_export_reply(&body)
    }
}

/// A mounted NFSv3 export.
pub struct NfsSession {
    mount: Box<dyn RpcTransport>,
    nfs: Box<dyn RpcTransport>,
    export: String,
    root: FileHandle,
    buffer_size_kb: u32,
    disconnected: bool,
}

impl NfsSession {
    /// Connects the MOUNT and NFS transports and performs `MOUNTPROC3_MNT` on `export`.
    pub fn connect(
        host: &str,
        port: u16,
        mount_port: u16,
        export: &str,
        uid: u32,
        gid: u32,
    ) -> Result<Self, String> {
        Self::connect_with_timeout(host, port, mount_port, export, uid, gid, NFS_TIMEOUT_SECS)
    }

    /// Connects the MOUNT and NFS transports with an explicit per-RPC timeout in seconds.
    pub fn connect_with_timeout(
        host: &str,
        port: u16,
        mount_port: u16,
        export: &str,
        uid: u32,
        gid: u32,
        timeout_secs: u64,
    ) -> Result<Self, String> {
        let timeout = Duration::from_secs(timeout_secs.clamp(3, 300));
        let mount_port = resolve_port(
            host,
            mount_port,
            MOUNT_PROGRAM,
            MOUNT_VERSION,
            DEFAULT_MOUNT_PORT,
            timeout,
        );
        let nfs_port = resolve_port(host, port, NFS_PROGRAM, NFS_VERSION, DEFAULT_NFS_PORT, timeout);
        let auth = RpcAuth::unix(uid, gid);
        let mount = TcpTransport::connect(host, mount_port, timeout, auth.clone()).map_err(|error| {
            format!(
                "NFS MOUNT service connection to {}:{} failed: {}",
                host, mount_port, error
            )
        })?;
        let nfs = TcpTransport::connect(host, nfs_port, timeout, auth).map_err(|error| {
            format!(
                "NFS service connection to {}:{} failed: {}",
                host, nfs_port, error
            )
        })?;
        Self::mount_with(Box::new(mount), Box::new(nfs), export)
    }

    /// Performs the MOUNTv3 exchange over an already connected transport pair.
    ///
    /// This is the seam tests use to drive the whole protocol with an in-memory mock server.
    pub fn mount_with(
        mut mount: Box<dyn RpcTransport>,
        nfs: Box<dyn RpcTransport>,
        export: &str,
    ) -> Result<Self, String> {
        let body = mount
            .call(MOUNT_PROGRAM, MOUNT_VERSION, MOUNTPROC3_MNT, &encode_mount_args(export))
            .map_err(|error| format!("NFS MOUNT request for '{}' failed: {}", export, error))?;
        let MountResult { root, auth_flavors } = parse_mount_reply(&body)
            .map_err(|error| format!("NFS mount of '{}' failed: {}", export, error))?;
        if !auth_flavors.is_empty() && !auth_flavors.contains(&super::rpc::AUTH_UNIX) && !auth_flavors.contains(&super::rpc::AUTH_NULL) {
            // The server only offers flavors this client does not implement (e.g. Kerberos).
            return Err(format!(
                "NFS mount of '{}' failed: the server requires an authentication flavor this client does not support (offered: {:?})",
                export, auth_flavors
            ));
        }
        Ok(Self {
            mount,
            nfs,
            export: export.to_string(),
            root,
            buffer_size_kb: 1024,
            disconnected: false,
        })
    }

    /// The mounted export path.
    pub fn export(&self) -> &str {
        &self.export
    }

    /// The export's root file handle (MOUNTv3 `MNT` result).
    pub fn root_handle(&self) -> &FileHandle {
        &self.root
    }

    /// Sets the transfer buffer size (KiB) used by the streaming read/write loops.
    pub fn set_buffer_size_kb(&mut self, buffer_size_kb: u32) {
        self.buffer_size_kb = buffer_size_kb;
    }

    fn transfer_chunk_size(&self) -> usize {
        ((self.buffer_size_kb as usize) * 1024).clamp(MIN_TRANSFER_CHUNK, MAX_TRANSFER_CHUNK)
    }

    fn call_nfs(&mut self, procedure: u32, args: &[u8], operation: &str, path: &str) -> Result<Vec<u8>, String> {
        self.nfs
            .call(NFS_PROGRAM, NFS_VERSION, procedure, args)
            .map_err(|error| format!("NFS {} '{}' failed: {}", operation, path, error))
    }

    /// Resolves a path inside the export to a file handle, walking one LOOKUP per component.
    pub fn resolve(&mut self, path: &str) -> Result<FileHandle, String> {
        let components = path_components(path)?;
        let mut current = self.root.clone();
        let mut traversed = String::new();
        for component in components {
            traversed.push('/');
            traversed.push_str(&component);
            let body = self.call_nfs(
                NFSPROC3_LOOKUP,
                &encode_dirop_args(&current, &component),
                "LOOKUP",
                &traversed,
            )?;
            let (handle, _attributes) = parse_lookup_reply(&body).map_err(|error| {
                format!("NFS LOOKUP '{}' failed: {}", traversed, error)
            })?;
            current = handle;
        }
        Ok(current)
    }

    /// Returns the `fattr3` of `path`.
    pub fn stat(&mut self, path: &str) -> Result<NfsAttrs, String> {
        let handle = self.resolve(path)?;
        let body = self.call_nfs(
            NFSPROC3_GETATTR,
            &encode_getattr_args(&handle),
            "GETATTR",
            path,
        )?;
        parse_getattr_reply(&body).map_err(|error| format!("NFS GETATTR '{}' failed: {}", path, error))
    }

    /// Returns the size of a remote file.
    pub fn file_size(&mut self, path: &str) -> Result<u64, String> {
        Ok(self.stat(path)?.size)
    }

    /// Lists a directory, preferring `READDIRPLUS` and falling back to `READDIR`.
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<NfsEntry>, String> {
        let handle = self.resolve(path)?;
        let mut entries: Vec<NfsEntry> = Vec::new();
        let mut cookie = 0u64;
        let mut verifier = [0u8; 8];
        let mut use_readdirplus = true;
        loop {
            let body = if use_readdirplus {
                self.call_nfs(
                    NFSPROC3_READDIRPLUS,
                    &encode_readdirplus_args(&handle, cookie, &verifier, 4096, 1 << 20),
                    "READDIRPLUS",
                    path,
                )?
            } else {
                self.call_nfs(
                    NFSPROC3_READDIR,
                    &encode_readdir_args(&handle, cookie, &verifier, 1 << 20),
                    "READDIR",
                    path,
                )?
            };
            if use_readdirplus && reply_status(&body) == Some(NFS3ERR_NOTSUPP) {
                use_readdirplus = false;
                entries.clear();
                cookie = 0;
                verifier = [0u8; 8];
                continue;
            }
            let listing = if use_readdirplus {
                parse_readdirplus_reply(&body)
                    .map_err(|error| format!("NFS READDIRPLUS '{}' failed: {}", path, error))?
            } else {
                parse_readdir_reply(&body)
                    .map_err(|error| format!("NFS READDIR '{}' failed: {}", path, error))?
            };
            let page_len = listing.entries.len();
            if page_len == 0 && !listing.eof {
                // A server that returns an empty page without EOF would loop forever.
                return Err(format!(
                    "NFS READDIRPLUS '{}' failed: the server returned an empty page without EOF",
                    path
                ));
            }
            verifier = listing.cookieverf;
            cookie = listing.entries.last().map(|entry| entry.cookie).unwrap_or(cookie);
            entries.extend(listing.entries);
            if entries.len() > MAX_LISTING_ENTRIES {
                return Err(format!(
                    "NFS READDIRPLUS '{}' failed: the server returned an implausible number of entries",
                    path
                ));
            }
            if listing.eof {
                break;
            }
            if cookie == 0 {
                break;
            }
        }
        Ok(entries)
    }

    /// `MKDIR` one directory. Returns an error when the path already exists.
    pub fn create_directory(&mut self, path: &str) -> Result<(), String> {
        let (parent, name) = parent_and_name(path)?;
        let parent_handle = self.resolve(&parent)?;
        let body = self.call_nfs(
            NFSPROC3_MKDIR,
            &encode_mkdir_args(&parent_handle, &name, 0o755),
            "MKDIR",
            path,
        )?;
        parse_create_reply(&body).map_err(|error| format!("NFS MKDIR '{}' failed: {}", path, error))?;
        Ok(())
    }

    /// Creates every missing directory on the way to `path` (idempotent).
    pub fn create_directory_all(&mut self, path: &str) -> Result<(), String> {
        let components = path_components(path)?;
        let mut current = self.root.clone();
        let mut traversed = String::new();
        for component in components {
            traversed.push('/');
            traversed.push_str(&component);
            let body = self.call_nfs(
                NFSPROC3_LOOKUP,
                &encode_dirop_args(&current, &component),
                "LOOKUP",
                &traversed,
            )?;
            match parse_lookup_reply(&body) {
                Ok((handle, attributes)) => {
                    if let Some(attributes) = attributes {
                        if !attributes.is_directory() {
                            return Err(format!(
                                "NFS MKDIR '{}' failed: the path exists and is not a directory",
                                traversed
                            ));
                        }
                    }
                    current = handle;
                }
                Err(error) if error.contains("no such file") => {
                    let body = self.call_nfs(
                        NFSPROC3_MKDIR,
                        &encode_mkdir_args(&current, &component, 0o755),
                        "MKDIR",
                        &traversed,
                    )?;
                    match parse_create_reply(&body) {
                        Ok(Some(handle)) => current = handle,
                        Ok(None) => current = self.resolve(&traversed)?,
                        Err(mkdir_error) => {
                            return Err(format!(
                                "NFS MKDIR '{}' failed: {}",
                                traversed, mkdir_error
                            ))
                        }
                    }
                }
                Err(error) => {
                    return Err(format!("NFS LOOKUP '{}' failed: {}", traversed, error));
                }
            }
        }
        Ok(())
    }

    /// Removes one remote file.
    pub fn remove_file(&mut self, path: &str) -> Result<(), String> {
        let (parent, name) = parent_and_name(path)?;
        let parent_handle = self.resolve(&parent)?;
        let body = self.call_nfs(
            NFSPROC3_REMOVE,
            &encode_dirop_args(&parent_handle, &name),
            "REMOVE",
            path,
        )?;
        parse_remove_reply(&body).map_err(|error| format!("NFS REMOVE '{}' failed: {}", path, error))
    }

    /// Alias kept so the engine can call the same method name for every remote protocol.
    pub fn delete_file(&mut self, path: &str) -> Result<(), String> {
        self.remove_file(path)
    }

    /// Removes one remote directory.
    pub fn remove_directory(&mut self, path: &str) -> Result<(), String> {
        let (parent, name) = parent_and_name(path)?;
        let parent_handle = self.resolve(&parent)?;
        let body = self.call_nfs(
            NFSPROC3_RMDIR,
            &encode_dirop_args(&parent_handle, &name),
            "RMDIR",
            path,
        )?;
        parse_remove_reply(&body).map_err(|error| format!("NFS RMDIR '{}' failed: {}", path, error))
    }

    /// Renames a file or directory inside the export.
    pub fn rename_file(&mut self, old_path: &str, new_path: &str) -> Result<(), String> {
        let (from_parent, from_name) = parent_and_name(old_path)?;
        let (to_parent, to_name) = parent_and_name(new_path)?;
        let from_handle = self
            .resolve(&from_parent)
            .map_err(|error| format!("NFS RENAME '{}' -> '{}' failed: {}", old_path, new_path, error))?;
        let to_handle = self
            .resolve(&to_parent)
            .map_err(|error| format!("NFS RENAME '{}' -> '{}' failed: {}", old_path, new_path, error))?;
        let body = self.call_nfs(
            NFSPROC3_RENAME,
            &encode_rename_args(&from_handle, &from_name, &to_handle, &to_name),
            "RENAME",
            old_path,
        )?;
        parse_rename_reply(&body)
            .map_err(|error| format!("NFS RENAME '{}' -> '{}' failed: {}", old_path, new_path, error))
    }

    fn read_chunk(
        &mut self,
        handle: &FileHandle,
        offset: u64,
        count: usize,
        path: &str,
    ) -> Result<ReadResult, String> {
        let body = self.call_nfs(
            NFSPROC3_READ,
            &encode_read_args(handle, offset, count as u32),
            "READ",
            path,
        )?;
        let result = parse_read_reply(&body)
            .map_err(|error| format!("NFS READ '{}' at offset {} failed: {}", path, offset, error))?;
        if result.data.len() > count {
            return Err(format!(
                "NFS READ '{}' at offset {} failed: the server returned more bytes than requested",
                path, offset
            ));
        }
        Ok(result)
    }

    fn write_chunk(
        &mut self,
        handle: &FileHandle,
        offset: u64,
        data: &[u8],
        path: &str,
    ) -> Result<WriteResult, String> {
        let body = self.call_nfs(
            NFSPROC3_WRITE,
            &encode_write_args(handle, offset, data, FILE_SYNC),
            "WRITE",
            path,
        )?;
        let result = parse_write_reply(&body)
            .map_err(|error| format!("NFS WRITE '{}' at offset {} failed: {}", path, offset, error))?;
        if result.count as usize != data.len() {
            return Err(format!(
                "NFS WRITE '{}' at offset {} failed: the server wrote {} of {} bytes",
                path,
                offset,
                result.count,
                data.len()
            ));
        }
        Ok(result)
    }

    fn wait_if_paused(pause: Option<HANDLE>, cancel: &AtomicBool) {
        if let Some(pause) = pause {
            if !pause.is_invalid() {
                while !cancel.load(Ordering::SeqCst) {
                    // SAFETY: the handle is a valid Win32 pause event owned by the caller.
                    let r = unsafe { WaitForSingleObject(pause, 50) };
                    if r == windows::Win32::Foundation::WAIT_OBJECT_0 {
                        break;
                    }
                }
            }
        }
    }

    /// Streams a remote file to a local path with progress, pause and cancel.
    ///
    /// A failed or cancelled transfer removes the local file **only when this call created it**:
    /// deleting a pre-existing destination would destroy the data the caller still has (the t9
    /// finding). The engine downloads through its own staging sibling, so its destination is never
    /// touched here.
    pub fn download_file_streaming<F>(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        if let Some(parent) = Path::new(local_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let pre_existed = Path::new(local_path).exists();
        let handle = match self.resolve(remote_path) {
            Ok(handle) => handle,
            Err(error) => {
                discard_local_file(local_path, pre_existed);
                return Err(error);
            }
        };
        let mut file = match std::fs::File::create(local_path) {
            Ok(file) => file,
            Err(error) => return Err(format!("Cannot create local file {}: {}", local_path, error)),
        };
        let chunk_size = self.transfer_chunk_size();
        let mut offset = 0u64;
        loop {
            if cancel.load(Ordering::SeqCst) {
                drop(file);
                discard_local_file(local_path, pre_existed);
                return Err("Operation cancelled".to_string());
            }
            Self::wait_if_paused(pause, cancel);
            if cancel.load(Ordering::SeqCst) {
                drop(file);
                discard_local_file(local_path, pre_existed);
                return Err("Operation cancelled".to_string());
            }
            let read = match self.read_chunk(&handle, offset, chunk_size, remote_path) {
                Ok(read) => read,
                Err(error) => {
                    drop(file);
                    discard_local_file(local_path, pre_existed);
                    return Err(error);
                }
            };
            if read.data.is_empty() {
                break;
            }
            if let Err(error) = file.write_all(&read.data) {
                drop(file);
                discard_local_file(local_path, pre_existed);
                return Err(format!("Error writing local file: {}", error));
            }
            offset += read.data.len() as u64;
            on_progress(offset);
            if read.eof {
                break;
            }
        }
        if let Err(error) = file.flush() {
            drop(file);
            discard_local_file(local_path, pre_existed);
            return Err(format!("Error flushing local file: {}", error));
        }
        Ok(offset)
    }

    /// Streams a local file to a remote path with progress, pause and cancel.
    ///
    /// Parent directories are created (like the SFTP and FTP paths). A cancelled or failed upload
    /// removes the partial remote file **only when this call created it** — a pre-existing
    /// destination is never deleted (the t9 finding).
    pub fn upload_file_streaming<F>(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        let (parent, name) = parent_and_name(remote_path)?;
        if parent != "/" {
            let _ = self.create_directory_all(&parent);
        }
        // CREATE (UNCHECKED) truncates an existing file, so remember whether this call owns the
        // remote path: a cancelled/failed upload must only remove the file it created, never a
        // pre-existing destination (the t9 finding).
        let remote_pre_existed = self.stat(remote_path).is_ok();
        let parent_handle = self.resolve(&parent)?;
        let body = self.call_nfs(
            NFSPROC3_CREATE,
            &encode_create_args(&parent_handle, &name, 0o644, Some(0)),
            "CREATE",
            remote_path,
        )?;
        let handle = match parse_create_reply(&body)
            .map_err(|error| format!("NFS CREATE '{}' failed: {}", remote_path, error))?
        {
            Some(handle) => handle,
            None => self.resolve(remote_path)?,
        };
        let mut source = std::fs::File::open(local_path)
            .map_err(|error| format!("Cannot open local file {}: {}", local_path, error))?;
        let chunk_size = self.transfer_chunk_size();
        let mut offset = 0u64;
        let mut buffer = vec![0u8; chunk_size];
        loop {
            if cancel.load(Ordering::SeqCst) {
                discard_remote_file(self, remote_path, remote_pre_existed);
                return Err("Operation cancelled".to_string());
            }
            Self::wait_if_paused(pause, cancel);
            if cancel.load(Ordering::SeqCst) {
                discard_remote_file(self, remote_path, remote_pre_existed);
                return Err("Operation cancelled".to_string());
            }
            let read = match source.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) => {
                    discard_remote_file(self, remote_path, remote_pre_existed);
                    return Err(format!("Error reading local file: {}", error));
                }
            };
            if let Err(error) = self.write_chunk(&handle, offset, &buffer[..read], remote_path) {
                discard_remote_file(self, remote_path, remote_pre_existed);
                return Err(error);
            }
            offset += read as u64;
            on_progress(offset);
        }
        Ok(offset)
    }

    /// Simple download helper without progress (mirrors `FtpSession::download_file`).
    pub fn download_file(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancel: &AtomicBool,
    ) -> Result<u64, String> {
        self.download_file_streaming(remote_path, local_path, cancel, None, |_| {})
    }

    /// Simple upload helper without progress (mirrors `FtpSession::upload_file`).
    pub fn upload_file(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
    ) -> Result<u64, String> {
        self.upload_file_streaming(local_path, remote_path, cancel, None, |_| {})
    }

    /// Sends `MOUNTPROC3_UMNT` (best effort) and closes the session.
    pub fn disconnect(&mut self, reason: &str) {
        if self.disconnected {
            return;
        }
        let _ = reason;
        let _ = self
            .mount
            .call(MOUNT_PROGRAM, MOUNT_VERSION, MOUNTPROC3_UMNT, &encode_umount_args(&self.export));
        self.disconnected = true;
    }
}

impl Drop for NfsSession {
    fn drop(&mut self) {
        self.disconnect("NFS session closed");
    }
}

/// Removes a local download file only when this transfer created it.
///
/// Deleting a pre-existing destination after a failed download destroyed user data (t9 finding);
/// a caller that wants an all-or-nothing destination must download to a staging path (the engine
/// does exactly that).
fn discard_local_file(local_path: &str, pre_existed: bool) {
    if !pre_existed {
        let _ = std::fs::remove_file(local_path);
    }
}

/// Removes a partially uploaded remote file only when this transfer created it.
fn discard_remote_file(session: &mut NfsSession, remote_path: &str, remote_pre_existed: bool) {
    if !remote_pre_existed {
        let _ = session.remove_file(remote_path);
    }
}

/// Splits a path inside the export into decoded components, rejecting `..` escapes.
pub fn path_components(path: &str) -> Result<Vec<String>, String> {
    let mut components = Vec::new();
    for raw in path.split('/') {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." {
            return Err(format!(
                "NFS path '{}' escapes the export ('..' is not allowed)",
                path
            ));
        }
        components.push(crate::core::remote::percent_decode(raw));
    }
    Ok(components)
}

/// Splits `path` into `(parent, name)`; both are percent-decoded where needed.
pub fn parent_and_name(path: &str) -> Result<(String, String), String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("NFS: the export root has no parent directory".to_string());
    }
    match trimmed.rfind('/') {
        Some(index) => {
            let parent = if index == 0 {
                "/".to_string()
            } else {
                trimmed[..index].to_string()
            };
            let name = &trimmed[index + 1..];
            if name.is_empty() {
                return Err(format!("NFS: '{}' has no file name", path));
            }
            Ok((parent, crate::core::remote::percent_decode(name)))
        }
        None => Ok(("/".to_string(), crate::core::remote::percent_decode(trimmed))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_escape_the_export() {
        assert_eq!(path_components("/a/b").unwrap(), ["a", "b"]);
        assert_eq!(path_components("a/b/").unwrap(), ["a", "b"]);
        assert_eq!(path_components("/").unwrap(), Vec::<String>::new());
        assert_eq!(path_components("/a/./b").unwrap(), ["a", "b"]);
        assert_eq!(path_components("/a%20b").unwrap(), ["a b"]);
        assert!(path_components("/../etc/passwd").is_err());
        assert!(path_components("a/../../b").is_err());
    }

    #[test]
    fn parent_and_name_are_split_for_creates_and_removes() {
        assert_eq!(parent_and_name("/a/b.txt").unwrap(), ("/a".to_string(), "b.txt".to_string()));
        assert_eq!(parent_and_name("/b.txt").unwrap(), ("/".to_string(), "b.txt".to_string()));
        assert_eq!(parent_and_name("/a/dir/").unwrap(), ("/a".to_string(), "dir".to_string()));
        assert_eq!(parent_and_name("/a%20b.txt").unwrap(), ("/".to_string(), "a b.txt".to_string()));
        assert!(parent_and_name("/").is_err());
        assert!(parent_and_name("").is_err());
    }
}
