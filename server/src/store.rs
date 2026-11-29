//! Append-only JSON-lines store with an in-memory index.
//!
//! One file per entity, one JSON object per line. Updates are appended as a new
//! row and the last row for a primary key wins (that is what makes revocation
//! and seat release cheap and crash-safe). Compaction rewrites a file to only
//! its live rows via temp file + `rename`, which is atomic on both NTFS and
//! POSIX. An exclusive lock on the data directory keeps two instances apart.
//!
//! Rows are designed for forward compatibility: every field added after v1 is
//! `#[serde(default)]`, so an older binary can read a newer file.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::lockfile::DataDirLock;

pub const PRODUCTS_FILE: &str = "products.jsonl";
pub const LICENSES_FILE: &str = "licenses.jsonl";
pub const ACTIVATIONS_FILE: &str = "activations.jsonl";
pub const RELEASES_FILE: &str = "releases.jsonl";

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Encoding(String),
    Corrupt {
        file: String,
        line: usize,
        detail: String,
    },
    DuplicateProduct(String),
    DuplicateLicense(String),
    ProductNotFound(String),
    LicenseNotFound(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Io(e) => write!(f, "store I/O error: {}", e),
            StoreError::Encoding(e) => write!(f, "store serialisation error: {}", e),
            StoreError::Corrupt { file, line, detail } => write!(
                f,
                "store file '{}' is corrupt at line {}: {} (restore from backup before starting)",
                file, line, detail
            ),
            StoreError::DuplicateProduct(id) => write!(f, "product '{}' already exists", id),
            StoreError::DuplicateLicense(id) => write!(f, "licence '{}' already exists", id),
            StoreError::ProductNotFound(id) => write!(f, "product '{}' not found", id),
            StoreError::LicenseNotFound(id) => write!(f, "licence '{}' not found", id),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> StoreError {
        StoreError::Io(e)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProductKey {
    pub key_id: String,
    #[serde(default = "default_algorithm")]
    pub algorithm: String,
    /// base64url (no padding) of the DER SubjectPublicKeyInfo.
    pub public_key: String,
    /// The same key as a PEM document, for pasting into an app build.
    #[serde(default)]
    pub public_key_pem: String,
    pub created_at: i64,
    /// 0 = currently used for signing. A rotation sets this to
    /// `now + grace_days` on the previous key.
    #[serde(default)]
    pub valid_until: i64,
}

fn default_algorithm() -> String {
    crate::sign::ALGORITHM.to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Product {
    pub product_id: String,
    pub display_name: String,
    #[serde(default = "default_algorithm")]
    pub algorithm: String,
    #[serde(default = "default_tier")]
    pub tier_default: String,
    #[serde(default = "default_max_devices")]
    pub max_devices: u32,
    #[serde(default = "default_grace_days")]
    pub grace_days: u32,
    pub created_at: i64,
    #[serde(default)]
    pub retired_at: i64,
    pub keys: Vec<ProductKey>,
}

fn default_tier() -> String {
    "pro".to_string()
}

fn default_max_devices() -> u32 {
    1
}

fn default_grace_days() -> u32 {
    14
}

impl Product {
    pub fn current_key(&self) -> Option<&ProductKey> {
        self.keys
            .iter()
            .filter(|k| k.valid_until == 0)
            .max_by_key(|k| k.created_at)
            .or_else(|| self.keys.iter().max_by_key(|k| k.created_at))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct License {
    pub license_uuid: String,
    pub product_id: String,
    /// Raw address, kept only here (support + GDPR deletion). Logs use
    /// `email_hash`.
    pub email: String,
    pub email_hash: String,
    /// `sha256(normalized license key)`, hex. The sellable key itself is shown
    /// once at issue time and never stored.
    #[serde(default)]
    pub key_hash: String,
    #[serde(default = "default_tier")]
    pub tier: String,
    #[serde(default = "default_max_devices")]
    pub max_devices: u32,
    #[serde(default = "default_grace_days")]
    pub grace_days: u32,
    pub created_at: i64,
    /// 0 = perpetual.
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub revoked_at: i64,
    #[serde(default)]
    pub revoked_reason: String,
    #[serde(default)]
    pub note: String,
}

impl License {
    pub fn is_revoked(&self) -> bool {
        self.revoked_at != 0
    }

    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at != 0 && self.expires_at <= now
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Activation {
    pub license_uuid: String,
    pub device_uuid: String,
    pub machine_id: String,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub os: String,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    /// 0 = seat held; otherwise the epoch at which it was released.
    #[serde(default)]
    pub released_at: i64,
    /// `sha256(ip + pepper)`; the raw address is not persisted.
    #[serde(default)]
    pub ip_hash: String,
}

impl Activation {
    pub fn is_active(&self) -> bool {
        self.released_at == 0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub product_id: String,
    pub version: String,
    pub channel: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub min_version: String,
    #[serde(default)]
    pub notes_url: String,
    pub published_at: i64,
    #[serde(default)]
    pub yanked: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreCounts {
    pub products: usize,
    pub licenses: usize,
    pub activations_active: usize,
    pub activations_total: usize,
    pub releases: usize,
}

pub struct Store {
    dir: PathBuf,
    products: BTreeMap<String, Product>,
    licenses: BTreeMap<String, License>,
    activations: BTreeMap<(String, String), Activation>,
    releases: BTreeMap<(String, String, String), Release>,
    line_counts: BTreeMap<&'static str, usize>,
    warnings: Vec<String>,
    _lock: DataDirLock,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.dir)
            .field("counts", &self.counts())
            .field("warnings", &self.warnings.len())
            .finish()
    }
}

impl Store {
    pub fn open(dir: &Path) -> Result<Store, StoreError> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        let lock = DataDirLock::acquire(dir)?;

        let (product_rows, product_lines, mut warnings) =
            load_jsonl::<Product>(&dir.join(PRODUCTS_FILE), PRODUCTS_FILE)?;
        let (license_rows, license_lines, license_warnings) =
            load_jsonl::<License>(&dir.join(LICENSES_FILE), LICENSES_FILE)?;
        let (activation_rows, activation_lines, activation_warnings) =
            load_jsonl::<Activation>(&dir.join(ACTIVATIONS_FILE), ACTIVATIONS_FILE)?;
        let (release_rows, release_lines, release_warnings) =
            load_jsonl::<Release>(&dir.join(RELEASES_FILE), RELEASES_FILE)?;
        warnings.extend(license_warnings);
        warnings.extend(activation_warnings);
        warnings.extend(release_warnings);

        // Last row for a primary key wins: appended updates are legitimate.
        let mut products = BTreeMap::new();
        for product in product_rows {
            products.insert(product.product_id.clone(), product);
        }
        let mut licenses = BTreeMap::new();
        for license in license_rows {
            licenses.insert(license.license_uuid.clone(), license);
        }
        let mut activations = BTreeMap::new();
        for activation in activation_rows {
            activations.insert(
                (
                    activation.license_uuid.clone(),
                    activation.device_uuid.clone(),
                ),
                activation,
            );
        }
        let mut releases = BTreeMap::new();
        for release in release_rows {
            releases.insert(
                (
                    release.product_id.clone(),
                    release.channel.clone(),
                    release.version.clone(),
                ),
                release,
            );
        }

        for license in licenses.values() {
            if !products.contains_key(&license.product_id) {
                warnings.push(format!(
                    "licence '{}' refers to unknown product '{}'",
                    license.license_uuid, license.product_id
                ));
            }
        }

        let mut store = Store {
            dir: dir.to_path_buf(),
            products,
            licenses,
            activations,
            releases,
            line_counts: BTreeMap::from([
                (PRODUCTS_FILE, product_lines),
                (LICENSES_FILE, license_lines),
                (ACTIVATIONS_FILE, activation_lines),
                (RELEASES_FILE, release_lines),
            ]),
            warnings,
            _lock: lock,
        };
        store.maybe_compact()?;
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn load_warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn counts(&self) -> StoreCounts {
        StoreCounts {
            products: self.products.len(),
            licenses: self.licenses.len(),
            activations_active: self.activations.values().filter(|a| a.is_active()).count(),
            activations_total: self.activations.len(),
            releases: self.releases.len(),
        }
    }

    // ---- products -------------------------------------------------------

    pub fn products(&self) -> Vec<Product> {
        self.products.values().cloned().collect()
    }

    pub fn product(&self, product_id: &str) -> Option<Product> {
        self.products.get(product_id).cloned()
    }

    pub fn create_product(&mut self, product: Product) -> Result<(), StoreError> {
        if self.products.contains_key(&product.product_id) {
            return Err(StoreError::DuplicateProduct(product.product_id));
        }
        self.append(PRODUCTS_FILE, &product)?;
        self.products.insert(product.product_id.clone(), product);
        Ok(())
    }

    pub fn save_product(&mut self, product: Product) -> Result<(), StoreError> {
        if !self.products.contains_key(&product.product_id) {
            return Err(StoreError::ProductNotFound(product.product_id));
        }
        self.append(PRODUCTS_FILE, &product)?;
        self.products.insert(product.product_id.clone(), product);
        Ok(())
    }

    // ---- licences -------------------------------------------------------

    pub fn licenses(&self) -> Vec<License> {
        self.licenses.values().cloned().collect()
    }

    pub fn license(&self, license_uuid: &str) -> Option<License> {
        self.licenses.get(license_uuid).cloned()
    }

    pub fn licenses_for_email_hash(&self, product_id: &str, email_hash: &str) -> Vec<License> {
        self.licenses
            .values()
            .filter(|l| l.product_id == product_id && l.email_hash == email_hash)
            .cloned()
            .collect()
    }

    pub fn license_for_key_hash(&self, product_id: &str, key_hash: &str) -> Option<License> {
        self.licenses
            .values()
            .find(|l| {
                l.product_id == product_id && !l.key_hash.is_empty() && l.key_hash == key_hash
            })
            .cloned()
    }

    pub fn insert_license(&mut self, license: License) -> Result<(), StoreError> {
        if self.licenses.contains_key(&license.license_uuid) {
            return Err(StoreError::DuplicateLicense(license.license_uuid));
        }
        self.append(LICENSES_FILE, &license)?;
        self.licenses.insert(license.license_uuid.clone(), license);
        Ok(())
    }

    pub fn save_license(&mut self, license: License) -> Result<(), StoreError> {
        if !self.licenses.contains_key(&license.license_uuid) {
            return Err(StoreError::LicenseNotFound(license.license_uuid));
        }
        self.append(LICENSES_FILE, &license)?;
        self.licenses.insert(license.license_uuid.clone(), license);
        Ok(())
    }

    /// GDPR-style erasure: drop the licence and every activation that belongs
    /// to it, then compact the affected files so the rows are physically gone.
    pub fn erase_license(
        &mut self,
        product_id: &str,
        license_uuid: &str,
    ) -> Result<usize, StoreError> {
        let license = self
            .licenses
            .get(license_uuid)
            .ok_or_else(|| StoreError::LicenseNotFound(license_uuid.to_string()))?;
        if license.product_id != product_id {
            return Err(StoreError::LicenseNotFound(license_uuid.to_string()));
        }
        let keys: Vec<(String, String)> = self
            .activations
            .keys()
            .filter(|(uuid, _)| uuid == license_uuid)
            .cloned()
            .collect();
        let removed = keys.len();
        for key in keys {
            self.activations.remove(&key);
        }
        self.licenses.remove(license_uuid);
        self.compact()?;
        Ok(removed)
    }

    // ---- activations ----------------------------------------------------

    pub fn activations_for(&self, license_uuid: &str) -> Vec<Activation> {
        self.activations
            .values()
            .filter(|a| a.license_uuid == license_uuid)
            .cloned()
            .collect()
    }

    pub fn active_seats(&self, license_uuid: &str) -> Vec<Activation> {
        self.activations
            .values()
            .filter(|a| a.license_uuid == license_uuid && a.is_active())
            .cloned()
            .collect()
    }

    pub fn active_seat_count(&self, license_uuid: &str) -> usize {
        self.active_seats(license_uuid).len()
    }

    /// Find the active seat that this activation request already owns:
    /// same device uuid, or (after a reinstall) the same machine id.
    pub fn active_activation(
        &self,
        license_uuid: &str,
        device_uuid: &str,
        machine_id: &str,
    ) -> Option<Activation> {
        let mut by_machine: Option<Activation> = None;
        for activation in self.activations.values() {
            if activation.license_uuid != license_uuid || !activation.is_active() {
                continue;
            }
            if activation.device_uuid == device_uuid {
                return Some(activation.clone());
            }
            if !machine_id.is_empty() && activation.machine_id == machine_id && by_machine.is_none()
            {
                by_machine = Some(activation.clone());
            }
        }
        by_machine
    }

    pub fn save_activation(&mut self, activation: Activation) -> Result<(), StoreError> {
        self.append(ACTIVATIONS_FILE, &activation)?;
        self.activations.insert(
            (
                activation.license_uuid.clone(),
                activation.device_uuid.clone(),
            ),
            activation,
        );
        Ok(())
    }

    pub fn release_activation(
        &mut self,
        license_uuid: &str,
        device_uuid: &str,
        now: i64,
    ) -> Result<bool, StoreError> {
        let key = (license_uuid.to_string(), device_uuid.to_string());
        let Some(mut activation) = self.activations.get(&key).cloned() else {
            return Ok(false);
        };
        if !activation.is_active() {
            return Ok(false);
        }
        activation.released_at = now;
        activation.last_seen_at = now;
        self.save_activation(activation)?;
        Ok(true)
    }

    /// Release every held seat for a licence. Used by admin re-seat.
    pub fn release_all_activations(
        &mut self,
        license_uuid: &str,
        now: i64,
    ) -> Result<usize, StoreError> {
        let seats = self.active_seats(license_uuid);
        let count = seats.len();
        for mut activation in seats {
            activation.released_at = now;
            activation.last_seen_at = now;
            self.save_activation(activation)?;
        }
        Ok(count)
    }

    // ---- releases -------------------------------------------------------

    pub fn releases(&self) -> Vec<Release> {
        self.releases.values().cloned().collect()
    }

    pub fn save_release(&mut self, release: Release) -> Result<(), StoreError> {
        self.append(RELEASES_FILE, &release)?;
        self.releases.insert(
            (
                release.product_id.clone(),
                release.channel.clone(),
                release.version.clone(),
            ),
            release,
        );
        Ok(())
    }

    // ---- durability -----------------------------------------------------

    fn append<T: Serialize>(&mut self, file: &'static str, row: &T) -> Result<(), StoreError> {
        let path = self.dir.join(file);
        let line = serde_json::to_string(row).map_err(|e| StoreError::Encoding(e.to_string()))?;
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&path)?;
        handle.write_all(line.as_bytes())?;
        handle.write_all(b"\n")?;
        handle.flush()?;
        handle.sync_data()?;
        *self.line_counts.entry(file).or_insert(0) += 1;
        Ok(())
    }

    /// Rewrite every file to its live rows. Called on erasure and when the logs
    /// hold too many superseded/tombstoned rows.
    pub fn compact(&mut self) -> Result<(), StoreError> {
        let products: Vec<Product> = self.products.values().cloned().collect();
        let licenses: Vec<License> = self.licenses.values().cloned().collect();
        let activations: Vec<Activation> = self.activations.values().cloned().collect();
        let releases: Vec<Release> = self.releases.values().cloned().collect();

        rewrite_jsonl(&self.dir.join(PRODUCTS_FILE), &products)?;
        rewrite_jsonl(&self.dir.join(LICENSES_FILE), &licenses)?;
        rewrite_jsonl(&self.dir.join(ACTIVATIONS_FILE), &activations)?;
        rewrite_jsonl(&self.dir.join(RELEASES_FILE), &releases)?;

        self.line_counts.insert(PRODUCTS_FILE, products.len());
        self.line_counts.insert(LICENSES_FILE, licenses.len());
        self.line_counts.insert(ACTIVATIONS_FILE, activations.len());
        self.line_counts.insert(RELEASES_FILE, releases.len());
        Ok(())
    }

    fn maybe_compact(&mut self) -> Result<(), StoreError> {
        let live = [
            (PRODUCTS_FILE, self.products.len()),
            (LICENSES_FILE, self.licenses.len()),
            (ACTIVATIONS_FILE, self.activations.len()),
            (RELEASES_FILE, self.releases.len()),
        ];
        let needs_compaction = live.iter().any(|(file, rows)| {
            let lines = self.line_counts.get(file).copied().unwrap_or(0);
            lines > rows * 2 + 64
        });
        if needs_compaction {
            self.compact()?;
            self.warnings
                .push("compacted append-only store on startup".to_string());
        }
        Ok(())
    }

    /// Live row count currently held in memory for one store file.
    pub fn live_rows(&self, file: &str) -> usize {
        match file {
            PRODUCTS_FILE => self.products.len(),
            LICENSES_FILE => self.licenses.len(),
            ACTIVATIONS_FILE => self.activations.len(),
            RELEASES_FILE => self.releases.len(),
            _ => 0,
        }
    }

    /// Non-empty line count physically present in one store file (tests and
    /// operator tooling).
    pub fn lines_on_disk(&self, file: &str) -> io::Result<usize> {
        let text = fs::read_to_string(self.dir.join(file))?;
        Ok(text.lines().filter(|l| !l.trim().is_empty()).count())
    }
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = bytes {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = bytes {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Parse a JSONL file. A torn final line (what a crash during `write` looks
/// like) is ignored with a warning; corruption anywhere else is fatal so the
/// operator restores a backup instead of silently losing licences.
fn load_jsonl<T: for<'de> Deserialize<'de>>(
    path: &Path,
    file: &'static str,
) -> Result<(Vec<T>, usize, Vec<String>), StoreError> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0, Vec::new())),
        Err(e) => return Err(StoreError::Io(e)),
    };
    let raw_lines: Vec<&[u8]> = data.split(|b| *b == b'\n').collect();
    let mut rows = Vec::new();
    let mut lines = 0usize;
    let mut warnings = Vec::new();
    for (index, raw) in raw_lines.iter().enumerate() {
        let trimmed = trim_ascii(raw);
        if trimmed.is_empty() {
            continue;
        }
        lines += 1;
        match serde_json::from_slice::<T>(trimmed) {
            Ok(row) => rows.push(row),
            Err(e) => {
                let is_final = raw_lines[index + 1..]
                    .iter()
                    .all(|line| trim_ascii(line).is_empty());
                if is_final {
                    warnings.push(format!("{}: ignored a truncated final line ({})", file, e));
                } else {
                    return Err(StoreError::Corrupt {
                        file: file.to_string(),
                        line: lines,
                        detail: e.to_string(),
                    });
                }
            }
        }
    }
    Ok((rows, lines, warnings))
}

fn rewrite_jsonl<T: Serialize>(path: &Path, rows: &[T]) -> Result<(), StoreError> {
    let tmp = path.with_extension("jsonl.tmp");
    {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&tmp)?;
        for row in rows {
            let line =
                serde_json::to_string(row).map_err(|e| StoreError::Encoding(e.to_string()))?;
            handle.write_all(line.as_bytes())?;
            handle.write_all(b"\n")?;
        }
        handle.flush()?;
        handle.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    sync_parent_dir(path);
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

#[cfg(windows)]
fn sync_parent_dir(_path: &Path) {
    // NTFS makes the rename durable through the file handle flush above; there
    // is no portable directory-fsync on Windows.
}

/// Test helper bundle: sample rows that are internally consistent.
#[cfg(test)]
pub fn sample_product(product_id: &str) -> Product {
    Product {
        product_id: product_id.to_string(),
        display_name: "Sample".to_string(),
        algorithm: crate::sign::ALGORITHM.to_string(),
        tier_default: "pro".to_string(),
        max_devices: 1,
        grace_days: 14,
        created_at: 1_700_000_000,
        retired_at: 0,
        keys: vec![ProductKey {
            key_id: "0123456789abcdef".to_string(),
            algorithm: crate::sign::ALGORITHM.to_string(),
            public_key: "test-public".to_string(),
            public_key_pem: "test-pem".to_string(),
            created_at: 1_700_000_000,
            valid_until: 0,
        }],
    }
}

#[cfg(test)]
pub fn sample_license(uuid: &str, product_id: &str) -> License {
    License {
        license_uuid: uuid.to_string(),
        product_id: product_id.to_string(),
        email: "user@example.com".to_string(),
        email_hash: crate::util::hash_email("pepper", "user@example.com"),
        key_hash: String::new(),
        tier: "pro".to_string(),
        max_devices: 1,
        grace_days: 14,
        created_at: 1_700_000_000,
        expires_at: 0,
        revoked_at: 0,
        revoked_reason: String::new(),
        note: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    fn activation(uuid: &str, device: &str, machine: &str) -> Activation {
        Activation {
            license_uuid: uuid.to_string(),
            device_uuid: device.to_string(),
            machine_id: machine.to_string(),
            app_version: "1.0.0".to_string(),
            os: "windows-10".to_string(),
            first_seen_at: 1_700_000_000,
            last_seen_at: 1_700_000_000,
            released_at: 0,
            ip_hash: String::new(),
        }
    }

    #[test]
    fn append_then_reload_keeps_rows() {
        let temp = TempDir::new("store-reload");
        let dir = temp.path().join("data");
        {
            let mut store = Store::open(&dir).unwrap();
            store.create_product(sample_product("supercopy")).unwrap();
            store
                .insert_license(sample_license("lic-1", "supercopy"))
                .unwrap();
            store
                .save_activation(activation("lic-1", "dev-1", "M1"))
                .unwrap();
            store
                .save_release(Release {
                    product_id: "supercopy".into(),
                    version: "1.0.8".into(),
                    channel: "stable".into(),
                    url: "https://cdn.example.com/a.exe".into(),
                    sha256: "a".repeat(64),
                    size: 123,
                    min_version: "1.0.0".into(),
                    notes_url: String::new(),
                    published_at: 1_700_000_000,
                    yanked: false,
                })
                .unwrap();
        }
        let store = Store::open(&dir).unwrap();
        let counts = store.counts();
        assert_eq!(counts.products, 1);
        assert_eq!(counts.licenses, 1);
        assert_eq!(counts.activations_active, 1);
        assert_eq!(counts.releases, 1);
        assert_eq!(store.active_seat_count("lic-1"), 1);
        assert!(store.product("supercopy").unwrap().current_key().is_some());
        assert!(store.load_warnings().is_empty());
    }

    #[test]
    fn duplicate_license_uuid_is_rejected() {
        let temp = TempDir::new("store-duplicate");
        let mut store = Store::open(&temp.path().join("data")).unwrap();
        store.create_product(sample_product("supercopy")).unwrap();
        store
            .insert_license(sample_license("dup", "supercopy"))
            .unwrap();
        let err = store
            .insert_license(sample_license("dup", "supercopy"))
            .unwrap_err();
        assert!(matches!(err, StoreError::DuplicateLicense(_)));
        assert!(err.to_string().contains("dup"));
        // Reload sees exactly one licence.
        assert_eq!(store.counts().licenses, 1);
    }

    #[test]
    fn last_row_for_a_key_wins_on_reload() {
        let temp = TempDir::new("store-lww");
        let dir = temp.path().join("data");
        {
            let mut store = Store::open(&dir).unwrap();
            store.create_product(sample_product("supercopy")).unwrap();
            let mut license = sample_license("lic-1", "supercopy");
            store.insert_license(license.clone()).unwrap();
            license.revoked_at = 1_700_000_500;
            license.revoked_reason = "chargeback".into();
            store.save_license(license).unwrap();
        }
        let store = Store::open(&dir).unwrap();
        let license = store.license("lic-1").unwrap();
        assert_eq!(license.revoked_at, 1_700_000_500);
        assert_eq!(license.revoked_reason, "chargeback");
        assert_eq!(store.lines_on_disk(LICENSES_FILE).unwrap(), 2);
    }

    #[test]
    fn compaction_removes_superseded_rows_and_keeps_all_live_ones() {
        let temp = TempDir::new("store-compact");
        let dir = temp.path().join("data");
        {
            let mut store = Store::open(&dir).unwrap();
            store.create_product(sample_product("supercopy")).unwrap();
            for i in 0..3 {
                store
                    .insert_license(sample_license(&format!("lic-{}", i), "supercopy"))
                    .unwrap();
            }
            store
                .save_activation(activation("lic-0", "dev-0", "M0"))
                .unwrap();
            store
                .save_activation(activation("lic-0", "dev-1", "M1"))
                .unwrap();
            // Release one seat: a tombstone row is appended.
            assert!(store
                .release_activation("lic-0", "dev-0", 1_700_000_100)
                .unwrap());
            assert_eq!(store.lines_on_disk(ACTIVATIONS_FILE).unwrap(), 3);
            store.compact().unwrap();
            assert_eq!(store.lines_on_disk(ACTIVATIONS_FILE).unwrap(), 2);
            assert_eq!(store.lines_on_disk(LICENSES_FILE).unwrap(), 3);
        }
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.counts().licenses, 3);
        assert_eq!(store.active_seat_count("lic-0"), 1);
        assert_eq!(store.license("lic-2").unwrap().license_uuid, "lic-2");
    }

    #[test]
    fn erasing_a_licence_removes_its_activations_from_disk() {
        let temp = TempDir::new("store-erase");
        let dir = temp.path().join("data");
        let mut store = Store::open(&dir).unwrap();
        store.create_product(sample_product("supercopy")).unwrap();
        store
            .insert_license(sample_license("keep", "supercopy"))
            .unwrap();
        store
            .insert_license(sample_license("erase", "supercopy"))
            .unwrap();
        store
            .save_activation(activation("keep", "dev-a", "MA"))
            .unwrap();
        store
            .save_activation(activation("erase", "dev-b", "MB"))
            .unwrap();
        store
            .save_activation(activation("erase", "dev-c", "MC"))
            .unwrap();

        assert_eq!(store.erase_license("supercopy", "erase").unwrap(), 2);
        assert!(store.license("erase").is_none());
        assert_eq!(store.active_seat_count("erase"), 0);
        assert_eq!(store.lines_on_disk(LICENSES_FILE).unwrap(), 1);
        assert_eq!(store.lines_on_disk(ACTIVATIONS_FILE).unwrap(), 1);
        // Erasing twice is a clean not-found, never a panic.
        assert!(matches!(
            store.erase_license("supercopy", "erase"),
            Err(StoreError::LicenseNotFound(_))
        ));
        drop(store);

        let reopened = Store::open(&dir).unwrap();
        assert_eq!(reopened.counts().licenses, 1);
        assert_eq!(reopened.active_seat_count("keep"), 1);
    }

    #[test]
    fn seat_accounting_tracks_release_and_rebind() {
        let temp = TempDir::new("store-seats");
        let mut store = Store::open(&temp.path().join("data")).unwrap();
        store.create_product(sample_product("supercopy")).unwrap();
        let mut license = sample_license("lic-1", "supercopy");
        license.max_devices = 2;
        store.insert_license(license).unwrap();

        store
            .save_activation(activation("lic-1", "dev-1", "M1"))
            .unwrap();
        store
            .save_activation(activation("lic-1", "dev-2", "M2"))
            .unwrap();
        assert_eq!(store.active_seat_count("lic-1"), 2);

        // Same machine, new device uuid after a reinstall: still the same seat.
        let found = store.active_activation("lic-1", "dev-new", "M2").unwrap();
        assert_eq!(found.device_uuid, "dev-2");

        assert!(store
            .release_activation("lic-1", "dev-1", 1_700_000_200)
            .unwrap());
        assert_eq!(store.active_seat_count("lic-1"), 1);
        // Releasing twice is a no-op.
        assert!(!store
            .release_activation("lic-1", "dev-1", 1_700_000_300)
            .unwrap());

        // Re-binding dev-1 restores the seat count to 2.
        store
            .save_activation(activation("lic-1", "dev-1", "M1"))
            .unwrap();
        assert_eq!(store.active_seat_count("lic-1"), 2);

        assert_eq!(
            store
                .release_all_activations("lic-1", 1_700_000_400)
                .unwrap(),
            2
        );
        assert_eq!(store.active_seat_count("lic-1"), 0);
    }

    #[test]
    fn corrupt_middle_line_is_fatal_but_torn_tail_is_tolerated() {
        let temp = TempDir::new("store-corrupt");
        let dir = temp.path().join("data");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(LICENSES_FILE),
            "{\"license_uuid\":\"a\",\"product_id\":\"p\",\"email\":\"e\",\"email_hash\":\"h\",\"created_at\":1}\nnope\n{\"license_uuid\":\"c\",\"product_id\":\"p\",\"email\":\"e\",\"email_hash\":\"h\",\"created_at\":2}\n",
        )
        .unwrap();
        let err = Store::open(&dir).unwrap_err();
        assert!(matches!(err, StoreError::Corrupt { .. }));

        // A truncated final line is treated as a crash artefact.
        fs::write(
            dir.join(LICENSES_FILE),
            "{\"license_uuid\":\"a\",\"product_id\":\"p\",\"email\":\"e\",\"email_hash\":\"h\",\"created_at\":1}\n{\"license_uuid\":\"b\",\"pro",
        )
        .unwrap();
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.counts().licenses, 1);
        assert!(store
            .load_warnings()
            .iter()
            .any(|w| w.contains("truncated")));
    }

    #[test]
    fn state_survives_reopen_with_a_new_lock_holder() {
        let temp = TempDir::new("store-lock-reopen");
        let dir = temp.path().join("data");
        let store = Store::open(&dir).unwrap();
        assert!(
            Store::open(&dir).is_err(),
            "second instance must be refused"
        );
        drop(store);
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.counts().products, 0);
    }
}
