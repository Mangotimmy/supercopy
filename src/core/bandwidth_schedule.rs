//! Time-of-day bandwidth schedule (Feature #2).
//!
//! Allows defining per-time-window and per-day-of-week throughput caps (e.g. 20 MB/s from
//! 09:00–18:00 on weekdays, unlimited overnight and on weekends). Zero external dependencies;
//! uses Win32 `GetLocalTime` for local wall-clock queries.

use std::fs;
use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// Bitmask of days of the week (Sunday = bit 0 .. Saturday = bit 6, matching `SYSTEMTIME::wDayOfWeek`).
pub const DAY_SUN: u8 = 1 << 0;
pub const DAY_MON: u8 = 1 << 1;
pub const DAY_TUE: u8 = 1 << 2;
pub const DAY_WED: u8 = 1 << 3;
pub const DAY_THU: u8 = 1 << 4;
pub const DAY_FRI: u8 = 1 << 5;
pub const DAY_SAT: u8 = 1 << 6;
pub const DAYS_WEEKDAYS: u8 = DAY_MON | DAY_TUE | DAY_WED | DAY_THU | DAY_FRI;
pub const DAYS_WEEKEND: u8 = DAY_SUN | DAY_SAT;
pub const DAYS_ALL: u8 = 0x7F;

/// A single time-of-day bandwidth cap rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BandwidthRule {
    /// Human-readable label (e.g. "Work hours").
    pub name: String,
    /// Start minute of the day (`0..=1439`, e.g. `09:00` = `540`).
    pub start_minute: u16,
    /// End minute of the day (`0..=1439`, exclusive). If `end_minute < start_minute`,
    /// the window wraps past midnight (e.g. `22:00..06:00`).
    pub end_minute: u16,
    /// Bitmask of active weekdays (`DAY_SUN`..`DAY_SAT`).
    pub days_mask: u8,
    /// Throughput cap in bytes per second (`0` = unlimited).
    pub limit_bytes_per_sec: u64,
    /// Whether this rule is active.
    pub enabled: bool,
}

impl BandwidthRule {
    /// Creates a new enabled rule using `HH:MM` start and end times.
    pub fn new(
        name: impl Into<String>,
        start_hour: u8,
        start_min: u8,
        end_hour: u8,
        end_min: u8,
        days_mask: u8,
        limit_bytes_per_sec: u64,
    ) -> Self {
        let start = ((start_hour as u16).min(23)) * 60 + ((start_min as u16).min(59));
        let end = ((end_hour as u16).min(23)) * 60 + ((end_min as u16).min(59));
        Self {
            name: name.into(),
            start_minute: start,
            end_minute: end,
            days_mask: days_mask & DAYS_ALL,
            limit_bytes_per_sec,
            enabled: true,
        }
    }

    /// Returns `true` if this rule applies at `(day_of_week: 0=Sun..=6=Sat, minute_of_day: 0..1440)`.
    pub fn matches(&self, day_of_week: u8, minute_of_day: u16) -> bool {
        if !self.enabled || day_of_week > 6 || minute_of_day >= 1440 {
            return false;
        }
        if self.start_minute == self.end_minute {
            // 24-hour window on the selected days.
            return (self.days_mask & (1u8 << day_of_week)) != 0;
        }
        if self.start_minute < self.end_minute {
            let day_ok = (self.days_mask & (1u8 << day_of_week)) != 0;
            day_ok && minute_of_day >= self.start_minute && minute_of_day < self.end_minute
        } else {
            // Overnight window: [start_minute..1440) on day D, or [0..end_minute) on day (D+1)%7.
            if minute_of_day >= self.start_minute {
                (self.days_mask & (1u8 << day_of_week)) != 0
            } else if minute_of_day < self.end_minute {
                let prev_day = (day_of_week + 6) % 7;
                (self.days_mask & (1u8 << prev_day)) != 0
            } else {
                false
            }
        }
    }
}

/// Ordered collection of time-of-day bandwidth rules with a fallback default cap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BandwidthSchedule {
    /// Fallback throughput limit when no rule matches (`0` = unlimited).
    pub default_limit_bytes_per_sec: u64,
    /// Rules evaluated in order; when multiple enabled rules match, the most restrictive
    /// non-zero limit wins (or `0` if every matching rule is unlimited).
    pub rules: Vec<BandwidthRule>,
}

impl BandwidthSchedule {
    /// Creates an empty schedule with the given default cap (`0` = unlimited).
    pub fn new(default_limit_bytes_per_sec: u64) -> Self {
        Self {
            default_limit_bytes_per_sec,
            rules: Vec::new(),
        }
    }

    /// Adds a rule to the schedule.
    pub fn add_rule(&mut self, rule: BandwidthRule) {
        self.rules.push(rule);
    }

    /// Evaluates the effective bandwidth cap (bytes/sec, `0` = unlimited) at the given local time.
    pub fn effective_limit_at(&self, day_of_week: u8, minute_of_day: u16) -> u64 {
        let mut matched_any = false;
        let mut min_nonzero: Option<u64> = None;
        for rule in &self.rules {
            if rule.matches(day_of_week, minute_of_day) {
                matched_any = true;
                if rule.limit_bytes_per_sec > 0 {
                    min_nonzero = Some(match min_nonzero {
                        Some(cur) => cur.min(rule.limit_bytes_per_sec),
                        None => rule.limit_bytes_per_sec,
                    });
                }
            }
        }
        if matched_any {
            min_nonzero.unwrap_or(0)
        } else {
            self.default_limit_bytes_per_sec
        }
    }

    /// Evaluates the effective bandwidth cap at the current local wall-clock time.
    pub fn effective_limit_now(&self) -> u64 {
        // SAFETY: `GetLocalTime` is a pure Win32 query with no preconditions.
        let st: SYSTEMTIME = unsafe { GetLocalTime() };
        let dow = (st.wDayOfWeek as u8).min(6);
        let minute = (st.wHour as u16) * 60 + (st.wMinute as u16);
        self.effective_limit_at(dow, minute)
    }

    /// Computes how long a worker should sleep after transferring `chunk_bytes` in `elapsed`
    /// to stay within `limit_bytes_per_sec`. Returns `Duration::ZERO` if unlimited or already slow.
    pub fn throttle_delay(
        chunk_bytes: u64,
        elapsed: Duration,
        limit_bytes_per_sec: u64,
    ) -> Duration {
        if limit_bytes_per_sec == 0 || chunk_bytes == 0 {
            return Duration::ZERO;
        }
        let target_nanos = (chunk_bytes as u128)
            .saturating_mul(1_000_000_000u128)
            / (limit_bytes_per_sec as u128);
        let elapsed_nanos = elapsed.as_nanos();
        if target_nanos > elapsed_nanos {
            let diff = (target_nanos - elapsed_nanos).min(u64::MAX as u128) as u64;
            Duration::from_nanos(diff)
        } else {
            Duration::ZERO
        }
    }

    /// Serializes the schedule into a compact line-oriented text format.
    pub fn to_text(&self) -> String {
        let mut out = format!("default={}\n", self.default_limit_bytes_per_sec);
        for r in &self.rules {
            let safe_name = r.name.replace(['\t', '\r', '\n'], " ");
            out.push_str(&format!(
                "rule\t{}\t{}\t{}\t{}\t{}\t{}\n",
                safe_name,
                r.start_minute,
                r.end_minute,
                r.days_mask,
                r.limit_bytes_per_sec,
                if r.enabled { 1 } else { 0 }
            ));
        }
        out
    }

    /// Parses a schedule from [`Self::to_text`].
    pub fn from_text(text: &str) -> Self {
        let mut sched = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("default=") {
                if let Ok(v) = rest.parse::<u64>() {
                    sched.default_limit_bytes_per_sec = v;
                }
            } else if let Some(rest) = line.strip_prefix("rule\t") {
                let parts: Vec<&str> = rest.split('\t').collect();
                if parts.len() >= 6 {
                    if let (Ok(start), Ok(end), Ok(mask), Ok(limit), Ok(en)) = (
                        parts[1].parse::<u16>(),
                        parts[2].parse::<u16>(),
                        parts[3].parse::<u8>(),
                        parts[4].parse::<u64>(),
                        parts[5].parse::<u8>(),
                    ) {
                        sched.rules.push(BandwidthRule {
                            name: parts[0].to_string(),
                            start_minute: start.min(1439),
                            end_minute: end.min(1439),
                            days_mask: mask & DAYS_ALL,
                            limit_bytes_per_sec: limit,
                            enabled: en != 0,
                        });
                    }
                }
            }
        }
        sched
    }

    /// Saves the schedule to a file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        fs::write(path, self.to_text()).map_err(|e| format!("failed to write schedule: {e}"))
    }

    /// Loads the schedule from a file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("failed to read schedule: {e}"))?;
        Ok(Self::from_text(&text))
    }
}
