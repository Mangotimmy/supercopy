//! Token-bucket rate limiting, per client IP and per email hash.
//!
//! Defaults follow the deployment blueprint: 10 requests/minute per IP and
//! 5 requests/hour per email on `/v1/activate` and `/v1/refresh`. Both buckets
//! are checked before either is consumed, so a request rejected by the email
//! bucket does not also burn the IP's allowance.

use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub ip_per_min: u32,
    pub email_per_hour: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            ip_per_min: 10,
            email_per_hour: 5,
        }
    }
}

struct Bucket {
    tokens: f64,
    updated: Instant,
}

struct Dimension {
    capacity: f64,
    window: Duration,
    buckets: HashMap<String, Bucket>,
}

impl Dimension {
    fn new(capacity: u32, window: Duration) -> Dimension {
        Dimension {
            capacity: capacity.max(1) as f64,
            window,
            buckets: HashMap::new(),
        }
    }

    fn rate_per_second(&self) -> f64 {
        self.capacity / self.window.as_secs_f64()
    }

    /// Refill without consuming. `Err(seconds)` is how long until one token is
    /// available again.
    fn peek(&mut self, key: &str, now: Instant) -> Result<(), u64> {
        let capacity = self.capacity;
        let rate = self.rate_per_second();
        let bucket = self.buckets.entry(key.to_string()).or_insert(Bucket {
            tokens: capacity,
            updated: now,
        });
        let elapsed = now.saturating_duration_since(bucket.updated).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * rate).min(capacity);
        bucket.updated = now;
        if bucket.tokens >= 1.0 {
            return Ok(());
        }
        let missing = 1.0 - bucket.tokens;
        let seconds = (missing / rate).ceil() as u64;
        Err(seconds.clamp(1, self.window.as_secs().max(1)))
    }

    fn consume(&mut self, key: &str, now: Instant) {
        if let Some(bucket) = self.buckets.get_mut(key) {
            bucket.tokens = (bucket.tokens - 1.0).max(0.0);
            bucket.updated = now;
        }
    }

    fn prune(&mut self, now: Instant) {
        let cutoff = self.window.saturating_mul(2);
        self.buckets
            .retain(|_, bucket| now.saturating_duration_since(bucket.updated) < cutoff);
    }
}

/// The limiter itself. Not internally synchronised: the app state wraps it in a
/// `Mutex`.
pub struct RateLimiter {
    ip: Dimension,
    email: Dimension,
    checks: u64,
}

impl RateLimiter {
    pub fn new(limits: Limits) -> RateLimiter {
        RateLimiter {
            ip: Dimension::new(limits.ip_per_min, Duration::from_secs(60)),
            email: Dimension::new(limits.email_per_hour, Duration::from_secs(3600)),
            checks: 0,
        }
    }

    /// `Ok(())` when the request may proceed; `Err(retry_after_seconds)` when
    /// either bucket is empty (both buckets are left untouched in that case).
    pub fn check(&mut self, ip: &str, email_hash: Option<&str>) -> Result<(), u64> {
        self.check_at(ip, email_hash, Instant::now())
    }

    /// Testable entry point with an explicit clock.
    pub fn check_at(
        &mut self,
        ip: &str,
        email_hash: Option<&str>,
        now: Instant,
    ) -> Result<(), u64> {
        self.checks = self.checks.wrapping_add(1);
        if self.checks & 511 == 0 {
            self.ip.prune(now);
            self.email.prune(now);
        }

        self.ip.peek(ip, now)?;
        if let Some(hash) = email_hash {
            self.email.peek(hash, now)?;
        }

        self.ip.consume(ip, now);
        if let Some(hash) = email_hash {
            self.email.consume(hash, now);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_bucket_refuses_after_the_limit() {
        let mut limiter = RateLimiter::new(Limits {
            ip_per_min: 2,
            email_per_hour: 100,
        });
        let now = Instant::now();
        assert!(limiter.check_at("1.2.3.4", None, now).is_ok());
        assert!(limiter.check_at("1.2.3.4", None, now).is_ok());
        let retry = limiter.check_at("1.2.3.4", None, now).unwrap_err();
        assert!((1..=60).contains(&retry), "retry_after was {}", retry);
        // Other IPs are unaffected.
        assert!(limiter.check_at("5.6.7.8", None, now).is_ok());
    }

    #[test]
    fn refill_after_the_window_allows_again() {
        let mut limiter = RateLimiter::new(Limits {
            ip_per_min: 1,
            email_per_hour: 100,
        });
        let now = Instant::now();
        assert!(limiter.check_at("1.2.3.4", None, now).is_ok());
        assert!(limiter.check_at("1.2.3.4", None, now).is_err());
        assert!(limiter
            .check_at("1.2.3.4", None, now + Duration::from_secs(61))
            .is_ok());
    }

    #[test]
    fn email_bucket_refuses_independently_of_ip() {
        let mut limiter = RateLimiter::new(Limits {
            ip_per_min: 100,
            email_per_hour: 1,
        });
        let now = Instant::now();
        assert!(limiter.check_at("1.1.1.1", Some("hash-a"), now).is_ok());
        assert!(limiter.check_at("2.2.2.2", Some("hash-a"), now).is_err());
        assert!(limiter.check_at("2.2.2.2", Some("hash-b"), now).is_ok());
    }

    #[test]
    fn a_refused_email_does_not_consume_an_ip_token() {
        let mut limiter = RateLimiter::new(Limits {
            ip_per_min: 3,
            email_per_hour: 1,
        });
        let now = Instant::now();
        assert!(limiter.check_at("1.1.1.1", Some("h"), now).is_ok());
        assert!(limiter.check_at("1.1.1.1", Some("h"), now).is_err());
        // The IP keeps both tokens: the email refusal happened before any
        // bucket was consumed.
        assert!(limiter.check_at("1.1.1.1", Some("other"), now).is_ok());
        assert!(limiter.check_at("1.1.1.1", Some("other-2"), now).is_ok());
    }
}
