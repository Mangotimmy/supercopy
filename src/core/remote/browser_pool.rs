//! Thread-safe TTL directory listing cache for remote file browsing (FTP/FTPS, SFTP, WebDAV, NFS, UNC).
//!
//! Keeps repeated folder navigation snappy without re-authenticating or re-listing unchanged
//! directories within the TTL window (15 seconds by default), while offering instant invalidation
//! on manual Refresh or mutating operations (upload, delete, rename, mkdir).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::core::browser::BrowserEntry;

/// Default directory cache TTL (15 seconds).
pub const DEFAULT_DIR_CACHE_TTL: Duration = Duration::from_secs(15);
const MAX_CACHE_ENTRIES: usize = 96;

/// Cached remote directory listing snapshot.
#[derive(Debug, Clone)]
pub struct CachedDirListing {
    pub path: String,
    pub entries: Vec<BrowserEntry>,
    pub truncated: bool,
}

#[derive(Clone)]
struct CachedListing {
    listing: CachedDirListing,
    inserted_at: Instant,
}

/// Thread-safe LRU-bounded TTL directory listing cache.
pub struct RemoteBrowserCache {
    entries: Mutex<HashMap<(String, String), CachedListing>>,
    ttl: Duration,
}

impl RemoteBrowserCache {
    /// Creates a cache with a custom TTL.
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// Normalizes `(site_key, path)` so trailing slashes and casing don't cause misses.
    fn key(site_key: &str, path: &str) -> (String, String) {
        let s = site_key.trim().to_ascii_lowercase();
        let p = path.trim().trim_end_matches(['/', '\\']).to_owned();
        (s, p)
    }

    /// Returns a cloned cached listing if present and within TTL.
    pub fn get(&self, site_key: &str, path: &str) -> Option<CachedDirListing> {
        let k = Self::key(site_key, path);
        let mut guard = self.entries.lock().ok()?;
        let entry = guard.get(&k)?;
        if entry.inserted_at.elapsed() <= self.ttl {
            return Some(entry.listing.clone());
        }
        guard.remove(&k);
        None
    }

    /// Inserts or refreshes a directory listing in the cache.
    pub fn insert(&self, site_key: &str, path: &str, listing: CachedDirListing) {
        let k = Self::key(site_key, path);
        let Ok(mut guard) = self.entries.lock() else {
            return;
        };
        if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&k) {
            // Evict expired entries first, then oldest entry if still full.
            let ttl = self.ttl;
            guard.retain(|_, v| v.inserted_at.elapsed() <= ttl);
            if guard.len() >= MAX_CACHE_ENTRIES {
                if let Some(oldest_k) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.inserted_at)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&oldest_k);
                }
            }
        }
        guard.insert(
            k,
            CachedListing {
                listing,
                inserted_at: Instant::now(),
            },
        );
    }

    /// Invalidates one specific directory path for `site_key`.
    pub fn invalidate_path(&self, site_key: &str, path: &str) {
        let k = Self::key(site_key, path);
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(&k);
        }
    }

    /// Invalidates all cached directories belonging to `site_key`.
    pub fn invalidate_site(&self, site_key: &str) {
        let s = site_key.trim().to_ascii_lowercase();
        if let Ok(mut guard) = self.entries.lock() {
            guard.retain(|(sk, _), _| *sk != s);
        }
    }

    /// Clears the entire directory cache.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.clear();
        }
    }

    /// Current number of cached entries (for diagnostics/tests).
    pub fn len(&self) -> usize {
        self.entries.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// True when the cache has no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Process-wide remote browser directory cache shared across UI browse threads.
pub fn global_remote_browser_cache() -> &'static RemoteBrowserCache {
    static CACHE: OnceLock<RemoteBrowserCache> = OnceLock::new();
    CACHE.get_or_init(|| RemoteBrowserCache::with_ttl(DEFAULT_DIR_CACHE_TTL))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_listing(path: &str) -> CachedDirListing {
        CachedDirListing {
            path: path.to_owned(),
            entries: Vec::new(),
            truncated: false,
        }
    }

    #[test]
    fn cache_hits_normalizes_and_invalidates() {
        let cache = RemoteBrowserCache::with_ttl(Duration::from_secs(30));
        cache.insert("nas1", "/photos/", sample_listing("/photos"));
        assert!(cache.get("NAS1", "/photos").is_some());
        assert_eq!(cache.len(), 1);

        cache.invalidate_path("nas1", "/photos/");
        assert!(cache.get("nas1", "/photos").is_none());

        cache.insert("nas1", "/a", sample_listing("/a"));
        cache.insert("nas1", "/b", sample_listing("/b"));
        cache.insert("nas2", "/a", sample_listing("/a"));
        cache.invalidate_site("nas1");
        assert!(cache.get("nas1", "/a").is_none());
        assert!(cache.get("nas2", "/a").is_some());
    }

    #[test]
    fn cache_expires_after_ttl() {
        let cache = RemoteBrowserCache::with_ttl(Duration::from_millis(10));
        cache.insert("site", "/dir", sample_listing("/dir"));
        std::thread::sleep(Duration::from_millis(25));
        assert!(cache.get("site", "/dir").is_none());
    }
}
