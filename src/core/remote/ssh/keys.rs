//! Private-key file parsing for `publickey` userauth.
//!
//! Supported: unencrypted OpenSSH `openssh-key-v1` containers with RSA or ECDSA-P256 keys.
//! Refused honestly (with the reason and an export suggestion): passphrase-protected OpenSSH
//! keys (CNG has no Blowfish/bcrypt_pbkdf), Ed25519 keys (no CNG Ed25519), PEM/PKCS#8 in this
//! build, and ssh-agent/Pageant.

use std::path::Path;

use super::cng::{self, PrivateSigner};
use super::wire::{self, Reader};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Rsa,
    EcdsaP256,
}

pub struct ParsedPrivateKey {
    pub kind: KeyKind,
    /// SSH public-key blob (`ssh-rsa` / `ecdsa-sha2-nistp256`) for USERAUTH_REQUEST.
    pub key_blob: Vec<u8>,
    pub signer: PrivateSigner,
    pub comment: String,
    pub bits: usize,
}

impl std::fmt::Debug for ParsedPrivateKey {
    /// Never prints key bytes or scalars.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedPrivateKey")
            .field("kind", &self.kind)
            .field("bits", &self.bits)
            .field("comment", &self.comment)
            .finish_non_exhaustive()
    }
}

impl ParsedPrivateKey {
    pub fn key_format(&self) -> &'static str {
        match self.kind {
            KeyKind::Rsa => "ssh-rsa",
            KeyKind::EcdsaP256 => "ecdsa-sha2-nistp256",
        }
    }
}

const OPENSSH_MAGIC: &[u8] = b"openssh-key-v1\0";

fn base64_body(text: &str, begin: &str, end: &str) -> Result<String, String> {
    let mut collecting = false;
    let mut body = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == begin {
            collecting = true;
            continue;
        }
        if trimmed == end {
            if collecting {
                return Ok(body);
            }
        }
        if collecting {
            body.push_str(trimmed);
        }
    }
    Err(format!(
        "私鑰缺少 {} / {} 標頭 (missing PEM armor)",
        begin, end
    ))
}

/// Loads and parses a private-key file.
pub fn parse_private_key_file(path: &Path) -> Result<ParsedPrivateKey, String> {
    let bytes = std::fs::read(path).map_err(|error| {
        format!(
            "無法讀取私鑰檔案 {}: {} (cannot read private key file)",
            path.display(),
            error
        )
    })?;
    let text = String::from_utf8_lossy(&bytes);
    parse_private_key_text(&text)
}

/// Parses an in-memory PEM private key (used by the file loader and the tests).
pub fn parse_private_key_text(text: &str) -> Result<ParsedPrivateKey, String> {
    if text.contains("BEGIN OPENSSH PRIVATE KEY") {
        let body = base64_body(
            text,
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "-----END OPENSSH PRIVATE KEY-----",
        )?;
        let decoded = super::base64::decode(&body)?;
        return parse_openssh_container(&decoded);
    }
    if text.contains("BEGIN ENCRYPTED PRIVATE KEY") {
        return Err(
            "不支援加密的 PKCS#8 私鑰。請匯出未加密的 OpenSSH 金鑰（ssh-keygen -p -N \"\" by exporting an unencrypted key）。\n\
             (Encrypted PKCS#8 private keys are not supported in this build; export an unencrypted key.)"
                .to_string(),
        );
    }
    if text.contains("BEGIN RSA PRIVATE KEY")
        || text.contains("BEGIN EC PRIVATE KEY")
        || text.contains("BEGIN PRIVATE KEY")
    {
        return Err(
            "此版本只支援未加密的 OpenSSH 私鑰格式（-----BEGIN OPENSSH PRIVATE KEY-----）。\n\
             請以 `ssh-keygen -p -f <key> -N \"\"` 轉換，或匯出 OpenSSH 格式。\n\
             (Only unencrypted OpenSSH-format private keys are supported in this build.)"
                .to_string(),
        );
    }
    Err("無法辨識的私鑰格式 (unrecognised private key format)".to_string())
}

fn parse_openssh_container(decoded: &[u8]) -> Result<ParsedPrivateKey, String> {
    if !decoded.starts_with(OPENSSH_MAGIC) {
        return Err("不是 OpenSSH 私鑰容器 (not an openssh-key-v1 container)".to_string());
    }
    let mut reader = Reader::new(&decoded[OPENSSH_MAGIC.len()..]);
    let cipher = reader.utf8()?;
    let kdf = reader.utf8()?;
    let _kdf_options = reader.string_owned()?;
    let key_count = reader.u32()?;
    if key_count != 1 {
        return Err(format!(
            "OpenSSH 私鑰包含 {} 個金鑰；只支援 1 個 (only single-key files are supported)",
            key_count
        ));
    }
    let public_blob = reader.string_owned()?;
    let private_section = reader.string_owned()?;

    if cipher != "none" {
        if kdf == "bcrypt" {
            return Err(
                "此 OpenSSH 私鑰受密碼保護。Windows CNG 沒有 Blowfish/bcrypt_pbkdf，無法解密。\n\
                 請以 `ssh-keygen -p -f <key> -N \"\"` 匯出未加密金鑰，或改用密碼驗證。\n\
                 (This OpenSSH key is passphrase-protected; Windows CNG cannot decrypt it. Export an unencrypted key or use password auth.)"
                    .to_string(),
            );
        }
        return Err(format!(
            "不支援的 OpenSSH 私鑰加密方式 '{}' (unsupported key cipher)",
            cipher
        ));
    }

    let mut private = Reader::new(&private_section);
    let check1 = private.u32()?;
    let check2 = private.u32()?;
    if check1 != check2 {
        return Err(
            "OpenSSH 私鑰驗證整數不符（檔案損壞或格式錯誤） (private key check integers differ)"
                .to_string(),
        );
    }
    let key_type = private.utf8()?;

    match key_type.as_str() {
        "ssh-rsa" => {
            let n = private.mpint()?;
            let e = private.mpint()?;
            let d = private.mpint()?;
            let _iqmp = private.mpint()?;
            let p = private.mpint()?;
            let q = private.mpint()?;
            let comment = private.utf8().unwrap_or_default();
            if n.is_empty() || e.is_empty() || p.is_empty() || q.is_empty() || d.is_empty() {
                return Err("RSA 私鑰缺少必要參數 (incomplete RSA private key)".to_string());
            }
            let signer = PrivateSigner::rsa(&n, &e, &p, &q)?;
            let mut expected_public = Vec::new();
            wire::put_str(&mut expected_public, "ssh-rsa");
            wire::put_mpint(&mut expected_public, &e);
            wire::put_mpint(&mut expected_public, &n);
            if !public_blob.is_empty() && public_blob != expected_public {
                return Err(
                    "OpenSSH 私鑰的公開部分與參數不一致 (public key blob mismatch)"
                        .to_string(),
                );
            }
            let bits = n.len() * 8;
            let mut secrets = vec![n, d, p, q];
            for secret in secrets.iter_mut() {
                cng::secure_zero(secret);
            }
            Ok(ParsedPrivateKey {
                kind: KeyKind::Rsa,
                key_blob: expected_public,
                signer,
                comment,
                bits,
            })
        }
        "ecdsa-sha2-nistp256" => {
            let curve = private.utf8()?;
            if curve != "nistp256" {
                return Err(format!(
                    "不支援的 ECDSA 曲線 '{}' (unsupported ECDSA curve)",
                    curve
                ));
            }
            let point = private.string_owned()?;
            let d = private.mpint()?;
            let comment = private.utf8().unwrap_or_default();
            if d.is_empty() || point.len() != 65 {
                return Err("ECDSA 私鑰參數不完整 (incomplete ECDSA private key)".to_string());
            }
            let signer = PrivateSigner::ecdsa_p256(&point, &d)?;
            let mut expected_public = Vec::new();
            wire::put_str(&mut expected_public, "ecdsa-sha2-nistp256");
            wire::put_str(&mut expected_public, "nistp256");
            wire::put_string(&mut expected_public, &point);
            if !public_blob.is_empty() && public_blob != expected_public {
                return Err(
                    "OpenSSH 私鑰的公開部分與參數不一致 (public key blob mismatch)"
                        .to_string(),
                );
            }
            let mut secret = d;
            cng::secure_zero(&mut secret);
            Ok(ParsedPrivateKey {
                kind: KeyKind::EcdsaP256,
                key_blob: expected_public,
                signer,
                comment,
                bits: 256,
            })
        }
        "ssh-ed25519" => Err(
            "此 OpenSSH 私鑰是 Ed25519，Windows CNG 不支援 Ed25519。\n\
             請改用 RSA 或 ECDSA 金鑰，或使用密碼驗證。\n\
             (Ed25519 keys are not supported by Windows CNG; use an RSA/ECDSA key or password auth.)"
                .to_string(),
        ),
        other => Err(format!(
            "不支援的 OpenSSH 私鑰類型 '{}' (unsupported key type; supported: ssh-rsa, ecdsa-sha2-nistp256)",
            other
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("ssh")
            .join(name)
    }

    #[test]
    fn unencrypted_rsa_and_ecdsa_keys_parse() {
        let rsa = parse_private_key_file(&fixture("id_rsa")).unwrap();
        assert_eq!(rsa.kind, KeyKind::Rsa);
        assert_eq!(rsa.bits, 2048);
        assert_eq!(rsa.comment, "supercopy-test-rsa");
        assert!(rsa.key_blob.starts_with(&[0, 0, 0, 7, b's', b's', b'h', b'-', b'r', b's', b'a']));
        let signature = rsa.signer.sign(b"signed data").unwrap();
        assert_eq!(signature.0, "rsa-sha2-256");
        assert_eq!(signature.1.len(), 256);

        let ecdsa = parse_private_key_file(&fixture("id_ecdsa")).unwrap();
        assert_eq!(ecdsa.kind, KeyKind::EcdsaP256);
        assert_eq!(ecdsa.comment, "supercopy-test-ecdsa");
        let signature = ecdsa.signer.sign(b"signed data").unwrap();
        assert_eq!(signature.0, "ecdsa-sha2-nistp256");
        assert!(!signature.1.is_empty());
    }

    #[test]
    fn encrypted_and_ed25519_keys_are_refused_honestly() {
        let error = parse_private_key_file(&fixture("id_rsa_encrypted")).unwrap_err();
        assert!(error.contains("密碼保護") || error.contains("passphrase"));
        assert!(error.contains("ssh-keygen"), "must suggest an export command: {error}");

        let error = parse_private_key_file(&fixture("id_ed25519")).unwrap_err();
        assert!(error.contains("Ed25519"));
        assert!(error.contains("RSA") || error.contains("ECDSA"));
    }

    #[test]
    fn malformed_containers_are_rejected_without_panicking() {
        assert!(parse_private_key_text("not a key").is_err());
        assert!(parse_private_key_text("-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----").is_err());
        let mut bad = OPENSSH_MAGIC.to_vec();
        bad.extend_from_slice(&[0, 0, 0, 1]);
        assert!(parse_openssh_container(&bad).is_err());
        // PKCS#8 / PEM forms are refused with an actionable message.
        let error = parse_private_key_text("-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----").unwrap_err();
        assert!(error.contains("OpenSSH"));
        let error = parse_private_key_text("-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----").unwrap_err();
        assert!(error.contains("PKCS#8"));
    }
}
