//! SSH user authentication (RFC 4252): `none` probe, `password` and `publickey`, with
//! `SSH_MSG_USERAUTH_BANNER` skipped and password-change demands refused honestly.
//!
//! Secrets never appear in an error string: the password is only ever placed into the wire
//! request, and signed data/key blobs are not logged.

use super::keys::{KeyKind, ParsedPrivateKey};
use super::transport::Transport;
use super::wire::{self, Reader};
use super::{MSG_USERAUTH_BANNER, MSG_USERAUTH_FAILURE, MSG_USERAUTH_PASSWD_CHANGEREQ, MSG_USERAUTH_REQUEST, MSG_USERAUTH_SUCCESS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Password,
    PublicKeyRsa,
    PublicKeyEcdsaP256,
}

impl AuthMethod {
    pub fn description(self) -> &'static str {
        match self {
            AuthMethod::Password => "password",
            AuthMethod::PublicKeyRsa => "publickey (RSA)",
            AuthMethod::PublicKeyEcdsaP256 => "publickey (ECDSA P-256)",
        }
    }
}

fn strip_control(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

fn parse_failure(body: &[u8]) -> Result<(Vec<String>, bool), String> {
    // `body` is the payload after the message id (as returned by `Transport::read_message`).
    let mut reader = Reader::new(body);
    let methods = reader.name_list()?;
    let partial = reader.bool_()?;
    Ok((methods, partial))
}

/// Sends the service request and the `none` probe, returning the server's offered methods.
fn probe_methods(transport: &mut Transport, user: &str) -> Result<Vec<String>, String> {
    let mut request = Vec::new();
    wire::put_str(&mut request, "ssh-userauth");
    transport.write_message(super::MSG_SERVICE_REQUEST, &request)?;

    loop {
        let (id, body) = transport.read_message()?;
        match id {
            super::MSG_SERVICE_ACCEPT => {
                let mut reader = Reader::new(&body);
                let service = reader.utf8()?;
                if service != "ssh-userauth" {
                    return Err(format!(
                        "伺服器接受了非預期的服務 '{}' (unexpected service)",
                        service
                    ));
                }
                break;
            }
            super::MSG_EXT_INFO | super::MSG_IGNORE | super::MSG_DEBUG => continue,
            other => {
                return Err(format!(
                    "預期 SSH_MSG_SERVICE_ACCEPT (6)，收到 {} (unexpected message)",
                    other
                ))
            }
        }
    }

    let mut request = Vec::new();
    wire::put_str(&mut request, user);
    wire::put_str(&mut request, "ssh-connection");
    wire::put_str(&mut request, "none");
    transport.write_message(MSG_USERAUTH_REQUEST, &request)?;

    loop {
        let (id, body) = transport.read_message()?;
        match id {
            MSG_USERAUTH_SUCCESS => return Ok(Vec::new()),
            MSG_USERAUTH_FAILURE => {
                let (methods, _partial) = parse_failure(&body)?;
                return Ok(methods);
            }
            MSG_USERAUTH_BANNER => {
                // Banner text may contain control characters; it is not displayed here (the UI
                // owns the banner surface), so it is only validated and skipped.
                let mut reader = Reader::new(&body);
                let _banner = strip_control(&reader.utf8().unwrap_or_default());
                continue;
            }
            super::MSG_EXT_INFO | super::MSG_IGNORE | super::MSG_DEBUG => continue,
            other => {
                return Err(format!(
                    "認證探測收到非預期訊息 {} (unexpected message during auth probe)",
                    other
                ))
            }
        }
    }
}

fn read_auth_result(transport: &mut Transport) -> Result<(), String> {
    loop {
        let (id, body) = transport.read_message()?;
        match id {
            MSG_USERAUTH_SUCCESS => return Ok(()),
            MSG_USERAUTH_FAILURE => {
                let (methods, partial) = parse_failure(&body)?;
                let offered = if methods.is_empty() {
                    "(none)".to_string()
                } else {
                    methods.join(", ")
                };
                return Err(format!(
                    "SSH 認證失敗{}。伺服器接受的認證方式：{}。\n(SSH authentication failed; server accepts: {})",
                    if partial { "（部分成功）" } else { "" },
                    offered,
                    offered
                ));
            }
            MSG_USERAUTH_BANNER => continue,
            MSG_USERAUTH_PASSWD_CHANGEREQ => {
                return Err(
                    "伺服器要求變更密碼 (SSH_MSG_USERAUTH_PASSWD_CHANGEREQ)。\n\
                     請先使用其他 SSH 用戶端變更密碼，或改用金鑰認證。\n\
                     (The server demands a password change; change it with another SSH client or use publickey auth.)"
                        .to_string(),
                );
            }
            super::MSG_EXT_INFO | super::MSG_IGNORE | super::MSG_DEBUG => continue,
            other => {
                return Err(format!(
                    "認證期間收到非預期訊息 {} (unexpected message during authentication)",
                    other
                ))
            }
        }
    }
}

fn password_auth(transport: &mut Transport, user: &str, password: &str) -> Result<(), String> {
    let mut request = Vec::new();
    wire::put_str(&mut request, user);
    wire::put_str(&mut request, "ssh-connection");
    wire::put_str(&mut request, "password");
    wire::put_bool(&mut request, false);
    wire::put_str(&mut request, password);
    transport.write_message(MSG_USERAUTH_REQUEST, &request)?;
    read_auth_result(transport)
}

fn publickey_auth(
    transport: &mut Transport,
    session_id: &[u8],
    user: &str,
    key: &ParsedPrivateKey,
) -> Result<(), String> {
    let signature_algorithm = match key.kind {
        KeyKind::Rsa => "rsa-sha2-256",
        KeyKind::EcdsaP256 => "ecdsa-sha2-nistp256",
    };
    // Signed data: string session_id || byte 50 || the USERAUTH_REQUEST fields with
    // has_signature = TRUE (RFC 4252 §7).
    let mut signed = Vec::new();
    wire::put_string(&mut signed, session_id);
    signed.push(MSG_USERAUTH_REQUEST);
    wire::put_str(&mut signed, user);
    wire::put_str(&mut signed, "ssh-connection");
    wire::put_str(&mut signed, "publickey");
    wire::put_bool(&mut signed, true);
    wire::put_str(&mut signed, key.key_format());
    wire::put_string(&mut signed, &key.key_blob);
    let (algorithm, signature_blob) = key.signer.sign(&signed)?;
    if algorithm != signature_algorithm {
        return Err(format!(
            "內部錯誤：簽章演算法 {} 與預期 {} 不一致 (signature algorithm mismatch)",
            algorithm, signature_algorithm
        ));
    }
    let mut signature_field = Vec::new();
    wire::put_str(&mut signature_field, algorithm);
    wire::put_string(&mut signature_field, &signature_blob);

    let mut request = Vec::new();
    wire::put_str(&mut request, user);
    wire::put_str(&mut request, "ssh-connection");
    wire::put_str(&mut request, "publickey");
    wire::put_bool(&mut request, true);
    wire::put_str(&mut request, key.key_format());
    wire::put_string(&mut request, &key.key_blob);
    wire::put_string(&mut request, &signature_field);
    transport.write_message(MSG_USERAUTH_REQUEST, &request)?;
    read_auth_result(transport)
}

const MSG_USERAUTH_INFO_REQUEST: u8 = 60;
const MSG_USERAUTH_INFO_RESPONSE: u8 = 61;

fn keyboard_interactive_auth(
    transport: &mut Transport,
    user: &str,
    password: &str,
) -> Result<(), String> {
    let mut request = Vec::new();
    wire::put_str(&mut request, user);
    wire::put_str(&mut request, "ssh-connection");
    wire::put_str(&mut request, "keyboard-interactive");
    wire::put_str(&mut request, "");
    wire::put_str(&mut request, "");
    transport.write_message(MSG_USERAUTH_REQUEST, &request)?;

    let mut rounds = 0u8;
    loop {
        let (id, body) = transport.read_message()?;
        match id {
            MSG_USERAUTH_SUCCESS => return Ok(()),
            MSG_USERAUTH_FAILURE => {
                let (methods, partial) = parse_failure(&body)?;
                let offered = if methods.is_empty() {
                    "(none)".to_string()
                } else {
                    methods.join(", ")
                };
                return Err(format!(
                    "SSH authentication failed{}. Server accepts: {}",
                    if partial { " (partial)" } else { "" },
                    offered
                ));
            }
            MSG_USERAUTH_INFO_REQUEST => {
                rounds = rounds.saturating_add(1);
                if rounds > 4 {
                    return Err(
                        "SSH keyboard-interactive exceeded maximum challenge rounds.".to_string(),
                    );
                }
                let mut reader = Reader::new(&body);
                let _name = reader.utf8()?;
                let _instruction = reader.utf8()?;
                let _lang = reader.utf8()?;
                let num_prompts = reader.u32()?;
                let mut resp = Vec::new();
                wire::put_u32(&mut resp, num_prompts);
                for _ in 0..num_prompts {
                    let _prompt = reader.utf8()?;
                    let _echo = reader.bool_()?;
                    wire::put_str(&mut resp, password);
                }
                transport.write_message(MSG_USERAUTH_INFO_RESPONSE, &resp)?;
            }
            MSG_USERAUTH_BANNER
            | super::MSG_EXT_INFO
            | super::MSG_IGNORE
            | super::MSG_DEBUG => continue,
            other => {
                return Err(format!(
                    "Unexpected message {} during SSH keyboard-interactive authentication.",
                    other
                ));
            }
        }
    }
}

/// Authenticates `user`. A configured key is preferred when the server offers `publickey`;
/// otherwise `password` or RFC 4256 `keyboard-interactive` is used when offered.
pub fn authenticate(
    transport: &mut Transport,
    session_id: &[u8],
    user: &str,
    password: Option<&str>,
    key: Option<&ParsedPrivateKey>,
) -> Result<AuthMethod, String> {
    let methods = probe_methods(transport, user)?;
    if methods.is_empty() {
        // The `none` probe succeeded: the account accepts no further authentication.
        return Ok(AuthMethod::Password);
    }
    if let Some(key) = key {
        if methods.iter().any(|method| method == "publickey") {
            publickey_auth(transport, session_id, user, key)?;
            return Ok(match key.kind {
                KeyKind::Rsa => AuthMethod::PublicKeyRsa,
                KeyKind::EcdsaP256 => AuthMethod::PublicKeyEcdsaP256,
            });
        }
    }
    if let Some(password) = password {
        if methods.iter().any(|method| method == "password") {
            match password_auth(transport, user, password) {
                Ok(()) => return Ok(AuthMethod::Password),
                Err(pw_err) => {
                    if methods.iter().any(|method| method == "keyboard-interactive") {
                        if keyboard_interactive_auth(transport, user, password).is_ok() {
                            return Ok(AuthMethod::Password);
                        }
                    }
                    return Err(pw_err);
                }
            }
        }
        if methods.iter().any(|method| method == "keyboard-interactive") {
            keyboard_interactive_auth(transport, user, password)?;
            return Ok(AuthMethod::Password);
        }
    }
    let offered = methods.join(", ");
    let wanted = match (key.is_some(), password.is_some()) {
        (true, true) => "publickey or password",
        (true, false) => "publickey",
        (false, true) => "password",
        (false, false) => "publickey/password (none configured)",
    };
    Err(format!(
        "SSH server does not accept the configured authentication method (wanted: {wanted}, server offers: {offered})."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_stripped_from_banner_text() {
        assert_eq!(strip_control("hello\u{1b}[31mworld\nok\t!"), "hello[31mworld\nok\t!");
    }

    #[test]
    fn failure_parser_reads_methods_and_partial_flag() {
        let mut body = Vec::new();
        wire::put_name_list(&mut body, &["password", "publickey"]);
        wire::put_bool(&mut body, true);
        let (methods, partial) = parse_failure(&body).unwrap();
        assert_eq!(methods, vec!["password", "publickey"]);
        assert!(partial);
        let mut truncated = Vec::new();
        wire::put_name_list(&mut truncated, &["password"]);
        assert!(parse_failure(&truncated).is_err());
    }
}
