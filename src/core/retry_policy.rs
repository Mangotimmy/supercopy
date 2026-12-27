//! Transient I/O and network error classification + exponential-backoff retry policy.
//!
//! Strictly UI-free (`src/core/`). Distinguishes temporary/recoverable errors (file locked by
//! antivirus/indexer, SMB/network blip, socket timeout) from permanent failures (access denied,
//! disk full, invalid path) so the copy engine retries smartly without wasting time on hard errors.

/// Transient Win32 / Winsock error codes safe to retry with exponential backoff.
const TRANSIENT_WIN32_CODES: &[u32] = &[
    32,    // ERROR_SHARING_VIOLATION
    33,    // ERROR_LOCK_VIOLATION
    53,    // ERROR_BAD_NETPATH (brief SMB reconnect)
    55,    // ERROR_DEV_NOT_EXIST
    59,    // ERROR_UNEXP_NET_ERR
    64,    // ERROR_NETNAME_DELETED
    67,    // ERROR_BAD_NET_NAME (transient share drop)
    121,   // ERROR_SEM_TIMEOUT
    170,   // ERROR_BUSY
    1203,  // ERROR_NO_NET_OR_BAD_PATH
    1222,  // ERROR_NO_NETWORK
    1231,  // ERROR_NETWORK_UNREACHABLE
    1236,  // ERROR_CONNECTION_ABORTED
    1450,  // ERROR_NO_SYSTEM_RESOURCES
    10053, // WSAECONNABORTED
    10054, // WSAECONNRESET
    10060, // WSAETIMEDOUT
    10061, // WSAECONNREFUSED
];

/// Permanent Win32 error codes that should NEVER be auto-retried.
const PERMANENT_WIN32_CODES: &[u32] = &[
    2,   // ERROR_FILE_NOT_FOUND
    3,   // ERROR_PATH_NOT_FOUND
    5,   // ERROR_ACCESS_DENIED
    19,  // ERROR_WRITE_PROTECT
    39,  // ERROR_HANDLE_DISK_FULL
    87,  // ERROR_INVALID_PARAMETER
    112, // ERROR_DISK_FULL
    123, // ERROR_INVALID_NAME
    206, // ERROR_FILENAME_EXCED_RANGE
    1326, // ERROR_LOGON_FAILURE
];

/// Returns `true` when `win32_code` or `error_text` indicates a transient, retryable condition.
pub fn is_transient_error(win32_code: Option<u32>, error_text: &str) -> bool {
    if let Some(code) = win32_code {
        if PERMANENT_WIN32_CODES.contains(&code) {
            return false;
        }
        if TRANSIENT_WIN32_CODES.contains(&code) {
            return true;
        }
    }
    let lower = error_text.to_ascii_lowercase();
    if lower.contains("access is denied")
        || lower.contains("disk full")
        || lower.contains("not enough space")
        || lower.contains("wrong password")
        || lower.contains("logon failure")
        || lower.contains("invalid name")
    {
        return false;
    }
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection reset")
        || lower.contains("connection aborted")
        || lower.contains("broken pipe")
        || lower.contains("sharing violation")
        || lower.contains("being used by another process")
        || lower.contains("lock violation")
        || lower.contains("network name is no longer available")
        || lower.contains("unexpected network error")
        || lower.contains("temporarily unavailable")
}

/// Computes bounded exponential backoff in milliseconds (`base_ms * 2^attempt`, capped at 16s).
pub fn backoff_delay_ms(attempt_zero_based: u32, base_ms: u32) -> u32 {
    let base = base_ms.clamp(150, 5_000) as u64;
    let shift = attempt_zero_based.min(6);
    let delay = base.saturating_mul(1u64 << shift);
    delay.min(16_000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_transient_vs_permanent_errors() {
        assert!(is_transient_error(Some(32), "sharing violation"));
        assert!(is_transient_error(Some(64), ""));
        assert!(is_transient_error(Some(10054), "connection reset by peer"));
        assert!(is_transient_error(None, "Socket timed out waiting for server"));

        assert!(!is_transient_error(Some(5), "Access is denied"));
        assert!(!is_transient_error(Some(112), "There is not enough space on the disk"));
        assert!(!is_transient_error(Some(1326), "Logon failure"));
        assert!(!is_transient_error(None, "Wrong password"));
    }

    #[test]
    fn exponential_backoff_grows_and_caps() {
        assert_eq!(backoff_delay_ms(0, 500), 500);
        assert_eq!(backoff_delay_ms(1, 500), 1000);
        assert_eq!(backoff_delay_ms(2, 500), 2000);
        assert_eq!(backoff_delay_ms(3, 500), 4000);
        assert_eq!(backoff_delay_ms(10, 500), 16_000);
    }
}
