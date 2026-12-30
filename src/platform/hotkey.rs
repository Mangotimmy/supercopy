//! Global system-wide summon hotkey (`RegisterHotKey` / `UnregisterHotKey`) helper.
//!
//! Uses standard Win32 `user32.dll` APIs available on Windows 7 SP1 through Windows 11.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

/// Win32 hotkey registration ID for summoning/hiding the SuperCopy main window.
pub const HOTKEY_SUMMON_ID: i32 = 0x5343;

/// Default global summon hotkey chord.
pub const DEFAULT_GLOBAL_HOTKEY: &str = "Ctrl+Alt+S";

/// Parsed Win32 modifier mask + virtual key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyChord {
    pub modifiers: u32,
    pub vk: u32,
}

/// Parses a human-readable chord like `"Ctrl+Alt+S"` or `"Ctrl+Shift+F12"`.
///
/// Requires at least one modifier key (`Ctrl`, `Alt`, `Shift`, or `Win`) so normal typing
/// keys can never be hijacked globally.
pub fn parse_hotkey_chord(text: &str) -> Result<HotkeyChord, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Hotkey cannot be empty.".to_owned());
    }
    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        let upper = part.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" => modifiers |= MOD_CONTROL.0,
            "ALT" => modifiers |= MOD_ALT.0,
            "SHIFT" => modifiers |= MOD_SHIFT.0,
            "WIN" | "SUPER" | "META" => modifiers |= MOD_WIN.0,
            _ => {
                if vk.is_some() {
                    return Err(format!("Multiple non-modifier keys in hotkey '{trimmed}'."));
                }
                vk = Some(parse_vk(&upper).ok_or_else(|| {
                    format!("Unsupported key '{part}' in hotkey '{trimmed}'.")
                })?);
            }
        }
    }

    let Some(vk) = vk else {
        return Err(format!("Hotkey '{trimmed}' must include a main key (e.g. S, F9)."));
    };
    if modifiers == 0 {
        return Err(format!(
            "Global hotkey '{trimmed}' must include at least one modifier (Ctrl, Alt, Shift, or Win)."
        ));
    }

    Ok(HotkeyChord {
        modifiers: modifiers | MOD_NOREPEAT.0,
        vk,
    })
}

fn parse_vk(upper: &str) -> Option<u32> {
    let bytes = upper.as_bytes();
    if bytes.len() == 1 {
        let b = bytes[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b as u32);
        }
    }
    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some(0x70 + (n - 1));
            }
        }
    }
    match upper {
        "SPACE" => Some(0x20),
        "INSERT" | "INS" => Some(0x2D),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        _ => None,
    }
}

/// Formats a parsed chord back into canonical `"Ctrl+Alt+S"` display notation.
pub fn format_hotkey_chord(chord: HotkeyChord) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(5);
    if (chord.modifiers & MOD_CONTROL.0) != 0 {
        parts.push("Ctrl".to_owned());
    }
    if (chord.modifiers & MOD_ALT.0) != 0 {
        parts.push("Alt".to_owned());
    }
    if (chord.modifiers & MOD_SHIFT.0) != 0 {
        parts.push("Shift".to_owned());
    }
    if (chord.modifiers & MOD_WIN.0) != 0 {
        parts.push("Win".to_owned());
    }
    let key_name = match chord.vk {
        0x41..=0x5A | 0x30..=0x39 => ((chord.vk as u8) as char).to_string(),
        0x70..=0x7B => format!("F{}", chord.vk - 0x70 + 1),
        0x20 => "Space".to_owned(),
        0x2D => "Insert".to_owned(),
        0x24 => "Home".to_owned(),
        0x23 => "End".to_owned(),
        0x21 => "PageUp".to_owned(),
        0x22 => "PageDown".to_owned(),
        other => format!("0x{other:02X}"),
    };
    parts.push(key_name);
    parts.join("+")
}

/// Registers the global summon hotkey on `hwnd` (replacing any prior registration first).
pub fn register_summon_hotkey(hwnd: HWND, chord_text: &str) -> Result<HotkeyChord, String> {
    if hwnd.is_invalid() {
        return Err("Window handle is not ready for global hotkey registration.".to_owned());
    }
    let chord = parse_hotkey_chord(chord_text)?;
    unregister_summon_hotkey(hwnd);
    // SAFETY: `hwnd` is a valid live window owned by the calling UI thread.
    unsafe {
        RegisterHotKey(hwnd, HOTKEY_SUMMON_ID, HOT_KEY_MODIFIERS(chord.modifiers), chord.vk)
            .map_err(|e| {
                format!(
                    "Could not register global hotkey '{}' (it may already be in use by another app): {e}",
                    format_hotkey_chord(chord)
                )
            })?;
    }
    Ok(chord)
}

/// Unregisters SuperCopy's global summon hotkey if currently registered (safe to call repeatedly).
pub fn unregister_summon_hotkey(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    // SAFETY: `hwnd` is a live window; unregistering a non-registered id is a harmless no-op.
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_SUMMON_ID);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_standard_chords() {
        let c = parse_hotkey_chord("ctrl + alt + s").unwrap();
        assert_eq!(c.vk, b'S' as u32);
        assert_ne!(c.modifiers & MOD_CONTROL.0, 0);
        assert_ne!(c.modifiers & MOD_ALT.0, 0);
        assert_ne!(c.modifiers & MOD_NOREPEAT.0, 0);
        assert_eq!(format_hotkey_chord(c), "Ctrl+Alt+S");

        let f12 = parse_hotkey_chord("Ctrl+Shift+F12").unwrap();
        assert_eq!(f12.vk, 0x7B);
        assert_eq!(format_hotkey_chord(f12), "Ctrl+Shift+F12");
    }

    #[test]
    fn rejects_bare_keys_empty_and_invalid_chords() {
        assert!(parse_hotkey_chord("").is_err());
        assert!(parse_hotkey_chord("S").is_err());
        assert!(parse_hotkey_chord("Ctrl+Alt").is_err());
        assert!(parse_hotkey_chord("Ctrl+Alt+S+D").is_err());
        assert!(parse_hotkey_chord("Ctrl+NotAKey").is_err());
    }
}
