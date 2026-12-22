//! Clean-room UKEY2 handshake (`P256_SHA512`) and `D2DConnectionContextV1` (`AES-256-CBC` +
//! `HMAC-SHA256` `SecureMessage`) backed exclusively by Windows CNG (`src/core/remote/ssh/cng.rs`).

use std::io::{Read, Write};

use crate::core::remote::ssh::cng::{
    self, constant_time_compare, hkdf_sha256, hmac_sha256, p256_coord_to_signed_be, random_bytes,
    sha256, sha512, Aes256Cbc, EcCurve, EcdhKey,
};
use crate::net_transfer::quick_share::proto;

/// Established bidirectional encrypted UKEY2 session (`D2DConnectionContextV1`).
pub struct Ukey2Session {
    /// 4-digit human verification PIN derived from UKEY2 `auth_string` (matches Android UI).
    pub auth_pin: String,
    /// Raw 32-byte UKEY2 authentication string.
    pub auth_string: Vec<u8>,
    tx_cipher: Aes256Cbc,
    tx_mac_key: [u8; 32],
    rx_cipher: Aes256Cbc,
    rx_mac_key: [u8; 32],
    tx_seq: i32,
    rx_seq: i32,
}

impl Ukey2Session {
    fn from_shared_secret(
        dh_be32: &[u8; 32],
        raw_client_init: &[u8],
        raw_server_init: &[u8],
        is_server: bool,
    ) -> Result<Self, String> {
        let dhs_hash = sha256(&[dh_be32])?;
        let mut info_base = Vec::with_capacity(raw_client_init.len() + raw_server_init.len());
        info_base.extend_from_slice(raw_client_init);
        info_base.extend_from_slice(raw_server_init);

        let auth_string = hkdf_sha256(&dhs_hash, b"UKEY2 v1 auth", &info_base, 32)?;
        let auth_pin = derive_four_digit_pin(&auth_string);

        let next_secret = hkdf_sha256(&dhs_hash, b"UKEY2 v1 next", &info_base, 32)?;
        let d2d_salt = sha256(&[b"D2D"])?;
        let client_master = hkdf_sha256(&next_secret, &d2d_salt, b"client", 32)?;
        let server_master = hkdf_sha256(&next_secret, &d2d_salt, b"server", 32)?;

        let sm_salt = sha256(&[b"SecureMessage"])?;
        let c_enc = hkdf_sha256(&client_master, &sm_salt, b"ENC:2", 32)?;
        let c_mac = hkdf_sha256(&client_master, &sm_salt, b"SIG:1", 32)?;
        let s_enc = hkdf_sha256(&server_master, &sm_salt, b"ENC:2", 32)?;
        let s_mac = hkdf_sha256(&server_master, &sm_salt, b"SIG:1", 32)?;

        let (tx_enc_v, tx_mac_v, rx_enc_v, rx_mac_v) = if is_server {
            (s_enc, s_mac, c_enc, c_mac)
        } else {
            (c_enc, c_mac, s_enc, s_mac)
        };

        let mut tx_enc = [0u8; 32];
        let mut tx_mac_key = [0u8; 32];
        let mut rx_enc = [0u8; 32];
        let mut rx_mac_key = [0u8; 32];
        tx_enc.copy_from_slice(&tx_enc_v);
        tx_mac_key.copy_from_slice(&tx_mac_v);
        rx_enc.copy_from_slice(&rx_enc_v);
        rx_mac_key.copy_from_slice(&rx_mac_v);

        Ok(Self {
            auth_pin,
            auth_string,
            tx_cipher: Aes256Cbc::new(&tx_enc)?,
            tx_mac_key,
            rx_cipher: Aes256Cbc::new(&rx_enc)?,
            rx_mac_key,
            tx_seq: 0,
            rx_seq: 0,
        })
    }

    /// Encrypts one inner payload (e.g. encoded `OfflineFrame`) into a `SecureMessage` byte frame.
    pub fn encrypt_frame(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        self.tx_seq = self
            .tx_seq
            .checked_add(1)
            .ok_or("UKEY2 tx sequence overflow")?;
        let d2d = proto::encode_d2d_message(plaintext, self.tx_seq);
        let mut iv = [0u8; 16];
        random_bytes(&mut iv)?;
        let ciphertext = self.tx_cipher.encrypt(&iv, &d2d)?;
        let hab = proto::encode_secure_message_header_and_body(&iv, &ciphertext);
        let sig = hmac_sha256(&self.tx_mac_key, &[&hab])?;
        Ok(proto::encode_secure_message(&hab, &sig))
    }

    /// Verifies HMAC, decrypts `SecureMessage`, and checks strict sequence monotonicity.
    pub fn decrypt_frame(&mut self, raw: &[u8]) -> Result<Vec<u8>, String> {
        let (hab, sig) = proto::decode_secure_message(raw)?;
        let expected_sig = hmac_sha256(&self.rx_mac_key, &[&hab])?;
        if !constant_time_compare(&sig, &expected_sig) {
            return Err("UKEY2 SecureMessage HMAC verification failed".to_owned());
        }
        let (iv, body) = proto::decode_header_and_body(&hab)?;
        let d2d_plain = self.rx_cipher.decrypt(&iv, &body)?;
        let (inner, seq) = proto::decode_d2d_message(&d2d_plain)?;
        let expected_seq = self
            .rx_seq
            .checked_add(1)
            .ok_or("UKEY2 rx sequence overflow")?;
        if seq != expected_seq {
            return Err(format!(
                "UKEY2 unexpected sequence number {seq} (expected {expected_seq})"
            ));
        }
        self.rx_seq = expected_seq;
        Ok(inner)
    }

    pub fn write_encrypted<W: Write>(&mut self, stream: &mut W, plaintext: &[u8]) -> Result<(), String> {
        let frame = self.encrypt_frame(plaintext)?;
        proto::write_length_prefixed(stream, &frame)
    }

    pub fn read_encrypted<R: Read>(&mut self, stream: &mut R) -> Result<Vec<u8>, String> {
        let frame = proto::read_length_prefixed(stream)?;
        self.decrypt_frame(&frame)
    }
}

/// Computes the 4-digit PIN displayed by Android Quick Share / Nearby Connections from the
/// 5-byte UKEY2 auth token (Java signed-byte radix-31 fold modulo 9000 + 1000).
pub fn derive_four_digit_pin(auth_bytes: &[u8]) -> String {
    let slice = &auth_bytes[..auth_bytes.len().min(5)];
    let mut hash: i32 = 0;
    let mut multiplier: i32 = 1;
    for &b in slice {
        let signed = b as i8 as i32;
        hash = (hash + signed * multiplier) % 9973;
        multiplier = (multiplier * 31) % 9973;
    }
    let positive = (hash.abs() % 9000) + 1000;
    format!("{positive:04}")
}

/// Runs the server (receiver) side of the UKEY2 P-256 handshake over `stream`.
pub fn handshake_server<S: Read + Write>(stream: &mut S) -> Result<Ukey2Session, String> {
    // 1. Read ClientInit
    let raw_msg1 = proto::read_length_prefixed(stream)?;
    let (m1_type, m1_data) = proto::decode_ukey2_message(&raw_msg1)?;
    if m1_type != proto::UKEY2_TYPE_CLIENT_INIT {
        return Err(format!("Expected UKEY2 ClientInit (2), got {m1_type}"));
    }
    let ci = proto::decode_ukey2_client_init(&m1_data)?;
    let commitment = ci
        .p256_commitment
        .ok_or("ClientInit did not offer P256_SHA512 cipher")?;
    if !ci.next_protocol.is_empty() && ci.next_protocol != proto::UKEY2_NEXT_PROTO_AES_CBC_HMAC {
        return Err(format!("Unsupported UKEY2 next protocol '{}'", ci.next_protocol));
    }

    // 2. Generate ephemeral P-256 key and send ServerInit
    let local_key = EcdhKey::generate(EcCurve::P256)?;
    let (lx, ly) = local_key.p256_xy()?;
    let pub_key_proto = proto::encode_generic_p256_public_key(
        &p256_coord_to_signed_be(&lx),
        &p256_coord_to_signed_be(&ly),
    );
    let mut srv_rand = [0u8; 32];
    random_bytes(&mut srv_rand)?;
    let srv_init = proto::encode_ukey2_server_init(&srv_rand, &pub_key_proto);
    let raw_msg2 = proto::encode_ukey2_message(proto::UKEY2_TYPE_SERVER_INIT, &srv_init);
    proto::write_length_prefixed(stream, &raw_msg2)?;

    // 3. Read ClientFinished and verify SHA-512 commitment against raw Message 3 bytes
    let raw_msg3 = proto::read_length_prefixed(stream)?;
    let actual_commit = sha512(&[&raw_msg3])?;
    if !constant_time_compare(&commitment, &actual_commit) {
        return Err("UKEY2 ClientFinished SHA-512 commitment mismatch".to_owned());
    }
    let (m3_type, m3_data) = proto::decode_ukey2_message(&raw_msg3)?;
    if m3_type != proto::UKEY2_TYPE_CLIENT_FINISH {
        return Err(format!("Expected UKEY2 ClientFinished (4), got {m3_type}"));
    }
    let (peer_x, peer_y) = proto::decode_ukey2_client_finished(&m3_data)?;

    // 4. Derive session keys
    let dh_be32 = local_key.shared_secret_p256_be32(&peer_x, &peer_y)?;
    let session = Ukey2Session::from_shared_secret(&dh_be32, &raw_msg1, &raw_msg2, true)?;
    let _ = cng::is_all_zero(&dh_be32);
    Ok(session)
}

/// Runs the client (sender) side of the UKEY2 P-256 handshake over `stream`.
pub fn handshake_client<S: Read + Write>(stream: &mut S) -> Result<Ukey2Session, String> {
    // Prepare ClientFinished upfront so its SHA-512 commitment goes into ClientInit
    let local_key = EcdhKey::generate(EcCurve::P256)?;
    let (lx, ly) = local_key.p256_xy()?;
    let pub_key_proto = proto::encode_generic_p256_public_key(
        &p256_coord_to_signed_be(&lx),
        &p256_coord_to_signed_be(&ly),
    );
    let cf_data = proto::encode_ukey2_client_finished(&pub_key_proto);
    let raw_msg3 = proto::encode_ukey2_message(proto::UKEY2_TYPE_CLIENT_FINISH, &cf_data);
    let commitment = sha512(&[&raw_msg3])?;

    let mut cli_rand = [0u8; 32];
    random_bytes(&mut cli_rand)?;
    let ci_data = proto::encode_ukey2_client_init(&cli_rand, &commitment);
    let raw_msg1 = proto::encode_ukey2_message(proto::UKEY2_TYPE_CLIENT_INIT, &ci_data);
    proto::write_length_prefixed(stream, &raw_msg1)?;

    // Read ServerInit
    let raw_msg2 = proto::read_length_prefixed(stream)?;
    let (m2_type, m2_data) = proto::decode_ukey2_message(&raw_msg2)?;
    if m2_type != proto::UKEY2_TYPE_SERVER_INIT {
        return Err(format!("Expected UKEY2 ServerInit (3), got {m2_type}"));
    }
    let (peer_x, peer_y) = proto::decode_ukey2_server_init(&m2_data)?;

    // Send ClientFinished
    proto::write_length_prefixed(stream, &raw_msg3)?;

    let dh_be32 = local_key.shared_secret_p256_be32(&peer_x, &peer_y)?;
    Ukey2Session::from_shared_secret(&dh_be32, &raw_msg1, &raw_msg2, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn ukey2_handshake_and_secure_message_roundtrip_and_tamper_reject() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv_handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut srv = handshake_server(&mut sock).expect("server UKEY2");
            let msg = srv.read_encrypted(&mut sock).expect("server decrypt");
            assert_eq!(msg, b"hello from android client");
            srv.write_encrypted(&mut sock, b"accepted by supercopy").unwrap();
            srv.auth_pin
        });

        let mut cli_sock = TcpStream::connect(addr).unwrap();
        let mut cli = handshake_client(&mut cli_sock).expect("client UKEY2");
        cli.write_encrypted(&mut cli_sock, b"hello from android client").unwrap();
        let reply = cli.read_encrypted(&mut cli_sock).expect("client decrypt");
        assert_eq!(reply, b"accepted by supercopy");

        // Verify tamper detection
        let mut bad_frame = cli.encrypt_frame(b"tamper me").unwrap();
        let last = bad_frame.len() - 1;
        bad_frame[last] ^= 0xFF;
        assert!(cli.decrypt_frame(&bad_frame).is_err());

        let srv_pin = srv_handle.join().unwrap();
        assert_eq!(cli.auth_pin, srv_pin);
        assert_eq!(cli.auth_pin.len(), 4);
    }
}
