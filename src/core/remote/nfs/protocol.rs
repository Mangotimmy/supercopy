//! NFSv3 (RFC 1813) and MOUNTv3 (RFC 1813 appendix I) wire protocol.
//!
//! Pure encoders/parsers: every function takes or returns bytes and has no I/O, so the whole
//! protocol surface is unit-testable without a server. Replies are parsed with explicit length
//! checks (`xdr::Reader`) and NFS status codes are translated into human-readable errors that
//! never contain credentials.

use super::xdr::{put_bool, put_fixed_opaque, put_opaque, put_string, put_u32, put_u64, Reader};

// ---------------------------------------------------------------------------------------------
// ONC RPC program numbers
// ---------------------------------------------------------------------------------------------

/// Portmapper / rpcbind program (used to discover `mountd` and `nfsd` ports).
pub const PMAP_PROGRAM: u32 = 100_000;
/// Portmapper v2.
pub const PMAP_VERSION: u32 = 2;
/// `PMAPPROC_GETPORT`.
pub const PMAPPROC_GETPORT: u32 = 3;

/// MOUNT program number.
pub const MOUNT_PROGRAM: u32 = 100_005;
/// MOUNT protocol version 3 (used by NFSv3).
pub const MOUNT_VERSION: u32 = 3;

/// NFS program number.
pub const NFS_PROGRAM: u32 = 100_003;
/// NFS protocol version 3.
pub const NFS_VERSION: u32 = 3;

// MOUNT v3 procedures.
pub const MOUNTPROC3_NULL: u32 = 0;
pub const MOUNTPROC3_MNT: u32 = 1;
pub const MOUNTPROC3_UMNT: u32 = 3;
pub const MOUNTPROC3_EXPORT: u32 = 5;

// NFS v3 procedures.
pub const NFSPROC3_NULL: u32 = 0;
pub const NFSPROC3_GETATTR: u32 = 1;
pub const NFSPROC3_SETATTR: u32 = 2;
pub const NFSPROC3_LOOKUP: u32 = 3;
pub const NFSPROC3_ACCESS: u32 = 4;
pub const NFSPROC3_READLINK: u32 = 5;
pub const NFSPROC3_READ: u32 = 6;
pub const NFSPROC3_WRITE: u32 = 7;
pub const NFSPROC3_CREATE: u32 = 8;
pub const NFSPROC3_MKDIR: u32 = 9;
pub const NFSPROC3_SYMLINK: u32 = 10;
pub const NFSPROC3_MKNOD: u32 = 11;
pub const NFSPROC3_REMOVE: u32 = 12;
pub const NFSPROC3_RMDIR: u32 = 13;
pub const NFSPROC3_RENAME: u32 = 14;
pub const NFSPROC3_LINK: u32 = 15;
pub const NFSPROC3_READDIR: u32 = 16;
pub const NFSPROC3_READDIRPLUS: u32 = 17;
pub const NFSPROC3_FSSTAT: u32 = 18;
pub const NFSPROC3_FSINFO: u32 = 19;
pub const NFSPROC3_PATHCONF: u32 = 20;
pub const NFSPROC3_COMMIT: u32 = 21;

/// Maximum NFSv3 file handle size (`NFS3_FHSIZE`).
pub const NFS3_FHSIZE: usize = 64;

// `createhow3` modes.
pub const UNCHECKED: u32 = 0;
pub const GUARDED: u32 = 1;
pub const EXCLUSIVE: u32 = 2;

// `stable_how`.
pub const UNSTABLE: u32 = 0;
pub const DATA_SYNC: u32 = 1;
pub const FILE_SYNC: u32 = 2;

// File types (`ftype3`).
pub const NF3REG: u32 = 1;
pub const NF3DIR: u32 = 2;
pub const NF3BLK: u32 = 3;
pub const NF3CHR: u32 = 4;
pub const NF3LNK: u32 = 5;
pub const NF3SOCK: u32 = 6;
pub const NF3FIFO: u32 = 7;

// NFSv3 status codes (`nfsstat3`).
pub const NFS3ERR_OK: u32 = 0;
pub const NFS3ERR_PERM: u32 = 1;
pub const NFS3ERR_NOENT: u32 = 2;
pub const NFS3ERR_IO: u32 = 5;
pub const NFS3ERR_NXIO: u32 = 6;
pub const NFS3ERR_ACCESS: u32 = 13;
pub const NFS3ERR_EXIST: u32 = 17;
pub const NFS3ERR_XDEV: u32 = 18;
pub const NFS3ERR_NODEV: u32 = 19;
pub const NFS3ERR_NOTDIR: u32 = 20;
pub const NFS3ERR_ISDIR: u32 = 21;
pub const NFS3ERR_INVAL: u32 = 22;
pub const NFS3ERR_FBIG: u32 = 27;
pub const NFS3ERR_NOSPC: u32 = 28;
pub const NFS3ERR_ROFS: u32 = 30;
pub const NFS3ERR_MLINK: u32 = 31;
pub const NFS3ERR_NAMETOOLONG: u32 = 63;
pub const NFS3ERR_NOTEMPTY: u32 = 66;
pub const NFS3ERR_DQUOT: u32 = 69;
pub const NFS3ERR_STALE: u32 = 70;
pub const NFS3ERR_REMOTE: u32 = 71;
pub const NFS3ERR_BADHANDLE: u32 = 10001;
pub const NFS3ERR_NOT_SYNC: u32 = 10002;
pub const NFS3ERR_BAD_COOKIE: u32 = 10003;
pub const NFS3ERR_NOTSUPP: u32 = 10004;
pub const NFS3ERR_TOOSMALL: u32 = 10005;
pub const NFS3ERR_SERVERFAULT: u32 = 10006;
pub const NFS3ERR_BADTYPE: u32 = 10007;
pub const NFS3ERR_JUKEBOX: u32 = 10008;

// MOUNTv3 status codes (`mountstat3`).
pub const MNT3_OK: u32 = 0;
pub const MNT3ERR_PERM: u32 = 1;
pub const MNT3ERR_NOENT: u32 = 2;
pub const MNT3ERR_IO: u32 = 5;
pub const MNT3ERR_ACCESS: u32 = 13;
pub const MNT3ERR_NOTDIR: u32 = 20;
pub const MNT3ERR_INVAL: u32 = 22;
pub const MNT3ERR_NAMETOOLONG: u32 = 63;
pub const MNT3ERR_NOTSUPP: u32 = 10004;
pub const MNT3ERR_SERVERFAULT: u32 = 10006;

/// Human-readable NFSv3 status text (no file path, no credentials).
pub fn nfs3_status_message(status: u32) -> &'static str {
    match status {
        NFS3ERR_OK => "success",
        NFS3ERR_PERM => "operation not permitted",
        NFS3ERR_NOENT => "no such file or directory",
        NFS3ERR_IO => "I/O error on the server",
        NFS3ERR_NXIO => "no such device or address",
        NFS3ERR_ACCESS => "permission denied",
        NFS3ERR_EXIST => "file already exists",
        NFS3ERR_XDEV => "cross-device link",
        NFS3ERR_NODEV => "no such device",
        NFS3ERR_NOTDIR => "not a directory",
        NFS3ERR_ISDIR => "is a directory",
        NFS3ERR_INVAL => "invalid argument",
        NFS3ERR_FBIG => "file too large",
        NFS3ERR_NOSPC => "no space left on the server",
        NFS3ERR_ROFS => "read-only file system",
        NFS3ERR_MLINK => "too many hard links",
        NFS3ERR_NAMETOOLONG => "file name too long",
        NFS3ERR_NOTEMPTY => "directory not empty",
        NFS3ERR_DQUOT => "disk quota exceeded",
        NFS3ERR_STALE => "stale file handle (the export was unmounted or moved)",
        NFS3ERR_REMOTE => "too many levels of remote in the path",
        NFS3ERR_BADHANDLE => "the server rejected the file handle",
        NFS3ERR_NOT_SYNC => "the server did not synchronise the write",
        NFS3ERR_BAD_COOKIE => "the server rejected the directory cookie",
        NFS3ERR_NOTSUPP => "operation not supported by the server",
        NFS3ERR_TOOSMALL => "buffer too small for the requested operation",
        NFS3ERR_SERVERFAULT => "an unexpected server fault occurred",
        NFS3ERR_BADTYPE => "invalid file type",
        NFS3ERR_JUKEBOX => "the server is busy; try again later",
        _ => "unknown NFS status",
    }
}

/// Human-readable MOUNTv3 status text.
pub fn mount3_status_message(status: u32) -> &'static str {
    match status {
        MNT3_OK => "success",
        MNT3ERR_PERM => "operation not permitted",
        MNT3ERR_NOENT => "the export does not exist on the server",
        MNT3ERR_IO => "I/O error on the server",
        MNT3ERR_ACCESS => "permission denied for this export",
        MNT3ERR_NOTDIR => "the export path is not a directory",
        MNT3ERR_INVAL => "invalid export path",
        MNT3ERR_NAMETOOLONG => "export path too long",
        MNT3ERR_NOTSUPP => "the server does not support MOUNT version 3",
        MNT3ERR_SERVERFAULT => "an unexpected server fault occurred",
        _ => "unknown MOUNT status",
    }
}

/// The first `u32` of an NFSv3 reply body (the status), when present.
pub fn reply_status(body: &[u8]) -> Option<u32> {
    if body.len() < 4 {
        return None;
    }
    Some(u32::from_be_bytes([body[0], body[1], body[2], body[3]]))
}

fn check_status(status: u32) -> Result<(), String> {
    if status == NFS3ERR_OK {
        Ok(())
    } else {
        Err(nfs3_status_message(status).to_string())
    }
}

// ---------------------------------------------------------------------------------------------
// File handles and attributes
// ---------------------------------------------------------------------------------------------

/// An opaque NFSv3 file handle (`nfs_fh3`, at most [`NFS3_FHSIZE`] bytes).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileHandle {
    bytes: Vec<u8>,
}

impl FileHandle {
    /// Creates a handle, rejecting empty or oversized values from a hostile peer.
    pub fn new(bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.is_empty() || bytes.len() > NFS3_FHSIZE {
            return Err(format!(
                "NFS: invalid file handle length {} (expected 1..={})",
                bytes.len(),
                NFS3_FHSIZE
            ));
        }
        Ok(Self { bytes })
    }

    /// The raw handle bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Encodes the handle (`nfs_fh3` = XDR opaque).
    pub fn encode(&self, out: &mut Vec<u8>) {
        put_opaque(out, &self.bytes);
    }

    /// Decodes a handle from an XDR stream.
    pub fn decode(reader: &mut Reader<'_>) -> Result<Self, String> {
        Self::new(reader.opaque_owned()?)
    }
}

/// NFSv3 file type (`ftype3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfsFileType {
    Regular,
    Directory,
    BlockDevice,
    CharacterDevice,
    Symlink,
    Socket,
    Fifo,
    Unknown(u32),
}

impl Default for NfsFileType {
    fn default() -> Self {
        Self::Unknown(0)
    }
}

impl NfsFileType {
    fn from_wire(value: u32) -> Self {
        match value {
            NF3REG => Self::Regular,
            NF3DIR => Self::Directory,
            NF3BLK => Self::BlockDevice,
            NF3CHR => Self::CharacterDevice,
            NF3LNK => Self::Symlink,
            NF3SOCK => Self::Socket,
            NF3FIFO => Self::Fifo,
            other => Self::Unknown(other),
        }
    }
}

/// Subset of `fattr3` the client needs (size, kind, mode, mtime, identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NfsAttrs {
    pub kind: NfsFileType,
    pub mode: u32,
    pub nlink: u32,
    pub size: u64,
    pub file_id: u64,
    /// Last modification time (seconds since the Unix epoch).
    pub mtime: u32,
}

impl NfsAttrs {
    /// True for a directory.
    pub fn is_directory(&self) -> bool {
        self.kind == NfsFileType::Directory
    }

    /// True for a symbolic link.
    pub fn is_symlink(&self) -> bool {
        self.kind == NfsFileType::Symlink
    }
}

/// One directory entry from `READDIRPLUS` (or `READDIR` when the server lacks `READDIRPLUS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsEntry {
    pub name: String,
    pub file_id: u64,
    pub cookie: u64,
    pub is_directory: bool,
    pub size: u64,
    pub mtime: u32,
}

impl NfsEntry {
    /// Attributes-shaped view, used where a directory entry is the only source of metadata.
    pub fn attrs(&self) -> NfsAttrs {
        NfsAttrs {
            kind: if self.is_directory {
                NfsFileType::Directory
            } else {
                NfsFileType::Regular
            },
            size: self.size,
            file_id: self.file_id,
            mtime: self.mtime,
            ..Default::default()
        }
    }
}

/// Result of `MOUNTPROC3_MNT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountResult {
    pub root: FileHandle,
    pub auth_flavors: Vec<u32>,
}

/// Result of `READ`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadResult {
    pub data: Vec<u8>,
    pub eof: bool,
}

/// Result of `WRITE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteResult {
    pub count: u32,
    pub committed: u32,
}

/// One page of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirListing {
    pub entries: Vec<NfsEntry>,
    pub cookieverf: [u8; 8],
    pub eof: bool,
}

// ---------------------------------------------------------------------------------------------
// Argument encoders
// ---------------------------------------------------------------------------------------------

/// `MOUNTPROC3_MNT` argument: the export path.
pub fn encode_mount_args(export: &str) -> Vec<u8> {
    let mut out = Vec::new();
    put_string(&mut out, export);
    out
}

/// `MOUNTPROC3_UMNT` argument: the export path.
pub fn encode_umount_args(export: &str) -> Vec<u8> {
    encode_mount_args(export)
}

/// `GETATTR` argument.
pub fn encode_getattr_args(handle: &FileHandle) -> Vec<u8> {
    let mut out = Vec::new();
    handle.encode(&mut out);
    out
}

/// A `diropargs3` (directory handle + entry name) used by LOOKUP/REMOVE/RMDIR.
pub fn encode_dirop_args(directory: &FileHandle, name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    directory.encode(&mut out);
    put_string(&mut out, name);
    out
}

/// `READ` argument.
pub fn encode_read_args(handle: &FileHandle, offset: u64, count: u32) -> Vec<u8> {
    let mut out = Vec::new();
    handle.encode(&mut out);
    put_u64(&mut out, offset);
    put_u32(&mut out, count);
    out
}

/// `WRITE` argument for a `FILE_SYNC` write.
pub fn encode_write_args(handle: &FileHandle, offset: u64, data: &[u8], stable: u32) -> Vec<u8> {
    let mut out = Vec::new();
    handle.encode(&mut out);
    put_u64(&mut out, offset);
    put_u32(&mut out, data.len() as u32);
    put_u32(&mut out, stable);
    put_opaque(&mut out, data);
    out
}

/// `sattr3`: mode, owner and size are set explicitly; times are left unchanged.
fn encode_sattr(out: &mut Vec<u8>, mode: u32, size: Option<u64>) {
    put_bool(out, true); // mode is set
    put_u32(out, mode);
    put_bool(out, false); // uid unchanged
    put_bool(out, false); // gid unchanged
    match size {
        Some(size) => {
            put_bool(out, true);
            put_u64(out, size);
        }
        None => put_bool(out, false),
    }
    put_u32(out, 0); // atime: DONT_CHANGE
    put_u32(out, 0); // mtime: DONT_CHANGE
}

/// `CREATE` argument (unchecked create of a regular file).
pub fn encode_create_args(directory: &FileHandle, name: &str, mode: u32, size: Option<u64>) -> Vec<u8> {
    let mut out = Vec::new();
    directory.encode(&mut out);
    put_string(&mut out, name);
    put_u32(&mut out, UNCHECKED);
    encode_sattr(&mut out, mode, size);
    out
}

/// `MKDIR` argument.
pub fn encode_mkdir_args(directory: &FileHandle, name: &str, mode: u32) -> Vec<u8> {
    let mut out = Vec::new();
    directory.encode(&mut out);
    put_string(&mut out, name);
    encode_sattr(&mut out, mode, None);
    out
}

/// `RENAME` argument.
pub fn encode_rename_args(
    from_directory: &FileHandle,
    from_name: &str,
    to_directory: &FileHandle,
    to_name: &str,
) -> Vec<u8> {
    let mut out = encode_dirop_args(from_directory, from_name);
    to_directory.encode(&mut out);
    put_string(&mut out, to_name);
    out
}

fn encode_cookieverf(out: &mut Vec<u8>, verifier: &[u8; 8]) {
    put_fixed_opaque(out, verifier);
}

/// `READDIRPLUS` argument.
pub fn encode_readdirplus_args(
    directory: &FileHandle,
    cookie: u64,
    verifier: &[u8; 8],
    dircount: u32,
    maxcount: u32,
) -> Vec<u8> {
    let mut out = Vec::new();
    directory.encode(&mut out);
    put_u64(&mut out, cookie);
    encode_cookieverf(&mut out, verifier);
    put_u32(&mut out, dircount);
    put_u32(&mut out, maxcount);
    out
}

/// `READDIR` argument (fallback when the server does not support `READDIRPLUS`).
pub fn encode_readdir_args(directory: &FileHandle, cookie: u64, verifier: &[u8; 8], count: u32) -> Vec<u8> {
    let mut out = Vec::new();
    directory.encode(&mut out);
    put_u64(&mut out, cookie);
    encode_cookieverf(&mut out, verifier);
    put_u32(&mut out, count);
    out
}

// ---------------------------------------------------------------------------------------------
// Reply parsers
// ---------------------------------------------------------------------------------------------

fn parse_fattr3(reader: &mut Reader<'_>) -> Result<NfsAttrs, String> {
    let kind = NfsFileType::from_wire(reader.u32()?);
    let mode = reader.u32()?;
    let nlink = reader.u32()?;
    let _uid = reader.u32()?;
    let _gid = reader.u32()?;
    let size = reader.u64()?;
    let _used = reader.u64()?;
    let _rdev_major = reader.u32()?;
    let _rdev_minor = reader.u32()?;
    let _fsid = reader.u64()?;
    let file_id = reader.u64()?;
    let _atime_seconds = reader.u32()?;
    let _atime_nanos = reader.u32()?;
    let mtime = reader.u32()?;
    let _mtime_nanos = reader.u32()?;
    let _ctime_seconds = reader.u32()?;
    let _ctime_nanos = reader.u32()?;
    Ok(NfsAttrs {
        kind,
        mode,
        nlink,
        size,
        file_id,
        mtime,
    })
}

fn parse_post_op_attr(reader: &mut Reader<'_>) -> Result<Option<NfsAttrs>, String> {
    if reader.bool()? {
        Ok(Some(parse_fattr3(reader)?))
    } else {
        Ok(None)
    }
}

fn parse_post_op_fh(reader: &mut Reader<'_>) -> Result<Option<FileHandle>, String> {
    if reader.bool()? {
        Ok(Some(FileHandle::decode(reader)?))
    } else {
        Ok(None)
    }
}

fn parse_wcc_data(reader: &mut Reader<'_>) -> Result<(), String> {
    // pre_op_attr: bool + (size, mtime, ctime) when present.
    if reader.bool()? {
        let _size = reader.u64()?;
        let _mtime_seconds = reader.u32()?;
        let _mtime_nanos = reader.u32()?;
        let _ctime_seconds = reader.u32()?;
        let _ctime_nanos = reader.u32()?;
    }
    // post_op_attr.
    let _ = parse_post_op_attr(reader)?;
    Ok(())
}

/// Parses the success half of a `post_op_fh3` (`CREATE`/`MKDIR`); the `wcc_data` follows.
fn parse_create_reply_body(reader: &mut Reader<'_>) -> Result<Option<FileHandle>, String> {
    let handle = parse_post_op_fh(reader)?;
    let _object_attributes = parse_post_op_attr(reader)?;
    parse_wcc_data(reader)?;
    Ok(handle)
}

/// Parses a `MOUNTPROC3_MNT` reply.
pub fn parse_mount_reply(body: &[u8]) -> Result<MountResult, String> {
    let mut reader = Reader::new(body);
    let status = reader.u32()?;
    if status != MNT3_OK {
        return Err(mount3_status_message(status).to_string());
    }
    let root = FileHandle::decode(&mut reader)?;
    let count = reader.u32()?;
    if count > 16 {
        return Err(format!("MOUNT: implausible auth flavor count {}", count));
    }
    let mut auth_flavors = Vec::with_capacity(count as usize);
    for _ in 0..count {
        auth_flavors.push(reader.u32()?);
    }
    Ok(MountResult { root, auth_flavors })
}

/// Parses a `MOUNTPROC3_EXPORT` (RFC 1813 §5.2.5) linked list reply into export directory paths.
pub fn parse_export_reply(body: &[u8]) -> Result<Vec<String>, String> {
    let mut reader = Reader::new(body);
    let mut exports = Vec::new();
    for _ in 0..256 {
        let value_follows = reader.u32()?;
        if value_follows == 0 {
            break;
        }
        let dir = reader.string()?;
        // Skip the `groups` linked list for this export node.
        for _ in 0..256 {
            let group_follows = reader.u32()?;
            if group_follows == 0 {
                break;
            }
            let _group = reader.string()?;
        }
        if !dir.is_empty() {
            exports.push(dir);
        }
    }
    exports.sort();
    exports.dedup();
    Ok(exports)
}

/// Parses a `GETATTR` reply.
pub fn parse_getattr_reply(body: &[u8]) -> Result<NfsAttrs, String> {
    let mut reader = Reader::new(body);
    check_status(reader.u32()?)?;
    parse_fattr3(&mut reader)
}

/// Parses a `LOOKUP` reply. On success the server always returns an object handle.
pub fn parse_lookup_reply(body: &[u8]) -> Result<(FileHandle, Option<NfsAttrs>), String> {
    let mut reader = Reader::new(body);
    let status = reader.u32()?;
    if status != NFS3ERR_OK {
        // LOOKUP3resfail carries the directory attributes only.
        let _dir_attributes = parse_post_op_attr(&mut reader)?;
        return Err(nfs3_status_message(status).to_string());
    }
    let handle = parse_post_op_fh(&mut reader)?
        .ok_or_else(|| "LOOKUP succeeded but the server returned no file handle".to_string())?;
    let attributes = parse_post_op_attr(&mut reader)?;
    let _dir_attributes = parse_post_op_attr(&mut reader)?;
    Ok((handle, attributes))
}

/// Parses a `CREATE`/`MKDIR` reply; the returned handle is absent when the server chooses not to
/// return one (the client then resolves the path again with LOOKUP).
pub fn parse_create_reply(body: &[u8]) -> Result<Option<FileHandle>, String> {
    let mut reader = Reader::new(body);
    let status = reader.u32()?;
    if status != NFS3ERR_OK {
        parse_wcc_data(&mut reader)?;
        return Err(nfs3_status_message(status).to_string());
    }
    parse_create_reply_body(&mut reader)
}

/// Parses a `REMOVE`/`RMDIR` reply.
pub fn parse_remove_reply(body: &[u8]) -> Result<(), String> {
    let mut reader = Reader::new(body);
    check_status(reader.u32()?)?;
    parse_wcc_data(&mut reader)?;
    Ok(())
}

/// Parses a `RENAME` reply.
pub fn parse_rename_reply(body: &[u8]) -> Result<(), String> {
    let mut reader = Reader::new(body);
    check_status(reader.u32()?)?;
    parse_wcc_data(&mut reader)?;
    parse_wcc_data(&mut reader)?;
    Ok(())
}

/// Parses a `READ` reply.
pub fn parse_read_reply(body: &[u8]) -> Result<ReadResult, String> {
    let mut reader = Reader::new(body);
    let status = reader.u32()?;
    if status != NFS3ERR_OK {
        let _file_attributes = parse_post_op_attr(&mut reader)?;
        return Err(nfs3_status_message(status).to_string());
    }
    let _file_attributes = parse_post_op_attr(&mut reader)?;
    let count = reader.u32()? as usize;
    let eof = reader.bool()?;
    let data = reader.opaque()?.to_vec();
    if data.len() != count {
        return Err(format!(
            "READ reply declared {} bytes but carried {}",
            count,
            data.len()
        ));
    }
    Ok(ReadResult { data, eof })
}

/// Parses a `WRITE` reply.
pub fn parse_write_reply(body: &[u8]) -> Result<WriteResult, String> {
    let mut reader = Reader::new(body);
    check_status(reader.u32()?)?;
    parse_wcc_data(&mut reader)?;
    let count = reader.u32()?;
    let committed = reader.u32()?;
    let _verifier = reader.fixed_opaque(8)?;
    Ok(WriteResult { count, committed })
}

fn parse_cookieverf(reader: &mut Reader<'_>) -> Result<[u8; 8], String> {
    let bytes = reader.fixed_opaque(8)?;
    let mut verifier = [0u8; 8];
    verifier.copy_from_slice(bytes);
    Ok(verifier)
}

/// Parses a `READDIRPLUS` reply.
pub fn parse_readdirplus_reply(body: &[u8]) -> Result<DirListing, String> {
    let mut reader = Reader::new(body);
    let status = reader.u32()?;
    if status != NFS3ERR_OK {
        let _dir_attributes = parse_post_op_attr(&mut reader)?;
        return Err(nfs3_status_message(status).to_string());
    }
    let _dir_attributes = parse_post_op_attr(&mut reader)?;
    let cookieverf = parse_cookieverf(&mut reader)?;
    let mut entries = Vec::new();
    loop {
        if !reader.bool()? {
            break;
        }
        let file_id = reader.u64()?;
        let name = reader.string()?;
        let cookie = reader.u64()?;
        let attributes = parse_post_op_attr(&mut reader)?;
        let _handle = parse_post_op_fh(&mut reader)?;
        let attrs = attributes.unwrap_or_default();
        entries.push(NfsEntry {
            name,
            file_id,
            cookie,
            is_directory: attrs.is_directory(),
            size: attrs.size,
            mtime: attrs.mtime,
        });
        if entries.len() > 1_000_000 {
            return Err("READDIRPLUS returned an implausible number of entries".to_string());
        }
    }
    let eof = reader.bool()?;
    Ok(DirListing {
        entries,
        cookieverf,
        eof,
    })
}

/// Parses a `READDIR` reply (fallback listing without attributes).
pub fn parse_readdir_reply(body: &[u8]) -> Result<DirListing, String> {
    let mut reader = Reader::new(body);
    let status = reader.u32()?;
    if status != NFS3ERR_OK {
        let _dir_attributes = parse_post_op_attr(&mut reader)?;
        return Err(nfs3_status_message(status).to_string());
    }
    let _dir_attributes = parse_post_op_attr(&mut reader)?;
    let cookieverf = parse_cookieverf(&mut reader)?;
    let mut entries = Vec::new();
    loop {
        if !reader.bool()? {
            break;
        }
        let file_id = reader.u64()?;
        let name = reader.string()?;
        let cookie = reader.u64()?;
        entries.push(NfsEntry {
            name,
            file_id,
            cookie,
            is_directory: false,
            size: 0,
            mtime: 0,
        });
        if entries.len() > 1_000_000 {
            return Err("READDIR returned an implausible number of entries".to_string());
        }
    }
    let eof = reader.bool()?;
    Ok(DirListing {
        entries,
        cookieverf,
        eof,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::remote::nfs::xdr::{put_bool, put_u32, put_u64};

    fn handle() -> FileHandle {
        FileHandle::new(vec![1, 2, 3, 4]).unwrap()
    }

    fn attrs_body(directory: bool, size: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        put_u32(&mut bytes, if directory { NF3DIR } else { NF3REG });
        put_u32(&mut bytes, if directory { 0o040755 } else { 0o100644 });
        put_u32(&mut bytes, 1);
        put_u32(&mut bytes, 1000);
        put_u32(&mut bytes, 1000);
        put_u64(&mut bytes, size);
        put_u64(&mut bytes, size);
        put_u32(&mut bytes, 0);
        put_u32(&mut bytes, 0);
        put_u64(&mut bytes, 7);
        put_u64(&mut bytes, 42);
        put_u32(&mut bytes, 10);
        put_u32(&mut bytes, 0);
        put_u32(&mut bytes, 20);
        put_u32(&mut bytes, 0);
        put_u32(&mut bytes, 30);
        put_u32(&mut bytes, 0);
        bytes
    }

    #[test]
    fn file_handles_are_bounded() {
        assert!(FileHandle::new(Vec::new()).is_err());
        assert!(FileHandle::new(vec![0u8; NFS3_FHSIZE + 1]).is_err());
        assert!(FileHandle::new(vec![0u8; NFS3_FHSIZE]).is_ok());
        let mut encoded = Vec::new();
        handle().encode(&mut encoded);
        assert_eq!(encoded, [0, 0, 0, 4, 1, 2, 3, 4]);
    }

    #[test]
    fn mount_reply_parses_handle_and_flavors() {
        let mut body = Vec::new();
        put_u32(&mut body, MNT3_OK);
        handle().encode(&mut body);
        put_u32(&mut body, 2);
        put_u32(&mut body, 1);
        put_u32(&mut body, 0);
        let parsed = parse_mount_reply(&body).unwrap();
        assert_eq!(parsed.root, handle());
        assert_eq!(parsed.auth_flavors, [1, 0]);

        let mut failed = Vec::new();
        put_u32(&mut failed, MNT3ERR_NOENT);
        assert!(parse_mount_reply(&failed).unwrap_err().contains("does not exist"));
        assert!(parse_mount_reply(&[0, 0]).is_err());
    }

    #[test]
    fn lookup_parses_success_and_failure_shapes() {
        let mut body = Vec::new();
        put_u32(&mut body, NFS3ERR_OK);
        put_bool(&mut body, true);
        handle().encode(&mut body);
        put_bool(&mut body, true);
        body.extend_from_slice(&attrs_body(false, 12));
        put_bool(&mut body, false);
        let (found, attributes) = parse_lookup_reply(&body).unwrap();
        assert_eq!(found, handle());
        assert_eq!(attributes.unwrap().size, 12);

        // Failure carries only the directory attributes.
        let mut missing = Vec::new();
        put_u32(&mut missing, NFS3ERR_NOENT);
        put_bool(&mut missing, false);
        assert!(parse_lookup_reply(&missing).unwrap_err().contains("no such file"));
        assert!(parse_lookup_reply(&[0, 0]).is_err());
    }

    #[test]
    fn getattr_and_read_shapes_are_parsed_strictly() {
        let mut body = Vec::new();
        put_u32(&mut body, NFS3ERR_OK);
        body.extend_from_slice(&attrs_body(true, 4096));
        let attrs = parse_getattr_reply(&body).unwrap();
        assert!(attrs.is_directory());
        assert_eq!(attrs.size, 4096);
        assert_eq!(attrs.file_id, 42);

        let mut read = Vec::new();
        put_u32(&mut read, NFS3ERR_OK);
        put_bool(&mut read, false);
        put_u32(&mut read, 5);
        put_bool(&mut read, true);
        put_opaque(&mut read, b"hello");
        let parsed = parse_read_reply(&read).unwrap();
        assert_eq!(parsed.data, b"hello");
        assert!(parsed.eof);

        // Declared count that disagrees with the payload must be rejected.
        let mut lying = Vec::new();
        put_u32(&mut lying, NFS3ERR_OK);
        put_bool(&mut lying, false);
        put_u32(&mut lying, 9);
        put_bool(&mut lying, false);
        put_opaque(&mut lying, b"hi");
        assert!(parse_read_reply(&lying).is_err());
    }

    #[test]
    fn readdirplus_list_is_parsed_until_the_end_marker() {
        let mut body = Vec::new();
        put_u32(&mut body, NFS3ERR_OK);
        put_bool(&mut body, false);
        body.extend_from_slice(&[0u8; 8]);
        put_bool(&mut body, true);
        put_u64(&mut body, 42);
        put_string(&mut body, "file.txt");
        put_u64(&mut body, 1);
        put_bool(&mut body, true);
        body.extend_from_slice(&attrs_body(false, 99));
        put_bool(&mut body, false);
        put_bool(&mut body, true);
        put_u64(&mut body, 43);
        put_string(&mut body, "dir");
        put_u64(&mut body, 2);
        put_bool(&mut body, true);
        body.extend_from_slice(&attrs_body(true, 4096));
        put_bool(&mut body, false);
        put_bool(&mut body, false);
        put_bool(&mut body, true);

        let listing = parse_readdirplus_reply(&body).unwrap();
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(listing.entries[0].name, "file.txt");
        assert_eq!(listing.entries[0].size, 99);
        assert!(!listing.entries[0].is_directory);
        assert_eq!(listing.entries[1].name, "dir");
        assert!(listing.entries[1].is_directory);
        assert!(listing.eof);
        assert_eq!(listing.cookieverf, [0u8; 8]);

        // NOTSUPP is surfaced so the caller can fall back to READDIR.
        let mut unsupported = Vec::new();
        put_u32(&mut unsupported, NFS3ERR_NOTSUPP);
        put_bool(&mut unsupported, false);
        assert_eq!(reply_status(&unsupported), Some(NFS3ERR_NOTSUPP));
    }

    #[test]
    fn status_messages_are_honest_and_never_leak_credentials() {
        assert!(nfs3_status_message(NFS3ERR_NOENT).contains("no such file"));
        assert!(nfs3_status_message(NFS3ERR_ACCESS).contains("permission denied"));
        assert!(nfs3_status_message(NFS3ERR_STALE).contains("stale"));
        assert!(mount3_status_message(MNT3ERR_NOTSUPP).contains("MOUNT version 3"));
        for status in [NFS3ERR_OK, NFS3ERR_NOENT, NFS3ERR_SERVERFAULT, 9999] {
            let message = nfs3_status_message(status);
            assert!(!message.contains("password"));
            assert!(!message.contains('\u{1b}'));
            assert!(!message.is_empty());
        }
    }

    #[test]
    fn argument_encoders_match_the_wire_layout() {
        let dir = handle();
        let args = encode_dirop_args(&dir, "name.txt");
        assert_eq!(&args[..8], &[0, 0, 0, 4, 1, 2, 3, 4]);
        assert_eq!(&args[8..], b"\x00\x00\x00\x08name.txt");

        let read = encode_read_args(&dir, 4096, 1024);
        assert_eq!(read.len(), 8 + 8 + 4);
        assert_eq!(&read[8..16], &4096u64.to_be_bytes());
        assert_eq!(&read[16..], &1024u32.to_be_bytes());
    }
}
