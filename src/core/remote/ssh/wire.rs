//! SSH wire encoding (RFC 4251 §5): `byte`, `boolean`, `uint32`, `string` and `mpint`.
//!
//! Every parser here is a pure function over `&[u8]` with explicit bounds checks: this is the
//! first place hostile bytes from the network reach our code, and it must never panic.

/// Bounds-checked reader over a borrowed SSH payload.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos.min(self.data.len())..]
    }

    pub fn byte(&mut self) -> Result<u8, String> {
        if self.remaining() < 1 {
            return Err("SSH 封包截斷：缺少 byte (truncated packet: missing byte)".to_string());
        }
        let b = self.data[self.pos];
        self.pos += 1;
        Ok(b)
    }

    pub fn bool_(&mut self) -> Result<bool, String> {
        Ok(self.byte()? != 0)
    }

    pub fn u32(&mut self) -> Result<u32, String> {
        if self.remaining() < 4 {
            return Err("SSH 封包截斷：缺少 uint32 (truncated packet: missing uint32)".to_string());
        }
        let v = u32::from_be_bytes([
            self.data[self.pos],
            self.data[self.pos + 1],
            self.data[self.pos + 2],
            self.data[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }

    /// A 64-bit big-endian unsigned integer (SFTP v3 offsets/sizes).
    pub fn u64(&mut self) -> Result<u64, String> {
        if self.remaining() < 8 {
            return Err("SSH 封包截斷：缺少 uint64 (truncated packet: missing uint64)".to_string());
        }
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.data[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_be_bytes(bytes))
    }

    /// A length-prefixed byte string. The returned slice borrows the packet; callers that keep
    /// it beyond the packet must copy it.
    pub fn string(&mut self) -> Result<&'a [u8], String> {
        let len = self.u32()? as usize;
        if self.remaining() < len {
            return Err(format!(
                "SSH 封包截斷：字串長度 {} 超過剩餘 {} bytes (string length overruns packet)",
                len,
                self.remaining()
            ));
        }
        let s = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(s)
    }

    pub fn string_owned(&mut self) -> Result<Vec<u8>, String> {
        Ok(self.string()?.to_vec())
    }

    pub fn utf8(&mut self) -> Result<String, String> {
        let s = self.string()?;
        String::from_utf8(s.to_vec())
            .map_err(|_| "SSH 字串不是合法 UTF-8 (string is not valid UTF-8)".to_string())
    }

    /// `name-list`: comma-separated UTF-8 names, possibly empty.
    pub fn name_list(&mut self) -> Result<Vec<String>, String> {
        let s = self.utf8()?;
        if s.is_empty() {
            return Ok(Vec::new());
        }
        Ok(s.split(',').map(|n| n.to_string()).collect())
    }

    /// An `mpint` decoded to its unsigned big-endian magnitude (leading zero bytes stripped).
    /// Negative mpints are rejected: every value SSH uses here is non-negative.
    pub fn mpint(&mut self) -> Result<Vec<u8>, String> {
        let raw = self.string()?;
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        if raw[0] & 0x80 != 0 {
            return Err("不支援負數 mpint (negative mpint is not supported)".to_string());
        }
        let mut i = 0;
        while i < raw.len() && raw[i] == 0 {
            i += 1;
        }
        Ok(raw[i..].to_vec())
    }
}

pub fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub fn put_bool(out: &mut Vec<u8>, value: bool) {
    out.push(if value { 1 } else { 0 });
}

pub fn put_string(out: &mut Vec<u8>, value: &[u8]) {
    put_u32(out, value.len() as u32);
    out.extend_from_slice(value);
}

pub fn put_str(out: &mut Vec<u8>, value: &str) {
    put_string(out, value.as_bytes());
}

pub fn put_name_list(out: &mut Vec<u8>, names: &[&str]) {
    put_str(out, &names.join(","));
}

/// Encodes a non-negative big-endian magnitude as an `mpint` (RFC 4251 §5).
pub fn encode_mpint(magnitude: &[u8]) -> Vec<u8> {
    let mut i = 0;
    while i < magnitude.len() && magnitude[i] == 0 {
        i += 1;
    }
    let magnitude = &magnitude[i..];
    let mut body = Vec::with_capacity(magnitude.len() + 1);
    if let Some(first) = magnitude.first() {
        if first & 0x80 != 0 {
            body.push(0);
        }
    }
    body.extend_from_slice(magnitude);
    let mut out = Vec::with_capacity(body.len() + 4);
    put_string(&mut out, &body);
    out
}

pub fn put_mpint(out: &mut Vec<u8>, magnitude: &[u8]) {
    out.extend_from_slice(&encode_mpint(magnitude));
}

/// Encodes `value` as an SSH `string` containing a 32-bit big-endian uint32.
pub fn encode_u32_string(out: &mut Vec<u8>, value: u32) {
    put_string(out, &value.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_round_trip() {
        let mut buf = Vec::new();
        buf.push(0x2a);
        put_bool(&mut buf, true);
        put_u32(&mut buf, 0xDEAD_BEEF);
        put_str(&mut buf, "ssh-rsa");
        put_name_list(&mut buf, &["a", "b", "c"]);
        put_mpint(&mut buf, &[0x00, 0x80, 0x01]);

        let mut r = Reader::new(&buf);
        assert_eq!(r.byte().unwrap(), 0x2a);
        assert!(r.bool_().unwrap());
        assert_eq!(r.u32().unwrap(), 0xDEAD_BEEF);
        assert_eq!(r.utf8().unwrap(), "ssh-rsa");
        assert_eq!(r.name_list().unwrap(), vec!["a", "b", "c"]);
        assert_eq!(r.mpint().unwrap(), vec![0x80, 0x01]);
        assert!(r.is_empty());
    }

    #[test]
    fn empty_string_and_name_list_are_valid() {
        let mut buf = Vec::new();
        put_string(&mut buf, &[]);
        put_name_list(&mut buf, &[]);
        let mut r = Reader::new(&buf);
        assert!(r.string().unwrap().is_empty());
        assert!(r.name_list().unwrap().is_empty());
        assert!(r.is_empty());
    }

    #[test]
    fn mpint_strips_zeros_and_protects_the_sign_bit() {
        let mut v = Vec::new();
        put_mpint(&mut v, &[0, 0, 0]);
        assert_eq!(v, vec![0, 0, 0, 0]);

        // High bit set: a 0x00 pad is required so the value stays positive.
        let mut v = Vec::new();
        put_mpint(&mut v, &[0x80]);
        assert_eq!(v, vec![0, 0, 0, 2, 0, 0x80]);
        // Leading zeros are removed.
        let mut v = Vec::new();
        put_mpint(&mut v, &[0, 0, 0x7f]);
        assert_eq!(v, vec![0, 0, 0, 1, 0x7f]);
    }

    #[test]
    fn truncated_packets_are_rejected_without_panicking() {
        for data in [
            vec![],
            vec![0, 0, 0],
            vec![0, 0, 0, 4, b'a'],
            vec![0xff, 0xff, 0xff, 0xff],
        ] {
            let mut r = Reader::new(&data);
            let _ = r.u32();
            let mut r = Reader::new(&data);
            let _ = r.string();
            let mut r = Reader::new(&data);
            let _ = r.name_list();
        }
        let mut r = Reader::new(&[0, 0, 0, 1, 0x80]);
        assert!(r.mpint().is_err(), "negative mpint must be rejected");
    }

    #[test]
    fn invalid_utf8_name_list_is_rejected() {
        let mut buf = Vec::new();
        put_string(&mut buf, &[0xff, 0xfe]);
        let mut r = Reader::new(&buf);
        assert!(r.name_list().is_err());
    }
}
