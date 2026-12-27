//! Clean-room pure-Rust Protobuf wire codec for Google Nearby Connections & Quick Share
//! (Nearby Share) wire messages. Zero `protoc` or external schema crates required.

use std::io::{Read, Write};

/// Maximum single length-prefixed Quick Share frame accepted (16 MiB).
pub const MAX_QS_FRAME_BYTES: usize = 16 * 1024 * 1024;

// -----------------------------------------------------------------------------
// Compact Protobuf Wire Primitives (varint = 0, len-delim = 2, fixed64 = 1, fixed32 = 5)
// -----------------------------------------------------------------------------

pub fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

pub fn encode_tag(field: u32, wire_type: u8, out: &mut Vec<u8>) {
    encode_varint(((field as u64) << 3) | (wire_type as u64), out);
}

pub fn put_varint(field: u32, val: u64, out: &mut Vec<u8>) {
    encode_tag(field, 0, out);
    encode_varint(val, out);
}

pub fn put_sint32_or_i32(field: u32, val: i32, out: &mut Vec<u8>) {
    encode_tag(field, 0, out);
    encode_varint(val as i64 as u64, out);
}

pub fn put_i64(field: u32, val: i64, out: &mut Vec<u8>) {
    encode_tag(field, 0, out);
    encode_varint(val as u64, out);
}

pub fn put_bytes(field: u32, data: &[u8], out: &mut Vec<u8>) {
    encode_tag(field, 2, out);
    encode_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

pub fn put_string(field: u32, s: &str, out: &mut Vec<u8>) {
    put_bytes(field, s.as_bytes(), out);
}

#[derive(Debug, Clone)]
pub enum WireValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64(u64),
    Fixed32(u32),
}

pub struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut out = 0u64;
        let mut shift = 0u32;
        while self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            out |= ((b & 0x7F) as u64) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
            shift += 7;
            if shift >= 64 {
                return Err("protobuf varint overflow".to_owned());
            }
        }
        Err("protobuf truncated varint".to_owned())
    }

    pub fn next_field(&mut self) -> Result<Option<(u32, WireValue<'a>)>, String> {
        if self.pos >= self.buf.len() {
            return Ok(None);
        }
        let tag = self.read_varint()?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x07) as u8;
        if field == 0 {
            return Err("protobuf invalid field 0".to_owned());
        }
        let val = match wire {
            0 => WireValue::Varint(self.read_varint()?),
            1 => {
                if self.pos + 8 > self.buf.len() {
                    return Err("protobuf truncated fixed64".to_owned());
                }
                let v = u64::from_le_bytes(self.buf[self.pos..self.pos + 8].try_into().unwrap());
                self.pos += 8;
                WireValue::Fixed64(v)
            }
            2 => {
                let len = self.read_varint()? as usize;
                if self.pos.saturating_add(len) > self.buf.len() {
                    return Err("protobuf truncated length-delimited field".to_owned());
                }
                let slice = &self.buf[self.pos..self.pos + len];
                self.pos += len;
                WireValue::Bytes(slice)
            }
            5 => {
                if self.pos + 4 > self.buf.len() {
                    return Err("protobuf truncated fixed32".to_owned());
                }
                let v = u32::from_le_bytes(self.buf[self.pos..self.pos + 4].try_into().unwrap());
                self.pos += 4;
                WireValue::Fixed32(v)
            }
            other => return Err(format!("protobuf unsupported wire type {other}")),
        };
        Ok(Some((field, val)))
    }
}

/// Writes a 4-byte big-endian length-prefixed frame to `stream`.
pub fn write_length_prefixed<W: Write>(stream: &mut W, payload: &[u8]) -> Result<(), String> {
    if payload.len() > MAX_QS_FRAME_BYTES {
        return Err(format!("Quick Share frame too large ({} bytes)", payload.len()));
    }
    let len = (payload.len() as u32).to_be_bytes();
    stream
        .write_all(&len)
        .and_then(|()| stream.write_all(payload))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("Quick Share write frame failed: {e}"))
}

/// Reads a 4-byte big-endian length-prefixed frame from `stream`.
pub fn read_length_prefixed<R: Read>(stream: &mut R) -> Result<Vec<u8>, String> {
    let mut hdr = [0u8; 4];
    stream
        .read_exact(&mut hdr)
        .map_err(|e| format!("Quick Share read frame length failed: {e}"))?;
    let len = u32::from_be_bytes(hdr) as usize;
    if len > MAX_QS_FRAME_BYTES {
        return Err(format!("Quick Share incoming frame exceeds limit ({len} bytes)"));
    }
    let mut buf = vec![0u8; len];
    if len > 0 {
        stream
            .read_exact(&mut buf)
            .map_err(|e| format!("Quick Share read frame body failed: {e}"))?;
    }
    Ok(buf)
}

// -----------------------------------------------------------------------------
// UKEY2 Protobuf Messages (`ukey.proto`, `securemessage.proto`, `device_to_device_messages.proto`)
// -----------------------------------------------------------------------------

pub const UKEY2_TYPE_ALERT: u64 = 1;
pub const UKEY2_TYPE_CLIENT_INIT: u64 = 2;
pub const UKEY2_TYPE_SERVER_INIT: u64 = 3;
pub const UKEY2_TYPE_CLIENT_FINISH: u64 = 4;

pub const UKEY2_CIPHER_P256_SHA512: u64 = 100;
pub const UKEY2_NEXT_PROTO_AES_CBC_HMAC: &str = "AES_256_CBC-HMAC_SHA256";

pub fn encode_ukey2_message(msg_type: u64, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    put_varint(1, msg_type, &mut out);
    put_bytes(2, data, &mut out);
    out
}

pub fn decode_ukey2_message(raw: &[u8]) -> Result<(u64, Vec<u8>), String> {
    let mut r = WireReader::new(raw);
    let mut msg_type = 0u64;
    let mut data = Vec::new();
    while let Some((f, v)) = r.next_field()? {
        match (f, v) {
            (1, WireValue::Varint(t)) => msg_type = t,
            (2, WireValue::Bytes(b)) => data = b.to_vec(),
            _ => {}
        }
    }
    if msg_type == 0 {
        return Err("Ukey2Message missing message_type".to_owned());
    }
    Ok((msg_type, data))
}

pub fn encode_ukey2_client_init(random: &[u8; 32], commitment_sha512: &[u8]) -> Vec<u8> {
    let mut commit = Vec::with_capacity(commitment_sha512.len() + 16);
    put_varint(1, UKEY2_CIPHER_P256_SHA512, &mut commit);
    put_bytes(2, commitment_sha512, &mut commit);

    let mut out = Vec::with_capacity(160);
    put_varint(1, 1, &mut out); // version = 1
    put_bytes(2, random, &mut out);
    put_bytes(3, &commit, &mut out);
    put_string(4, UKEY2_NEXT_PROTO_AES_CBC_HMAC, &mut out);
    out
}

#[derive(Debug, Clone)]
pub struct DecodedUkey2ClientInit {
    pub version: u64,
    pub random: Vec<u8>,
    pub p256_commitment: Option<Vec<u8>>,
    pub next_protocol: String,
}

pub fn decode_ukey2_client_init(raw: &[u8]) -> Result<DecodedUkey2ClientInit, String> {
    let mut r = WireReader::new(raw);
    let mut out = DecodedUkey2ClientInit {
        version: 0,
        random: Vec::new(),
        p256_commitment: None,
        next_protocol: String::new(),
    };
    while let Some((f, v)) = r.next_field()? {
        match (f, v) {
            (1, WireValue::Varint(ver)) => out.version = ver,
            (2, WireValue::Bytes(b)) => out.random = b.to_vec(),
            (3, WireValue::Bytes(commit_raw)) => {
                let mut cr = WireReader::new(commit_raw);
                let mut cipher = 0u64;
                let mut cbytes = Vec::new();
                while let Some((cf, cv)) = cr.next_field()? {
                    match (cf, cv) {
                        (1, WireValue::Varint(c)) => cipher = c,
                        (2, WireValue::Bytes(b)) => cbytes = b.to_vec(),
                        _ => {}
                    }
                }
                if cipher == UKEY2_CIPHER_P256_SHA512 && !cbytes.is_empty() {
                    out.p256_commitment = Some(cbytes);
                }
            }
            (4, WireValue::Bytes(s)) => {
                out.next_protocol = String::from_utf8_lossy(s).into_owned();
            }
            _ => {}
        }
    }
    Ok(out)
}

pub fn encode_generic_p256_public_key(x_signed_be: &[u8], y_signed_be: &[u8]) -> Vec<u8> {
    let mut ec = Vec::with_capacity(x_signed_be.len() + y_signed_be.len() + 8);
    put_bytes(1, x_signed_be, &mut ec);
    put_bytes(2, y_signed_be, &mut ec);

    let mut generic = Vec::with_capacity(ec.len() + 8);
    put_varint(1, 1, &mut generic); // PublicKeyType::EC_P256 = 1
    put_bytes(2, &ec, &mut generic);
    generic
}

pub fn decode_generic_p256_public_key(raw: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut r = WireReader::new(raw);
    let mut key_type = 0u64;
    let mut ec_raw: Option<&[u8]> = None;
    while let Some((f, v)) = r.next_field()? {
        match (f, v) {
            (1, WireValue::Varint(t)) => key_type = t,
            (2, WireValue::Bytes(b)) => ec_raw = Some(b),
            _ => {}
        }
    }
    if key_type != 1 {
        return Err(format!("Unsupported UKEY2 public key type {key_type} (expected EC_P256)"));
    }
    let ec_bytes = ec_raw.ok_or("Missing ec_p256_public_key")?;
    let mut er = WireReader::new(ec_bytes);
    let mut x = Vec::new();
    let mut y = Vec::new();
    while let Some((f, v)) = er.next_field()? {
        match (f, v) {
            (1, WireValue::Bytes(b)) => x = b.to_vec(),
            (2, WireValue::Bytes(b)) => y = b.to_vec(),
            _ => {}
        }
    }
    if x.is_empty() || y.is_empty() {
        return Err("Incomplete EC_P256 public key coordinates".to_owned());
    }
    Ok((x, y))
}

pub fn encode_ukey2_server_init(random: &[u8; 32], generic_pub_key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(generic_pub_key.len() + 64);
    put_varint(1, 1, &mut out); // version = 1
    put_bytes(2, random, &mut out);
    put_varint(3, UKEY2_CIPHER_P256_SHA512, &mut out);
    put_bytes(4, generic_pub_key, &mut out);
    out
}

pub fn decode_ukey2_server_init(raw: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut r = WireReader::new(raw);
    let mut cipher = 0u64;
    let mut pub_key = Vec::new();
    while let Some((f, v)) = r.next_field()? {
        match (f, v) {
            (3, WireValue::Varint(c)) => cipher = c,
            (4, WireValue::Bytes(b)) => pub_key = b.to_vec(),
            _ => {}
        }
    }
    if cipher != UKEY2_CIPHER_P256_SHA512 {
        return Err(format!("Unsupported UKEY2 server cipher {cipher}"));
    }
    decode_generic_p256_public_key(&pub_key)
}

pub fn encode_ukey2_client_finished(generic_pub_key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(generic_pub_key.len() + 8);
    put_bytes(1, generic_pub_key, &mut out);
    out
}

pub fn decode_ukey2_client_finished(raw: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut r = WireReader::new(raw);
    let mut pub_key = Vec::new();
    while let Some((f, v)) = r.next_field()? {
        if let (1, WireValue::Bytes(b)) = (f, v) {
            pub_key = b.to_vec();
        }
    }
    decode_generic_p256_public_key(&pub_key)
}

pub fn encode_gcm_metadata_d2d() -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    put_varint(1, 7, &mut out); // Type::DEVICE_TO_DEVICE_MESSAGE = 7
    put_varint(2, 1, &mut out); // version = 1
    out
}

pub fn encode_d2d_message(payload: &[u8], sequence_number: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 16);
    put_bytes(1, payload, &mut out);
    put_sint32_or_i32(2, sequence_number, &mut out);
    out
}

pub fn decode_d2d_message(raw: &[u8]) -> Result<(Vec<u8>, i32), String> {
    let mut r = WireReader::new(raw);
    let mut msg = Vec::new();
    let mut seq = 0i32;
    while let Some((f, v)) = r.next_field()? {
        match (f, v) {
            (1, WireValue::Bytes(b)) => msg = b.to_vec(),
            (2, WireValue::Varint(s)) => seq = s as i32,
            _ => {}
        }
    }
    Ok((msg, seq))
}

pub fn encode_secure_message_header_and_body(iv: &[u8; 16], ciphertext: &[u8]) -> Vec<u8> {
    let meta = encode_gcm_metadata_d2d();
    let mut header = Vec::with_capacity(48);
    put_varint(1, 1, &mut header); // signature_scheme = HMAC_SHA256 (1)
    put_varint(2, 2, &mut header); // encryption_scheme = AES_256_CBC (2)
    // Official securemessage.proto Header: field 3 = verification_key_id,
    // field 4 = decryption_key_id, field 5 = iv (16 bytes), field 6 = public_metadata.
    put_bytes(5, iv, &mut header);
    put_bytes(6, &meta, &mut header);

    let mut hab = Vec::with_capacity(header.len() + ciphertext.len() + 16);
    put_bytes(1, &header, &mut hab);
    put_bytes(2, ciphertext, &mut hab);
    hab
}

pub fn encode_secure_message(header_and_body: &[u8], signature: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(header_and_body.len() + signature.len() + 16);
    put_bytes(1, header_and_body, &mut out);
    put_bytes(2, signature, &mut out);
    out
}

pub fn decode_secure_message(raw: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut r = WireReader::new(raw);
    let mut hab = Vec::new();
    let mut sig = Vec::new();
    while let Some((f, v)) = r.next_field()? {
        match (f, v) {
            (1, WireValue::Bytes(b)) => hab = b.to_vec(),
            (2, WireValue::Bytes(b)) => sig = b.to_vec(),
            _ => {}
        }
    }
    if hab.is_empty() || sig.is_empty() {
        return Err("SecureMessage missing header_and_body or signature".to_owned());
    }
    Ok((hab, sig))
}

pub fn decode_header_and_body(hab: &[u8]) -> Result<([u8; 16], Vec<u8>), String> {
    let mut r = WireReader::new(hab);
    let mut header_raw: Option<&[u8]> = None;
    let mut body = Vec::new();
    while let Some((f, v)) = r.next_field()? {
        match (f, v) {
            (1, WireValue::Bytes(b)) => header_raw = Some(b),
            (2, WireValue::Bytes(b)) => body = b.to_vec(),
            _ => {}
        }
    }
    let h = header_raw.ok_or("HeaderAndBody missing header")?;
    let mut hr = WireReader::new(h);
    let mut iv_vec = Vec::new();
    while let Some((f, v)) = hr.next_field()? {
        if let (5, WireValue::Bytes(b)) = (f, v) {
            iv_vec = b.to_vec();
        }
    }
    if iv_vec.len() != 16 {
        return Err(format!("SecureMessage IV length {} != 16", iv_vec.len()));
    }
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&iv_vec);
    Ok((iv, body))
}

// -----------------------------------------------------------------------------
// Nearby Connections OfflineFrame (`offline_wire_formats.proto`)
// -----------------------------------------------------------------------------

pub const V1_FRAME_CONNECTION_REQUEST: u64 = 1;
pub const V1_FRAME_CONNECTION_RESPONSE: u64 = 2;
pub const V1_FRAME_PAYLOAD_TRANSFER: u64 = 3;
pub const V1_FRAME_KEEP_ALIVE: u64 = 5;
pub const V1_FRAME_DISCONNECTION: u64 = 6;

pub const PAYLOAD_TYPE_BYTES: u64 = 1;
pub const PAYLOAD_TYPE_FILE: u64 = 2;

pub const CHUNK_FLAG_LAST: u64 = 1;

pub fn wrap_offline_v1(v1_type: u64, inner_field: u32, inner_bytes: &[u8]) -> Vec<u8> {
    let mut v1 = Vec::with_capacity(inner_bytes.len() + 16);
    put_varint(1, v1_type, &mut v1);
    if !inner_bytes.is_empty() {
        put_bytes(inner_field, inner_bytes, &mut v1);
    }
    let mut frame = Vec::with_capacity(v1.len() + 8);
    put_varint(1, 1, &mut frame); // Version::V1 = 1
    put_bytes(2, &v1, &mut frame);
    frame
}

pub fn encode_connection_request(
    endpoint_id: &str,
    endpoint_name: &str,
    endpoint_info: &[u8],
    nonce: i32,
) -> Vec<u8> {
    let mut req = Vec::with_capacity(endpoint_info.len() + 64);
    put_string(1, endpoint_id, &mut req);
    put_string(2, endpoint_name, &mut req);
    put_bytes(3, endpoint_info, &mut req);
    put_sint32_or_i32(4, nonce, &mut req);
    // mediums: WIFI_LAN = 5
    put_varint(7, 5, &mut req);
    put_varint(8, 5000, &mut req); // keep_alive_interval_millis
    put_varint(9, 30000, &mut req); // keep_alive_timeout_millis
    wrap_offline_v1(V1_FRAME_CONNECTION_REQUEST, 2, &req)
}

pub fn encode_connection_response(accept: bool) -> Vec<u8> {
    let mut resp = Vec::with_capacity(16);
    put_varint(1, if accept { 0 } else { 8004 }, &mut resp); // legacy status (0 = OK)
    put_varint(2, if accept { 1 } else { 2 }, &mut resp); // ResponseStatus: ACCEPT=1, REJECT=2
    wrap_offline_v1(V1_FRAME_CONNECTION_RESPONSE, 3, &resp)
}

pub fn encode_keep_alive(ack: bool) -> Vec<u8> {
    let mut ka = Vec::new();
    put_varint(1, if ack { 1 } else { 0 }, &mut ka);
    wrap_offline_v1(V1_FRAME_KEEP_ALIVE, 6, &ka)
}

pub fn encode_disconnection() -> Vec<u8> {
    let disc = Vec::new();
    wrap_offline_v1(V1_FRAME_DISCONNECTION, 7, &disc)
}

pub fn encode_payload_transfer_chunk(
    payload_id: i64,
    payload_type: u64,
    total_size: i64,
    offset: i64,
    flags: u64,
    body: &[u8],
) -> Vec<u8> {
    let mut header = Vec::with_capacity(32);
    put_i64(1, payload_id, &mut header);
    put_varint(2, payload_type, &mut header);
    put_i64(3, total_size, &mut header);

    let mut chunk = Vec::with_capacity(body.len() + 24);
    put_varint(1, flags, &mut chunk);
    put_i64(2, offset, &mut chunk);
    if !body.is_empty() {
        put_bytes(3, body, &mut chunk);
    }

    let mut pt = Vec::with_capacity(header.len() + chunk.len() + 16);
    put_varint(1, 1, &mut pt); // PacketType::DATA = 1
    put_bytes(2, &header, &mut pt);
    put_bytes(3, &chunk, &mut pt);
    wrap_offline_v1(V1_FRAME_PAYLOAD_TRANSFER, 4, &pt)
}

#[derive(Debug, Clone)]
pub enum DecodedOfflineFrame {
    ConnectionRequest {
        endpoint_id: String,
        endpoint_name: String,
        endpoint_info: Vec<u8>,
    },
    ConnectionResponse {
        accepted: bool,
    },
    PayloadChunk {
        payload_id: i64,
        payload_type: u64,
        total_size: i64,
        offset: i64,
        is_last: bool,
        body: Vec<u8>,
    },
    PayloadControlCancel {
        payload_id: i64,
    },
    KeepAlive {
        ack: bool,
    },
    Disconnection,
    Other(u64),
}

pub fn decode_offline_frame(raw: &[u8]) -> Result<DecodedOfflineFrame, String> {
    let mut r = WireReader::new(raw);
    let mut v1_raw: Option<&[u8]> = None;
    while let Some((f, v)) = r.next_field()? {
        if let (2, WireValue::Bytes(b)) = (f, v) {
            v1_raw = Some(b);
        }
    }
    let v1 = v1_raw.ok_or("OfflineFrame missing v1 payload")?;
    let mut vr = WireReader::new(v1);
    let mut v1_type = 0u64;
    let mut conn_req: Option<&[u8]> = None;
    let mut conn_resp: Option<&[u8]> = None;
    let mut payload_tr: Option<&[u8]> = None;
    let mut keep_alive: Option<&[u8]> = None;
    while let Some((f, v)) = vr.next_field()? {
        match (f, v) {
            (1, WireValue::Varint(t)) => v1_type = t,
            (2, WireValue::Bytes(b)) => conn_req = Some(b),
            (3, WireValue::Bytes(b)) => conn_resp = Some(b),
            (4, WireValue::Bytes(b)) => payload_tr = Some(b),
            (6, WireValue::Bytes(b)) => keep_alive = Some(b),
            _ => {}
        }
    }
    match v1_type {
        V1_FRAME_CONNECTION_REQUEST => {
            let mut endpoint_id = String::new();
            let mut endpoint_name = String::new();
            let mut endpoint_info = Vec::new();
            if let Some(req) = conn_req {
                let mut rr = WireReader::new(req);
                while let Some((f, v)) = rr.next_field()? {
                    match (f, v) {
                        (1, WireValue::Bytes(b)) => {
                            endpoint_id = String::from_utf8_lossy(b).into_owned();
                        }
                        (2, WireValue::Bytes(b)) => {
                            endpoint_name = String::from_utf8_lossy(b).into_owned();
                        }
                        (3, WireValue::Bytes(b)) => endpoint_info = b.to_vec(),
                        _ => {}
                    }
                }
            }
            Ok(DecodedOfflineFrame::ConnectionRequest {
                endpoint_id,
                endpoint_name,
                endpoint_info,
            })
        }
        V1_FRAME_CONNECTION_RESPONSE => {
            let mut legacy_status = 0u64;
            let mut response_enum = 0u64;
            if let Some(resp) = conn_resp {
                let mut rr = WireReader::new(resp);
                while let Some((f, v)) = rr.next_field()? {
                    match (f, v) {
                        (1, WireValue::Varint(s)) => legacy_status = s,
                        (2, WireValue::Varint(r_enum)) => response_enum = r_enum,
                        _ => {}
                    }
                }
            }
            let accepted = if response_enum != 0 {
                response_enum == 1
            } else {
                legacy_status == 0
            };
            Ok(DecodedOfflineFrame::ConnectionResponse { accepted })
        }
        V1_FRAME_PAYLOAD_TRANSFER => {
            let pt = payload_tr.ok_or("PayloadTransferFrame missing body")?;
            let mut pr = WireReader::new(pt);
            let mut packet_type = 0u64;
            let mut hdr_raw: Option<&[u8]> = None;
            let mut chunk_raw: Option<&[u8]> = None;
            let mut ctrl_raw: Option<&[u8]> = None;
            while let Some((f, v)) = pr.next_field()? {
                match (f, v) {
                    (1, WireValue::Varint(t)) => packet_type = t,
                    (2, WireValue::Bytes(b)) => hdr_raw = Some(b),
                    (3, WireValue::Bytes(b)) => chunk_raw = Some(b),
                    (4, WireValue::Bytes(b)) => ctrl_raw = Some(b),
                    _ => {}
                }
            }
            let mut payload_id = 0i64;
            let mut payload_type = 0u64;
            let mut total_size = 0i64;
            if let Some(h) = hdr_raw {
                let mut hr = WireReader::new(h);
                while let Some((f, v)) = hr.next_field()? {
                    match (f, v) {
                        (1, WireValue::Varint(id)) => payload_id = id as i64,
                        (2, WireValue::Varint(pt)) => payload_type = pt,
                        (3, WireValue::Varint(sz)) => total_size = sz as i64,
                        _ => {}
                    }
                }
            }
            if packet_type == 2 {
                // CONTROL
                if let Some(c) = ctrl_raw {
                    let mut cr = WireReader::new(c);
                    while let Some((f, v)) = cr.next_field()? {
                        if let (1, WireValue::Varint(3)) = (f, v) {
                            return Ok(DecodedOfflineFrame::PayloadControlCancel { payload_id });
                        }
                    }
                }
                return Ok(DecodedOfflineFrame::Other(V1_FRAME_PAYLOAD_TRANSFER));
            }
            let mut flags = 0u64;
            let mut offset = 0i64;
            let mut body = Vec::new();
            if let Some(ch) = chunk_raw {
                let mut cr = WireReader::new(ch);
                while let Some((f, v)) = cr.next_field()? {
                    match (f, v) {
                        (1, WireValue::Varint(fl)) => flags = fl,
                        (2, WireValue::Varint(off)) => offset = off as i64,
                        (3, WireValue::Bytes(b)) => body = b.to_vec(),
                        _ => {}
                    }
                }
            }
            Ok(DecodedOfflineFrame::PayloadChunk {
                payload_id,
                payload_type,
                total_size,
                offset,
                is_last: (flags & CHUNK_FLAG_LAST) != 0,
                body,
            })
        }
        V1_FRAME_KEEP_ALIVE => {
            let mut ack = false;
            if let Some(ka) = keep_alive {
                let mut kr = WireReader::new(ka);
                while let Some((f, v)) = kr.next_field()? {
                    if let (1, WireValue::Varint(a)) = (f, v) {
                        ack = a != 0;
                    }
                }
            }
            Ok(DecodedOfflineFrame::KeepAlive { ack })
        }
        V1_FRAME_DISCONNECTION => Ok(DecodedOfflineFrame::Disconnection),
        other => Ok(DecodedOfflineFrame::Other(other)),
    }
}

// -----------------------------------------------------------------------------
// Quick Share Application Layer (`wire_format.proto`: SharingFrame v1)
// -----------------------------------------------------------------------------

pub const SHARING_V1_INTRODUCTION: u64 = 1;
pub const SHARING_V1_RESPONSE: u64 = 2;
pub const SHARING_V1_PAIRED_KEY_ENCRYPTION: u64 = 3;
pub const SHARING_V1_PAIRED_KEY_RESULT: u64 = 4;
pub const SHARING_V1_CANCEL: u64 = 6;

pub const SHARING_RESP_ACCEPT: u64 = 1;
pub const SHARING_RESP_REJECT: u64 = 2;
pub const SHARING_RESP_NOT_ENOUGH_SPACE: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickShareFileMeta {
    pub id: i64,
    pub payload_id: i64,
    pub name: String,
    pub size: u64,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickShareTextMeta {
    pub id: i64,
    pub payload_id: i64,
    pub title: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub enum DecodedSharingFrame {
    Introduction {
        files: Vec<QuickShareFileMeta>,
        texts: Vec<QuickShareTextMeta>,
    },
    Response {
        status: u64,
    },
    PairedKeyEncryption {
        qr_handshake_data: Option<Vec<u8>>,
    },
    PairedKeyResult {
        status: u64,
    },
    Cancel,
    Other(u64),
}

fn wrap_sharing_v1(frame_type: u64, field: u32, inner: &[u8]) -> Vec<u8> {
    let mut v1 = Vec::with_capacity(inner.len() + 16);
    put_varint(1, frame_type, &mut v1);
    if !inner.is_empty() {
        put_bytes(field, inner, &mut v1);
    }
    let mut frame = Vec::with_capacity(v1.len() + 8);
    put_varint(1, 1, &mut frame); // Version::V1 = 1
    put_bytes(2, &v1, &mut frame);
    frame
}

pub fn encode_sharing_paired_key_encryption(signed_data: &[u8], secret_id_hash: &[u8]) -> Vec<u8> {
    encode_sharing_paired_key_encryption_with_qr(signed_data, secret_id_hash, None)
}

pub fn encode_sharing_paired_key_encryption_with_qr(
    signed_data: &[u8],
    secret_id_hash: &[u8],
    qr_handshake_data: Option<&[u8]>,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(
        signed_data.len()
            + secret_id_hash.len()
            + qr_handshake_data.map_or(0, |q| q.len())
            + 16,
    );
    put_bytes(1, signed_data, &mut body);
    put_bytes(2, secret_id_hash, &mut body);
    if let Some(qr_sig) = qr_handshake_data {
        if !qr_sig.is_empty() {
            put_bytes(4, qr_sig, &mut body);
        }
    }
    wrap_sharing_v1(SHARING_V1_PAIRED_KEY_ENCRYPTION, 4, &body)
}

pub fn encode_sharing_paired_key_result(status: u64) -> Vec<u8> {
    let mut body = Vec::with_capacity(8);
    put_varint(1, status, &mut body); // 3 = UNABLE (standard for non-contact public discovery)
    wrap_sharing_v1(SHARING_V1_PAIRED_KEY_RESULT, 5, &body)
}

pub fn encode_sharing_introduction(files: &[QuickShareFileMeta]) -> Vec<u8> {
    let mut intro = Vec::with_capacity(files.len() * 64);
    for f in files {
        let mut fm = Vec::with_capacity(f.name.len() + f.mime_type.len() + 32);
        put_string(1, &f.name, &mut fm);
        put_varint(2, guess_file_type_enum(&f.name), &mut fm);
        put_i64(3, f.payload_id, &mut fm);
        put_i64(4, f.size as i64, &mut fm);
        put_string(5, &f.mime_type, &mut fm);
        put_i64(6, f.id, &mut fm);
        put_bytes(1, &fm, &mut intro);
    }
    wrap_sharing_v1(SHARING_V1_INTRODUCTION, 2, &intro)
}

pub fn encode_sharing_response(status: u64) -> Vec<u8> {
    let mut resp = Vec::with_capacity(8);
    put_varint(1, status, &mut resp);
    wrap_sharing_v1(SHARING_V1_RESPONSE, 3, &resp)
}

pub fn encode_sharing_cancel() -> Vec<u8> {
    wrap_sharing_v1(SHARING_V1_CANCEL, 7, &[])
}

pub fn decode_sharing_frame(raw: &[u8]) -> Result<DecodedSharingFrame, String> {
    let mut r = WireReader::new(raw);
    let mut v1_raw: Option<&[u8]> = None;
    while let Some((f, v)) = r.next_field()? {
        if let (2, WireValue::Bytes(b)) = (f, v) {
            v1_raw = Some(b);
        }
    }
    let v1 = v1_raw.ok_or("SharingFrame missing v1")?;
    let mut vr = WireReader::new(v1);
    let mut ftype = 0u64;
    let mut intro_raw: Option<&[u8]> = None;
    let mut resp_raw: Option<&[u8]> = None;
    let mut pke_raw: Option<&[u8]> = None;
    let mut pk_res_raw: Option<&[u8]> = None;
    while let Some((f, v)) = vr.next_field()? {
        match (f, v) {
            (1, WireValue::Varint(t)) => ftype = t,
            (2, WireValue::Bytes(b)) => intro_raw = Some(b),
            (3, WireValue::Bytes(b)) => resp_raw = Some(b),
            (4, WireValue::Bytes(b)) => pke_raw = Some(b),
            (5, WireValue::Bytes(b)) => pk_res_raw = Some(b),
            _ => {}
        }
    }
    match ftype {
        SHARING_V1_INTRODUCTION => {
            let mut files = Vec::new();
            let mut texts = Vec::new();
            if let Some(intro) = intro_raw {
                let mut ir = WireReader::new(intro);
                while let Some((f, v)) = ir.next_field()? {
                    match (f, v) {
                        (1, WireValue::Bytes(fm_raw)) => {
                            let mut fr = WireReader::new(fm_raw);
                            let mut meta = QuickShareFileMeta {
                                id: 0,
                                payload_id: 0,
                                name: String::new(),
                                size: 0,
                                mime_type: "application/octet-stream".to_owned(),
                            };
                            while let Some((ff, fv)) = fr.next_field()? {
                                match (ff, fv) {
                                    (1, WireValue::Bytes(s)) => {
                                        meta.name = String::from_utf8_lossy(s).into_owned();
                                    }
                                    (3, WireValue::Varint(pid)) => meta.payload_id = pid as i64,
                                    (4, WireValue::Varint(sz)) => meta.size = sz,
                                    (5, WireValue::Bytes(s)) => {
                                        meta.mime_type = String::from_utf8_lossy(s).into_owned();
                                    }
                                    (6, WireValue::Varint(id)) => meta.id = id as i64,
                                    _ => {}
                                }
                            }
                            if !meta.name.is_empty() {
                                files.push(meta);
                            }
                        }
                        (2, WireValue::Bytes(tm_raw)) => {
                            let mut tr = WireReader::new(tm_raw);
                            let mut tm = QuickShareTextMeta {
                                id: 0,
                                payload_id: 0,
                                title: String::new(),
                                size: 0,
                            };
                            while let Some((tf, tv)) = tr.next_field()? {
                                match (tf, tv) {
                                    (1, WireValue::Bytes(s)) => {
                                        tm.title = String::from_utf8_lossy(s).into_owned();
                                    }
                                    (3, WireValue::Varint(pid)) => tm.payload_id = pid as i64,
                                    (4, WireValue::Varint(sz)) => tm.size = sz,
                                    (5, WireValue::Varint(id)) => tm.id = id as i64,
                                    _ => {}
                                }
                            }
                            texts.push(tm);
                        }
                        _ => {}
                    }
                }
            }
            Ok(DecodedSharingFrame::Introduction { files, texts })
        }
        SHARING_V1_RESPONSE => {
            let mut status = 0u64;
            if let Some(rr_raw) = resp_raw {
                let mut rr = WireReader::new(rr_raw);
                while let Some((f, v)) = rr.next_field()? {
                    if let (1, WireValue::Varint(s)) = (f, v) {
                        status = s;
                    }
                }
            }
            Ok(DecodedSharingFrame::Response { status })
        }
        SHARING_V1_PAIRED_KEY_ENCRYPTION => {
            let mut qr_handshake_data = None;
            if let Some(pke) = pke_raw {
                let mut pr = WireReader::new(pke);
                while let Some((f, v)) = pr.next_field()? {
                    if let (4, WireValue::Bytes(b)) = (f, v) {
                        if !b.is_empty() {
                            qr_handshake_data = Some(b.to_vec());
                        }
                    }
                }
            }
            Ok(DecodedSharingFrame::PairedKeyEncryption { qr_handshake_data })
        }
        SHARING_V1_PAIRED_KEY_RESULT => {
            let mut status = 0u64;
            if let Some(pk) = pk_res_raw {
                let mut pr = WireReader::new(pk);
                while let Some((f, v)) = pr.next_field()? {
                    if let (1, WireValue::Varint(s)) = (f, v) {
                        status = s;
                    }
                }
            }
            Ok(DecodedSharingFrame::PairedKeyResult { status })
        }
        SHARING_V1_CANCEL => Ok(DecodedSharingFrame::Cancel),
        other => Ok(DecodedSharingFrame::Other(other)),
    }
}

fn guess_file_type_enum(name: &str) -> u64 {
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "bmp" => 1, // IMAGE
        "mp4" | "mkv" | "mov" | "webm" | "avi" => 2,                    // VIDEO
        "apk" => 3,                                                     // ANDROID_APP
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" => 4,            // AUDIO
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" => 5, // DOCUMENT
        _ => 0,                                                         // UNKNOWN
    }
}

pub fn guess_mime_type(name: &str) -> &'static str {
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_and_sharing_frames_roundtrip() {
        let req = encode_connection_request("ABCD", "MyPC", b"\x01\x02", 42);
        match decode_offline_frame(&req).unwrap() {
            DecodedOfflineFrame::ConnectionRequest {
                endpoint_id,
                endpoint_name,
                endpoint_info,
            } => {
                assert_eq!(endpoint_id, "ABCD");
                assert_eq!(endpoint_name, "MyPC");
                assert_eq!(endpoint_info, b"\x01\x02");
            }
            other => panic!("unexpected {other:?}"),
        }

        let files = vec![QuickShareFileMeta {
            id: 1,
            payload_id: 9001,
            name: "photo.jpg".to_owned(),
            size: 123456,
            mime_type: "image/jpeg".to_owned(),
        }];
        let intro = encode_sharing_introduction(&files);
        match decode_sharing_frame(&intro).unwrap() {
            DecodedSharingFrame::Introduction { files: parsed, .. } => {
                assert_eq!(parsed, files);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
