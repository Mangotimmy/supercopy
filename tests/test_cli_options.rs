//! Integration test: command-line switch parsing and application.
//!
//! Covers the switches the shell verbs in `platform/shell.rs` emit (`--delete`, `--no-confirm-del`,
//! `--auto-close`, `--tray`, `--move-no-overwrite`, `--paste`, `--dest`, the Integration page's
//! `--copy-mode`/`--no-confirm`/`--confirm`) plus the longstanding maintenance flags (`--selftest`,
//! `--install`, `/job=`), and proves that unknown or malformed arguments stay safely ignored.

use supercopy::core::types::{ConflictPolicy, TransferMode};
use supercopy::ui::main_window::{CommandLineOptions, MainWindow};

fn parse(arguments: &[&str]) -> CommandLineOptions {
    CommandLineOptions::parse_args(arguments.iter().copied())
}

#[test]
fn every_standalone_switch_parses() {
    let options = parse(&[
        "--selftest",
        "--fail-render",
        "--settings-dialog",
        "--move",
        "--install-shell",
        "--uninstall-shell",
        "--install",
        "--uninstall",
        "--auto-close",
        "--tray",
        "--delete",
        "--no-confirm-del",
        "--no-confirm",
        "--confirm",
        "--move-no-overwrite",
        "--paste",
    ]);
    assert!(options.self_test);
    assert!(options.inject_render_failure);
    assert!(options.open_settings);
    assert!(options.move_requested);
    assert!(options.install_shell);
    assert!(options.uninstall_shell);
    assert!(options.install_app);
    assert!(options.uninstall_app);
    assert!(options.auto_close);
    assert!(options.run_in_tray);
    assert!(options.delete_requested);
    assert!(options.no_confirm_del);
    assert!(options.no_confirm);
    assert!(options.confirm_every_time);
    assert!(options.move_no_overwrite);
    assert!(options.paste_requested);
}

#[test]
fn valued_switches_parse_with_their_value() {
    let options = parse(&[
        "--sources",
        "C:\\data\\one.txt",
        "C:\\data\\two.txt",
        "--dest",
        "C:\\data\\out",
        "--copy-src",
        "C:\\selftest\\src.bin",
        "--copy-dst",
        "C:\\selftest\\dst",
    ]);
    assert_eq!(
        options.sources,
        vec!["C:\\data\\one.txt".to_owned(), "C:\\data\\two.txt".to_owned()]
    );
    assert_eq!(options.destination, "C:\\data\\out");
    assert_eq!(options.copy_source, "C:\\selftest\\src.bin");
    assert_eq!(options.copy_destination, "C:\\selftest\\dst");

    // `--dest=<dir>` is accepted too (some launchers prefer the single-token form).
    let options = parse(&["--dest=C:\\data\\out"]);
    assert_eq!(options.destination, "C:\\data\\out");
}

#[test]
fn superdelete_verb_command_line_parses() {
    // Exactly what `platform/shell.rs` registers for the SuperDelete verb.
    let options = parse(&[
        "--delete",
        "--no-confirm-del",
        "--auto-close",
        "--tray",
        "--sources",
        "C:\\data\\one.txt",
    ]);
    assert!(options.delete_requested);
    assert!(options.no_confirm_del);
    assert!(options.auto_close);
    assert!(options.run_in_tray);
    assert_eq!(options.sources, vec!["C:\\data\\one.txt".to_owned()]);
    assert!(!options.move_requested, "--delete must not request a Move");
}

#[test]
fn superpaste_verb_command_line_parses() {
    // Exactly what `platform/shell.rs` registers for the SuperPaste verb.
    let options = parse(&["--paste", "--auto-close", "--tray", "--dest", "C:\\data\\out"]);
    assert!(options.paste_requested);
    assert!(options.auto_close);
    assert!(options.run_in_tray);
    assert_eq!(options.destination, "C:\\data\\out");
    assert!(options.sources.is_empty());
}

#[test]
fn supercopy_verb_command_line_parses_the_shell_copy_mode() {
    // Exactly what `platform/shell.rs` registers for the SuperCopy verb when the Integration page
    // selects "Diff (No overwrite)" and "Don't confirm in Copy(drag&drop) / Move / Paste".
    let options = parse(&[
        "--copy-mode",
        "Diff (No overwrite)",
        "--no-confirm",
        "--sources",
        "C:\\data\\one.txt",
    ]);
    assert_eq!(options.copy_mode, "Diff (No overwrite)");
    assert!(options.no_confirm);
    assert!(!options.confirm_every_time);

    let mut window = MainWindow::new();
    window
        .apply_command_line_options(&options)
        .expect("the SuperCopy verb options must apply");
    assert_eq!(
        window.transfer_mode_for_test(),
        TransferMode::DiffNoOverwrite,
        "the shell copy mode must select the transfer mode"
    );
    let (no_confirm, confirm_every_time) = window.cli_shell_confirm_switches_for_test();
    assert!(no_confirm);
    assert!(!confirm_every_time);

    // The single-token form is accepted as well.
    let options = parse(&["--copy-mode=Diff (Newer)"]);
    assert_eq!(options.copy_mode, "Diff (Newer)");
}

#[test]
fn supermove_verb_command_line_parses_confirm_every_time() {
    // "Confirm every time" puts `--confirm` on the Copy/Move verbs; Move also carries its mode.
    let options = parse(&[
        "--move-no-overwrite",
        "--confirm",
        "--sources",
        "C:\\data\\one.txt",
    ]);
    let mut window = MainWindow::new();
    window
        .apply_command_line_options(&options)
        .expect("the SuperMove verb options must apply");
    assert_eq!(window.transfer_mode_for_test(), TransferMode::MoveNoOverwrite);
    let (no_confirm, confirm_every_time) = window.cli_shell_confirm_switches_for_test();
    assert!(confirm_every_time);
    assert!(!no_confirm);
}

#[test]
fn a_destructive_shell_copy_mode_is_refused() {
    // A stale/hand-edited `shellCopyMode` must never turn the Copy verb into a Delete/Verify/Move.
    for label in ["Delete all", "Verify", "Move (Overwrite)", "Not a mode"] {
        let options = parse(&["--copy-mode", label]);
        let mut window = MainWindow::new();
        let error = window
            .apply_command_line_options(&options)
            .expect_err("a destructive or unknown shell copy mode must be reported");
        assert!(!error.is_empty(), "{label}");
        assert_ne!(
            window.transfer_mode_for_test(),
            TransferMode::DeleteAll,
            "{label}"
        );
        assert!(!window.transfer_mode_for_test().is_move(), "{label}");
    }
}

#[test]
fn apply_delete_enters_delete_mode_not_copy() {
    let options = parse(&["--delete", "--sources", "C:\\data\\one.txt"]);
    let mut window = MainWindow::new();
    window
        .apply_command_line_options(&options)
        .expect("SuperDelete options must apply");
    assert_eq!(
        window.transfer_mode_for_test(),
        TransferMode::DeleteAll,
        "--delete must select the delete transfer mode so the run cannot silently become a Copy"
    );
    let (auto_close, tray_start, no_confirm_del) = window.cli_switches_for_test();
    assert!(!auto_close);
    assert!(!tray_start);
    assert!(!no_confirm_del, "--no-confirm-del was not passed");
}

#[test]
fn no_confirm_del_is_only_meaningful_with_delete() {
    let options = parse(&["--no-confirm-del", "--fetch=FALSE"]);
    assert!(options.no_confirm_del);
    let mut window = MainWindow::new();
    window
        .apply_command_line_options(&options)
        .expect("a lone --no-confirm-del must not fail");
    let (_, _, no_confirm_del) = window.cli_switches_for_test();
    assert!(
        !no_confirm_del,
        "--no-confirm-del without --delete must not suppress any confirmation"
    );
}

#[test]
fn apply_move_no_overwrite_sets_move_and_skip_policy() {
    let options = parse(&["--move-no-overwrite", "--sources", "C:\\data\\one.txt"]);
    assert!(options.move_requested);
    assert!(options.move_no_overwrite);
    let mut window = MainWindow::new();
    window
        .apply_command_line_options(&options)
        .expect("--move-no-overwrite options must apply");
    assert_eq!(
        window.transfer_mode_for_test(),
        TransferMode::MoveNoOverwrite,
        "the Move must carry the no-overwrite conflict handling"
    );
    assert_eq!(
        window.conflict_policy_for_test(),
        ConflictPolicy::Skip,
        "no-overwrite maps to the Skip conflict policy"
    );
}

#[test]
fn apply_auto_close_and_tray_store_the_switches() {
    let options = parse(&["--auto-close", "--tray", "--sources", "C:\\data\\one.txt"]);
    let mut window = MainWindow::new();
    window
        .apply_command_line_options(&options)
        .expect("--auto-close/--tray must apply");
    let (auto_close, tray_start, no_confirm_del) = window.cli_switches_for_test();
    assert!(auto_close);
    assert!(tray_start);
    assert!(!no_confirm_del);
}

#[test]
fn apply_dest_sets_the_destination() {
    let options = parse(&["--paste", "--dest", "C:\\data\\out"]);
    let mut window = MainWindow::new();
    window
        .apply_command_line_options(&options)
        .expect("--paste with --dest must apply");
    assert_eq!(window.destination_for_test(), "C:\\data\\out");
}

#[test]
fn paste_without_destination_is_an_honest_error() {
    let options = parse(&["--paste"]);
    assert!(options.paste_requested);
    assert!(options.destination.is_empty());
    let mut window = MainWindow::new();
    let error = window
        .apply_command_line_options(&options)
        .expect_err("--paste without --dest must report an error, not panic or copy silently");
    assert!(!error.is_empty());
    assert!(error.to_lowercase().contains("destination"));
}

#[test]
fn unknown_and_malformed_arguments_stay_ignored() {
    // A dangling `--dest` must not consume the following option, unknown switches are ignored and
    // an unknown single-dash argument is not treated as a source.
    let options = parse(&["--bogus", "--dest", "--tray", "--source", "C:\\ignored.txt"]);
    assert!(options.destination.is_empty());
    assert!(options.run_in_tray);
    assert!(options.sources.is_empty());
    assert!(!options.paste_requested);
    assert!(!options.delete_requested);

    let options = parse(&["--sources"]);
    assert!(options.sources.is_empty());

    let options = parse(&["--job"]);
    assert!(options.job_name.is_empty());
}

#[test]
fn maintenance_flags_still_parse() {
    let options = parse(&["--selftest", "--install", "/job=nightly"]);
    assert!(options.self_test);
    assert!(options.install_app);
    assert_eq!(options.job_name, "nightly");

    let options = parse(&["--job", "weekly"]);
    assert_eq!(options.job_name, "weekly");

    let options = parse(&["--job=monthly"]);
    assert_eq!(options.job_name, "monthly");

    let options = parse(&["--self-test"]);
    assert!(options.self_test);
}

#[test]
fn dangling_dest_after_paste_is_a_missing_destination() {
    let options = parse(&["--paste", "--dest"]);
    assert!(options.paste_requested);
    assert!(options.destination.is_empty());
    let mut window = MainWindow::new();
    assert!(
        window.apply_command_line_options(&options).is_err(),
        "a dangling --dest must be treated as no destination (honest error), not crash"
    );
}

#[test]
fn tier2_sfx_and_iso_flags_parse_cleanly() {
    let options = parse(&[
        "--pack-sfx",
        "C:\\out\\bundle.exe",
        "--pack-iso=C:\\out\\disc.iso",
        "--iso-label",
        "MyDisc",
        "--skip-build-caches",
        "--no-sfx",
        "--silent",
        "--sources",
        "C:\\proj",
    ]);
    assert_eq!(options.pack_sfx_path, "C:\\out\\bundle.exe");
    assert_eq!(options.pack_iso_path, "C:\\out\\disc.iso");
    assert_eq!(options.iso_label, "MyDisc");
    assert!(options.skip_build_caches);
    assert!(options.no_sfx);
    assert!(options.silent);
    assert_eq!(options.sources, vec!["C:\\proj"]);
}
