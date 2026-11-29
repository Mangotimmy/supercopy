//! Pure tests for the speed-display settings: unit formatting, readout mode selection and the
//! sampler that feeds the status strip (`speedDisplayMode`, the three `speed_*_enabled` toggles,
//! `decimalSpeedUnits`, and the pause/cancel/completion behaviour).

use supercopy::platform::speed::{
    format_speed_line, format_speed_value, resolve_speed_display, status_speed_text, SpeedDisplay,
    SpeedMeter, SpeedSample, SpeedSampler,
};

#[test]
fn speed_display_mode_and_toggles_resolve_to_the_documented_readout() {
    // Mode 0 is always the total throughput.
    assert_eq!(
        resolve_speed_display(0, true, true, true),
        SpeedDisplay::Total
    );
    assert_eq!(
        resolve_speed_display(0, false, false, false),
        SpeedDisplay::Total
    );

    // A readout can only be selected when its checkbox is enabled; otherwise total is used.
    assert_eq!(
        resolve_speed_display(1, true, false, false),
        SpeedDisplay::Source
    );
    assert_eq!(
        resolve_speed_display(1, false, false, false),
        SpeedDisplay::Total
    );
    assert_eq!(
        resolve_speed_display(2, false, true, false),
        SpeedDisplay::Destination
    );
    assert_eq!(
        resolve_speed_display(2, false, false, false),
        SpeedDisplay::Total
    );
    assert_eq!(
        resolve_speed_display(3, false, false, true),
        SpeedDisplay::Both
    );
    // Src+Dest also counts when both individual readouts are enabled.
    assert_eq!(
        resolve_speed_display(3, true, true, false),
        SpeedDisplay::Both
    );
    assert_eq!(
        resolve_speed_display(3, false, false, false),
        SpeedDisplay::Total
    );

    // Out-of-range modes clamp to the total readout.
    assert_eq!(
        resolve_speed_display(99, true, true, true),
        SpeedDisplay::Total
    );
    assert_eq!(SpeedDisplay::Source.mode_index(), 1);
    assert_eq!(SpeedDisplay::Both.mode_index(), 3);
}

#[test]
fn decimal_and_binary_unit_formatting() {
    // Decimal: 10^6 bytes per MB.
    assert_eq!(format_speed_value(12_300_000.0, true), "12.3 MB/s");
    assert_eq!(format_speed_value(1_000_000.0, true), "1.0 MB/s");
    assert_eq!(format_speed_value(2_000_000_000.0, true), "2.00 GB/s");
    assert_eq!(format_speed_value(500.0, true), "0.5 KB/s");

    // Binary: 2^20 bytes per MiB, labelled with the IEC units.
    assert_eq!(format_speed_value(12_300_000.0, false), "11.7 MiB/s");
    assert_eq!(format_speed_value(1_048_576.0, false), "1.0 MiB/s");
    assert_eq!(format_speed_value(1_000_000.0, false), "976.6 KiB/s");
    assert_eq!(format_speed_value(500.0, false), "500 B/s");
    assert_eq!(format_speed_value(4_294_967_296.0, false), "4.0 GiB/s");

    // No stale/zero readout: the strip hides the field instead of printing "0 B/s".
    assert_eq!(format_speed_value(0.0, true), "");
    assert_eq!(format_speed_value(-5.0, true), "");
    assert_eq!(format_speed_value(f64::NAN, true), "");
}

#[test]
fn the_meter_smooths_over_its_window_and_handles_resets() {
    let mut meter = SpeedMeter::with_window(1000);
    assert_eq!(meter.sample(0, 0), 0.0, "a single sample has no rate");
    assert_eq!(meter.sample(1000, 1_000_000), 1_000_000.0);
    assert_eq!(meter.rate(), 1_000_000.0);

    // Ticking with no growth reports zero instead of freezing the previous speed.
    assert_eq!(meter.sample(2000, 1_000_000), 0.0);

    // Only the samples inside the window count.
    let mut windowed = SpeedMeter::with_window(1000);
    windowed.sample(0, 0);
    windowed.sample(500, 500_000);
    windowed.sample(1000, 1_000_000);
    let rate = windowed.sample(1500, 1_500_000);
    assert!(
        (rate - 1_000_000.0).abs() < 1.0,
        "windowed rate should be ~1 MB/s, got {rate}"
    );

    // Time going backwards keeps the last rate (no division by a negative delta).
    let before = windowed.rate();
    assert_eq!(windowed.sample(1200, 1_500_000), before);

    // Reset (start/resume/finish) forgets everything.
    windowed.reset();
    assert_eq!(windowed.rate(), 0.0);
    assert!(!windowed.has_samples());

    // A counter that went backwards starts a new baseline instead of a huge spike.
    let mut reset_counter = SpeedMeter::with_window(1000);
    reset_counter.sample(0, 5_000_000);
    assert_eq!(reset_counter.sample(1000, 10), 0.0);
    assert_eq!(reset_counter.sample(2000, 1_010), 1_000.0);
}

#[test]
fn the_sampler_uses_engine_total_and_real_source_destination_counters() {
    let mut sampler = SpeedSampler::new();
    sampler.sample(0, 0, Some((0, 0)), 0.0);
    let sample = sampler.sample(1000, 1_000_000, Some((1_000_000, 900_000)), 1_200_000.0);
    assert_eq!(sample.total_bps, 1_200_000.0, "the engine total wins when present");
    assert_eq!(sample.source_bps, 1_000_000.0);
    assert_eq!(sample.destination_bps, 900_000.0);
    assert!(sample.source_available && sample.destination_available);
    assert_eq!(sampler.current(), sample);

    // Without the process counters the sides fall back to the total readout.
    let mut fallback = SpeedSampler::new();
    fallback.sample(0, 0, None, 0.0);
    let sample = fallback.sample(1000, 2_000_000, None, 0.0);
    assert_eq!(sample.total_bps, 2_000_000.0, "sampled total when the engine has none");
    assert!(!sample.source_available);
    assert!(!sample.destination_available);

    // Pausing/resuming/finishing clears the sample.
    fallback.reset();
    assert_eq!(fallback.current(), SpeedSample::default());
}

fn sample(total: f64, src: f64, dst: f64) -> SpeedSample {
    SpeedSample {
        total_bps: total,
        source_bps: src,
        destination_bps: dst,
        source_available: true,
        destination_available: true,
    }
}

#[test]
fn the_status_line_labels_the_selected_readout() {
    let sample = sample(12_300_000.0, 1_000_000.0, 900_000.0);
    assert_eq!(
        format_speed_line(SpeedDisplay::Total, &sample, true, "Src", "Dest"),
        "12.3 MB/s"
    );
    assert_eq!(
        format_speed_line(SpeedDisplay::Source, &sample, true, "Src", "Dest"),
        "Src 1.0 MB/s"
    );
    assert_eq!(
        format_speed_line(SpeedDisplay::Destination, &sample, true, "Src", "Dest"),
        "Dest 900.0 KB/s"
    );
    assert_eq!(
        format_speed_line(SpeedDisplay::Both, &sample, true, "Src", "Dest"),
        "Src 1.0 MB/s \u{00B7} Dest 900.0 KB/s"
    );

    // Unavailable sides fall back to the total throughput, never a wrong side's number.
    let no_io = SpeedSample {
        total_bps: 2_000_000.0,
        source_available: false,
        destination_available: false,
        ..SpeedSample::default()
    };
    assert_eq!(
        format_speed_line(SpeedDisplay::Source, &no_io, true, "Src", "Dest"),
        "2.0 MB/s"
    );
    assert_eq!(
        format_speed_line(SpeedDisplay::Both, &no_io, true, "Src", "Dest"),
        "2.0 MB/s"
    );

    // Zero rates produce an empty line (the strip hides it).
    let idle = SpeedSample::default();
    assert_eq!(
        format_speed_line(SpeedDisplay::Total, &idle, true, "Src", "Dest"),
        ""
    );
    assert_eq!(
        format_speed_line(SpeedDisplay::Source, &idle, true, "Src", "Dest"),
        ""
    );
}

#[test]
fn the_status_text_is_empty_when_not_moving_across_pause_cancel_completion() {
    let sample = sample(5_000_000.0, 5_000_000.0, 4_900_000.0);
    // Running: shown.
    assert!(!status_speed_text(true, false, SpeedDisplay::Total, &sample, true, "Src", "Dest").is_empty());
    // Paused: hidden (the state text already says Paused).
    assert!(status_speed_text(true, true, SpeedDisplay::Total, &sample, true, "Src", "Dest").is_empty());
    // Cancelled/completed (running false): hidden instead of a frozen speed.
    assert!(status_speed_text(false, false, SpeedDisplay::Total, &sample, true, "Src", "Dest").is_empty());
    // Still empty after the sampler is reset on completion.
    assert!(status_speed_text(
        false,
        false,
        SpeedDisplay::Both,
        &SpeedSample::default(),
        true,
        "Src",
        "Dest"
    )
    .is_empty());
}
