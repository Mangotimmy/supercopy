//! Shared pure-Rust P2P discovery, 6-digit PIN pairing, "Remember this PC" mutual trust store,
//! and encrypted high-bandwidth small-file batch transfer for SuperCopy across Windows, Linux,
//! and macOS.

pub mod discovery;
pub mod identity;
pub mod pin_auth;
pub mod transfer;
pub mod trusted_peers;

pub use discovery::{DiscoveredPeer, DiscoveryService, TransportKind};
pub use identity::{DeviceIdentity, PeerOs};
pub use pin_auth::{
    client_authenticate, format_pin, generate_pin, host_authenticate, AuthOutcome, ClientAuthMode,
    PinGuard, MAX_PIN_ATTEMPTS,
};
pub use transfer::{receive_files, send_files, TransferProgress, TransferSummary};
pub use trusted_peers::{TrustedPeer, TrustedPeerStore};

/// Constant-time 32-byte equality comparison to prevent timing side-channels on MACs/proofs.
pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| format!("OS CSPRNG failed: {e}"))?;
    Ok(out)
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub(crate) fn hex_decode_32(s: &str) -> Result<[u8; 32], String> {
    let s = s.trim();
    if s.len() != 64 {
        return Err("Expected 64-char hex key".to_owned());
    }
    let mut out = [0u8; 32];
    let bytes = s.as_bytes();
    for i in 0..32 {
        let hi = from_hex_nibble(bytes[i * 2])?;
        let lo = from_hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn from_hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("Invalid hex character".to_owned()),
    }
}
