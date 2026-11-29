//! Thread-safe, dynamically reconfigurable Token-Bucket rate limiter shared across copy workers.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

/// Shared token-bucket rate limiter (`0` bytes/sec = unlimited).
///
/// Updating [`TokenBucketRateLimiter::set_limit_bps`] wakes any blocked worker immediately via
/// [`Condvar::notify_all`] so mid-transfer rate adjustments take effect without restarting jobs.
#[derive(Debug)]
pub struct TokenBucketRateLimiter {
    limit_bps: AtomicU64,
    state: Mutex<BucketState>,
    cv: Condvar,
}

impl TokenBucketRateLimiter {
    /// Creates a new token-bucket limiter with initial cap in bytes/sec (`0` = unlimited).
    pub fn new(limit_bps: u64) -> Self {
        let now = Instant::now();
        let initial_tokens = if limit_bps == 0 {
            0.0
        } else {
            Self::burst_cap(limit_bps)
        };
        Self {
            limit_bps: AtomicU64::new(limit_bps),
            state: Mutex::new(BucketState {
                tokens: initial_tokens,
                last_refill: now,
            }),
            cv: Condvar::new(),
        }
    }

    #[inline]
    fn burst_cap(limit_bps: u64) -> f64 {
        (limit_bps as f64 * 0.25).max(65_536.0)
    }

    /// Returns the active global cap in bytes/sec (`0` = unlimited).
    #[inline]
    pub fn limit_bps(&self) -> u64 {
        self.limit_bps.load(Ordering::Relaxed)
    }

    /// Updates the global speed cap live and wakes waiting workers immediately.
    pub fn set_limit_bps(&self, limit_bps: u64) {
        self.limit_bps.store(limit_bps, Ordering::SeqCst);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        guard.last_refill = now;
        if limit_bps == 0 {
            guard.tokens = 0.0;
        } else {
            let cap = Self::burst_cap(limit_bps);
            guard.tokens = guard.tokens.min(cap).max(cap * 0.25);
        }
        drop(guard);
        self.cv.notify_all();
    }

    /// Resets the bucket tokens and refill timestamp for a fresh transfer run.
    pub fn reset(&self) {
        let limit = self.limit_bps.load(Ordering::Relaxed);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.last_refill = Instant::now();
        guard.tokens = if limit == 0 {
            0.0
        } else {
            Self::burst_cap(limit)
        };
    }

    /// Consumes tokens for `bytes` transferred, pacing cleanly until `bytes` are permitted or
    /// `cancel` / unlimited cap triggers.
    pub fn acquire(&self, bytes: u64, cancel: &AtomicBool) {
        if bytes == 0 || self.limit_bps.load(Ordering::Relaxed) == 0 || cancel.load(Ordering::Relaxed)
        {
            return;
        }
        let mut remaining = bytes as f64;
        while remaining > 0.0 {
            let limit = self.limit_bps.load(Ordering::Relaxed);
            if limit == 0 || cancel.load(Ordering::Relaxed) {
                return;
            }
            let cap = Self::burst_cap(limit);
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(guard.last_refill).as_secs_f64();
            if elapsed > 0.0 {
                guard.tokens = (guard.tokens + elapsed * (limit as f64)).min(cap);
                guard.last_refill = now;
            }
            if guard.tokens >= 1.0 {
                let take = guard.tokens.min(remaining);
                guard.tokens -= take;
                remaining -= take;
                if remaining <= 0.0 {
                    return;
                }
            }
            let chunk_need = remaining.min((cap * 0.5).max(4096.0));
            let wait_secs = (chunk_need / (limit as f64)).clamp(0.002, 0.050);
            let _ = self
                .cv
                .wait_timeout(guard, Duration::from_secs_f64(wait_secs));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn unlimited_is_instant() {
        let limiter = TokenBucketRateLimiter::new(0);
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        limiter.acquire(100 * 1024 * 1024, &cancel);
        assert!(start.elapsed() < Duration::from_millis(20));
    }

    #[test]
    fn throttles_bytes_near_target_rate() {
        // 512 KiB/s -> burst = 128 KiB, acquiring 256 KiB should take ~250ms.
        let limiter = TokenBucketRateLimiter::new(512 * 1024);
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        limiter.acquire(256 * 1024, &cancel);
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(120),
            "expected throttling delay, got {:?}",
            elapsed
        );
    }

    #[test]
    fn live_cap_increase_wakes_immediately() {
        let limiter = Arc::new(TokenBucketRateLimiter::new(64 * 1024));
        let cancel = Arc::new(AtomicBool::new(false));
        // Drain initial burst.
        limiter.acquire(64 * 1024, &cancel);

        let l2 = Arc::clone(&limiter);
        let c2 = Arc::clone(&cancel);
        let start = Instant::now();
        let handle = std::thread::spawn(move || {
            l2.acquire(512 * 1024, &c2);
        });
        std::thread::sleep(Duration::from_millis(25));
        // Removing cap wakes worker promptly instead of sleeping seconds.
        limiter.set_limit_bps(0);
        handle.join().unwrap();
        assert!(start.elapsed() < Duration::from_millis(400));
    }

    #[test]
    fn cancel_exits_promptly() {
        let limiter = Arc::new(TokenBucketRateLimiter::new(16 * 1024));
        let cancel = Arc::new(AtomicBool::new(false));
        // Drain initial 64 KiB burst.
        limiter.acquire(64 * 1024, &cancel);

        let l2 = Arc::clone(&limiter);
        let c2 = Arc::clone(&cancel);
        let start = Instant::now();
        let handle = std::thread::spawn(move || {
            l2.acquire(1024 * 1024, &c2);
        });
        std::thread::sleep(Duration::from_millis(15));
        cancel.store(true, Ordering::SeqCst);
        handle.join().unwrap();
        assert!(start.elapsed() < Duration::from_millis(250));
    }
}
