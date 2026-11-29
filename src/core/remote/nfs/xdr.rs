//! XDR (RFC 4506) primitives used by ONC RPC v2 and the NFSv3 / MOUNTv3 protocols.
//!
//! Everything is big-endian and 4-byte aligned. The reader is deliberately strict: a hostile
//! length can never grow a buffer beyond [`MAX_XDR_LEN`], and every accessor checks the remaining
//! bytes before reading, so a truncated or malformed reply becomes an `Err` instead of a panic.

/// Hard cap for an XDR opaque/string length (NFS file names and handles are far smaller).
pub const MAX_XDR_LEN: usize = 8 * 1024 * 1024;

/// Length of `length` bytes rounded up to the next 4-byte XDR boundary.
pub fn padded_len(length: usize) -> usize {
    (length + 3) & !3
}

/// Appends a 32-bit unsigned integer.
pub fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// Appends a 64-bit unsigned integer.
pub fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// Appends an XDR boolean (0 or 1).
pub fn put_bool(out: &mut Vec<u8>, value: bool) {
    put_u32(out, u32::from(value));
}

/// Appends a variable-length opaque (`length || bytes || padding`).
pub fn put_opaque(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(out, bytes.len() as u32);
    put_fixed_opaque(out, bytes);
}

/// Appends fixed-length opaque data (`bytes || padding`, no length prefix).
pub fn put_fixed_opaque(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
    let padding = padded_len(bytes.len()) - bytes.len();
    out.extend(std::iter::repeat(0u8).take(padding));
}

/// Appends an XDR string (UTF-8 bytes inside a variable-length opaque).
pub fn put_string(out: &mut Vec<u8>, value: &str) {
    put_opaque(out, value.as_bytes());
}

/// A bounds-checked cursor over an XDR message.
pub struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    /// Starts reading at the first byte of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    /// Bytes consumed so far.
    pub fn position(&self) -> usize {
        self.position
    }

    /// Bytes still available.
    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    /// True when the message is fully consumed.
    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// Consumes exactly `length` bytes (no padding).
    pub fn take(&mut self, length: usize) -> Result<&'a [u8], String> {
        let end = self
            .position
            .checked_add(length)
            .ok_or_else(|| "XDR: length overflow".to_string())?;
        if end > self.bytes.len() {
            return Err(format!(
                "XDR: truncated message (wanted {} bytes at offset {}, only {} available)",
                length,
                self.position,
                self.remaining()
            ));
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
    }

    /// Consumes `length` bytes plus their XDR padding.
    pub fn skip(&mut self, length: usize) -> Result<(), String> {
        self.take(padded_len(length))?;
        Ok(())
    }

    /// Reads a 32-bit unsigned integer.
    pub fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Reads a 64-bit unsigned integer.
    pub fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.take(8)?;
        let mut value = [0u8; 8];
        value.copy_from_slice(bytes);
        Ok(u64::from_be_bytes(value))
    }

    /// Reads an XDR boolean. Values other than 0/1 are rejected as malformed.
    pub fn bool(&mut self) -> Result<bool, String> {
        match self.u32()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(format!("XDR: malformed boolean {}", other)),
        }
    }

    /// Reads a variable-length opaque and returns a borrowed slice of the payload.
    pub fn opaque(&mut self) -> Result<&'a [u8], String> {
        let length = self.u32()? as usize;
        if length > MAX_XDR_LEN {
            return Err(format!(
                "XDR: opaque length {} exceeds the {} byte limit",
                length, MAX_XDR_LEN
            ));
        }
        let padded = padded_len(length);
        let bytes = self.take(padded)?;
        Ok(&bytes[..length])
    }

    /// Reads a variable-length opaque and returns an owned copy.
    pub fn opaque_owned(&mut self) -> Result<Vec<u8>, String> {
        Ok(self.opaque()?.to_vec())
    }

    /// Reads fixed-length opaque data.
    pub fn fixed_opaque(&mut self, length: usize) -> Result<&'a [u8], String> {
        self.take(length)
    }

    /// Reads an XDR string, decoding invalid UTF-8 lossily (remote file names are not trusted).
    pub fn string(&mut self) -> Result<String, String> {
        let bytes = self.opaque()?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_round_trip() {
        let mut bytes = Vec::new();
        put_u32(&mut bytes, 0xdead_beef);
        put_u64(&mut bytes, 0x0123_4567_89ab_cdef);
        put_bool(&mut bytes, true);
        put_string(&mut bytes, "hello");
        assert_eq!(bytes.len() % 4, 0);

        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u32().unwrap(), 0xdead_beef);
        assert_eq!(reader.u64().unwrap(), 0x0123_4567_89ab_cdef);
        assert!(reader.bool().unwrap());
        assert_eq!(reader.string().unwrap(), "hello");
        assert!(reader.is_empty());
    }

    #[test]
    fn padding_and_truncation_are_checked() {
        assert_eq!(padded_len(0), 0);
        assert_eq!(padded_len(1), 4);
        assert_eq!(padded_len(4), 4);
        assert_eq!(padded_len(5), 8);

        let mut bytes = Vec::new();
        put_opaque(&mut bytes, b"abc");
        assert_eq!(bytes.len(), 8);
        for split in 0..bytes.len() {
            assert!(Reader::new(&bytes[..split]).u32().is_ok() || split < 4);
            let mut reader = Reader::new(&bytes[..split]);
            if split < 4 {
                assert!(reader.u32().is_err());
            } else {
                assert!(reader.opaque().is_err(), "split at {} must not read a full opaque", split);
            }
        }

        // A hostile length may not allocate: the declared length is bigger than the message.
        let hostile = [0x00, 0x00, 0x00, 0x08];
        assert!(Reader::new(&hostile).opaque().is_err());
        let huge = [0x7f, 0xff, 0xff, 0xff];
        assert!(Reader::new(&huge).opaque().is_err());
    }

    #[test]
    fn booleans_must_be_zero_or_one() {
        assert!(!Reader::new(&[0, 0, 0, 0]).bool().unwrap());
        assert!(Reader::new(&[0, 0, 0, 1]).bool().unwrap());
        assert!(Reader::new(&[0, 0, 0, 2]).bool().is_err());
    }
}
