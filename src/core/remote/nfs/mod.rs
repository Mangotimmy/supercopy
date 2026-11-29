//! NFS: the Windows NFS/UNC path helpers and the native NFSv3 client.
//!
//! Windows can mount NFS exports through the *Client for NFS* feature, in which case the export
//! appears as a UNC path (`\\server\share\...`) and the ordinary Win32 file APIs (SMB/UNC via the
//! OS redirector) handle it — that is [`normalize_nfs_path`] / [`is_nfs_or_unc`].
//!
//! Independently, `nfs://host/export/path` URLs are served natively by the NFSv3 client in this
//! module (`client.rs`, ONC RPC in `rpc.rs`, XDR in `xdr.rs`): MOUNTv3 fetches the export's root
//! file handle and NFSv3 procedures do LOOKUP/GETATTR/READ/WRITE/CREATE/MKDIR/REMOVE/RMDIR/RENAME
//! and READDIRPLUS. No extra Windows feature has to be installed for the `nfs://` path.

pub mod client;
pub mod protocol;
pub mod rpc;
pub mod xdr;

pub use client::{
    parent_and_name, path_components, NfsClient, NfsSession, DEFAULT_MOUNT_PORT, DEFAULT_NFS_PORT,
};
pub use protocol::{
    mount3_status_message, nfs3_status_message, DirListing, FileHandle, MountResult, NfsAttrs,
    NfsEntry, NfsFileType, ReadResult, WriteResult,
};
pub use rpc::{portmap_getport, resolve_port, RpcAuth, RpcTransport, TcpTransport};

/// Normalizes an NFS or UNC path, prepending `\\?\UNC\` if needed for 32k character paths.
pub fn normalize_nfs_path(path: &str) -> String {
    let normalized = path.replace('/', "\\");
    if normalized.starts_with(r"\\?\") {
        return normalized;
    }
    if normalized.starts_with(r"\\") {
        // UNC path: \\server\share -> \\?\UNC\server\share
        format!(r"\\?\UNC\{}", &normalized[2..])
    } else {
        normalized
    }
}

/// Checks whether the path refers to a remote UNC / NFS share.
pub fn is_nfs_or_unc(path: &str) -> bool {
    let p = path.trim();
    p.starts_with(r"\\") || p.starts_with("//") || p.starts_with(r"\\?\UNC\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unc_paths_stay_supported_and_are_not_nfs_urls() {
        assert_eq!(normalize_nfs_path(r"\\server\share\a"), r"\\?\UNC\server\share\a");
        assert_eq!(normalize_nfs_path("//server/share/a"), r"\\?\UNC\server\share\a");
        assert_eq!(normalize_nfs_path(r"\\?\UNC\server\share"), r"\\?\UNC\server\share");
        assert_eq!(normalize_nfs_path(r"C:\data"), r"C:\data");
        assert!(is_nfs_or_unc(r"\\server\share"));
        assert!(is_nfs_or_unc("//server/share"));
        assert!(!is_nfs_or_unc("nfs://server/export"));
    }
}
