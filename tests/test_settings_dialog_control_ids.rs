//! Guard tests for the Settings dialog's native control ids and its `WM_COMMAND` routing.
//!
//! The Advanced page used to define the drive picker and the logging controls with the same ids
//! (`ID_DRIVE_LIST`/`ID_HISTORY_COUNT` = 1095, `ID_BTN_DRIVE_ADD_PARALLEL`/`ID_ERROR_LOG` = 1096,
//! `ID_BTN_DRIVE_ADD_GROUP`/`ID_LOG_ACL_ERRORS` = 1097, `ID_BTN_DRIVE_REFRESH`/`ID_LOG_ADS_ERRORS`
//! = 1098). Because `handle_command` checks the drive ids first, ticking "Write errors to error log"
//! also ran "add selection to parallel drives". The same latent collision existed for
//! `ID_SOUND_ON_ERROR`/`ID_SHELL_AUTO_CLOSE` (1100) and `ID_SOUND_ON_COMPLETE`/
//! `ID_SHELL_NO_CONFIRM_DEL` (1101) on the Behavior and Integration pages. The collision was found
//! by the gap-closure audit and is pinned here.
//!
//! These tests re-run the audit's duplicate scan against the source (private constants included)
//! and prove that every id routes to exactly one handler.

use std::collections::BTreeMap;
use std::path::PathBuf;

use supercopy::ui::settings_dialog::{command_target, CommandTarget};

/// Reads `src/ui/settings_dialog.rs` from the crate root (test binaries run from `target\...`).
fn dialog_source() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("ui")
        .join("settings_dialog.rs");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// Enumerates `const ID_<NAME>: i32 = <literal>;` declarations, like the audit's PowerShell scan.
/// Only literal values are collected: those are the native control ids the router sees.
fn control_ids(source: &str) -> Vec<(String, i32)> {
    let mut ids = Vec::new();
    for raw in source.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("const ") else {
            continue;
        };
        let Some((name, rest)) = rest.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if !name.starts_with("ID_") {
            continue;
        }
        let Some(rest) = rest.trim().strip_prefix("i32") else {
            continue;
        };
        let Some(rest) = rest.trim().strip_prefix('=') else {
            continue;
        };
        let Some(value) = rest.trim().strip_suffix(';') else {
            continue;
        };
        if let Ok(value) = value.trim().parse::<i32>() {
            ids.push((name.to_string(), value));
        }
    }
    ids
}

fn id_of(ids: &[(String, i32)], name: &str) -> i32 {
    ids.iter()
        .find(|(candidate, _)| candidate == name)
        .unwrap_or_else(|| panic!("no control-id constant named {name}"))
        .1
}

/// The parse must stay honest: if the constant style changes, fail loudly instead of letting the
/// duplicate scan silently pass on an empty list.
#[test]
fn control_id_scan_finds_every_dialog_constant() {
    let ids = control_ids(&dialog_source());
    assert!(
        ids.len() >= 120,
        "source scan found only {} control ids; the parser or the file layout changed",
        ids.len()
    );
    for name in [
        "ID_DRIVE_LIST",
        "ID_HISTORY_COUNT",
        "ID_ERROR_LOG",
        "ID_LOG_ACL_ERRORS",
        "ID_LOG_ADS_ERRORS",
        "ID_SHELL_AUTO_CLOSE",
    ] {
        assert!(
            ids.iter().any(|(candidate, _)| candidate == name),
            "source scan missed {name}"
        );
    }
}

/// Completion sound is a user-facing option again (the earlier visual-only policy was superseded):
/// the Behavior page must expose a real control wired to `Settings::play_sounds`, while the old
/// per-event sound switches stay gone.
#[test]
fn completion_sound_control_is_wired() {
    let source = dialog_source();
    for token in [
        "ID_COMPLETION_SOUND",
        "context.completion_sound",
        "set_checked(context.completion_sound",
        "result.play_sounds = is_checked(context.completion_sound);",
    ] {
        assert!(
            source.contains(token),
            "'{token}' is missing from the Settings dialog"
        );
    }
    for token in ["ID_SOUND_ON_ERROR", "ID_SOUND_ON_COMPLETE", "context.sound_on"] {
        assert!(
            !source.contains(token),
            "'{token}' still appears in the Settings dialog source"
        );
    }
    let settings_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("platform")
        .join("settings.rs");
    let settings_source = std::fs::read_to_string(&settings_path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", settings_path.display()));
    assert!(
        settings_source.contains("pub play_sounds"),
        "the completion-sound control needs a persisted `play_sounds` setting"
    );
    for field in [
        "pub sound_enabled",
        "pub sound_on_error",
        "pub sound_on_complete",
        "pub test_creation_mode",
    ] {
        assert!(
            !settings_source.contains(field),
            "'{field}' still exists in Settings"
        );
    }
    assert!(
        settings_source.contains("\"soundEnabled\" | \"soundOnError\" | \"soundOnComplete\"")
            && settings_source.contains("\"testCreationMode\""),
        "from_json must keep read-and-ignore arms for the removed legacy keys"
    );
}

/// `test_creation_mode` was a FastCopy diagnostic with no consumer; the control is gone.
#[test]
fn fastcopy_only_diagnostic_control_is_removed() {
    let source = dialog_source();
    assert!(
        !source.contains("test_creation_mode"),
        "the removed FastCopy diagnostic control is still built"
    );
}

/// Returns the body of `mark_inert_controls` (the hand-maintained honest-disable list).
fn mark_inert_block(source: &str) -> &str {
    let start = source
        .find("fn mark_inert_controls")
        .expect("mark_inert_controls disappeared; update this guard");
    let rest = &source[start..];
    let end = rest
        .find("\n}\n")
        .or_else(|| rest.find("\n}\r\n"))
        .expect("mark_inert_controls has no closing brace");
    &rest[..end]
}

/// Extracts every `context.<field>` token from a source fragment (first occurrence order).
fn context_fields(fragment: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut rest = fragment;
    while let Some(pos) = rest.find("context.") {
        rest = &rest[pos + "context.".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() {
            fields.push(name);
        }
    }
    fields
}

/// Extracts every `t("settings.inert.<name>")` key from a source fragment.
fn inert_reason_keys(fragment: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = fragment;
    while let Some(pos) = rest.find("t(\"settings.inert.") {
        rest = &rest[pos + 3..];
        let key: String = rest.chars().take_while(|c| *c != '"').collect();
        let key_len = key.len();
        keys.push(key);
        rest = &rest[key_len..];
    }
    keys
}

/// Accessibility is part of the same dialog contract: every owner-drawn dialog must answer
/// `WM_GETOBJECT` and give its controls an explicit MSAA name instead of relying on the legacy
/// "sibling static precedes the control" heuristic.
#[test]
fn accessible_names_are_wired_for_the_owner_drawn_dialogs() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join("ui");
    let read = |name: &str| -> String {
        let path = root.join(name);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
    };

    // Settings and the shared Fluent modal host must answer WM_GETOBJECT directly.
    for host in ["settings_dialog.rs", "fluent_dialog.rs"] {
        let source = read(host);
        assert!(
            source.contains("WM_GETOBJECT"),
            "{host} does not answer WM_GETOBJECT; screen readers would see no dialog object"
        );
        assert!(
            source.contains("dialog_wm_getobject"),
            "{host} does not return the standard accessible object"
        );
        assert!(
            source.contains("accessibility::label_control"),
            "{host} does not give its controls explicit accessible names"
        );
    }

    // All migrated dialogs run through the shared Fluent modal host (which supplies WM_GETOBJECT)
    // and label their controls via accessibility::label_control.
    for dialog in [
        "font_dialog.rs",
        "ftp_dialog.rs",
        "ftp_advanced_dialog.rs",
        "job_dialog.rs",
        "license_dialog.rs",
        "mount_dialog.rs",
    ] {
        let source = read(dialog);
        assert!(
            source.contains("fluent_dialog::run_fluent_modal"),
            "{dialog} must delegate its modal window host to fluent_dialog::run_fluent_modal"
        );
        assert!(
            source.contains("label_control"),
            "{dialog} does not give its controls explicit accessible names"
        );
    }

    // The Settings navigation list is owner-drawn: it must carry an explicit name.
    let settings = read("settings_dialog.rs");
    assert!(settings.contains("LBS_OWNERDRAWFIXED"));
    assert!(
        settings.contains("label_control(nav"),
        "the owner-drawn navigation list has no accessible name"
    );

    // The Direct2D main window exposes its own IAccessible snapshot.
    let main = read("main_window/mod.rs");
    assert!(main.contains("custom_wm_getobject") && main.contains("fn accessible_snapshot"));
}

/// The honest-disable list must track the engine: only genuinely unwired settings are marked, and
/// every wired setting that used to be listed here (`direct_io`, `symlink_policy`, `non_stop`,
/// `max_procs`, …) stays unmarked. This is the regression guard for "remove stale inert marks".
#[test]
fn inert_marks_match_the_unwired_settings() {
    let source = dialog_source();
    let block = mark_inert_block(&source);
    let crlf_source = source.replace("\r\n", "\n").replace('\n', "\r\n");
    let crlf_block = mark_inert_block(&crlf_source);
    assert_eq!(
        context_fields(crlf_block),
        context_fields(block),
        "mark_inert_controls parsing must work with Windows CRLF line endings"
    );

    let mut marked = context_fields(block);
    marked.sort_unstable();
    marked.dedup();
    assert_eq!(
        marked,
        [
            "balloon_notify",
            "delete_dirs_with_filter",
            "shell_hook_default_dd",
            "timeout"
        ],
        "mark_inert_controls no longer matches the four unwired settings; if a mark was added, \
         prove the setting is inert; if one was removed, wire it first"
    );

    // Settings the engine now honours must never be disabled with a "not applied" tooltip.
    for wired in [
        "direct_io",
        "direct_io_thresh",
        "symlink_policy",
        "non_stop",
        "max_procs",
        "verify_perfect",
        "large_fetch",
        "estimate_mode",
    ] {
        assert!(
            !marked.iter().any(|field| field == wired),
            "stale inert mark for wired setting '{wired}'"
        );
    }

    let mut reasons = inert_reason_keys(block);
    reasons.sort_unstable();
    reasons.dedup();
    assert_eq!(
        reasons,
        [
            "settings.inert.balloon_notify",
            "settings.inert.delete_dirs_filter",
            "settings.inert.hook_default_dd",
            "settings.inert.network_timeout"
        ],
        "one reason key per marked control, and no stale `settings.inert.*` key"
    );

    // The suffix is translated too (not a hard-coded bilingual string).
    assert!(
        source.contains("t(\"settings.inert.not_applied\")"),
        "mark_not_applied must append the translated 'not applied' suffix"
    );
}

/// The audit's scan: no two control-id constants may share a value.
#[test]
fn every_control_id_is_unique() {
    let ids = control_ids(&dialog_source());
    let mut by_value: BTreeMap<i32, Vec<&str>> = BTreeMap::new();
    for (name, value) in &ids {
        by_value.entry(*value).or_default().push(name.as_str());
    }
    let duplicates: Vec<String> = by_value
        .iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(value, names)| format!("{value}: {}", names.join(", ")))
        .collect();
    assert!(
        duplicates.is_empty(),
        "duplicate dialog control ids:\n{}",
        duplicates.join("\n")
    );
}

/// The logging controls that used to collide with the drive picker now live in the free range.
#[test]
fn logging_controls_use_the_free_id_range() {
    let ids = control_ids(&dialog_source());
    let drive_ids = [
        id_of(&ids, "ID_DRIVE_LIST"),
        id_of(&ids, "ID_BTN_DRIVE_ADD_PARALLEL"),
        id_of(&ids, "ID_BTN_DRIVE_ADD_GROUP"),
        id_of(&ids, "ID_BTN_DRIVE_REFRESH"),
    ];
    for name in [
        "ID_HISTORY_COUNT",
        "ID_ERROR_LOG",
        "ID_LOG_ACL_ERRORS",
        "ID_LOG_ADS_ERRORS",
    ] {
        let value = id_of(&ids, name);
        assert!(
            value >= 1100,
            "{name} must live in the free id range >= 1100, found {value}"
        );
        assert!(
            !drive_ids.contains(&value),
            "{name} ({value}) collides with a drive-picker id"
        );
    }
}

/// Every control id reaches exactly its own handler: the drive buttons reach the drive commands,
/// the logging controls reach none, and a check row's label toggles its own checkbox.
#[test]
fn each_control_fires_only_its_own_handler() {
    let ids = control_ids(&dialog_source());

    // Only the three drive-picker buttons may reach a drive handler.
    let mut drive_targets: Vec<&str> = ids
        .iter()
        .filter(|(_, value)| {
            matches!(
                command_target(*value),
                CommandTarget::DriveRefresh
                    | CommandTarget::DriveAddParallel
                    | CommandTarget::DriveAddGroup
            )
        })
        .map(|(name, _)| name.as_str())
        .collect();
    drive_targets.sort_unstable();
    assert_eq!(
        drive_targets,
        [
            "ID_BTN_DRIVE_ADD_GROUP",
            "ID_BTN_DRIVE_ADD_PARALLEL",
            "ID_BTN_DRIVE_REFRESH"
        ],
        "a control outside the drive picker routes to a drive command"
    );

    // Each drive button reaches its own command, not a neighbour's.
    assert_eq!(
        command_target(id_of(&ids, "ID_BTN_DRIVE_ADD_PARALLEL")),
        CommandTarget::DriveAddParallel
    );
    assert_eq!(
        command_target(id_of(&ids, "ID_BTN_DRIVE_ADD_GROUP")),
        CommandTarget::DriveAddGroup
    );
    assert_eq!(
        command_target(id_of(&ids, "ID_BTN_DRIVE_REFRESH")),
        CommandTarget::DriveRefresh
    );

    // The renumbered controls have no immediate command: their value is read when Save is pressed.
    for name in [
        "ID_HISTORY_COUNT",
        "ID_ERROR_LOG",
        "ID_LOG_ACL_ERRORS",
        "ID_LOG_ADS_ERRORS",
    ] {
        assert_eq!(
            command_target(id_of(&ids, name)),
            CommandTarget::None,
            "{name} must not fire a command handler"
        );
    }

    // Clicking a check row's label toggles exactly its own checkbox (`id + 2000` label band).
    for name in ["ID_ERROR_LOG", "ID_LOG_ACL_ERRORS", "ID_LOG_ADS_ERRORS"] {
        let checkbox_id = id_of(&ids, name);
        assert_eq!(
            command_target(checkbox_id + 2000),
            CommandTarget::CheckboxLabel { checkbox_id },
            "the label of {name} must toggle {name} and nothing else"
        );
    }

    // The former shell ids (which collided with the removed sound switches) are still distinct and
    // have no immediate command handler.
    assert_ne!(
        id_of(&ids, "ID_SHELL_AUTO_CLOSE"),
        id_of(&ids, "ID_SHELL_NO_CONFIRM_DEL")
    );
    for name in ["ID_SHELL_AUTO_CLOSE", "ID_SHELL_NO_CONFIRM_DEL"] {
        assert_eq!(command_target(id_of(&ids, name)), CommandTarget::None);
    }

    // The footer keeps its routing.
    assert_eq!(command_target(1), CommandTarget::Save); // IDOK
    assert_eq!(command_target(2), CommandTarget::Cancel); // IDCANCEL
}
