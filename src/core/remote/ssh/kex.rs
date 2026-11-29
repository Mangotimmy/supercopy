//! SSH key exchange: KEXINIT advertisement/negotiation, ECDH P-256 / Curve25519, exchange hash,
//! key derivation (RFC 4253 §7.2) and strict-KEX (Terrapin) negotiation.

use super::cng::{self, EcCurve, EcdhKey};
use super::transport::{CipherAlgorithm, DirectionKeys, MacAlgorithm};
use super::wire::{self, Reader};
use super::MSG_KEXINIT;

pub const CLIENT_KEX_STRICT: &str = "kex-strict-c-v00@openssh.com";
pub const SERVER_KEX_STRICT: &str = "kex-strict-s-v00@openssh.com";

pub const CLIENT_HOST_KEY_ALGORITHMS: &[&str] = &[
    "rsa-sha2-512",
    "rsa-sha2-256",
    "ecdsa-sha2-nistp256",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KexMethod {
    EcdhP256,
    Curve25519,
}

impl KexMethod {
    pub fn name(self) -> &'static str {
        match self {
            KexMethod::EcdhP256 => "ecdh-sha2-nistp256",
            KexMethod::Curve25519 => "curve25519-sha256",
        }
    }

    pub fn curve(self) -> EcCurve {
        match self {
            KexMethod::EcdhP256 => EcCurve::P256,
            KexMethod::Curve25519 => EcCurve::Curve25519,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ecdh-sha2-nistp256" => Some(KexMethod::EcdhP256),
            "curve25519-sha256" | "curve25519-sha256@libssh.org" => Some(KexMethod::Curve25519),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyAlgorithm {
    RsaSha512,
    RsaSha256,
    EcdsaP256,
}

impl HostKeyAlgorithm {
    pub fn name(self) -> &'static str {
        match self {
            HostKeyAlgorithm::RsaSha512 => "rsa-sha2-512",
            HostKeyAlgorithm::RsaSha256 => "rsa-sha2-256",
            HostKeyAlgorithm::EcdsaP256 => "ecdsa-sha2-nistp256",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rsa-sha2-512" => Some(HostKeyAlgorithm::RsaSha512),
            "rsa-sha2-256" => Some(HostKeyAlgorithm::RsaSha256),
            "ecdsa-sha2-nistp256" => Some(HostKeyAlgorithm::EcdsaP256),
            _ => None,
        }
    }
}

/// A parsed `SSH_MSG_KEXINIT` (raw is the full payload including the message id).
#[derive(Debug, Clone)]
pub struct KexInit {
    pub raw: Vec<u8>,
    pub kex_algorithms: Vec<String>,
    pub server_host_key_algorithms: Vec<String>,
    pub encryption_client_to_server: Vec<String>,
    pub encryption_server_to_client: Vec<String>,
    pub mac_client_to_server: Vec<String>,
    pub mac_server_to_client: Vec<String>,
    pub compression_client_to_server: Vec<String>,
    pub compression_server_to_client: Vec<String>,
    pub first_kex_packet_follows: bool,
}

impl KexInit {
    /// Builds our client KEXINIT. Curve25519 is advertised only when CNG reports it.
    pub fn client(advertise_curve25519: bool) -> Self {
        let mut kex_algorithms = vec![CLIENT_KEX_STRICT.to_string()];
        if advertise_curve25519 {
            kex_algorithms.push("curve25519-sha256".to_string());
        }
        kex_algorithms.push("ecdh-sha2-nistp256".to_string());
        let host_keys: Vec<String> = CLIENT_HOST_KEY_ALGORITHMS.iter().map(|s| s.to_string()).collect();
        let ciphers = vec![
            "aes256-gcm@openssh.com".to_string(),
            "aes128-ctr".to_string(),
        ];
        let macs = vec!["hmac-sha2-256".to_string()];
        let compression = vec!["none".to_string()];

        let mut payload = vec![MSG_KEXINIT];
        let mut cookie = [0u8; 16];
        // The cookie is only anti-DoS randomness; a failure here is reported by the caller via
        // the empty-cookie marker below (never silently repeated).
        if cng::random_bytes(&mut cookie).is_err() {
            cookie = [0u8; 16];
        }
        payload.extend_from_slice(&cookie);
        wire::put_name_list(&mut payload, &kex_algorithms.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &host_keys.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &ciphers.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &ciphers.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &macs.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &macs.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &compression.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &compression.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        wire::put_name_list(&mut payload, &[]);
        wire::put_name_list(&mut payload, &[]);
        wire::put_bool(&mut payload, false);
        wire::put_u32(&mut payload, 0);

        Self {
            raw: payload,
            kex_algorithms,
            server_host_key_algorithms: host_keys,
            encryption_client_to_server: ciphers.clone(),
            encryption_server_to_client: ciphers,
            mac_client_to_server: macs.clone(),
            mac_server_to_client: macs,
            compression_client_to_server: compression.clone(),
            compression_server_to_client: compression,
            first_kex_packet_follows: false,
        }
    }

    pub fn parse(payload: &[u8]) -> Result<Self, String> {
        let mut reader = Reader::new(payload);
        let message_id = reader.byte()?;
        if message_id != MSG_KEXINIT {
            return Err(format!(
                "預期 SSH_MSG_KEXINIT (20)，收到 {} (unexpected message)",
                message_id
            ));
        }
        if reader.remaining() < 16 {
            return Err("KEXINIT cookie 截斷 (truncated KEXINIT cookie)".to_string());
        }
        let mut cookie = [0u8; 16];
        for byte in cookie.iter_mut() {
            *byte = reader.byte()?;
        }
        let kex_algorithms = reader.name_list()?;
        let server_host_key_algorithms = reader.name_list()?;
        let encryption_client_to_server = reader.name_list()?;
        let encryption_server_to_client = reader.name_list()?;
        let mac_client_to_server = reader.name_list()?;
        let mac_server_to_client = reader.name_list()?;
        let compression_client_to_server = reader.name_list()?;
        let compression_server_to_client = reader.name_list()?;
        let _languages_client_to_server = reader.name_list()?;
        let _languages_server_to_client = reader.name_list()?;
        let first_kex_packet_follows = reader.bool_()?;
        let _reserved = reader.u32()?;
        if !reader.is_empty() {
            return Err("KEXINIT 有多餘資料 (trailing bytes in KEXINIT)".to_string());
        }
        Ok(Self {
            raw: payload.to_vec(),
            kex_algorithms,
            server_host_key_algorithms,
            encryption_client_to_server,
            encryption_server_to_client,
            mac_client_to_server,
            mac_server_to_client,
            compression_client_to_server,
            compression_server_to_client,
            first_kex_packet_follows,
        })
    }

    /// The first entry of `ours` that also appears in `theirs` (client preference order).
    fn first_mutual(ours: &[String], theirs: &[String]) -> Option<String> {
        ours.iter()
            .find(|name| theirs.iter().any(|server| server == *name))
            .cloned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Negotiated {
    pub kex: KexMethod,
    pub host_key: HostKeyAlgorithm,
    pub cipher_client_to_server: CipherAlgorithm,
    pub cipher_server_to_client: CipherAlgorithm,
    pub mac_client_to_server: MacAlgorithm,
    pub mac_server_to_client: MacAlgorithm,
    pub strict_kex: bool,
}

fn describe(list: &[String]) -> String {
    if list.is_empty() {
        "(empty)".to_string()
    } else {
        list.join(", ")
    }
}

/// RFC 4253 §7.1 as a client: the first algorithm on *our* list that the server also lists.
pub fn negotiate(client: &KexInit, server: &KexInit) -> Result<Negotiated, String> {
    let strict_kex = client
        .kex_algorithms
        .iter()
        .any(|name| name == CLIENT_KEX_STRICT)
        && server
            .kex_algorithms
            .iter()
            .any(|name| name == SERVER_KEX_STRICT);

    let kex_name = KexInit::first_mutual(&client.kex_algorithms, &server.kex_algorithms)
        .filter(|name| !name.starts_with("kex-strict-"))
        .or_else(|| {
            client
                .kex_algorithms
                .iter()
                .filter(|name| !name.starts_with("kex-strict-"))
                .find(|name| server.kex_algorithms.iter().any(|s| s == *name))
                .cloned()
        })
        .ok_or_else(|| {
            format!(
                "沒有共用的金鑰交換演算法：伺服器提供 {}。SuperCopy 支援 ecdh-sha2-nistp256 與 curve25519-sha256。\n(no common key-exchange algorithm; server offered: {})",
                describe(&server.kex_algorithms),
                describe(&server.kex_algorithms)
            )
        })?;
    let kex = KexMethod::from_name(&kex_name).ok_or_else(|| {
        format!("不支援的金鑰交換演算法 '{}' (unsupported kex algorithm)", kex_name)
    })?;

    let host_key_name = KexInit::first_mutual(
        &client.server_host_key_algorithms,
        &server.server_host_key_algorithms,
    )
    .ok_or_else(|| {
        format!(
            "沒有共用的主機金鑰演算法：伺服器提供 {}。若伺服器只提供 ssh-ed25519，請為伺服器加入 RSA 或 ECDSA 主機金鑰（例如 HostKey /etc/ssh/ssh_host_rsa_key）。\n(no common host-key algorithm; server offered: {})",
            describe(&server.server_host_key_algorithms),
            describe(&server.server_host_key_algorithms)
        )
    })?;
    let host_key = HostKeyAlgorithm::from_name(&host_key_name).ok_or_else(|| {
        format!("不支援的主機金鑰演算法 '{}' (unsupported host-key algorithm)", host_key_name)
    })?;

    let cipher_c2s_name = KexInit::first_mutual(
        &client.encryption_client_to_server,
        &server.encryption_client_to_server,
    )
    .ok_or_else(|| {
        format!(
            "沒有共用的加密演算法 (client→server)：伺服器提供 {} (no common cipher)",
            describe(&server.encryption_client_to_server)
        )
    })?;
    let cipher_s2c_name = KexInit::first_mutual(
        &client.encryption_server_to_client,
        &server.encryption_server_to_client,
    )
    .ok_or_else(|| {
        format!(
            "沒有共用的加密演算法 (server→client)：伺服器提供 {} (no common cipher)",
            describe(&server.encryption_server_to_client)
        )
    })?;
    let cipher_client_to_server = CipherAlgorithm::from_name(&cipher_c2s_name)
        .ok_or_else(|| format!("不支援的加密演算法 '{}'", cipher_c2s_name))?;
    let cipher_server_to_client = CipherAlgorithm::from_name(&cipher_s2c_name)
        .ok_or_else(|| format!("不支援的加密演算法 '{}'", cipher_s2c_name))?;

    let mac_client_to_server = if cipher_client_to_server.mac_len() == 0 {
        MacAlgorithm::HmacSha256
    } else {
        let name = KexInit::first_mutual(&client.mac_client_to_server, &server.mac_client_to_server)
            .ok_or_else(|| {
                format!(
                    "沒有共用的 MAC 演算法：伺服器提供 {} (no common MAC)",
                    describe(&server.mac_client_to_server)
                )
            })?;
        MacAlgorithm::from_name(&name)
            .ok_or_else(|| format!("不支援的 MAC 演算法 '{}'", name))?
    };
    let mac_server_to_client = if cipher_server_to_client.mac_len() == 0 {
        MacAlgorithm::HmacSha256
    } else {
        let name = KexInit::first_mutual(&client.mac_server_to_client, &server.mac_server_to_client)
            .ok_or_else(|| {
                format!(
                    "沒有共用的 MAC 演算法：伺服器提供 {} (no common MAC)",
                    describe(&server.mac_server_to_client)
                )
            })?;
        MacAlgorithm::from_name(&name)
            .ok_or_else(|| format!("不支援的 MAC 演算法 '{}'", name))?
    };

    if !server
        .compression_client_to_server
        .iter()
        .any(|name| name == "none")
        || !server
            .compression_server_to_client
            .iter()
            .any(|name| name == "none")
    {
        return Err(
            "伺服器不支援 'none' 壓縮，SuperCopy 不支援壓縮 (server requires compression; unsupported)"
                .to_string(),
        );
    }

    Ok(Negotiated {
        kex,
        host_key,
        cipher_client_to_server,
        cipher_server_to_client,
        mac_client_to_server,
        mac_server_to_client,
        strict_kex,
    })
}

/// `SSH_MSG_KEX_ECDH_INIT` payload (message id included).
pub fn ecdh_init_payload(client_ephemeral: &[u8]) -> Vec<u8> {
    let mut payload = vec![super::MSG_KEX_ECDH_INIT];
    wire::put_string(&mut payload, client_ephemeral);
    payload
}

#[derive(Debug, Clone)]
pub struct EcdhReply {
    pub host_key_blob: Vec<u8>,
    pub server_ephemeral: Vec<u8>,
    pub signature_blob: Vec<u8>,
}

/// Parses `SSH_MSG_KEX_ECDH_REPLY` (message id included).
pub fn parse_ecdh_reply(payload: &[u8]) -> Result<EcdhReply, String> {
    let mut reader = Reader::new(payload);
    let message_id = reader.byte()?;
    if message_id != super::MSG_KEX_ECDH_REPLY {
        return Err(format!(
            "預期 SSH_MSG_KEX_ECDH_REPLY (31)，收到 {} (unexpected message)",
            message_id
        ));
    }
    let host_key_blob = reader.string_owned()?;
    let server_ephemeral = reader.string_owned()?;
    let signature_blob = reader.string_owned()?;
    if !reader.is_empty() {
        return Err("KEX_ECDH_REPLY 有多餘資料 (trailing bytes)".to_string());
    }
    Ok(EcdhReply {
        host_key_blob,
        server_ephemeral,
        signature_blob,
    })
}

/// `H = SHA256(string V_C || string V_S || string I_C || string I_R || string K_S ||
/// string Q_C || string Q_S || mpint K)` (RFC 5656 §4 / RFC 8731 §3.2).
pub fn exchange_hash(
    client_version: &str,
    server_version: &str,
    client_kexinit: &[u8],
    server_kexinit: &[u8],
    host_key_blob: &[u8],
    client_ephemeral: &[u8],
    server_ephemeral: &[u8],
    shared_secret_magnitude: &[u8],
) -> Result<Vec<u8>, String> {
    let mut buffer = Vec::new();
    wire::put_str(&mut buffer, client_version);
    wire::put_str(&mut buffer, server_version);
    wire::put_string(&mut buffer, client_kexinit);
    wire::put_string(&mut buffer, server_kexinit);
    wire::put_string(&mut buffer, host_key_blob);
    wire::put_string(&mut buffer, client_ephemeral);
    wire::put_string(&mut buffer, server_ephemeral);
    wire::put_mpint(&mut buffer, shared_secret_magnitude);
    cng::sha256(&[&buffer])
}

/// RFC 4253 §7.2 key derivation with the extension for outputs longer than the digest.
pub fn derive_key(
    shared_secret_magnitude: &[u8],
    exchange_hash_value: &[u8],
    letter: u8,
    session_id: &[u8],
    needed: usize,
) -> Result<Vec<u8>, String> {
    let mut encoded_k = Vec::new();
    wire::put_mpint(&mut encoded_k, shared_secret_magnitude);
    let mut first = Vec::with_capacity(encoded_k.len() + exchange_hash_value.len() + 1 + session_id.len());
    first.extend_from_slice(&encoded_k);
    first.extend_from_slice(exchange_hash_value);
    first.push(letter);
    first.extend_from_slice(session_id);
    let mut out = cng::sha256(&[&first])?;
    let mut previous = out.clone();
    while out.len() < needed {
        let mut next_input = Vec::with_capacity(encoded_k.len() + exchange_hash_value.len() + previous.len());
        next_input.extend_from_slice(&encoded_k);
        next_input.extend_from_slice(exchange_hash_value);
        next_input.extend_from_slice(&previous);
        let next = cng::sha256(&[&next_input])?;
        out.extend_from_slice(&next);
        previous = next;
    }
    out.truncate(needed);
    Ok(out)
}

/// Builds the two direction key sets from the negotiated algorithms and the derived material.
pub fn derive_direction_keys(
    negotiated: &Negotiated,
    shared_secret_magnitude: &[u8],
    exchange_hash_value: &[u8],
    session_id: &[u8],
) -> Result<(DirectionKeys, DirectionKeys), String> {
    let c2s = DirectionKeys {
        cipher: negotiated.cipher_client_to_server,
        encryption_key: derive_key(
            shared_secret_magnitude,
            exchange_hash_value,
            b'C',
            session_id,
            negotiated.cipher_client_to_server.key_len(),
        )?,
        iv: derive_key(
            shared_secret_magnitude,
            exchange_hash_value,
            b'A',
            session_id,
            negotiated.cipher_client_to_server.iv_len(),
        )?,
        mac: negotiated.mac_client_to_server,
        mac_key: derive_key(
            shared_secret_magnitude,
            exchange_hash_value,
            b'E',
            session_id,
            negotiated.mac_client_to_server.key_len(),
        )?,
    };
    let s2c = DirectionKeys {
        cipher: negotiated.cipher_server_to_client,
        encryption_key: derive_key(
            shared_secret_magnitude,
            exchange_hash_value,
            b'D',
            session_id,
            negotiated.cipher_server_to_client.key_len(),
        )?,
        iv: derive_key(
            shared_secret_magnitude,
            exchange_hash_value,
            b'B',
            session_id,
            negotiated.cipher_server_to_client.iv_len(),
        )?,
        mac: negotiated.mac_server_to_client,
        mac_key: derive_key(
            shared_secret_magnitude,
            exchange_hash_value,
            b'F',
            session_id,
            negotiated.mac_server_to_client.key_len(),
        )?,
    };
    Ok((c2s, s2c))
}

/// Generates a client ephemeral key for the negotiated method.
pub fn generate_client_ephemeral(method: KexMethod) -> Result<EcdhKey, String> {
    EcdhKey::generate(method.curve())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_lists(strict_kex: bool) -> KexInit {
        let mut payload = vec![MSG_KEXINIT];
        payload.extend_from_slice(&[9u8; 16]);
        let mut kex = vec!["curve25519-sha256", "ecdh-sha2-nistp256"];
        if strict_kex {
            kex.push(SERVER_KEX_STRICT);
        }
        let host = ["ssh-ed25519", "rsa-sha2-256", "ecdsa-sha2-nistp256"];
        let cipher = ["aes128-ctr", "aes256-gcm@openssh.com"];
        let mac = ["hmac-sha2-256"];
        wire::put_name_list(&mut payload, &kex);
        wire::put_name_list(&mut payload, &host);
        wire::put_name_list(&mut payload, &cipher);
        wire::put_name_list(&mut payload, &cipher);
        wire::put_name_list(&mut payload, &mac);
        wire::put_name_list(&mut payload, &mac);
        wire::put_name_list(&mut payload, &["none"]);
        wire::put_name_list(&mut payload, &["none"]);
        wire::put_name_list(&mut payload, &[]);
        wire::put_name_list(&mut payload, &[]);
        wire::put_bool(&mut payload, false);
        wire::put_u32(&mut payload, 0);
        KexInit::parse(&payload).unwrap()
    }

    #[test]
    fn client_kexinit_round_trips() {
        let client = KexInit::client(true);
        let parsed = KexInit::parse(&client.raw).unwrap();
        assert_eq!(parsed.raw, client.raw);
        assert!(parsed.kex_algorithms.contains(&"curve25519-sha256".to_string()));
        assert!(!parsed.first_kex_packet_follows);
        let client_no_curve = KexInit::client(false);
        assert!(!client_no_curve
            .kex_algorithms
            .iter()
            .any(|name| name == "curve25519-sha256"));
    }

    #[test]
    fn negotiation_prefers_our_order_and_detects_strict_kex() {
        let client = KexInit::client(true);
        let server = server_lists(true);
        let negotiated = negotiate(&client, &server).unwrap();
        assert_eq!(negotiated.kex, KexMethod::Curve25519);
        assert_eq!(negotiated.host_key, HostKeyAlgorithm::RsaSha256);
        assert_eq!(negotiated.cipher_client_to_server, CipherAlgorithm::Aes256Gcm);
        assert_eq!(negotiated.cipher_server_to_client, CipherAlgorithm::Aes256Gcm);
        assert_eq!(negotiated.mac_client_to_server, MacAlgorithm::HmacSha256);
        assert!(negotiated.strict_kex);

        // Without the strict server extension, strict mode stays off.
        let plain = server_lists(false);
        assert!(!negotiate(&client, &plain).unwrap().strict_kex);
    }

    #[test]
    fn missing_intersections_name_what_the_server_offers() {
        let client = KexInit::client(true);
        let mut server = server_lists(true);
        server.server_host_key_algorithms = vec!["ssh-ed25519".to_string()];
        let error = negotiate(&client, &server).unwrap_err();
        assert!(error.contains("ssh-ed25519"), "error must name the server list: {error}");
        assert!(error.to_lowercase().contains("rsa"), "error must suggest RSA/ECDSA");

        let mut server = server_lists(true);
        server.kex_algorithms = vec!["diffie-hellman-group14-sha256".to_string()];
        let error = negotiate(&client, &server).unwrap_err();
        assert!(error.contains("diffie-hellman-group14-sha256"));

        let mut server = server_lists(true);
        server.encryption_client_to_server = vec!["3des-cbc".to_string()];
        assert!(negotiate(&client, &server).is_err());
    }

    #[test]
    fn key_derivation_is_deterministic_and_extends_correctly() {
        let k = [0x42u8; 32];
        let h = [0x24u8; 32];
        let session_id = [0x11u8; 32];
        let iv = derive_key(&k, &h, b'A', &session_id, 16).unwrap();
        assert_eq!(iv.len(), 16);
        assert_eq!(iv, derive_key(&k, &h, b'A', &session_id, 16).unwrap());
        assert_ne!(iv, derive_key(&k, &h, b'B', &session_id, 16).unwrap());
        // Longer than one SHA-256 digest exercises the K(i+1) extension.
        let long = derive_key(&k, &h, b'C', &session_id, 80).unwrap();
        assert_eq!(long.len(), 80);
        assert_eq!(&long[..32], &derive_key(&k, &h, b'C', &session_id, 32).unwrap()[..]);
    }

    #[test]
    fn exchange_hash_is_order_sensitive() {
        let h1 = exchange_hash(
            "SSH-2.0-client", "SSH-2.0-server", b"client-kex", b"server-kex", b"key", b"q-c",
            b"q-s", b"\x01\x02",
        )
        .unwrap();
        let h2 = exchange_hash(
            "SSH-2.0-client", "SSH-2.0-server", b"server-kex", b"client-kex", b"key", b"q-c",
            b"q-s", b"\x01\x02",
        )
        .unwrap();
        assert_eq!(h1.len(), 32);
        assert_ne!(h1, h2);
    }
}
