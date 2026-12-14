//! Fluent modal remote folder picker for deep directory selection in Job Manager & Scheduler.
//!
//! Connects to a saved [`FtpSite`] (FTP/FTPS/SFTP/WebDAV/NFS/UNC) via
//! [`crate::core::remote::browse::list_remote_with_resolved_path`] and lets the user
//! navigate nested directories (`..` parent + child folders) or type a deep path directly,
//! returning the full transfer URL for the chosen directory.

use crate::core::remote::browse::{
    build_transfer_url, join_remote_path, list_remote_with_resolved_path,
    normalize_remote_path_for_host, parent_remote_path, pro_required_reason,
};
use crate::core::remote::credentials::FtpSite;
use crate::ui::fluent_dialog::{show_fluent_form, FluentField, FluentFormSpec};
use crate::ui::i18n::tf;
use windows::Win32::Foundation::HWND;

/// Opens a Fluent modal to browse deep directories on `site`.
///
/// Returns `Some(url)` when the user clicks "Select This Folder", or `None` if cancelled.
pub fn pick_remote_folder_modal(
    owner: HWND,
    site: &FtpSite,
    initial_path: Option<&str>,
    is_dark: bool,
    dpi: u32,
) -> Option<String> {
    if let Some(reason_key) = pro_required_reason(site, crate::platform::license::is_pro_active()) {
        let _ = crate::ui::fluent_dialog::show_fluent_message(
            owner,
            &crate::ui::fluent_dialog::FluentDialogSpec::new(tf("remote.picker.title"), tf(reason_key))
                .button(tf("modal.cancel"), true),
            is_dark,
            dpi,
        );
        return None;
    }

    let is_unc = site.protocol.eq_ignore_ascii_case("unc");
    let mut current_path = match initial_path {
        Some(p) if !p.trim().is_empty() => p.trim().to_string(),
        _ if !site.remote_path.trim().is_empty() => site.remote_path.trim().to_string(),
        _ if is_unc => format!("\\\\{}", site.host),
        _ => "/".to_string(),
    };
    if !is_unc {
        current_path = normalize_remote_path_for_host(&current_path, &site.host);
    }

    loop {
        let mut list_items: Vec<String> = Vec::new();
        let mut target_paths: Vec<Option<String>> = Vec::new();
        let mut error_note: Option<String> = None;

        match list_remote_with_resolved_path(site, &current_path, 500, None) {
            Ok((resolved, entries, _truncated)) => {
                if !resolved.is_empty() {
                    current_path = resolved;
                }
                if is_unc {
                    if let Some(parent) = unc_parent_path(&current_path) {
                        list_items.push(tf("remote.picker.parent").to_string());
                        target_paths.push(Some(parent));
                    }
                } else if let Some(parent) = parent_remote_path(&current_path) {
                    list_items.push(tf("remote.picker.parent").to_string());
                    target_paths.push(Some(parent));
                }

                let mut dir_count = 0usize;
                for entry in entries.into_iter().filter(|e| e.is_dir) {
                    dir_count += 1;
                    let next_path = if is_unc {
                        entry.path.clone()
                    } else {
                        join_remote_path(&current_path, &entry.name)
                    };
                    list_items.push(format!("📁  {}", entry.name));
                    target_paths.push(Some(next_path));
                }
                if dir_count == 0 && list_items.is_empty() {
                    list_items.push(tf("remote.picker.empty").to_string());
                    target_paths.push(None);
                }
            }
            Err(err) => {
                error_note = Some(err);
                if is_unc {
                    if let Some(parent) = unc_parent_path(&current_path) {
                        list_items.push(tf("remote.picker.parent").to_string());
                        target_paths.push(Some(parent));
                    }
                } else if let Some(parent) = parent_remote_path(&current_path) {
                    list_items.push(tf("remote.picker.parent").to_string());
                    target_paths.push(Some(parent));
                }
                if list_items.is_empty() {
                    list_items.push(tf("remote.picker.empty").to_string());
                    target_paths.push(None);
                }
            }
        }

        let subtitle = if let Some(err) = &error_note {
            format!("{} ({}) — {}", site.name, site.host, err)
        } else {
            format!("{} ({}) — {}", site.name, site.host, tf("remote.picker.subtitle"))
        };

        let spec = FluentFormSpec::new(format!("{} — {}", tf("remote.picker.title"), site.name))
            .subtitle(subtitle)
            .width_dip(560)
            .field(FluentField::text("path", tf("ftp.remote_path"), &current_path))
            .field(FluentField::list(
                "folders",
                &current_path,
                list_items,
                Some(0),
                240,
            ))
            .button(tf("modal.cancel"), false)
            .button(tf("remote.picker.select"), false)
            .button(tf("browser.ctx.open"), true);

        let result = show_fluent_form(owner, &spec, is_dark, dpi)?;
        let typed_path = result.text("path").trim().to_string();

        match result.button_index {
            // 0: Cancel
            0 => return None,
            // 1: Select This Folder
            1 => {
                let final_path = if !typed_path.is_empty() {
                    if is_unc {
                        typed_path
                    } else {
                        normalize_remote_path_for_host(&typed_path, &site.host)
                    }
                } else {
                    current_path
                };
                return Some(build_transfer_url(site, &final_path));
            }
            // 2: Open Folder (primary — also triggered by double-clicking a list item)
            2 => {
                if !typed_path.is_empty() && typed_path != current_path {
                    current_path = if is_unc {
                        typed_path
                    } else {
                        normalize_remote_path_for_host(&typed_path, &site.host)
                    };
                    continue;
                }
                if let Some(idx) = result.index("folders") {
                    if let Some(Some(next)) = target_paths.get(idx) {
                        current_path = next.clone();
                        continue;
                    }
                }
                // Nothing navigable selected — stay on current directory.
            }
            _ => return None,
        }
    }
}

fn unc_parent_path(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let rest = trimmed.strip_prefix("\\\\")?;
    let mut parts: Vec<&str> = rest.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
    if parts.len() <= 2 {
        // Keep at least \\server\share as root for UNC browsing
        return None;
    }
    parts.pop();
    Some(format!("\\\\{}", parts.join("\\")))
}
