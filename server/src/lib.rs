//! `supercopy-license` — a single-binary, multi-product licence/activation and
//! update-entitlement server.
//!
//! The library crate exists so the HTTP layer, the business rules and the
//! signing contract can all be exercised by real tests (unit tests in-module and
//! end-to-end tests over `std::net::TcpListener` on port 0).
//!
//! Deployment shape: one process, one data directory, N products. Each product
//! has its own ECDSA P-256 key pair. Clients verify signed blobs with a public
//! key compiled into the app, so a fake server cannot mint licences. TLS is
//! terminated by a reverse proxy; this binary speaks plain HTTP/1.1 only.

pub mod activate;
pub mod admin;
pub mod audit;
pub mod client_verify;
pub mod config;
pub mod db;
pub mod http;
pub mod keystore;
pub mod lockfile;
pub mod ratelimit;
pub mod routes;
pub mod shutdown;
pub mod sign;
pub mod store;
pub mod testing;
pub mod update;
pub mod util;

use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use audit::Logger;
use keystore::{Keystore, Signers};
use ratelimit::RateLimiter;
use store::{Store, StoreError};

pub use config::Config;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug)]
pub enum BootError {
    Store(StoreError),
    KeyDir(io::Error),
    Database(String),
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootError::Store(error) => write!(f, "{}", error),
            BootError::KeyDir(error) => {
                write!(f, "could not open the signing key directory: {}", error)
            }
            BootError::Database(error) => {
                write!(f, "could not open SQLite user database: {}", error)
            }
        }
    }
}

impl std::error::Error for BootError {}

pub struct AppState {
    pub cfg: Config,
    pub store: Mutex<Store>,
    pub user_db: Mutex<db::UserDb>,
    pub signers: RwLock<Signers>,
    pub keystore: Keystore,
    pub limiter: Mutex<RateLimiter>,
    pub log: Logger,
    pub started_at: i64,
}

impl AppState {
    /// Open the store (taking the exclusive data-directory lock), load the
    /// per-product signing keys and build the shared state. Fails fast: the
    /// process must not start with an unusable store or a missing key.
    pub fn bootstrap(cfg: Config) -> Result<Arc<AppState>, BootError> {
        let log = Logger::new(cfg.log_level);
        let limits = cfg.rate_limits();
        let started_at = util::now_ts();
        log.info(&format!(
            "supercopy-license {} starting (data_dir={}, key_dir={}, listen={})",
            VERSION,
            cfg.data_dir.display(),
            cfg.key_dir.display(),
            cfg.listen
        ));

        let store = Store::open(&cfg.data_dir).map_err(BootError::Store)?;
        let user_db = db::UserDb::open(&cfg.data_dir).map_err(BootError::Database)?;
        for warning in store.load_warnings() {
            log.warn(warning);
        }
        let keystore = Keystore::new(&cfg.key_dir).map_err(BootError::KeyDir)?;
        let (signers, problems) = Signers::load_from(&store, &keystore);
        for problem in &problems {
            log.error(problem);
        }
        let counts = store.counts();
        log.info(&format!(
            "store loaded: {} product(s), {} licence(s), {} active seat(s), {} release(s)",
            counts.products, counts.licenses, counts.activations_active, counts.releases
        ));
        log.info(&format!(
            "signing keys loaded: {} of {} active product(s)",
            signers.len(),
            counts.products
        ));
        if !problems.is_empty() {
            log.error("one or more products cannot sign; /healthz will report degraded");
        }

        Ok(Arc::new(AppState {
            cfg,
            store: Mutex::new(store),
            user_db: Mutex::new(user_db),
            signers: RwLock::new(signers),
            keystore,
            limiter: Mutex::new(RateLimiter::new(limits)),
            log,
            started_at,
        }))
    }

    pub fn lock_user_db(&self) -> MutexGuard<'_, db::UserDb> {
        self.user_db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A panic in one request thread must not poison the store for everyone
    /// else, so poisoning is recovered rather than propagated.
    pub fn lock_store(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn lock_signers(&self) -> RwLockReadGuard<'_, Signers> {
        self.signers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn lock_signers_mut(&self) -> RwLockWriteGuard<'_, Signers> {
        self.signers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn lock_limiter(&self) -> MutexGuard<'_, RateLimiter> {
        self.limiter
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_creates_directories_and_reports_healthy_without_products() {
        let temp = testing::TempDir::new("bootstrap");
        let cfg = Config::for_tests(temp.path().join("data"), temp.path().join("keys"));
        let state = AppState::bootstrap(cfg).unwrap();
        assert!(temp.path().join("data").is_dir());
        assert!(temp.path().join("keys").is_dir());
        assert_eq!(state.lock_store().counts().products, 0);
        assert!(state.lock_signers().is_empty());
    }

    #[test]
    fn boot_error_display_mentions_the_problem() {
        let temp = testing::TempDir::new("bootstrap-lock");
        let data = temp.path().join("data");
        let cfg = Config::for_tests(data.clone(), temp.path().join("keys"));
        let _first = AppState::bootstrap(cfg.clone()).unwrap();
        let error = AppState::bootstrap(cfg).err().unwrap();
        let text = error.to_string();
        assert!(text.contains("locked"), "unexpected error: {}", text);
    }
}
