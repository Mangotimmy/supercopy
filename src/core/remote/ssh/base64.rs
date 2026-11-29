//! Minimal, dependency-free base64 used by SSH key/known_hosts parsing and fingerprints.
//! Whitespace is ignored on decode; malformed input is rejected, never panicked on.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn encode_no_padding(data: &[u8]) -> String {
    encode(data).trim_end_matches('=').to_string()
}

fn value_of(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'a'..=b'z' => Some((byte - b'a') as u32 + 26),
        b'0'..=b'9' => Some((byte - b'0') as u32 + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn decode(input: &str) -> Result<Vec<u8>, String> {
    let mut bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let remainder = bytes.len() % 4;
    if remainder == 1 {
        return Err("base64 長度無效 (invalid base64 length)".to_string());
    }
    if remainder != 0 {
        // Accept unpadded base64 (known_hosts hashed hashes are written without '=').
        bytes.extend(std::iter::repeat(b'=').take(4 - remainder));
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        let mut valid = 0usize;
        for (index, byte) in chunk.iter().enumerate() {
            if *byte == b'=' {
                if index < 2 {
                    return Err("base64 填充位置無效 (invalid base64 padding)".to_string());
                }
                n <<= 6;
            } else {
                let Some(value) = value_of(*byte) else {
                    return Err(format!("base64 字元無效: 0x{:02X}", byte));
                };
                n = (n << 6) | value;
                valid += 1;
            }
        }
        if valid < 2 {
            return Err("base64 區塊無效 (invalid base64 block)".to_string());
        }
        let decoded = [
            ((n >> 16) & 0xff) as u8,
            ((n >> 8) & 0xff) as u8,
            (n & 0xff) as u8,
        ];
        let take = if chunk[2] == b'=' {
            1
        } else if chunk[3] == b'=' {
            2
        } else {
            3
        };
        out.extend_from_slice(&decoded[..take]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rfc_vectors() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"foob"), "Zm9vYg==");
        assert_eq!(encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(decode("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(decode("Zm9v\nYmFy").unwrap(), b"foobar");
        assert_eq!(decode("Zg==").unwrap(), b"f");
        assert_eq!(encode_no_padding(b"f"), "Zg");
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(decode("Z").is_err());
        assert!(decode("Z===").is_err());
        assert!(decode("!!!!").is_err());
        assert!(decode("Zg==").is_ok());
        assert!(decode("Zg=").is_ok(), "unpadded input is tolerated");
        assert!(decode("Zg==Zg==").is_ok(), "multiple blocks are valid");
    }
}
