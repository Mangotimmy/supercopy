//! Integration test: the Settings-driven Explorer menu and `--install`/`--uninstall` (port of
//! `tests/test_shell_integration.cpp`).
//!
//! **No live registry**: every install/uninstall runs through
//! [`MemoryRegistry`](supercopy::platform::shell::MemoryRegistry) injected through
//! `ApplicationLayout`, and every filesystem path is a temporary folder. Shortcut creation uses
//! real `.lnk` files in those temporary folders (COM only, no registry).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use supercopy::platform::shell::{
    ApplicationLayout, MaintenanceReport, MemoryRegistry, RegistryBackend, ShellIntegration,
    VerbMenu,
};
use supercopy::platform::Settings;
use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};

#[test]
fn shell_verb_command_lines_are_quoted_and_flag_correct() {
    let exe = "C:\\Program Files\\SuperCopy\\SuperCopy.exe";
    assert_eq!(
        ShellIntegration::build_verb_command_line(exe, false, "%1"),
        "\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\" --sources \"%1\""
    );
    assert_eq!(
        ShellIntegration::build_verb_command_line(exe, true, "%1"),
        "\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\" --move --sources \"%1\""
    );
    assert_eq!(
        ShellIntegration::build_verb_command_line(exe, false, "%V"),
        "\"C:\\Program Files\\SuperCopy\\SuperCopy.exe\" --sources \"%V\""
    );
}

#[test]
fn shell_verb_registry_paths_cover_files_folders_backgrounds_drives() {
    assert_eq!(ShellIntegration::registry_root(), "Software\\Classes");
    assert_eq!(ShellIntegration::target_count(), 4);
    assert_eq!(ShellIntegration::placeholder_for_target(2), "%V");
    assert_eq!(
        ShellIntegration::build_verb_key_path(false, 0),
        "*\\shell\\SuperCopy"
    );
    assert_eq!(
        ShellIntegration::build_verb_key_path(false, 1),
        "Directory\\shell\\SuperCopy"
    );
    assert_eq!(
        ShellIntegration::build_verb_key_path(false, 2),
        "Directory\\Background\\shell\\SuperCopy"
    );
    assert_eq!(
        ShellIntegration::build_verb_key_path(false, 3),
        "Drive\\shell\\SuperCopy"
    );
    assert_eq!(
        ShellIntegration::build_verb_key_path(true, 0),
        "*\\shell\\SuperMove"
    );
    assert_eq!(
        ShellIntegration::command_key_path(false, 0),
        "*\\shell\\SuperCopy\\command"
    );
    assert_eq!(
        ShellIntegration::command_key_path(true, 3),
        "Drive\\shell\\SuperMove\\command"
    );
    assert!(ShellIntegration::send_to_shortcut_path().contains("SuperCopy.lnk"));
    assert_eq!(ShellIntegration::build_send_to_arguments(), "--sources");
}

#[test]
fn shell_verb_set_contains_both_copy_and_move_verbs_for_every_target() {
    let verbs = ShellIntegration::build_verbs("C:\\Tools\\SuperCopy.exe");
    assert_eq!(verbs.len(), 8);
    let mut copy_count = 0;
    let mut move_count = 0;
    for verb in verbs {
        assert!(verb.command_line.contains("\"C:\\Tools\\SuperCopy.exe\""));
        if verb.key_path.contains("SuperMove") {
            move_count += 1;
            assert_eq!(verb.menu, VerbMenu::DragDrop);
            assert!(verb.command_line.contains("--move"));
            assert_eq!(verb.display_name, "SuperMove to...");
        } else {
            copy_count += 1;
            assert_eq!(verb.menu, VerbMenu::Both);
            assert!(verb.command_line.contains("--sources"));
            assert_eq!(verb.display_name, "SuperCopy to...");
        }
    }
    assert_eq!(copy_count, 4);
    assert_eq!(move_count, 4);
}

// ---------------------------------------------------------------------------------------------
// Settings ??verb command lines
// ---------------------------------------------------------------------------------------------

/// Every verb switch on: used as the baseline for the command-line assertions.
fn enabled_settings() -> Settings {
    let mut settings = Settings::defaults();
    settings.shell_enabled = true;
    settings.shell_right_click_copy = true;
    settings.shell_right_click_delete = true;
    settings.shell_right_click_paste = true;
    settings.shell_dd_copy = true;
    settings.shell_dd_move = true;
    settings.shell_move_no_overwrite = true;
    settings.shell_no_confirm_del = true;
    settings.shell_auto_close = true;
    settings.shell_run_in_tasktray = true;
    settings.shell_copy_mode = "Diff (No overwrite)".to_owned();
    settings
}

fn command_for(settings: &Settings, leaf: &str) -> String {
    let verbs =
        ShellIntegration::build_verbs_with_settings("C:\\Tools\\SuperCopy.exe", settings);
    let suffix = format!("\\shell\\{leaf}");
    verbs
        .iter()
        .find(|verb| verb.key_path.ends_with(&suffix))
        .unwrap_or_else(|| panic!("verb {leaf} must be registered"))
        .command_line
        .clone()
}

#[test]
fn settings_drive_the_copy_mode_and_confirmation_flags() {
    let mut settings = enabled_settings();
    settings.shell_no_confirm_ops = true;

    let copy = command_for(&settings, "SuperCopy");
    assert!(copy.contains("--copy-mode=\"Diff (No overwrite)\""), "{copy}");
    assert!(copy.contains("--no-confirm"), "{copy}");
    assert!(copy.contains("--auto-close"), "{copy}");
    assert!(copy.contains("--tray"), "{copy}");
    assert!(copy.contains("--sources \"%1\""), "{copy}");

    let move_verb = command_for(&settings, "SuperMove");
    assert!(move_verb.contains("--move-no-overwrite"), "{move_verb}");
    assert!(move_verb.contains("--no-confirm"), "{move_verb}");

    let delete = command_for(&settings, "SuperDelete");
    assert!(delete.contains("--delete --no-confirm-del"), "{delete}");

    let paste = command_for(&settings, "SuperPaste");
    assert!(paste.contains("--paste"), "{paste}");
    assert!(paste.contains("--no-confirm"), "{paste}");
    assert!(paste.contains("--dest \"%1\""), "{paste}");
}

#[test]
fn confirm_every_time_wins_over_no_confirm_for_drag_and_drop() {
    let mut settings = enabled_settings();
    settings.shell_no_confirm_ops = true;
    settings.shell_dd_confirm_every_time = true;

    for leaf in ["SuperCopy", "SuperMove"] {
        let command = command_for(&settings, leaf);
        assert!(command.contains("--confirm"), "{leaf}: {command}");
        assert!(!command.contains("--no-confirm"), "{leaf}: {command}");
    }
    // Paste is not a drag/drop verb: "Don't confirm ... / Paste" still applies to it.
    let paste = command_for(&settings, "SuperPaste");
    assert!(paste.contains("--no-confirm"), "{paste}");
}

#[test]
fn the_shell_copy_mode_never_becomes_destructive() {
    let mut settings = enabled_settings();
    settings.shell_copy_mode = "Delete all".to_owned();
    let menu = ShellIntegration::build_menu_with_settings("C:\\Tools\\SuperCopy.exe", &settings);
    let copy = menu
        .verbs
        .iter()
        .find(|verb| verb.key_path == "*\\shell\\SuperCopy")
        .expect("copy verb");
    assert!(
        copy.command_line.contains("--copy-mode=\"Diff (Size/Date)\""),
        "{}",
        copy.command_line
    );
    assert!(
        menu.notes.iter().any(|note| note.contains("destructive")),
        "{:?}",
        menu.notes
    );

    settings.shell_copy_mode = "Not a mode".to_owned();
    let menu = ShellIntegration::build_menu_with_settings("C:\\Tools\\SuperCopy.exe", &settings);
    assert!(
        menu.notes.iter().any(|note| note.contains("not a known transfer mode")),
        "{:?}",
        menu.notes
    );
}

// ---------------------------------------------------------------------------------------------
// Sub-menu grouping / Win11 top level
// ---------------------------------------------------------------------------------------------

fn keys_starting_with(settings: &Settings, prefix: &str) -> Vec<String> {
    ShellIntegration::build_verbs_with_settings("C:\\Tools\\SuperCopy.exe", settings)
        .into_iter()
        .map(|verb| verb.key_path)
        .filter(|key| key.starts_with(prefix))
        .collect()
}

#[test]
fn the_right_click_sub_menu_groups_only_the_right_click_verbs() {
    let mut settings = enabled_settings();
    settings.shell_sub_menu = true;
    let menu = ShellIntegration::build_menu_with_settings("C:\\Tools\\SuperCopy.exe", &settings);

    // One cascade per target, written before its children.
    assert_eq!(menu.containers.len(), 4);
    assert_eq!(menu.containers[0].key_path, "*\\shell\\SuperCopyMenu");
    assert_eq!(menu.containers[0].display_name, "SuperCopy");

    let grouped = keys_starting_with(&settings, "*\\shell\\SuperCopyMenu\\shell\\");
    assert_eq!(
        grouped,
        vec![
            "*\\shell\\SuperCopyMenu\\shell\\SuperCopy".to_owned(),
            "*\\shell\\SuperCopyMenu\\shell\\SuperDelete".to_owned(),
            "*\\shell\\SuperCopyMenu\\shell\\SuperPaste".to_owned(),
        ]
    );
    // Move belongs to the drag/drop menu, whose sub-menu switch is off: it stays top level.
    assert_eq!(
        keys_starting_with(&settings, "*\\shell\\SuperMove"),
        vec!["*\\shell\\SuperMove".to_owned()]
    );
}

#[test]
fn the_drag_drop_sub_menu_groups_copy_and_move() {
    let mut settings = enabled_settings();
    settings.shell_dd_sub_menu = true;
    let grouped = keys_starting_with(&settings, "*\\shell\\SuperCopyMenu\\shell\\");
    assert_eq!(
        grouped,
        vec![
            "*\\shell\\SuperCopyMenu\\shell\\SuperCopy".to_owned(),
            "*\\shell\\SuperCopyMenu\\shell\\SuperMove".to_owned(),
        ]
    );
    // Delete/Paste belong to the right-click menu, whose sub-menu switch is off.
    assert_eq!(
        keys_starting_with(&settings, "*\\shell\\SuperDelete"),
        vec!["*\\shell\\SuperDelete".to_owned()]
    );
    assert_eq!(
        keys_starting_with(&settings, "*\\shell\\SuperPaste"),
        vec!["*\\shell\\SuperPaste".to_owned()]
    );
}

#[test]
fn the_win11_top_level_switch_groups_every_verb() {
    let mut settings = enabled_settings();
    settings.shell_no_top_win11 = true;
    let verbs = ShellIntegration::build_verbs_with_settings("C:\\Tools\\SuperCopy.exe", &settings);
    assert_eq!(verbs.len(), 16);
    for verb in verbs {
        assert!(
            verb.key_path.contains("\\shell\\SuperCopyMenu\\shell\\"),
            "{} must be one level down",
            verb.key_path
        );
    }
}

#[test]
fn hook_default_dnd_is_reported_as_unavailable_not_faked() {
    let mut settings = enabled_settings();
    settings.shell_hook_default_dd = true;
    let menu = ShellIntegration::build_menu_with_settings("C:\\Tools\\SuperCopy.exe", &settings);
    assert!(
        menu.notes
            .iter()
            .any(|note| note.contains("Hook default D&D") && note.contains("shell-extension DLL")),
        "the report must explain the missing capability: {:?}",
        menu.notes
    );

    // Only the documented verb/container locations are written: no fake DropHandler keys.
    let mut store = MemoryRegistry::new();
    ShellIntegration::install_with_settings_store(
        &mut store,
        "C:\\Tools\\SuperCopy.exe",
        &settings,
        None,
    )
    .expect("install through the memory store");
    for key in store.key_paths() {
        assert!(
            !key.to_ascii_lowercase().contains("droptarget")
                && !key.to_ascii_lowercase().contains("drop_handler")
                && !key.to_ascii_lowercase().contains("shellex"),
            "unexpected registry location: {key}"
        );
    }
}

#[test]
fn set_default_drop_handler_registers_and_removes_only_supercopy_clsid() {
    use supercopy::platform::shell::RegistryStore;
    let mut store = MemoryRegistry::new();
    supercopy::platform::shell::set_default_drop_handler_with_store(&mut store, true)
        .expect("register DropHandler");
    assert_eq!(
        store.value(r"Directory\shellex\DropHandler", ""),
        Some("{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}")
    );

    // Disabling removes SuperCopy's own CLSID cleanly.
    supercopy::platform::shell::set_default_drop_handler_with_store(&mut store, false)
        .expect("unregister DropHandler");
    assert!(!store.key_exists(r"Directory\shellex\DropHandler"));

    // Disabling must NOT remove a third-party DropHandler.
    store
        .set_string(
            r"Directory\shellex\DropHandler",
            "",
            "{11111111-2222-3333-4444-555555555555}",
        )
        .unwrap();
    supercopy::platform::shell::set_default_drop_handler_with_store(&mut store, false)
        .expect("leave third-party DropHandler intact");
    assert_eq!(
        store.value(r"Directory\shellex\DropHandler", ""),
        Some("{11111111-2222-3333-4444-555555555555}")
    );
}

#[test]
fn the_master_switch_registers_nothing_and_explains_why() {
    let mut settings = enabled_settings();
    settings.shell_enabled = false;
    let mut store = MemoryRegistry::new();
    let notes = ShellIntegration::install_with_settings_store(
        &mut store,
        "C:\\Tools\\SuperCopy.exe",
        &settings,
        None,
    )
    .expect("a disabled integration is not an error");
    assert_eq!(store.key_count(), 0);
    assert!(
        notes.iter().any(|note| note.contains("shellEnabled=false")),
        "{notes:?}"
    );
    assert!(!ShellIntegration::is_installed_with_options(&store, None));
}

// ---------------------------------------------------------------------------------------------
// --install / --uninstall (temporary folders + in-memory registry)
// ---------------------------------------------------------------------------------------------

static UNIQUE_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn com_init() {
    // S_FALSE (already initialized on this thread) is Ok in windows-rs; both are fine for tests.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
}

fn scratch_dir(label: &str) -> PathBuf {
    // Absolute paths: `IPersistFile::Save` rejects a relative `.lnk` path with E_INVALIDARG.
    let base = std::env::current_dir().expect("current directory for the scratch folder");
    let dir = base.join("target").join(format!(
        "test-shell-{}-{}-{}",
        label,
        std::process::id(),
        UNIQUE_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the test scratch folder");
    dir
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the test file's parent");
    }
    std::fs::write(path, bytes).expect("write the test file");
}

fn clear_readonly_tree(path: &Path) {
    if path.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                clear_readonly_tree(&entry.path());
            }
        }
    }
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(path, permissions);
        }
    }
}

/// Temporary folders + an in-memory registry for one install test.
struct InstallEnv {
    root: PathBuf,
    layout: ApplicationLayout,
    registry: Rc<RefCell<MemoryRegistry>>,
}

impl InstallEnv {
    fn new(label: &str) -> Self {
        com_init();
        let root = scratch_dir(label);
        let source = root.join("source").join("SuperCopy.exe");
        write_file(&source, b"fake supercopy binary");
        let (registry_backend, registry) = RegistryBackend::memory();
        let layout = ApplicationLayout {
            source_exe: source.to_string_lossy().into_owned(),
            install_dir: root.join("installed").to_string_lossy().into_owned(),
            registry: registry_backend,
            send_to_shortcut: Some(
                root.join("SendTo")
                    .join("SuperCopy.lnk")
                    .to_string_lossy()
                    .into_owned(),
            ),
            start_menu_shortcut: Some(
                root.join("StartMenu")
                    .join("SuperCopy.lnk")
                    .to_string_lossy()
                    .into_owned(),
            ),
            desktop_shortcut: Some(
                root.join("Desktop")
                    .join("SuperCopy.lnk")
                    .to_string_lossy()
                    .into_owned(),
            ),
        };
        Self {
            root,
            layout,
            registry,
        }
    }

    fn installed_exe(&self) -> PathBuf {
        PathBuf::from(self.layout.installed_executable())
    }

    fn command(&self, sub_key: &str) -> Option<String> {
        self.registry
            .borrow()
            .value(sub_key, "")
            .map(|value| value.to_owned())
    }

    fn is_installed(&self) -> bool {
        ShellIntegration::is_installed_with_options(
            &*self.registry.borrow(),
            self.layout.send_to_shortcut.as_deref(),
        )
    }

    fn key_count(&self) -> usize {
        self.registry.borrow().key_count()
    }
}

impl Drop for InstallEnv {
    fn drop(&mut self) {
        clear_readonly_tree(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn install_path_helpers_target_per_user_folders() {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        assert!(ShellIntegration::installed_directory().ends_with("Programs\\SuperCopy"));
        assert_eq!(
            ShellIntegration::installed_executable_path(),
            format!("{local_app_data}\\Programs\\SuperCopy\\SuperCopy.exe")
        );
    }
    if std::env::var("APPDATA").is_ok() {
        assert!(ShellIntegration::start_menu_shortcut_path().ends_with("SuperCopy.lnk"));
        assert!(ShellIntegration::start_menu_shortcut_path().contains("Start Menu"));
    }
    if std::env::var("USERPROFILE").is_ok() {
        assert!(ShellIntegration::desktop_shortcut_path().ends_with("SuperCopy.lnk"));
    }
}

#[test]
fn install_executable_copies_into_the_install_folder_and_is_a_noop_on_itself() {
    let root = scratch_dir("copy");
    let source = root.join("source").join("SuperCopy.exe");
    write_file(&source, b"payload v1");
    let install_dir = root.join("Programs").join("SuperCopy");

    let target = ShellIntegration::install_executable(
        source.to_str().unwrap(),
        install_dir.to_str().unwrap(),
    )
    .expect("copy the executable into the install folder");
    assert_eq!(PathBuf::from(&target), install_dir.join("SuperCopy.exe"));
    assert_eq!(std::fs::read(&target).unwrap(), b"payload v1");

    // Running --install from the installed copy must not try to copy the file over itself.
    let same = ShellIntegration::install_executable(&target, install_dir.to_str().unwrap())
        .expect("installing from the installed copy is a successful no-op");
    assert_eq!(same, target);
    assert_eq!(std::fs::read(&target).unwrap(), b"payload v1");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn install_executable_reports_read_only_and_locked_targets() {
    let root = scratch_dir("locked");
    let source = root.join("source").join("SuperCopy.exe");
    write_file(&source, b"new payload");
    let install_dir = root.join("Programs").join("SuperCopy");
    let target = install_dir.join("SuperCopy.exe");
    write_file(&target, b"old payload");

    // Read-only installed executable: a clear error naming the file, not a silent overwrite.
    let mut permissions = std::fs::metadata(&target).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&target, permissions).unwrap();
    let error = ShellIntegration::install_executable(
        source.to_str().unwrap(),
        install_dir.to_str().unwrap(),
    )
    .expect_err("a read-only installed executable must fail with a clear message");
    assert!(error.contains("cannot write"), "{error}");
    assert!(
        error.contains("read-only") || error.contains("access denied"),
        "{error}"
    );

    let mut permissions = std::fs::metadata(&target).unwrap().permissions();
    permissions.set_readonly(false);
    std::fs::set_permissions(&target, permissions).unwrap();

    // Locked installed executable (exclusive handle, e.g. a running SuperCopy):
    let target_wide = target
        .to_str()
        .unwrap()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<u16>>();
    let lock = unsafe {
        CreateFileW(
            PCWSTR(target_wide.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .expect("lock the installed executable for the test");
    let error = ShellIntegration::install_executable(
        source.to_str().unwrap(),
        install_dir.to_str().unwrap(),
    )
    .expect_err("a locked installed executable must fail with a clear message");
    assert!(error.contains("cannot write"), "{error}");
    assert!(error.contains("in use"), "{error}");
    unsafe {
        let _ = CloseHandle(lock);
    }

    clear_readonly_tree(&root);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn install_registers_settings_verbs_and_shortcuts() {
    let env = InstallEnv::new("install");
    let mut settings = enabled_settings();
    settings.shell_sub_menu = false;

    let report = ShellIntegration::install_application_with_layout(&env.layout, &settings);
    assert!(report.is_ok(), "install must succeed: {:?}", report);
    assert_eq!(report.exit_code(), 0);

    // The executable was copied into the per-user Programs folder.
    assert_eq!(
        std::fs::read(env.installed_exe()).unwrap(),
        b"fake supercopy binary"
    );

    // Start Menu, Desktop and SendTo shortcuts exist and all point at the INSTALLED copy.
    for shortcut in [
        env.layout.start_menu_shortcut.as_deref().unwrap(),
        env.layout.desktop_shortcut.as_deref().unwrap(),
        env.layout.send_to_shortcut.as_deref().unwrap(),
    ] {
        assert!(Path::new(shortcut).exists(), "shortcut missing: {shortcut}");
        assert_eq!(
            ShellIntegration::shortcut_target(shortcut).unwrap(),
            env.layout.installed_executable()
        );
    }

    // The verbs came from the CURRENT Settings, not from the settings-less copy/move set.
    let installed = env.layout.installed_executable();
    let delete = env
        .command("*\\shell\\SuperDelete\\command")
        .expect("SuperDelete command must be registered");
    assert!(delete.contains(&installed), "{delete}");
    assert!(delete.contains("--delete"), "{delete}");
    assert!(delete.contains("--no-confirm-del"), "{delete}");
    assert!(delete.contains("--auto-close"), "{delete}");
    assert!(delete.contains("--tray"), "{delete}");

    let paste = env
        .command("*\\shell\\SuperPaste\\command")
        .expect("SuperPaste must be registered");
    assert!(paste.contains("--paste"), "{paste}");
    assert!(paste.contains("--dest"), "{paste}");

    let copy = env
        .command("*\\shell\\SuperCopy\\command")
        .expect("SuperCopy must be registered");
    assert!(copy.contains("--copy-mode=\"Diff (No overwrite)\""), "{copy}");

    let move_verb = env
        .command("*\\shell\\SuperMove\\command")
        .expect("SuperMove must be registered");
    assert!(move_verb.contains("--move-no-overwrite"), "{move_verb}");

    assert!(env.is_installed());
}

#[test]
fn install_skips_desktop_verbs_and_sendto_when_integration_is_disabled() {
    let env = InstallEnv::new("no-integration");
    let mut settings = enabled_settings();
    settings.shell_enabled = false;

    let report = ShellIntegration::install_application_with_layout(&env.layout, &settings);
    assert!(report.is_ok(), "install must succeed: {:?}", report);

    assert!(Path::new(env.layout.start_menu_shortcut.as_deref().unwrap()).exists());
    assert!(!Path::new(env.layout.desktop_shortcut.as_deref().unwrap()).exists());
    assert!(!Path::new(env.layout.send_to_shortcut.as_deref().unwrap()).exists());
    assert_eq!(env.key_count(), 0, "no verb may be registered");
    assert!(!env.is_installed());
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("Desktop shortcut skipped")),
        "the skipped desktop shortcut must be explained: {:?}",
        report.notes
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("shellEnabled=false")),
        "the disabled integration must be explained: {:?}",
        report.notes
    );
}

#[test]
fn install_application_reports_a_read_only_installed_executable_and_registers_nothing() {
    let root = scratch_dir("install-fail");
    let source = root.join("source").join("SuperCopy.exe");
    write_file(&source, b"new payload");
    let install_dir = root.join("Programs").join("SuperCopy");
    let target = install_dir.join("SuperCopy.exe");
    write_file(&target, b"old payload");
    let mut permissions = std::fs::metadata(&target).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&target, permissions).unwrap();

    let (registry_backend, registry) = RegistryBackend::memory();
    let layout = ApplicationLayout {
        source_exe: source.to_string_lossy().into_owned(),
        install_dir: install_dir.to_string_lossy().into_owned(),
        registry: registry_backend,
        send_to_shortcut: Some(
            root.join("SendTo")
                .join("SuperCopy.lnk")
                .to_string_lossy()
                .into_owned(),
        ),
        start_menu_shortcut: Some(
            root.join("StartMenu")
                .join("SuperCopy.lnk")
                .to_string_lossy()
                .into_owned(),
        ),
        desktop_shortcut: Some(
            root.join("Desktop")
                .join("SuperCopy.lnk")
                .to_string_lossy()
                .into_owned(),
        ),
    };

    let report =
        ShellIntegration::install_application_with_layout(&layout, &enabled_settings());
    assert!(!report.is_ok(), "a read-only installed exe must be reported");
    assert_eq!(report.exit_code(), 1);
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("cannot write")),
        "{:?}",
        report.errors
    );
    // Nothing may point at a half-written install.
    assert!(!Path::new(layout.start_menu_shortcut.as_deref().unwrap()).exists());
    assert_eq!(registry.borrow().key_count(), 0);

    clear_readonly_tree(&root);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn uninstall_removes_shortcuts_verbs_and_folder_but_keeps_settings() {
    let env = InstallEnv::new("uninstall");
    let settings = enabled_settings();
    let install = ShellIntegration::install_application_with_layout(&env.layout, &settings);
    assert!(install.is_ok(), "install must succeed: {:?}", install);
    assert!(env.installed_exe().exists());
    assert!(env.is_installed());

    // Uninstall must not touch %APPDATA%\SuperCopy (settings, jobs, licence state, logs).
    let settings_path = Settings::default_storage_path();
    let settings_mtime = std::fs::metadata(&settings_path)
        .and_then(|metadata| metadata.modified())
        .ok();
    let jobs_path = std::env::var("APPDATA")
        .map(|app_data| format!("{app_data}\\SuperCopy\\jobs.json"))
        .unwrap_or_default();
    let jobs_bytes = std::fs::read(&jobs_path).ok();

    let report = ShellIntegration::uninstall_application_with_layout(&env.layout);
    assert!(report.is_ok(), "uninstall must succeed: {:?}", report);
    assert_eq!(report.exit_code(), 0);

    assert!(!env.installed_exe().exists());
    assert!(!Path::new(&env.layout.install_dir).exists());
    for shortcut in [
        env.layout.start_menu_shortcut.as_deref().unwrap(),
        env.layout.desktop_shortcut.as_deref().unwrap(),
        env.layout.send_to_shortcut.as_deref().unwrap(),
    ] {
        assert!(
            !Path::new(shortcut).exists(),
            "shortcut left behind: {shortcut}"
        );
    }
    assert!(!env.is_installed());
    assert_eq!(env.key_count(), 0, "every verb key must be removed");
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("left untouched")),
        "the report must document that settings/jobs are preserved: {:?}",
        report.notes
    );
    assert_eq!(
        std::fs::metadata(&settings_path)
            .and_then(|metadata| metadata.modified())
            .ok(),
        settings_mtime,
        "settings.json must not be modified by --uninstall"
    );
    assert_eq!(std::fs::read(&jobs_path).ok(), jobs_bytes);
}

#[test]
fn uninstall_removes_the_sub_menu_cascade_too() {
    let env = InstallEnv::new("uninstall-cascade");
    let mut settings = enabled_settings();
    settings.shell_sub_menu = true;
    settings.shell_dd_sub_menu = true;
    settings.shell_no_top_win11 = true;
    let install = ShellIntegration::install_application_with_layout(&env.layout, &settings);
    assert!(install.is_ok(), "install must succeed: {:?}", install);
    assert!(env.key_count() > 0);
    assert!(env.is_installed());

    let report = ShellIntegration::uninstall_application_with_layout(&env.layout);
    assert!(report.is_ok(), "uninstall must succeed: {:?}", report);
    assert_eq!(env.key_count(), 0, "the SuperCopyMenu cascade must be removed");
    assert!(!env.is_installed());
}

#[test]
fn uninstall_application_reports_partial_failure_for_a_locked_installed_exe() {
    let env = InstallEnv::new("uninstall-fail");
    let settings = enabled_settings();
    let install = ShellIntegration::install_application_with_layout(&env.layout, &settings);
    assert!(install.is_ok(), "install must succeed: {:?}", install);

    // A running SuperCopy holds the installed executable open without sharing: deletion fails
    // with a sharing violation. (Since Windows 10 1809 the read-only attribute alone no longer
    // blocks `DeleteFileW`, so a lock — not the attribute — is the honest failure case.)
    let installed = env.installed_exe();
    let installed_wide = installed
        .to_str()
        .unwrap()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<u16>>();
    let lock = unsafe {
        CreateFileW(
            PCWSTR(installed_wide.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .expect("lock the installed executable for the test");

    let report = ShellIntegration::uninstall_application_with_layout(&env.layout);
    assert!(
        !report.is_ok(),
        "a locked installed exe must fail the uninstall: {report:?}"
    );
    assert_eq!(report.exit_code(), 1);
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("cannot remove")),
        "{:?}",
        report.errors
    );
    // Partial failures are reported honestly: the shortcuts/verbs were still removed.
    assert!(!Path::new(env.layout.start_menu_shortcut.as_deref().unwrap()).exists());
    assert!(!Path::new(env.layout.desktop_shortcut.as_deref().unwrap()).exists());
    assert!(!env.is_installed());
    assert!(installed.exists(), "the locked executable cannot be removed");
    assert!(report.succeeded.len() >= 2, "{:?}", report.succeeded);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("left untouched")),
        "{:?}",
        report.notes
    );

    unsafe {
        let _ = CloseHandle(lock);
    }
}

#[test]
fn maintenance_report_summary_is_honest_and_maps_to_the_exit_code() {
    let mut report = MaintenanceReport::new("install");
    report.succeeded.push("Copied the executable.".to_owned());
    assert!(report.is_ok());
    assert_eq!(report.exit_code(), 0);
    let text = report.summary();
    assert!(text.contains("completed"), "{text}");
    assert!(text.contains("ok: Copied the executable."), "{text}");

    report.errors.push("Cannot write the executable.".to_owned());
    report.notes.push("Settings were left untouched.".to_owned());
    assert!(!report.is_ok());
    assert_eq!(report.exit_code(), 1);
    let text = report.summary();
    assert!(text.contains("FAILED"), "{text}");
    assert!(text.contains("error: Cannot write the executable."), "{text}");
    assert!(text.contains("note: Settings were left untouched."), "{text}");
}
