//! Per-product signing keys on disk.
//!
//! Layout under `LICENSE_KEY_DIR`:
//!
//! ```text
//! <product>.<key_id>.key.pem   PKCS#8 PEM, mode 0600 on Unix
//! <product>.<key_id>.pub.pem   SubjectPublicKeyInfo PEM (safe to publish)
//! ```
//!
//! One pair per product. A rotation writes a new pair and leaves the old files
//! in place: the old public key must keep verifying already-issued blobs for
//! the documented grace window.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use p256::ecdsa::SigningKey;

use crate::sign::{self, GeneratedKey};

#[derive(Debug)]
pub enum KeyStoreError {
    Io(io::Error),
    Crypto(String),
    Missing(PathBuf),
}

impl fmt::Display for KeyStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyStoreError::Io(e) => write!(f, "key store I/O error: {}", e),
            KeyStoreError::Crypto(e) => write!(f, "key store crypto error: {}", e),
            KeyStoreError::Missing(p) => write!(
                f,
                "signing key file '{}' is missing; restore it from backup or run \
                 `supercopy-license gen-key --product <id>`",
                p.display()
            ),
        }
    }
}

impl From<io::Error> for KeyStoreError {
    fn from(e: io::Error) -> KeyStoreError {
        KeyStoreError::Io(e)
    }
}

pub struct Keystore {
    dir: PathBuf,
}

impl Keystore {
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Keystore> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        Ok(Keystore { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn private_path(&self, product: &str, key_id: &str) -> PathBuf {
        self.dir.join(format!("{}.{}.key.pem", product, key_id))
    }

    pub fn public_path(&self, product: &str, key_id: &str) -> PathBuf {
        self.dir.join(format!("{}.{}.pub.pem", product, key_id))
    }

    /// Persist a generated pair. The private key file is created (or replaced)
    /// with mode 0600 on Unix and is never world-readable.
    pub fn write_key(&self, product: &str, key: &GeneratedKey) -> io::Result<()> {
        let private = self.private_path(product, &key.key_id);
        {
            use std::io::Write as _;
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&private)?;
            file.write_all(key.secret_pem.as_bytes())?;
            file.flush()?;
            file.sync_all()?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&private, fs::Permissions::from_mode(0o600))?;
        }
        fs::write(
            self.public_path(product, &key.key_id),
            key.public_pem.as_bytes(),
        )?;
        Ok(())
    }

    pub fn has_private_key(&self, product: &str, key_id: &str) -> bool {
        self.private_path(product, key_id).is_file()
    }

    pub fn load_signing_key(
        &self,
        product: &str,
        key_id: &str,
    ) -> Result<SigningKey, KeyStoreError> {
        let path = self.private_path(product, key_id);
        if !path.is_file() {
            return Err(KeyStoreError::Missing(path));
        }
        let pem = fs::read_to_string(&path)?;
        sign::parse_signing_key(&pem).map_err(|e| KeyStoreError::Crypto(e.to_string()))
    }
}

pub struct LoadedSigner {
    pub key_id: String,
    pub signing: SigningKey,
}

/// Process-wide map of product id -> the key currently used to sign for it.
/// Held behind an `RwLock` by the app state so `rotate-key` can swap it without
/// a restart.
#[derive(Default)]
pub struct Signers {
    products: HashMap<String, LoadedSigner>,
}

impl Signers {
    pub fn new() -> Signers {
        Signers::default()
    }

    pub fn get(&self, product: &str) -> Option<&LoadedSigner> {
        self.products.get(product)
    }

    pub fn insert(&mut self, product: &str, key_id: String, signing: SigningKey) {
        self.products
            .insert(product.to_string(), LoadedSigner { key_id, signing });
    }

    pub fn len(&self) -> usize {
        self.products.len()
    }

    pub fn is_empty(&self) -> bool {
        self.products.is_empty()
    }

    /// Load the current signing key for every active product. Missing or
    /// unreadable keys are returned as human-readable problems; `/healthz`
    /// reports them, and requests for that product fail with `server_error`
    /// rather than silently returning an unverifiable blob.
    pub fn load_from(store: &crate::store::Store, keystore: &Keystore) -> (Signers, Vec<String>) {
        let mut signers = Signers::new();
        let mut problems = Vec::new();
        for product in store.products() {
            if product.retired_at != 0 {
                continue;
            }
            let Some(key) = product.current_key() else {
                problems.push(format!(
                    "product '{}' has no signing key row",
                    product.product_id
                ));
                continue;
            };
            match keystore.load_signing_key(&product.product_id, &key.key_id) {
                Ok(signing) => signers.insert(&product.product_id, key.key_id.clone(), signing),
                Err(e) => problems.push(format!(
                    "product '{}' key '{}': {}",
                    product.product_id, key.key_id, e
                )),
            }
        }
        (signers, problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn writes_and_loads_a_key_pair() {
        let temp = TempDir::new("keystore");
        let keystore = Keystore::new(temp.path().join("keys")).unwrap();
        let key = sign::generate_key().unwrap();
        keystore.write_key("supercopy", &key).unwrap();
        assert!(keystore.has_private_key("supercopy", &key.key_id));

        let loaded = keystore.load_signing_key("supercopy", &key.key_id).unwrap();
        let blob = sign::sign_claims(
            &crate::sign::LicenseClaims {
                product: "supercopy".into(),
                license_uuid: "u".into(),
                device_uuid: "d".into(),
                machine_id: "m".into(),
                tier: "pro".into(),
                issued_at: 1,
                expires_at: 0,
                grace_days: 14,
                nonce: "n".into(),
            },
            &loaded,
            &key.key_id,
        )
        .unwrap();
        sign::verify_blob(&key.public_pem, &blob).unwrap();
        sign::verify_blob(&key.public_key_b64, &blob).unwrap();
    }

    #[test]
    fn missing_key_is_reported_not_panicked() {
        let temp = TempDir::new("keystore-missing");
        let keystore = Keystore::new(temp.path().join("keys")).unwrap();
        match keystore.load_signing_key("supercopy", "deadbeef") {
            Err(KeyStoreError::Missing(_)) => {}
            other => panic!("expected Missing, got {:?}", other.err()),
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_key_file_is_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new("keystore-mode");
        let keystore = Keystore::new(temp.path().join("keys")).unwrap();
        let key = sign::generate_key().unwrap();
        keystore.write_key("supercopy", &key).unwrap();
        let mode = fs::metadata(keystore.private_path("supercopy", &key.key_id))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
