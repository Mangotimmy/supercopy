//! Transfer-rate sampling and status-strip formatting for the speed-display settings.
//!
//! FastCopy parity (`settings_page.md`, "Shows current speed in TransRate"):
//!
//! - `speed_display_mode`: `0` total throughput, `1` source read rate, `2` destination write
//!   rate, `3` source read + destination write.
//! - `speed_src_enabled` / `speed_dest_enabled` / `speed_both_enabled`: the corresponding readout
//!   can only be selected when its checkbox is on; a disabled readout falls back to the **total**
//!   throughput instead of showing a wrong/empty number.
//! - `decimal_speed_units`: `true` = decimal MB/s (10^6 B/s), `false` = binary MiB/s (2^20 B/s).
//!
//! The total rate comes from the engine's rolling throughput (`CopyProgress::current_speed_bps`,
//! which already honours "TransRate includes verify"). Source and destination rates are measured
//! from the process I/O counters (`GetProcessIoCounters`) so they are real per-direction numbers,
//! not a copy of the total. When those counters are unavailable the readout falls back to total.
//!
//! The readout is empty while the run is not moving (not started, paused, cancelled or finished),
//! so the status strip never freezes a stale speed.

use std::collections::VecDeque;

use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS,
};

/// Rolling window used to smooth a sampled byte counter (about one second).
pub const SPEED_WINDOW_MS: u64 = 1000;

/// Which readout the status strip should show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedDisplay {
    /// Combined transfer throughput.
    Total,
    /// Source read rate (process read I/O).
    Source,
    /// Destination write rate (process write I/O).
    Destination,
    /// Source read + destination write together.
    Both,
}

impl SpeedDisplay {
    /// Applies the Settings mode/checkbox combination (see the module docs for the fallbacks).
    ///
    /// Out-of-range modes (a stale/hand-edited settings file) resolve to the total readout instead
    /// of accidentally selecting "Src+Dest".
    pub fn resolve(
        mode: u32,
        src_enabled: bool,
        dest_enabled: bool,
        both_enabled: bool,
    ) -> SpeedDisplay {
        match mode {
            1 if src_enabled => SpeedDisplay::Source,
            2 if dest_enabled => SpeedDisplay::Destination,
            3 if both_enabled || (src_enabled && dest_enabled) => SpeedDisplay::Both,
            _ => SpeedDisplay::Total,
        }
    }

    /// The Settings combo index this readout belongs to.
    pub fn mode_index(self) -> u32 {
        match self {
            SpeedDisplay::Total => 0,
            SpeedDisplay::Source => 1,
            SpeedDisplay::Destination => 2,
            SpeedDisplay::Both => 3,
        }
    }
}

/// Convenience wrapper around [`SpeedDisplay::resolve`] (pure mode-selection helper).
pub fn resolve_speed_display(
    mode: u32,
    src_enabled: bool,
    dest_enabled: bool,
    both_enabled: bool,
) -> SpeedDisplay {
    SpeedDisplay::resolve(mode, src_enabled, dest_enabled, both_enabled)
}

/// One sampled rate snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpeedSample {
    /// Combined throughput in bytes/second.
    pub total_bps: f64,
    /// Source read throughput in bytes/second.
    pub source_bps: f64,
    /// Destination write throughput in bytes/second.
    pub destination_bps: f64,
    /// True when the source/destination counters were available for this sample.
    pub source_available: bool,
    /// True when the destination counter was available for this sample.
    pub destination_available: bool,
}

/// Rolling byte-counter meter: rate = (newest - oldest sample) / elapsed seconds.
#[derive(Debug, Clone)]
pub struct SpeedMeter {
    samples: VecDeque<(u64, u64)>,
    window_ms: u64,
    rate: f64,
}

impl Default for SpeedMeter {
    fn default() -> Self {
        Self::with_window(SPEED_WINDOW_MS)
    }
}

impl SpeedMeter {
    /// Meter with the default one-second window.
    pub fn new() -> Self {
        Self::default()
    }

    /// Meter with an explicit smoothing window.
    pub fn with_window(window_ms: u64) -> Self {
        Self {
            samples: VecDeque::new(),
            window_ms: window_ms.max(1),
            rate: 0.0,
        }
    }

    /// Drops every sample (used when a run starts/resumes or finishes).
    pub fn reset(&mut self) {
        self.samples.clear();
        self.rate = 0.0;
    }

    /// Adds a counter sample and returns the smoothed rate in bytes/second.
    pub fn sample(&mut self, now_ms: u64, value: u64) -> f64 {
        if let Some((last_ms, last_value)) = self.samples.back() {
            // Time cannot go backwards; a counter that went backwards means a new baseline.
            if now_ms < *last_ms {
                return self.rate;
            }
            if *last_value > value {
                self.samples.clear();
            }
        }
        if self.samples.back().map(|(ms, _)| *ms == now_ms).unwrap_or(false) {
            // Keep one sample per timestamp (the newest value wins).
            self.samples.pop_back();
        }
        self.samples.push_back((now_ms, value));
        while let Some((oldest_ms, _)) = self.samples.front() {
            if now_ms.saturating_sub(*oldest_ms) > self.window_ms {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        self.rate = match (self.samples.front(), self.samples.back()) {
            (Some((first_ms, first_value)), Some((last_ms, last_value))) if last_ms > first_ms => {
                let bytes = last_value.saturating_sub(*first_value) as f64;
                bytes * 1000.0 / last_ms.saturating_sub(*first_ms) as f64
            }
            _ => 0.0,
        };
        self.rate
    }

    /// Last computed rate in bytes/second.
    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// True when the meter has enough samples for a non-zero elapsed window.
    pub fn has_samples(&self) -> bool {
        self.samples.len() >= 2
    }
}

/// Samples the total (from the engine) plus the process read/write counters for one run.
#[derive(Debug, Clone, Default)]
pub struct SpeedSampler {
    total: SpeedMeter,
    source: SpeedMeter,
    destination: SpeedMeter,
    current: SpeedSample,
}

impl SpeedSampler {
    /// Fresh sampler (no samples; every readout empty).
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets all samples; the next status update shows nothing until new data arrives.
    pub fn reset(&mut self) {
        self.total.reset();
        self.source.reset();
        self.destination.reset();
        self.current = SpeedSample::default();
    }

    /// Samples one UI update.
    ///
    /// `completed_bytes` is the engine's completed payload, `engine_total_bps` its rolling
    /// throughput, and `io` the `(read, write)` process counters (`None` when unavailable).
    pub fn sample(
        &mut self,
        now_ms: u64,
        completed_bytes: u64,
        io: Option<(u64, u64)>,
        engine_total_bps: f64,
    ) -> SpeedSample {
        let sampled_total = self.total.sample(now_ms, completed_bytes);
        let total_bps = if engine_total_bps.is_finite() && engine_total_bps > 0.0 {
            engine_total_bps
        } else {
            sampled_total
        };
        self.current = match io {
            Some((read, write)) => SpeedSample {
                total_bps,
                source_bps: self.source.sample(now_ms, read),
                destination_bps: self.destination.sample(now_ms, write),
                source_available: true,
                destination_available: true,
            },
            None => SpeedSample {
                total_bps,
                source_bps: 0.0,
                destination_bps: 0.0,
                source_available: false,
                destination_available: false,
            },
        };
        self.current
    }

    /// Latest snapshot.
    pub fn current(&self) -> SpeedSample {
        self.current
    }
}

/// `(read, write)` transfer counters of this process, if Windows can provide them.
pub fn process_io_counters() -> Option<(u64, u64)> {
    let mut counters = IO_COUNTERS::default();
    // SAFETY: the current process pseudo-handle needs no cleanup and `counters` is a live
    // out-parameter.
    unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut counters).ok()? };
    Some((counters.ReadTransferCount, counters.WriteTransferCount))
}

/// Formats a bytes/second value using the configured unit convention.
///
/// Empty for zero/negative/NaN (the strip hides the field instead of printing "0 B/s").
pub fn format_speed_value(bytes_per_second: f64, decimal_units: bool) -> String {
    if !bytes_per_second.is_finite() || bytes_per_second <= 0.0 {
        return String::new();
    }
    if decimal_units {
        // Decimal notation: MB/s = 10^6 bytes per second.
        let mb = bytes_per_second / 1_000_000.0;
        if mb >= 1000.0 {
            return format!("{:.2} GB/s", mb / 1000.0);
        }
        if mb >= 1.0 {
            return format!("{mb:.1} MB/s");
        }
        return format!("{:.1} KB/s", bytes_per_second / 1000.0);
    }
    // Binary notation keeps the 1024-based value and labels it with the IEC unit.
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes_per_second >= GB {
        format!("{:.1} GiB/s", bytes_per_second / GB)
    } else if bytes_per_second >= MB {
        format!("{:.1} MiB/s", bytes_per_second / MB)
    } else if bytes_per_second >= KB {
        format!("{:.1} KiB/s", bytes_per_second / KB)
    } else {
        format!("{:.0} B/s", bytes_per_second)
    }
}

/// Builds the status-strip speed text for the selected readout.
///
/// `src_label`/`dest_label` are the localized short labels (e.g. `Src`/`Dest`). A disabled or
/// unavailable source/destination readout falls back to the total throughput, so the strip never
/// shows a wrong side's number.
pub fn format_speed_line(
    display: SpeedDisplay,
    sample: &SpeedSample,
    decimal_units: bool,
    src_label: &str,
    dest_label: &str,
) -> String {
    let total = || format_speed_value(sample.total_bps, decimal_units);
    let source = || format_speed_value(sample.source_bps, decimal_units);
    let destination = || format_speed_value(sample.destination_bps, decimal_units);
    match display {
        SpeedDisplay::Total => total(),
        SpeedDisplay::Source => {
            if sample.source_available {
                let value = source();
                if value.is_empty() {
                    String::new()
                } else {
                    format!("{src_label} {value}")
                }
            } else {
                total()
            }
        }
        SpeedDisplay::Destination => {
            if sample.destination_available {
                let value = destination();
                if value.is_empty() {
                    String::new()
                } else {
                    format!("{dest_label} {value}")
                }
            } else {
                total()
            }
        }
        SpeedDisplay::Both => {
            let src = if sample.source_available { source() } else { String::new() };
            let dst = if sample.destination_available { destination() } else { String::new() };
            match (src.is_empty(), dst.is_empty()) {
                (false, false) => format!("{src_label} {src} \u{00B7} {dest_label} {dst}"),
                (false, true) => format!("{src_label} {src}"),
                (true, false) => format!("{dest_label} {dst}"),
                (true, true) => total(),
            }
        }
    }
}

/// The exact text the status strip shows, or empty when nothing is moving.
///
/// Paused, cancelled and finished runs return an empty string: the surrounding state text already
/// says "Paused"/"Cancelled"/"Completed", and a frozen speed would be dishonest.
pub fn status_speed_text(
    running: bool,
    paused: bool,
    display: SpeedDisplay,
    sample: &SpeedSample,
    decimal_units: bool,
    src_label: &str,
    dest_label: &str,
) -> String {
    if !running || paused {
        return String::new();
    }
    format_speed_line(display, sample, decimal_units, src_label, dest_label)
}
