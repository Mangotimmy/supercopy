//! 6-Digit PIN & "Remember this PC" Mutual Authentication Protocol.
//!
//! Wire handshake (runs over any reliable TCP / Wi-Fi Direct stream):
//! 1. Host sends `HELLO_HOST`: `[MAGIC "SCP4":4][host_id_len:1][host_id][name_len:1][name][os:1][host_nonce:32]`
//! 2. Client sends `AUTH_REQ`: `[mode:1 (0=PIN, 1=Trusted)][remember:1][client_id_len:1][client_id][name_len:1][name][os:1][client_nonce:32][proof:32]`
//! 3. Host verifies `proof`:
//!    - For `PIN` mode: verifies against `PinGuard`'s current 6-digit PIN; after `MAX_PIN_ATTEMPTS`
//!      (3) failures, auto-rotates the PIN and replies `STATUS_PIN_ROTATED (2)`.
//!    - For `Trusted` mode: looks up `client_id` in `TrustedPeerStore` and verifies against the
//!      stored 256-bit `trust_key`.
//! 4. On success, Host replies `AUTH_OK`: `[STATUS_OK (0):1][host_proof:32]`.
//!    Both sides derive identical `session_key` (32B) and (when `remember == true` in PIN mode)
//!    identical `trust_key` (32B) and persist the peer in `TrustedPeerStore`.

use crate::identity::{DeviceIdentity, PeerOs};
use crate::trusted_peers::{TrustedPeer, TrustedPeerStore};
use std::io::{Read, Write};
use std::sync::Mutex;

pub const MAX_PIN_ATTEMPTS: u32 = 3;
const HELLO_MAGIC: [u8; 4] = *b"SCP4";
const MODE_PIN: u8 = 0;
const MODE_TRUSTED: u8 = 1;
const STATUS_OK: u8 = 0;
const STATUS_REJECTED: u8 = 1;
const STATUS_PIN_ROTATED: u8 = 2;

/// Generates a uniform random 6-digit numeric PIN (`"000000"`..=`"999999"`).
pub fn generate_pin() -> String {
    let bytes = crate::random_bytes::<4>().unwrap_or([1, 2, 3, 4]);
    let val = u32::from_le_bytes(bytes) % 1_000_000;
    format!("{val:06}")
}

/// Formats a 6-digit PIN for display (`"482917"` -> `"482 917"`).
pub fn format_pin(pin: &str) -> String {
    let digits: String = pin.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 6 {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        digits
    }
}

/// Strips spaces/dashes from user-typed PIN input.
pub fn normalize_pin(pin: &str) -> String {
    pin.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Thread-safe host PIN holder with automatic rotation after [`MAX_PIN_ATTEMPTS`] failures.
pub struct PinGuard {
    inner: Mutex<PinState>,
}

struct PinState {
    pin: String,
    failed_attempts: u32,
}

impl Default for PinGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl PinGuard {
    pub fn new() -> Self {
        Self::with_pin(generate_pin())
    }

    pub fn with_pin(pin: String) -> Self {
        Self {
            inner: Mutex::new(PinState {
                pin: normalize_pin(&pin),
                failed_attempts: 0,
            }),
        }
    }

    pub fn current_pin(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pin
            .clone()
    }

    pub fn rotate(&self) -> String {
        let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        st.pin = generate_pin();
        st.failed_attempts = 0;
        st.pin.clone()
    }

    /// Records a failed attempt; returns `Some(new_pin)` if the lockout threshold triggered rotation.
    pub fn record_failure(&self) -> Option<String> {
        let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        st.failed_attempts += 1;
        if st.failed_attempts >= MAX_PIN_ATTEMPTS {
            st.pin = generate_pin();
            st.failed_attempts = 0;
            Some(st.pin.clone())
        } else {
            None
        }
    }

    pub fn reset_failures(&self) {
        let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        st.failed_attempts = 0;
    }
}

#[derive(Debug, Clone)]
pub enum ClientAuthMode {
    Pin { pin: String, remember: bool },
    Trusted { trust_key: [u8; 32] },
}

#[derive(Debug, Clone)]
pub struct AuthOutcome {
    pub peer_device_id: String,
    pub peer_name: String,
    pub peer_os: PeerOs,
    pub session_key: [u8; 32],
    pub remembered: bool,
    pub used_trusted_token: bool,
}

fn derive_pin_secret(pin: &str, host_id: &str, client_id: &str, host_nonce: &[u8; 32], client_nonce: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("SuperCopy-v4-PIN-Auth-Secret");
    h.update(normalize_pin(pin).as_bytes());
    h.update(b"|");
    h.update(host_id.as_bytes());
    h.update(b"|");
    h.update(client_id.as_bytes());
    h.update(host_nonce);
    h.update(client_nonce);
    *h.finalize().as_bytes()
}

fn derive_proof(secret: &[u8; 32], role_tag: &[u8], host_nonce: &[u8; 32], client_nonce: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(secret);
    h.update(role_tag);
    h.update(host_nonce);
    h.update(client_nonce);
    *h.finalize().as_bytes()
}

fn derive_session_key(secret: &[u8; 32], host_nonce: &[u8; 32], client_nonce: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(secret);
    h.update(b"SuperCopy-v4-SessionKey");
    h.update(host_nonce);
    h.update(client_nonce);
    *h.finalize().as_bytes()
}

fn derive_trust_key(session_key: &[u8; 32], host_id: &str, client_id: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(session_key);
    h.update(b"SuperCopy-v4-RememberPC-TrustKey");
    h.update(host_id.as_bytes());
    h.update(b"|");
    h.update(client_id.as_bytes());
    *h.finalize().as_bytes()
}

fn write_short_str<W: Write>(w: &mut W, s: &str) -> Result<(), String> {
    let bytes = s.as_bytes();
    let len = bytes.len().min(200);
    w.write_all(&[len as u8]).map_err(|e| format!("Write len: {e}"))?;
    w.write_all(&bytes[..len]).map_err(|e| format!("Write str: {e}"))?;
    Ok(())
}

fn read_short_str<R: Read>(r: &mut R) -> Result<String, String> {
    let mut len = [0u8; 1];
    r.read_exact(&mut len).map_err(|e| format!("Read len: {e}"))?;
    let mut buf = vec![0u8; len[0] as usize];
    r.read_exact(&mut buf).map_err(|e| format!("Read str: {e}"))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn os_to_byte(os: PeerOs) -> u8 {
    match os {
        PeerOs::Windows => 1,
        PeerOs::Linux => 2,
        PeerOs::MacOs => 3,
        PeerOs::Android => 4,
        PeerOs::Ios => 5,
        PeerOs::Unknown => 0,
    }
}

fn byte_to_os(b: u8) -> PeerOs {
    match b {
        1 => PeerOs::Windows,
        2 => PeerOs::Linux,
        3 => PeerOs::MacOs,
        4 => PeerOs::Android,
        5 => PeerOs::Ios,
        _ => PeerOs::Unknown,
    }
}

/// Host-side authentication: advertises identity + nonce, verifies client's 6-digit PIN or
/// remembered 256-bit trust token, rotates PIN after 3 failures, and saves mutual trust if requested.
pub fn host_authenticate<S: Read + Write>(
    stream: &mut S,
    local: &DeviceIdentity,
    pin_guard: &PinGuard,
    trusted: &mut TrustedPeerStore,
    transport_label: &str,
) -> Result<AuthOutcome, String> {
    let host_nonce = crate::random_bytes::<32>()?;
    stream.write_all(&HELLO_MAGIC).map_err(|e| format!("Write hello magic: {e}"))?;
    write_short_str(stream, &local.device_id)?;
    write_short_str(stream, &local.hostname)?;
    stream.write_all(&[os_to_byte(local.os)]).map_err(|e| format!("Write os: {e}"))?;
    stream.write_all(&host_nonce).map_err(|e| format!("Write nonce: {e}"))?;
    stream.flush().map_err(|e| format!("Flush hello: {e}"))?;

    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr).map_err(|e| format!("Read auth header: {e}"))?;
    let mode = hdr[0];
    let want_remember = hdr[1] != 0;
    let client_id = read_short_str(stream)?;
    let client_name = read_short_str(stream)?;
    let mut os_b = [0u8; 1];
    stream.read_exact(&mut os_b).map_err(|e| format!("Read client os: {e}"))?;
    let client_os = byte_to_os(os_b[0]);
    let mut client_nonce = [0u8; 32];
    stream.read_exact(&mut client_nonce).map_err(|e| format!("Read client nonce: {e}"))?;
    let mut client_proof = [0u8; 32];
    stream.read_exact(&mut client_proof).map_err(|e| format!("Read client proof: {e}"))?;

    let (secret, used_trusted) = match mode {
        MODE_PIN => {
            let pin = pin_guard.current_pin();
            let secret = derive_pin_secret(&pin, &local.device_id, &client_id, &host_nonce, &client_nonce);
            let expected = derive_proof(&secret, b"CLIENT", &host_nonce, &client_nonce);
            if !crate::ct_eq_32(&client_proof, &expected) {
                let rotated = pin_guard.record_failure().is_some();
                let status = if rotated { STATUS_PIN_ROTATED } else { STATUS_REJECTED };
                let _ = stream.write_all(&[status]);
                let _ = stream.flush();
                return Err(if rotated {
                    "Incorrect PIN (3 attempts reached — PIN rotated)".to_owned()
                } else {
                    "Incorrect PIN".to_owned()
                });
            }
            pin_guard.reset_failures();
            (secret, false)
        }
        MODE_TRUSTED => {
            let Some(peer) = trusted.get(&client_id) else {
                let _ = stream.write_all(&[STATUS_REJECTED]);
                let _ = stream.flush();
                return Err("Peer is no longer remembered on this PC".to_owned());
            };
            let secret = peer.trust_key;
            let expected = derive_proof(&secret, b"CLIENT", &host_nonce, &client_nonce);
            if !crate::ct_eq_32(&client_proof, &expected) {
                let _ = stream.write_all(&[STATUS_REJECTED]);
                let _ = stream.flush();
                return Err("Remembered peer trust token mismatch".to_owned());
            }
            (secret, true)
        }
        _ => {
            let _ = stream.write_all(&[STATUS_REJECTED]);
            let _ = stream.flush();
            return Err("Unsupported auth mode".to_owned());
        }
    };

    let host_proof = derive_proof(&secret, b"HOST", &host_nonce, &client_nonce);
    stream.write_all(&[STATUS_OK]).map_err(|e| format!("Write status: {e}"))?;
    stream.write_all(&host_proof).map_err(|e| format!("Write host proof: {e}"))?;
    stream.flush().map_err(|e| format!("Flush auth ok: {e}"))?;

    let session_key = derive_session_key(&secret, &host_nonce, &client_nonce);
    let mut remembered = used_trusted;
    if !used_trusted && want_remember {
        let trust_key = derive_trust_key(&session_key, &local.device_id, &client_id);
        trusted.remember(TrustedPeer {
            device_id: client_id.clone(),
            display_name: client_name.clone(),
            os: client_os,
            trust_key,
            last_connected_unix: 0,
            last_transport: transport_label.to_owned(),
        })?;
        remembered = true;
    } else if used_trusted {
        let _ = trusted.touch(&client_id, transport_label);
    }

    Ok(AuthOutcome {
        peer_device_id: client_id,
        peer_name: client_name,
        peer_os: client_os,
        session_key,
        remembered,
        used_trusted_token: used_trusted,
    })
}

/// Client-side authentication: reads host hello, sends 6-digit PIN or remembered 256-bit trust
/// proof, verifies host's mutual proof, and saves mutual trust if `remember == true`.
pub fn client_authenticate<S: Read + Write>(
    stream: &mut S,
    local: &DeviceIdentity,
    auth: ClientAuthMode,
    trusted: &mut TrustedPeerStore,
    transport_label: &str,
) -> Result<AuthOutcome, String> {
    let mut magic = [0u8; 4];
    stream.read_exact(&mut magic).map_err(|e| format!("Read hello magic: {e}"))?;
    if magic != HELLO_MAGIC {
        return Err("Peer is not running SuperCopy PIN auth (SCP4)".to_owned());
    }
    let host_id = read_short_str(stream)?;
    let host_name = read_short_str(stream)?;
    let mut os_b = [0u8; 1];
    stream.read_exact(&mut os_b).map_err(|e| format!("Read host os: {e}"))?;
    let host_os = byte_to_os(os_b[0]);
    let mut host_nonce = [0u8; 32];
    stream.read_exact(&mut host_nonce).map_err(|e| format!("Read host nonce: {e}"))?;

    let client_nonce = crate::random_bytes::<32>()?;
    let (mode_byte, want_remember, secret, used_trusted) = match auth {
        ClientAuthMode::Pin { pin, remember } => {
            let secret = derive_pin_secret(&pin, &host_id, &local.device_id, &host_nonce, &client_nonce);
            (MODE_PIN, remember, secret, false)
        }
        ClientAuthMode::Trusted { trust_key } => (MODE_TRUSTED, false, trust_key, true),
    };
    let client_proof = derive_proof(&secret, b"CLIENT", &host_nonce, &client_nonce);

    stream
        .write_all(&[mode_byte, if want_remember { 1 } else { 0 }])
        .map_err(|e| format!("Write auth hdr: {e}"))?;
    write_short_str(stream, &local.device_id)?;
    write_short_str(stream, &local.hostname)?;
    stream.write_all(&[os_to_byte(local.os)]).map_err(|e| format!("Write os: {e}"))?;
    stream.write_all(&client_nonce).map_err(|e| format!("Write client nonce: {e}"))?;
    stream.write_all(&client_proof).map_err(|e| format!("Write client proof: {e}"))?;
    stream.flush().map_err(|e| format!("Flush auth req: {e}"))?;

    let mut status = [0u8; 1];
    stream.read_exact(&mut status).map_err(|e| format!("Read auth status: {e}"))?;
    match status[0] {
        STATUS_OK => {}
        STATUS_PIN_ROTATED => {
            return Err("Incorrect PIN — host generated a new 6-digit PIN after 3 failed tries".to_owned());
        }
        _ => {
            return Err(if used_trusted {
                "Host no longer remembers this PC — please enter the 6-digit PIN".to_owned()
            } else {
                "Incorrect 6-digit PIN".to_owned()
            });
        }
    }
    let mut host_proof = [0u8; 32];
    stream.read_exact(&mut host_proof).map_err(|e| format!("Read host proof: {e}"))?;
    let expected_host = derive_proof(&secret, b"HOST", &host_nonce, &client_nonce);
    if !crate::ct_eq_32(&host_proof, &expected_host) {
        return Err("Host authentication proof failed (possible MITM)".to_owned());
    }

    let session_key = derive_session_key(&secret, &host_nonce, &client_nonce);
    let mut remembered = used_trusted;
    if !used_trusted && want_remember {
        let trust_key = derive_trust_key(&session_key, &host_id, &local.device_id);
        trusted.remember(TrustedPeer {
            device_id: host_id.clone(),
            display_name: host_name.clone(),
            os: host_os,
            trust_key,
            last_connected_unix: 0,
            last_transport: transport_label.to_owned(),
        })?;
        remembered = true;
    } else if used_trusted {
        let _ = trusted.touch(&host_id, transport_label);
    }

    Ok(AuthOutcome {
        peer_device_id: host_id,
        peer_name: host_name,
        peer_os: host_os,
        session_key,
        remembered,
        used_trusted_token: used_trusted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;

    fn temp_store(tag: &str) -> TrustedPeerStore {
        let p = std::env::temp_dir().join(format!(
            "sc_peer_test_{tag}_{}_{}.tsv",
            std::process::id(),
            crate::hex_encode(&crate::random_bytes::<4>().unwrap())
        ));
        TrustedPeerStore::load(p)
    }

    #[test]
    fn pin_pairing_remember_zero_pin_reconnect_and_forget() {
        let host_id = DeviceIdentity {
            device_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            hostname: "Win-Desktop".to_owned(),
            os: PeerOs::Windows,
        };
        let client_id = DeviceIdentity {
            device_id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
            hostname: "MacBook-Pro".to_owned(),
            os: PeerOs::MacOs,
        };
        let mut host_store = temp_store("host");
        let mut client_store = temp_store("client");
        let pin_guard = Arc::new(PinGuard::with_pin("482917".to_owned()));

        // 1. First pairing with 6-digit PIN + remember = true
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h_id = host_id.clone();
        let pg = Arc::clone(&pin_guard);
        let h_thread = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let out = host_authenticate(&mut s, &h_id, &pg, &mut host_store, "wifi_direct").unwrap();
            (out, host_store)
        });
        let mut cs = TcpStream::connect(addr).unwrap();
        let c_out = client_authenticate(
            &mut cs,
            &client_id,
            ClientAuthMode::Pin {
                pin: "482 917".to_owned(),
                remember: true,
            },
            &mut client_store,
            "wifi_direct",
        )
        .unwrap();
        let (h_out, mut host_store) = h_thread.join().unwrap();
        assert_eq!(c_out.session_key, h_out.session_key);
        assert!(c_out.remembered && h_out.remembered);
        assert!(client_store.is_remembered(&host_id.device_id));
        assert!(host_store.is_remembered(&client_id.device_id));

        // 2. Second connection: zero-PIN reconnect using stored trust token
        let trust_key = client_store.get(&host_id.device_id).unwrap().trust_key;
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let h_id2 = host_id.clone();
        let pg2 = Arc::clone(&pin_guard);
        let h_thread2 = std::thread::spawn(move || {
            let (mut s, _) = listener2.accept().unwrap();
            let out = host_authenticate(&mut s, &h_id2, &pg2, &mut host_store, "lan").unwrap();
            (out, host_store)
        });
        let mut cs2 = TcpStream::connect(addr2).unwrap();
        let c_out2 = client_authenticate(
            &mut cs2,
            &client_id,
            ClientAuthMode::Trusted { trust_key },
            &mut client_store,
            "lan",
        )
        .unwrap();
        let (h_out2, mut host_store) = h_thread2.join().unwrap();
        assert_eq!(c_out2.session_key, h_out2.session_key);
        assert!(c_out2.used_trusted_token && h_out2.used_trusted_token);

        // 3. Forget PC on host -> trusted reconnect is rejected!
        assert!(host_store.forget(&client_id.device_id).unwrap());
        let listener3 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr3 = listener3.local_addr().unwrap();
        let h_id3 = host_id.clone();
        let pg3 = Arc::clone(&pin_guard);
        let h_thread3 = std::thread::spawn(move || {
            let (mut s, _) = listener3.accept().unwrap();
            host_authenticate(&mut s, &h_id3, &pg3, &mut host_store, "lan")
        });
        let mut cs3 = TcpStream::connect(addr3).unwrap();
        let c_res3 = client_authenticate(
            &mut cs3,
            &client_id,
            ClientAuthMode::Trusted { trust_key },
            &mut client_store,
            "lan",
        );
        assert!(c_res3.is_err());
        assert!(h_thread3.join().unwrap().is_err());
    }

    #[test]
    fn wrong_pin_rotates_after_three_attempts() {
        let host_id = DeviceIdentity {
            device_id: "11111111111111111111111111111111".to_owned(),
            hostname: "Host".to_owned(),
            os: PeerOs::Linux,
        };
        let client_id = DeviceIdentity {
            device_id: "22222222222222222222222222222222".to_owned(),
            hostname: "Client".to_owned(),
            os: PeerOs::Windows,
        };
        let pin_guard = Arc::new(PinGuard::with_pin("123456".to_owned()));
        let mut host_store = temp_store("rot_h");
        let mut client_store = temp_store("rot_c");

        for attempt in 1..=3 {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let h_id = host_id.clone();
            let pg = Arc::clone(&pin_guard);
            let mut hs = host_store.clone();
            let th = std::thread::spawn(move || {
                let (mut s, _) = listener.accept().unwrap();
                host_authenticate(&mut s, &h_id, &pg, &mut hs, "lan")
            });
            let mut cs = TcpStream::connect(addr).unwrap();
            let err = client_authenticate(
                &mut cs,
                &client_id,
                ClientAuthMode::Pin {
                    pin: "000000".to_owned(),
                    remember: false,
                },
                &mut client_store,
                "lan",
            )
            .unwrap_err();
            let _ = th.join().unwrap();
            if attempt == 3 {
                assert!(err.contains("new 6-digit PIN"), "got: {err}");
            }
        }
        // After 3 wrong tries, PIN has rotated (very high probability != 123456, and failures reset).
        let _ = &mut host_store;
    }
}
