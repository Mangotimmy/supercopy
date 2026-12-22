//! Per-worker persistent session cache for remote protocols (FTP/FTPS, SFTP, WebDAV, NFSv3).
//!
//! Previously, every remote file transfer opened a brand-new TCP + TLS/SSH/RPC handshake and
//! login, turning 1 GB of small files into thousands of round-trip handshakes. Each worker thread
//! now keeps a lock-free [`WorkerRemoteSessions`] cache keyed by endpoint so consecutive files
//! reuse the already-authenticated session, with automatic 1-shot transparent reconnect if an
//! idle or pooled session fails.

use std::collections::HashMap;
use std::hash::Hash;

use crate::core::remote::ftp::{FtpClient, FtpSession};
use crate::core::remote::nfs::client::NfsSession;
use crate::core::remote::ssh::sftp::SftpSession;
use crate::core::remote::webdav::WebDavSession;

const MAX_CACHED_ENDPOINTS_PER_WORKER: usize = 4;

/// Generic per-worker session cache keyed by endpoint `K`.
///
/// Zero-lock because each worker thread owns its own instance; automatically drops (and
/// disconnects) every cached session when the worker exits.
pub struct RemoteSessionCache<K: Eq + Hash + Clone, S> {
    sessions: HashMap<K, S>,
    max_entries: usize,
}

impl<K: Eq + Hash + Clone, S> Default for RemoteSessionCache<K, S> {
    fn default() -> Self {
        Self::new(MAX_CACHED_ENDPOINTS_PER_WORKER)
    }
}

impl<K: Eq + Hash + Clone, S> RemoteSessionCache<K, S> {
    pub fn new(max_entries: usize) -> Self {
        Self {
            sessions: HashMap::new(),
            max_entries: max_entries.max(1),
        }
    }

    /// Returns `(session, was_reused)` for `key`, connecting via `connect` on cache miss.
    pub fn take_or_connect<E, F>(&mut self, key: &K, connect: F) -> Result<(S, bool), E>
    where
        F: FnOnce() -> Result<S, E>,
    {
        if let Some(existing) = self.sessions.remove(key) {
            return Ok((existing, true));
        }
        Ok((connect()?, false))
    }

    /// Returns a healthy session to the cache for reuse by the next file on this worker.
    pub fn put(&mut self, key: K, session: S) {
        if self.sessions.len() >= self.max_entries && !self.sessions.contains_key(&key) {
            if let Some(evict_key) = self.sessions.keys().next().cloned() {
                self.sessions.remove(&evict_key);
            }
        }
        self.sessions.insert(key, session);
    }

    /// Executes `op` against a cached (or freshly connected) session.
    ///
    /// If `op` fails on a **reused** session and `is_cancelled()` is false, the stale session is
    /// dropped and `op` is transparently retried once on a fresh connection. Healthy sessions are
    /// returned to the cache automatically; failed or cancelled sessions are discarded.
    pub fn run_with_retry<T, E, Connect, Op, Cancelled>(
        &mut self,
        key: &K,
        mut connect: Connect,
        mut op: Op,
        is_cancelled: Cancelled,
    ) -> Result<T, E>
    where
        Connect: FnMut() -> Result<S, E>,
        Op: FnMut(&mut S) -> Result<T, E>,
        Cancelled: Fn() -> bool,
    {
        let (mut session, reused) = self.take_or_connect(key, &mut connect)?;
        match op(&mut session) {
            Ok(val) => {
                if !is_cancelled() {
                    self.put(key.clone(), session);
                }
                Ok(val)
            }
            Err(first_err) => {
                drop(session);
                if !reused || is_cancelled() {
                    return Err(first_err);
                }
                let mut fresh = connect()?;
                match op(&mut fresh) {
                    Ok(val) => {
                        if !is_cancelled() {
                            self.put(key.clone(), fresh);
                        }
                        Ok(val)
                    }
                    Err(retry_err) => Err(retry_err),
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    pub fn clear(&mut self) {
        self.sessions.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FtpPoolKey {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub use_ssl: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SftpPoolKey {
    pub host: String,
    pub port: u16,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WebDavPoolKey {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub use_ssl: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NfsPoolKey {
    pub host: String,
    pub port: u16,
    pub mount_port: u16,
    pub export: String,
    pub uid: u32,
    pub gid: u32,
}

/// Per-worker bundle of persistent remote sessions across all 4 supported protocols.
pub struct WorkerRemoteSessions<'a> {
    pub ftp_client: Option<&'a FtpClient>,
    pub ftp: RemoteSessionCache<FtpPoolKey, FtpSession<'a>>,
    pub sftp: RemoteSessionCache<SftpPoolKey, SftpSession>,
    pub webdav: RemoteSessionCache<WebDavPoolKey, WebDavSession>,
    pub nfs: RemoteSessionCache<NfsPoolKey, NfsSession>,
}

impl<'a> WorkerRemoteSessions<'a> {
    pub fn new(ftp_client: Option<&'a FtpClient>) -> Self {
        Self {
            ftp_client,
            ftp: RemoteSessionCache::default(),
            sftp: RemoteSessionCache::default(),
            webdav: RemoteSessionCache::default(),
            nfs: RemoteSessionCache::default(),
        }
    }
}

impl Drop for WorkerRemoteSessions<'_> {
    fn drop(&mut self) {
        for (_, mut session) in self.sftp.sessions.drain() {
            session.disconnect("worker shutdown");
        }
        for (_, mut session) in self.nfs.sessions.drain() {
            session.disconnect("worker shutdown");
        }
        self.ftp.clear();
        self.webdav.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[derive(Debug)]
    struct MockSession {
        id: usize,
        broken: bool,
    }

    #[test]
    fn reuses_single_session_across_many_small_files() {
        let mut cache: RemoteSessionCache<String, MockSession> = RemoteSessionCache::default();
        let connects = Cell::new(0usize);

        for file_idx in 0..100usize {
            let out = cache
                .run_with_retry(
                    &"ftps://100.73.53.46:21".to_owned(),
                    || {
                        let id = connects.get() + 1;
                        connects.set(id);
                        Ok::<MockSession, String>(MockSession { id, broken: false })
                    },
                    |sess| Ok((sess.id, file_idx)),
                    || false,
                )
                .expect("pooled transfer succeeds");
            assert_eq!(out, (1, file_idx));
        }
        assert_eq!(connects.get(), 1, "must connect once and reuse across all 100 files");
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn broken_pooled_session_triggers_single_transparent_reconnect() {
        let mut cache: RemoteSessionCache<String, MockSession> = RemoteSessionCache::default();
        let connects = Cell::new(0usize);
        let key = "sftp://100.73.53.46:22".to_owned();

        // Seed a session that will break on its next use.
        cache.put(key.clone(), MockSession { id: 1, broken: true });

        let out = cache
            .run_with_retry(
                &key,
                || {
                    let count = connects.get() + 1;
                    connects.set(count);
                    Ok::<MockSession, String>(MockSession { id: 2, broken: false })
                },
                |sess| {
                    if sess.broken {
                        Err("broken pipe".to_owned())
                    } else {
                        Ok(sess.id)
                    }
                },
                || false,
            )
            .expect("transparent reconnect succeeds");

        assert_eq!(out, 2);
        assert_eq!(connects.get(), 1);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn fresh_session_failure_does_not_loop_and_is_not_cached() {
        let mut cache: RemoteSessionCache<String, MockSession> = RemoteSessionCache::default();
        let connects = Cell::new(0usize);
        let key = "webdav://100.73.53.46:443".to_owned();

        let err = cache
            .run_with_retry(
                &key,
                || {
                    connects.set(connects.get() + 1);
                    Ok::<MockSession, String>(MockSession { id: 1, broken: true })
                },
                |_| Err::<(), String>("403 Forbidden".to_owned()),
                || false,
            )
            .unwrap_err();

        assert_eq!(err, "403 Forbidden");
        assert_eq!(connects.get(), 1);
        assert!(cache.is_empty());
    }
}
