//! Persistent "Remember this PC" mutual trust store.
//!
//! Stores 256-bit mutual trust keys derived during an authenticated 6-digit PIN pairing so
//! remembered PCs can reconnect with 1 click and zero PIN, and can be revoked ("Forget") anytime.

use crate::identity::{config_dir, PeerOs};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPeer {
    pub device_id: String,
    pub display_name: String,
    pub os: PeerOs,
    pub trust_key: [u8; 32],
    pub last_connected_unix: u64,
    pub last_transport: String,
}

#[derive(Debug, Clone)]
pub struct TrustedPeerStore {
    path: PathBuf,
    peers: BTreeMap<String, TrustedPeer>,
}

impl TrustedPeerStore {
    pub fn default_path() -> PathBuf {
        config_dir().join("trusted_peers.tsv")
    }

    pub fn load_default() -> Self {
        Self::load(Self::default_path())
    }

    pub fn load(path: PathBuf) -> Self {
        let mut peers = BTreeMap::new();
        if let Ok(raw) = fs::read_to_string(&path) {
            for line in raw.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() < 6 {
                    continue;
                }
                let device_id = parts[0].trim().to_ascii_lowercase();
                let Ok(trust_key) = crate::hex_decode_32(parts[3]) else {
                    continue;
                };
                let peer = TrustedPeer {
                    device_id: device_id.clone(),
                    display_name: unescape_field(parts[1]),
                    os: PeerOs::from_tag(parts[2]),
                    trust_key,
                    last_connected_unix: parts[4].parse().unwrap_or(0),
                    last_transport: unescape_field(parts[5]),
                };
                peers.insert(device_id, peer);
            }
        }
        Self { path, peers }
    }

    pub fn list(&self) -> Vec<TrustedPeer> {
        let mut out: Vec<TrustedPeer> = self.peers.values().cloned().collect();
        out.sort_by(|a, b| b.last_connected_unix.cmp(&a.last_connected_unix));
        out
    }

    pub fn get(&self, device_id: &str) -> Option<&TrustedPeer> {
        self.peers.get(&device_id.trim().to_ascii_lowercase())
    }

    pub fn is_remembered(&self, device_id: &str) -> bool {
        self.get(device_id).is_some()
    }

    pub fn remember(&mut self, mut peer: TrustedPeer) -> Result<(), String> {
        peer.device_id = peer.device_id.trim().to_ascii_lowercase();
        if peer.last_connected_unix == 0 {
            peer.last_connected_unix = now_unix();
        }
        self.peers.insert(peer.device_id.clone(), peer);
        self.save()
    }

    pub fn touch(&mut self, device_id: &str, transport: &str) -> Result<(), String> {
        let key = device_id.trim().to_ascii_lowercase();
        if let Some(p) = self.peers.get_mut(&key) {
            p.last_connected_unix = now_unix();
            if !transport.is_empty() {
                p.last_transport = transport.to_owned();
            }
            self.save()?;
        }
        Ok(())
    }

    pub fn forget(&mut self, device_id: &str) -> Result<bool, String> {
        let key = device_id.trim().to_ascii_lowercase();
        let removed = self.peers.remove(&key).is_some();
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Create config dir failed: {e}"))?;
        }
        let mut buf = String::from("# SuperCopy Trusted Peers v1\n");
        for p in self.peers.values() {
            buf.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                p.device_id,
                escape_field(&p.display_name),
                p.os.as_tag(),
                crate::hex_encode(&p.trust_key),
                p.last_connected_unix,
                escape_field(&p.last_transport),
            ));
        }
        let tmp = temp_sibling(&self.path);
        fs::write(&tmp, buf.as_bytes()).map_err(|e| format!("Write trusted peers failed: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &self.path).or_else(|_| {
            let _ = fs::remove_file(&self.path);
            fs::rename(&tmp, &self.path)
        }).map_err(|e| format!("Commit trusted peers failed: {e}"))?;
        Ok(())
    }
}

fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "trusted_peers.tsv".to_owned());
    name.push_str(".tmp");
    path.with_file_name(name)
}

fn escape_field(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn unescape_field(s: &str) -> String {
    s.trim().to_owned()
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
