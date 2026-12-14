//! Pure text-fitting math shared by the Direct2D renderer, native dialogs and unit tests.
//!
//! The UI has many fixed-width labels whose translated text is longer than the box (the shipped
//! screenshots showed the share code, peer names, tour body and empty-state buttons clipped or
//! "eaten"). The renderer measures real DirectWrite layouts; these helpers only contain the
//! geometry decisions, so they stay UI-free and testable.

/// Smallest font size (DIPs) the renderer will shrink a label to before falling back to ellipsis.
pub const MIN_FIT_FONT_PX: f32 = 9.0;

/// Scale in `(0, 1]` that makes `text_width` fit `rect_width`; `1.0` when it already fits.
///
/// Returns `0.0` for degenerate inputs so callers can fall back deliberately instead of dividing by
/// zero or producing an infinite scale.
pub fn fit_scale(text_width: f32, rect_width: f32) -> f32 {
    if !text_width.is_finite() || !rect_width.is_finite() || text_width <= 0.0 || rect_width <= 0.0 {
        return 0.0;
    }
    (rect_width / text_width).clamp(0.0, 1.0)
}

/// Font size (DIPs) needed so a label measured at `base_px` fits `rect_width`, clamped to
/// `[MIN_FIT_FONT_PX, base_px]`. Returns `0.0` for degenerate inputs.
pub fn fit_font_px(base_px: f32, text_width_at_base: f32, rect_width: f32) -> f32 {
    let scale = fit_scale(text_width_at_base, rect_width);
    if scale <= 0.0 {
        return 0.0;
    }
    (base_px * scale).clamp(MIN_FIT_FONT_PX.min(base_px), base_px)
}

/// Number of wrapped lines a single-line measurement needs at `rect_width` (at least 1).
pub fn wrapped_line_count(text_width: f32, rect_width: f32) -> usize {
    if !text_width.is_finite() || !rect_width.is_finite() || rect_width <= 0.0 {
        return 1;
    }
    ((text_width / rect_width).ceil() as usize).max(1)
}

/// Height needed for `lines` wrapped lines, including an optional gap between lines.
pub fn wrapped_height(lines: usize, line_height: f32, line_gap: f32) -> f32 {
    if lines == 0 || !line_height.is_finite() || line_height <= 0.0 {
        return 0.0;
    }
    let lines = lines as f32;
    let gap = if line_gap.is_finite() && line_gap > 0.0 {
        line_gap
    } else {
        0.0
    };
    lines * line_height + (lines - 1.0).max(0.0) * gap
}

/// Middle-ellipsis for URLs/hosts: keeps both the scheme/start and the distinctive tail.
///
/// Used by the QR caption so `https://quad-daughters-star.trycloudflare.com/` shows the host tail
/// instead of being clipped at the card edge.
pub fn ellipsize_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    // URLs: keep a short scheme prefix and a longer, distinctive host tail.
    let keep_left = (max_chars - 1) / 3;
    let keep_right = max_chars - 1 - keep_left;
    let mut out: String = chars[..keep_left].iter().collect();
    out.push('…');
    out.extend(chars[chars.len() - keep_right..].iter());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_scale_handles_exact_overflow_and_degenerate_inputs() {
        assert_eq!(fit_scale(100.0, 200.0), 1.0);
        assert_eq!(fit_scale(200.0, 100.0), 0.5);
        assert_eq!(fit_scale(0.0, 100.0), 0.0);
        assert_eq!(fit_scale(100.0, 0.0), 0.0);
        assert_eq!(fit_scale(f32::NAN, 100.0), 0.0);
    }

    #[test]
    fn fit_font_never_goes_below_the_minimum() {
        assert_eq!(fit_font_px(13.0, 100.0, 200.0), 13.0);
        assert_eq!(fit_font_px(13.0, 200.0, 100.0), 9.0);
        // A 1000 px label in a 50 px box would compute 0.65 px; clamp to the floor.
        assert_eq!(fit_font_px(13.0, 1000.0, 50.0), MIN_FIT_FONT_PX);
    }

    #[test]
    fn wrapped_lines_and_height_are_monotonic() {
        assert_eq!(wrapped_line_count(100.0, 200.0), 1);
        assert_eq!(wrapped_line_count(201.0, 200.0), 2);
        assert_eq!(wrapped_line_count(400.0, 200.0), 2);
        assert_eq!(wrapped_height(2, 18.0, 3.0), 39.0);
        assert_eq!(wrapped_height(0, 18.0, 3.0), 0.0);
    }

    #[test]
    fn middle_ellipsis_keeps_the_distinctive_tail() {
        let host = "https://quad-daughters-star-42.trycloudflare.com/";
        let short = ellipsize_middle(host, 28);
        assert!(short.starts_with("https:"));
        assert!(short.ends_with("trycloudflare.com/"));
        assert_eq!(short.chars().count(), 28);
        assert_eq!(ellipsize_middle("short", 28), "short");
        assert_eq!(ellipsize_middle("abcdefgh", 4), "abcdefgh");
    }
}
