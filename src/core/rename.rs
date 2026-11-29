//! Custom file renaming and conflict formatting engine.
//!
//! Evaluates template tokens to generate custom file names:
//! - `{name}`: Original base filename (without extension)
//! - `{ext}`: Original extension (without dot)
//! - `{date}`: Current UTC date in `YYYY-MM-DD`
//! - `{time}`: Current UTC time in `HH-MM-SS`
//! - `{num}`: Collision / incremental counter starting at 1
//! - `{num:02}`: Zero-padded counter (e.g. 01, 02)
//! - `{num:03}`: Zero-padded counter (e.g. 001, 002)
//! - `{size}`: Human-readable file size string (e.g. `14MB`)
//! - `{source_dir}`: Name of the immediate parent source directory

use crate::core::path_utils::{
    combine_path, directory_exists, file_exists, get_file_extension, get_file_name,
    get_parent_directory, get_stem,
};

/// Formats a file name according to a template string and variable values.
pub fn format_rename_template(
    template: &str,
    source_path: &str,
    counter: u32,
    size_bytes: u64,
) -> String {
    let full_filename = get_file_name(source_path);
    let base_name = get_stem(&full_filename);
    let ext_with_dot = get_file_extension(&full_filename);
    let ext = ext_with_dot.strip_prefix('.').unwrap_or(&ext_with_dot);

    let parent_path = get_parent_directory(source_path);
    let source_dir = get_file_name(&parent_path);

    // Current local/UTC date and time
    let now = get_current_system_time();
    let date_str = format!("{:04}-{:02}-{:02}", now.year, now.month, now.day);
    let time_str = format!("{:02}-{:02}-{:02}", now.hour, now.minute, now.second);

    let size_str = format_bytes_brief(size_bytes);

    let num_str = counter.to_string();
    let num_02_str = format!("{:02}", counter);
    let num_03_str = format!("{:03}", counter);

    // Single-pass token substitution so literal `{...}` sequences inside filenames or parent
    // folder names are never re-expanded as template variables.
    let mut result = String::with_capacity(template.len() + full_filename.len());
    let mut saw_ext = false;
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        result.push_str(&rest[..open]);
        let after_open = &rest[open..];
        if let Some(close) = after_open.find('}') {
            let token = &after_open[..=close];
            match token {
                "{name}" => result.push_str(&base_name),
                "{date}" => result.push_str(&date_str),
                "{time}" => result.push_str(&time_str),
                "{source_dir}" => result.push_str(&source_dir),
                "{size}" => result.push_str(&size_str),
                "{num:03}" => result.push_str(&num_03_str),
                "{num:02}" => result.push_str(&num_02_str),
                "{num}" => result.push_str(&num_str),
                "{ext}" => {
                    result.push_str(ext);
                    saw_ext = true;
                }
                _ => result.push_str(token),
            }
            rest = &after_open[close + 1..];
        } else {
            result.push_str(after_open);
            rest = "";
            break;
        }
    }
    result.push_str(rest);

    if !saw_ext && !ext_with_dot.is_empty() {
        result.push_str(&ext_with_dot);
    }

    result
}

/// Generates a unique destination path by expanding the template and incrementing
/// `{num}` until an uncollided target path is found.
pub fn generate_unique_renamed_path(
    source_path: &str,
    destination_dir: &str,
    template: &str,
    size_bytes: u64,
) -> String {
    let has_counter = template.contains("{num}")
        || template.contains("{num:02}")
        || template.contains("{num:03}");
    let mut counter = 1u32;
    loop {
        let filename = format_rename_template(template, source_path, counter, size_bytes);
        let candidate = combine_path(destination_dir, &filename);
        if !file_exists(&candidate) && !directory_exists(&candidate) {
            return candidate;
        }
        if !has_counter {
            // Template contains no counter token: avoid spinning 99,999 times on the exact same
            // colliding path and instead disambiguate with a unique ` (N)` suffix.
            return crate::core::conflict::generate_renamed_path(&candidate);
        }
        if counter >= 99_999 {
            return crate::core::conflict::generate_renamed_path(&candidate);
        }
        counter += 1;
    }
}

struct SimpleDateTime {
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
}

fn get_current_system_time() -> SimpleDateTime {
    use windows::Win32::System::SystemInformation::GetLocalTime;

    unsafe {
        let st = GetLocalTime();
        SimpleDateTime {
            year: st.wYear,
            month: st.wMonth,
            day: st.wDay,
            hour: st.wHour,
            minute: st.wMinute,
            second: st.wSecond,
        }
    }
}

fn format_bytes_brief(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{}B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2}GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rename_template_counter_and_ext() {
        let src = r"C:\Photos\Sunset.jpg";
        let out = format_rename_template("{name} ({num})", src, 1, 1024 * 500);
        assert_eq!(out, "Sunset (1).jpg");

        let out2 = format_rename_template("{name}_{num:02}", src, 5, 1024 * 500);
        assert_eq!(out2, "Sunset_05.jpg");

        let out3 = format_rename_template("{name}_backup.{ext}", src, 1, 1024);
        assert_eq!(out3, "Sunset_backup.jpg");
    }

    #[test]
    fn test_rename_template_tokens() {
        let src = r"D:\Documents\Report.pdf";
        let out = format_rename_template("{name}_{date}", src, 1, 1024 * 1024 * 10);
        assert!(out.starts_with("Report_202"));
        assert!(out.ends_with(".pdf"));
    }
}
