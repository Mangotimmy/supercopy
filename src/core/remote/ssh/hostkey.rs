//! Server host-key parsing and signature verification (RFC 4253 §6.6, RFC 8332, RFC 5656 §3.1).
//!
//! The key blob is matched byte-for-byte against `known_hosts`; the *negotiated* algorithm only
//! selects the signature format (`ssh-rsa` keys are still authorised by an `rsa-sha2-256` line).

use super::cng;
use super::kex::HostKeyAlgorithm;
use super::known_hosts::fingerprint_sha256;
use super::wire::{self, Reader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyInfo {
    /// Blob type: `ssh-rsa` or `ecdsa-sha2-nistp256`.
    pub key_type: String,
    pub key_blob: Vec<u8>,
    pub fingerprint: String,
    /// Bit length for RSA keys / 256 for ECDSA.
    pub bits: usize,
    /// The SSH public key as `known_hosts`-comparable base64 material is the raw blob, so this
    /// is only the decoded structural view used by the verifier.
    pub ecdsa_point: Option<Vec<u8>>,
    pub rsa_exponent: Option<Vec<u8>>,
    pub rsa_modulus: Option<Vec<u8>>,
}

/// Parses a server host-key blob, rejecting unsupported types with an actionable message.
pub fn parse_host_key(blob: &[u8]) -> Result<HostKeyInfo, String> {
    let mut reader = Reader::new(blob);
    let key_type = reader.utf8()?;
    match key_type.as_str() {
        "ssh-rsa" => {
            let exponent = reader.mpint()?;
            let modulus = reader.mpint()?;
            if !reader.is_empty() {
                return Err("ssh-rsa 主機金鑰有多餘資料 (trailing bytes)".to_string());
            }
            if modulus.len() < 128 {
                return Err(
                    "RSA 主機金鑰小於 1024 bits，已拒絕 (RSA host key shorter than 1024 bits)"
                        .to_string(),
                );
            }
            if exponent.is_empty() || exponent[0] & 1 == 0 || exponent == [1] {
                return Err("RSA 主機金鑰公開指數無效 (invalid RSA public exponent)".to_string());
            }
            Ok(HostKeyInfo {
                key_type,
                key_blob: blob.to_vec(),
                fingerprint: fingerprint_sha256(blob),
                bits: modulus.len() * 8,
                ecdsa_point: None,
                rsa_exponent: Some(exponent),
                rsa_modulus: Some(modulus),
            })
        }
        "ecdsa-sha2-nistp256" => {
            let curve = reader.utf8()?;
            if curve != "nistp256" {
                return Err(format!(
                    "不支援的 ECDSA 曲線 '{}' (unsupported ECDSA curve)",
                    curve
                ));
            }
            let point = reader.string_owned()?;
            if !reader.is_empty() {
                return Err("ECDSA 主機金鑰有多餘資料 (trailing bytes)".to_string());
            }
            if point.len() != 65 || point[0] != 0x04 {
                return Err(
                    "ECDSA 主機金鑰不是 65-byte SEC1 點 (not a 65-byte SEC1 point)".to_string(),
                );
            }
            Ok(HostKeyInfo {
                key_type,
                key_blob: blob.to_vec(),
                fingerprint: fingerprint_sha256(blob),
                bits: 256,
                ecdsa_point: Some(point),
                rsa_exponent: None,
                rsa_modulus: None,
            })
        }
        "ssh-ed25519" => Err(
            "伺服器只提供 ssh-ed25519 主機金鑰，但 Windows CNG 不支援 Ed25519。\n\
             請在伺服器加入 RSA 或 ECDSA 主機金鑰（例如 HostKey /etc/ssh/ssh_host_rsa_key），或改用 FTPS/WebDAV。\n\
             (The server offers ssh-ed25519, which Windows CNG cannot verify; add an RSA or ECDSA host key to the server.)"
                .to_string(),
        ),
        other if other.ends_with("-cert-v01@openssh.com") => Err(format!(
            "不支援 SSH 主機憑證 '{}'，請使用一般主機金鑰 (SSH host certificates are not supported: {})",
            other, other
        )),
        other => Err(format!(
            "不支援的主機金鑰類型 '{}' (unsupported host-key type; supported: ssh-rsa, ecdsa-sha2-nistp256)",
            other
        )),
    }
}

/// Verifies the KEX reply signature over the exchange hash `H`.
///
/// `H` is the SHA-256 exchange hash. `rsa-sha2-256`/`rsa-sha2-512` sign `H` with that hash, and
/// `ecdsa-sha2-nistp256` signs `H` with SHA-256 (so the verifier hashes `H` again for ECDSA and
/// for RSA-SHA512).
pub fn verify_host_key_signature(
    key_blob: &[u8],
    signature_blob: &[u8],
    negotiated: HostKeyAlgorithm,
    exchange_hash: &[u8],
) -> Result<HostKeyInfo, String> {
    let info = parse_host_key(key_blob)?;

    let mut reader = Reader::new(signature_blob);
    let signature_algorithm = reader.utf8()?;
    let signature = reader.string_owned()?;
    if !reader.is_empty() {
        return Err("主機金鑰簽章有多餘資料 (trailing bytes after signature)".to_string());
    }

    match (negotiated, info.key_type.as_str()) {
        (HostKeyAlgorithm::RsaSha256, "ssh-rsa") => {
            if signature_algorithm != "rsa-sha2-256" {
                return Err(format!(
                    "伺服器簽章演算法 '{}' 與協商的 rsa-sha2-256 不符 (signature algorithm mismatch)",
                    signature_algorithm
                ));
            }
            let key = cng::RsaPublicKey::from_components(
                info.rsa_exponent.as_deref().unwrap_or(&[]),
                info.rsa_modulus.as_deref().unwrap_or(&[]),
            )?;
            // RFC 8332: rsa-sha2-256 signs the exchange hash H with SHA-256, so the digest fed
            // to PKCS#1 verification is SHA-256(H).
            let digest = cng::sha256(&[exchange_hash])?;
            key.verify_digest_sha256(&digest, &signature)?;
        }
        (HostKeyAlgorithm::RsaSha512, "ssh-rsa") => {
            if signature_algorithm != "rsa-sha2-512" {
                return Err(format!(
                    "伺服器簽章演算法 '{}' 與協商的 rsa-sha2-512 不符 (signature algorithm mismatch)",
                    signature_algorithm
                ));
            }
            let key = cng::RsaPublicKey::from_components(
                info.rsa_exponent.as_deref().unwrap_or(&[]),
                info.rsa_modulus.as_deref().unwrap_or(&[]),
            )?;
            let digest = cng::sha512(&[exchange_hash])?;
            key.verify_digest_sha512(&digest, &signature)?;
        }
        (HostKeyAlgorithm::EcdsaP256, "ecdsa-sha2-nistp256") => {
            if signature_algorithm != "ecdsa-sha2-nistp256" {
                return Err(format!(
                    "伺服器簽章演算法 '{}' 與協商的 ecdsa-sha2-nistp256 不符 (signature algorithm mismatch)",
                    signature_algorithm
                ));
            }
            let point = info
                .ecdsa_point
                .as_deref()
                .ok_or_else(|| "ECDSA 公鑰缺少點 (missing ECDSA point)".to_string())?;
            let key = cng::EcdsaPublicKey::from_point(point)?;
            let digest = cng::sha256(&[exchange_hash])?;
            key.verify_ssh_signature(&digest, &signature)?;
        }
        (algorithm, key_type) => {
            return Err(format!(
                "協商的主機金鑰演算法 {} 與伺服器金鑰類型 {} 不一致 (algorithm/key type mismatch)",
                algorithm.name(),
                key_type
            ));
        }
    }
    Ok(info)
}

/// Builds an SSH host-key blob from components (used by tests and key tooling).
pub fn build_rsa_host_key_blob(exponent: &[u8], modulus: &[u8]) -> Vec<u8> {
    let mut blob = Vec::new();
    wire::put_str(&mut blob, "ssh-rsa");
    wire::put_mpint(&mut blob, exponent);
    wire::put_mpint(&mut blob, modulus);
    blob
}

pub fn build_ecdsa_host_key_blob(point: &[u8]) -> Vec<u8> {
    let mut blob = Vec::new();
    wire::put_str(&mut blob, "ecdsa-sha2-nistp256");
    wire::put_str(&mut blob, "nistp256");
    wire::put_string(&mut blob, point);
    blob
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rsa_and_ecdsa_keys() {
        let rsa = build_rsa_host_key_blob(&[0x01, 0x00, 0x01], &[0x7f; 256]);
        let info = parse_host_key(&rsa).unwrap();
        assert_eq!(info.key_type, "ssh-rsa");
        assert_eq!(info.bits, 2048);
        assert!(info.fingerprint.starts_with("SHA256:"));

        let mut point = vec![0x04];
        point.extend_from_slice(&[0x11; 64]);
        let ecdsa = build_ecdsa_host_key_blob(&point);
        let info = parse_host_key(&ecdsa).unwrap();
        assert_eq!(info.key_type, "ecdsa-sha2-nistp256");
        assert_eq!(info.ecdsa_point.as_deref(), Some(&point[..]));
    }

    #[test]
    fn rejects_ed25519_certificates_and_malformed_blobs() {
        let mut ed = Vec::new();
        wire::put_str(&mut ed, "ssh-ed25519");
        wire::put_string(&mut ed, &[0u8; 32]);
        let error = parse_host_key(&ed).unwrap_err();
        assert!(error.contains("ssh-ed25519") && error.contains("RSA"));

        let mut cert = Vec::new();
        wire::put_str(&mut cert, "ssh-rsa-cert-v01@openssh.com");
        assert!(parse_host_key(&cert).unwrap_err().contains("憑證"));

        assert!(parse_host_key(&[]).is_err());
        let mut short = Vec::new();
        wire::put_str(&mut short, "ssh-rsa");
        wire::put_mpint(&mut short, &[3]);
        wire::put_mpint(&mut short, &[0x7f; 64]);
        assert!(parse_host_key(&short).unwrap_err().contains("1024"));

        let mut bad_curve = Vec::new();
        wire::put_str(&mut bad_curve, "ecdsa-sha2-nistp384");
        wire::put_str(&mut bad_curve, "nistp256");
        assert!(parse_host_key(&bad_curve).is_err());

        let mut trailing = build_rsa_host_key_blob(&[0x01, 0x00, 0x01], &[0x7f; 256]);
        trailing.push(0);
        assert!(parse_host_key(&trailing).is_err());
    }

    #[test]
    fn signature_algorithm_mismatch_is_reported() {
        let rsa = build_rsa_host_key_blob(&[0x01, 0x00, 0x01], &[0x7f; 256]);
        let mut signature = Vec::new();
        wire::put_str(&mut signature, "ssh-rsa");
        wire::put_string(&mut signature, &[0u8; 256]);
        let error = verify_host_key_signature(
            &rsa,
            &signature,
            HostKeyAlgorithm::RsaSha256,
            &[0x11; 32],
        )
        .unwrap_err();
        assert!(error.contains("rsa-sha2-256"), "{error}");

        let mut garbage = Vec::new();
        wire::put_str(&mut garbage, "rsa-sha2-256");
        wire::put_string(&mut garbage, &[0u8; 256]);
        let error = verify_host_key_signature(
            &rsa,
            &garbage,
            HostKeyAlgorithm::RsaSha256,
            &[0x11; 32],
        )
        .unwrap_err();
        assert!(error.contains("RSA 簽章"), "{error}");
    }
}
