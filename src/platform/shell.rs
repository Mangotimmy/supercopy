//! Explorer context-menu + SendTo integration ??port of `src/core/ShellIntegration.h`
//! (DESIGN.md section 10). HKCU only, no elevation.
//!
//! Everything the installer writes goes through [`RegistryStore`]: production uses
//! [`HiveRegistry`] (`HKCU\Software\Classes`), and tests use [`MemoryRegistry`], so **no test ever
//! touches the live registry**. The `--install`/`--uninstall` path additionally injects every
//! filesystem path through [`ApplicationLayout`] (temporary folders in tests).
//!
//! ## Explorer menu switches (Settings ??Integration)
//!
//! | Setting | Effect on the registered verbs |
//! |---|---|
//! | `shell_enabled` | Master switch. When off, no verbs and no SendTo shortcut are registered. |
//! | `shell_right_click_*` / `shell_dd_*` | Which verbs exist at all. |
//! | `shell_copy_mode` | `--copy-mode="<label>"` on the Copy verb (copy modes only; a destructive or unknown label falls back to `Diff (Size/Date)`). |
//! | `shell_no_confirm_ops` | `--no-confirm` on Copy/Move/Paste (the app then skips its confirmations). |
//! | `shell_dd_confirm_every_time` | `--confirm` on Copy/Move; it wins over `--no-confirm` for those verbs (the registry offers one Copy verb to both menus, so the right-click Copy carries it too). |
//! | `shell_sub_menu` | Groups the right-click verbs under a `SuperCopy` cascade (`MUIVerb` + `SubCommands`). |
//! | `shell_dd_sub_menu` | Groups the drag/drop verbs (Copy/Move) under the same cascade. |
//! | `shell_no_top_win11` | Groups **all** verbs under the cascade so nothing is at the classic menu's top level. |
//! | `shell_hook_default_dd` | **Cannot be applied** by a registry-only build (it needs the shell-extension DLL's `IDropTarget`). The install report says so explicitly instead of pretending. |
//!
//! Windows 11's compact context menu only accepts packaged `IExplorerCommand` handlers, so a
//! registry-only integration appears in the classic "Show more options" menu; the
//! `shell_no_top_win11` switch therefore controls the classic menu's top level, which is the only
//! level this build can actually place entries on.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HMODULE};
use windows::Win32::System::Com::IPersistFile;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHChangeNotify, ShellLink, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};

use crate::core::types::TransferMode;

/// Name of the cascading submenu that groups the verbs when a "Use sub menu" switch is on.
const CONTAINER_LEAF: &str = "SuperCopyMenu";
/// Display text of that cascade.
const CONTAINER_DISPLAY_NAME: &str = "SuperCopy";
/// Leaf registry names used for the four verbs.
const COPY_LEAF: &str = "SuperCopy";
const MOVE_LEAF: &str = "SuperMove";
const DELETE_LEAF: &str = "SuperDelete";
const PASTE_LEAF: &str = "SuperPaste";

/// Which Explorer menu a verb belongs to. Used only to honour the two "Use sub menu" switches
/// (`shell_sub_menu` for the right-click menu, `shell_dd_sub_menu` for the drag/drop menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerbMenu {
    /// Right-click on a file/folder/background/drive.
    RightClick,
    /// Right-drag/drop menu.
    DragDrop,
    /// The Copy verb is offered by both menus.
    Both,
}

/// One Explorer context-menu verb (`HKCU\Software\Classes\<key_path>` default display name,
/// `<key_path>\command` default command line). Port of `struct ShellVerb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellVerb {
    /// e.g. `*\shell\SuperCopy` or `*\shell\SuperCopyMenu\shell\SuperCopy`.
    pub key_path: String,
    /// e.g. `SuperCopy to...`.
    pub display_name: String,
    /// Full `"<exe>" --copy-mode="..." --sources "%1"` command line.
    pub command_line: String,
    /// Which menu offers the verb (only affects sub-menu grouping).
    pub menu: VerbMenu,
}

/// A cascading submenu that groups several verbs (`MUIVerb` + `SubCommands`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellContainer {
    /// e.g. `*\shell\SuperCopyMenu`.
    pub key_path: String,
    /// Display text, e.g. `SuperCopy`.
    pub display_name: String,
}

/// The complete Explorer menu described by the current Settings.
///
/// `enabled == false` means the master switch is off: [`ShellMenu::verbs`] is empty and an install
/// registers nothing. `notes` carries honest explanations for switches that could not be applied
/// (today: `shell_hook_default_dd`) and for a copy mode that had to be clamped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellMenu {
    /// `settings.shell_enabled`: the master switch.
    pub enabled: bool,
    /// Cascading submenus that must be written before the verbs inside them.
    pub containers: Vec<ShellContainer>,
    /// Leaf verbs (including the ones nested in a container).
    pub verbs: Vec<ShellVerb>,
    /// Display-ready notes for the install report.
    pub notes: Vec<String>,
}

/// Number of registry targets: file, directory, directory background and drive.
const TARGET_COUNT: i32 = 4;

/// Registry key targets, in the C++ order (`kTargetKeys`).
const TARGET_KEYS: [&str; TARGET_COUNT as usize] =
    ["*", "Directory", "Directory\\Background", "Drive"];

/// Per-target Explorer placeholder tokens (`kTargetPlaceholders`).
const TARGET_PLACEHOLDERS: [&str; TARGET_COUNT as usize] = ["%1", "%1", "%V", "%1"];

/// Outcome of a self-install/self-uninstall (`--install`/`--uninstall`) with honest partial
/// failures: every successful step and every error is recorded instead of stopping at the first
/// one, and [`MaintenanceReport::exit_code`] maps the result to the process exit code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    /// `"install"` or `"uninstall"`.
    pub action: String,
    /// Human-readable descriptions of the completed steps.
    pub succeeded: Vec<String>,
    /// Human-readable descriptions of the failed steps (empty = success).
    pub errors: Vec<String>,
    /// Informational lines that are not failures (e.g. "settings were left untouched").
    pub notes: Vec<String>,
}

impl MaintenanceReport {
    /// Starts an empty report for `action`.
    pub fn new(action: &str) -> Self {
        Self {
            action: action.to_owned(),
            succeeded: Vec::new(),
            errors: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// True when every step succeeded.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Process exit code: `0` for a fully successful run, `1` when any step failed.
    pub fn exit_code(&self) -> i32 {
        if self.is_ok() { 0 } else { 1 }
    }

    /// Multi-line, display-ready summary with one line per ok/error/note entry.
    pub fn summary(&self) -> String {
        let mut text = if self.is_ok() {
            format!(
                "SuperCopy {} completed ({} step(s)).\n",
                self.action,
                self.succeeded.len()
            )
        } else {
            format!(
                "SuperCopy {} FAILED ({} step(s) succeeded, {} error(s)).\n",
                self.action,
                self.succeeded.len(),
                self.errors.len()
            )
        };
        for line in &self.succeeded {
            text.push_str("  ok: ");
            text.push_str(line);
            text.push('\n');
        }
        for line in &self.errors {
            text.push_str("  error: ");
            text.push_str(line);
            text.push('\n');
        }
        for line in &self.notes {
            text.push_str("  note: ");
            text.push_str(line);
            text.push('\n');
        }
        text
    }
}

// ---------------------------------------------------------------------------
// Registry abstraction (production hive vs. in-memory test double)
// ---------------------------------------------------------------------------

/// The write/query surface the installer needs from the per-user class registry.
///
/// Production code uses [`HiveRegistry`] (`HKCU\Software\Classes`); tests use
/// [`MemoryRegistry`]. `sub_key` is always relative to the classes root held by the store, so tests
/// never have to know or create a live registry root.
pub trait RegistryStore {
    /// Creates the key when needed and stores a `REG_SZ` value (empty `value_name` = default value).
    fn set_string(&mut self, sub_key: &str, value_name: &str, value: &str) -> Result<(), String>;
    /// Reads a `REG_SZ` value (empty `value_name` = default value), if present.
    fn get_string(&self, sub_key: &str, value_name: &str) -> Option<String> {
        let _ = (sub_key, value_name);
        None
    }
    /// Removes the key and every descendant. A missing key is not an error.
    fn delete_tree(&mut self, sub_key: &str) -> Result<(), String>;
    /// True when the key itself exists.
    fn key_exists(&self, sub_key: &str) -> bool;
    /// True when the key is absent or has neither values nor child keys.
    fn key_is_empty(&self, sub_key: &str) -> bool;
}

/// The live per-user class registry (`HKCU\Software\Classes`).
#[derive(Debug, Clone)]
pub struct HiveRegistry {
    root: HKEY,
    classes_root: String,
}

impl HiveRegistry {
    /// Uses `root` and prefixes every key with `classes_root`.
    pub fn new(root: HKEY, classes_root: &str) -> Self {
        Self {
            root,
            classes_root: classes_root.to_owned(),
        }
    }

    /// `HKCU\Software\Classes` ??the per-user shell integration root.
    pub fn live() -> Self {
        Self::new(HKEY_CURRENT_USER, &ShellIntegration::registry_root())
    }

    fn full_path(&self, sub_key: &str) -> String {
        if self.classes_root.is_empty() {
            sub_key.to_owned()
        } else if sub_key.is_empty() {
            self.classes_root.clone()
        } else {
            format!("{}\\{}", self.classes_root, sub_key)
        }
    }
}

impl RegistryStore for HiveRegistry {
    fn set_string(&mut self, sub_key: &str, value_name: &str, value: &str) -> Result<(), String> {
        write_registry_string(self.root, &self.full_path(sub_key), value_name, value)
    }

    fn get_string(&self, sub_key: &str, value_name: &str) -> Option<String> {
        crate::platform::self_check::read_string_with_access(
            self.root,
            &self.full_path(sub_key),
            value_name,
            KEY_READ,
        )
    }

    fn delete_tree(&mut self, sub_key: &str) -> Result<(), String> {
        if delete_registry_tree(self.root, &self.full_path(sub_key)) {
            Ok(())
        } else {
            Err(format!("shell: cannot remove '{sub_key}'."))
        }
    }

    fn key_exists(&self, sub_key: &str) -> bool {
        registry_key_exists(self.root, &self.full_path(sub_key))
    }

    fn key_is_empty(&self, sub_key: &str) -> bool {
        let path = self.full_path(sub_key);
        let wide = to_wide_null(&path);
        let mut key = HKEY::default();
        // SAFETY: the wide string and out-parameter live for the call.
        let status = unsafe { RegOpenKeyExW(self.root, PCWSTR(wide.as_ptr()), 0, KEY_READ, &mut key) };
        if status != ERROR_SUCCESS {
            return true;
        }
        let mut sub_keys = 0u32;
        let mut values = 0u32;
        // SAFETY: `key` was opened above; every out-parameter points at a live `u32`.
        let info = unsafe {
            RegQueryInfoKeyW(
                key,
                PWSTR::null(),
                None,
                None,
                Some(&mut sub_keys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                None,
            )
        };
        // SAFETY: `key` is owned by this function.
        unsafe {
            let _ = RegCloseKey(key);
        }
        info == ERROR_SUCCESS && sub_keys == 0 && values == 0
    }
}

/// In-memory [`RegistryStore`] used by the tests: it records the same key/value shape as the
/// registry without any live registry access.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MemoryRegistry {
    keys: BTreeMap<String, BTreeMap<String, String>>,
}

impl MemoryRegistry {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stored value (`""` is the default value), if present.
    pub fn value(&self, sub_key: &str, value_name: &str) -> Option<&str> {
        self.keys
            .get(sub_key)
            .and_then(|values| values.get(value_name))
            .map(|value| value.as_str())
    }

    /// Every key currently present, in stable order (useful for assertions).
    pub fn key_paths(&self) -> Vec<String> {
        self.keys.keys().cloned().collect()
    }

    /// Number of keys written so far.
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    fn children_of(&self, sub_key: &str) -> Vec<&String> {
        let prefix = format!("{sub_key}\\");
        self.keys
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .collect()
    }
}

impl RegistryStore for MemoryRegistry {
    fn set_string(&mut self, sub_key: &str, value_name: &str, value: &str) -> Result<(), String> {
        self.keys
            .entry(sub_key.to_owned())
            .or_default()
            .insert(value_name.to_owned(), value.to_owned());
        Ok(())
    }

    fn get_string(&self, sub_key: &str, value_name: &str) -> Option<String> {
        self.value(sub_key, value_name).map(str::to_owned)
    }

    fn delete_tree(&mut self, sub_key: &str) -> Result<(), String> {
        let prefix = format!("{sub_key}\\");
        self.keys
            .retain(|key, _values| key != sub_key && !key.starts_with(&prefix));
        Ok(())
    }

    fn key_exists(&self, sub_key: &str) -> bool {
        self.keys.contains_key(sub_key)
    }

    fn key_is_empty(&self, sub_key: &str) -> bool {
        match self.keys.get(sub_key) {
            Some(values) => values.is_empty() && self.children_of(sub_key).is_empty(),
            None => self.children_of(sub_key).is_empty(),
        }
    }
}

/// `Rc`-shared [`MemoryRegistry`] handed to [`ApplicationLayout`] by tests so the installer can
/// write through the layout and the test can still inspect every key afterwards.
#[derive(Debug, Clone)]
struct SharedMemoryStore(Rc<RefCell<MemoryRegistry>>);

impl RegistryStore for SharedMemoryStore {
    fn set_string(&mut self, sub_key: &str, value_name: &str, value: &str) -> Result<(), String> {
        self.0.borrow_mut().set_string(sub_key, value_name, value)
    }

    fn delete_tree(&mut self, sub_key: &str) -> Result<(), String> {
        self.0.borrow_mut().delete_tree(sub_key)
    }

    fn key_exists(&self, sub_key: &str) -> bool {
        self.0.borrow().key_exists(sub_key)
    }

    fn key_is_empty(&self, sub_key: &str) -> bool {
        self.0.borrow().key_is_empty(sub_key)
    }
}

/// Which registry the installer writes to.
#[derive(Debug, Clone)]
pub enum RegistryBackend {
    /// The live per-user class registry rooted at `root` (production: HKCU).
    Live { root: HKEY, classes_root: String },
    /// A shared in-memory registry (tests only ??never the live hive).
    Memory(Rc<RefCell<MemoryRegistry>>),
}

impl RegistryBackend {
    /// Production backend: `HKCU\Software\Classes`.
    pub fn live() -> Self {
        Self::Live {
            root: HKEY_CURRENT_USER,
            classes_root: ShellIntegration::registry_root(),
        }
    }

    /// Test backend plus the handle used to inspect what was written.
    pub fn memory() -> (Self, Rc<RefCell<MemoryRegistry>>) {
        let registry = Rc::new(RefCell::new(MemoryRegistry::new()));
        (Self::Memory(registry.clone()), registry)
    }
}

/// Every filesystem path and registry root the self-install/self-uninstall touches.
///
/// Production code uses [`ApplicationLayout::live`] (the real per-user folders and HKCU); tests
/// build the struct with temporary directories and [`RegistryBackend::memory`], so no test ever
/// touches the live registry or the real Start Menu/Desktop.
#[derive(Debug, Clone)]
pub struct ApplicationLayout {
    /// Executable to copy into `install_dir` (the running copy for `--install`).
    pub source_exe: String,
    /// `%LOCALAPPDATA%\Programs\SuperCopy`.
    pub install_dir: String,
    /// Registry backend (live HKCU in production, in-memory in tests).
    pub registry: RegistryBackend,
    /// `%APPDATA%\Microsoft\Windows\SendTo\SuperCopy.lnk`.
    pub send_to_shortcut: Option<String>,
    /// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\SuperCopy.lnk`.
    pub start_menu_shortcut: Option<String>,
    /// `%USERPROFILE%\Desktop\SuperCopy.lnk`.
    pub desktop_shortcut: Option<String>,
}

impl ApplicationLayout {
    /// The live per-user layout: LOCALAPPDATA install folder, HKCU verbs, real shortcut folders.
    pub fn live() -> Self {
        let send_to = ShellIntegration::send_to_shortcut_path();
        let start_menu = ShellIntegration::start_menu_shortcut_path();
        let desktop = ShellIntegration::desktop_shortcut_path();
        Self {
            source_exe: get_executable_path().unwrap_or_default(),
            install_dir: ShellIntegration::installed_directory(),
            registry: RegistryBackend::live(),
            send_to_shortcut: (!send_to.is_empty()).then_some(send_to),
            start_menu_shortcut: (!start_menu.is_empty()).then_some(start_menu),
            desktop_shortcut: (!desktop.is_empty()).then_some(desktop),
        }
    }

    /// `<install_dir>\SuperCopy.exe` (empty when `install_dir` is unknown).
    pub fn installed_executable(&self) -> String {
        if self.install_dir.is_empty() {
            String::new()
        } else {
            crate::core::path_utils::combine_path(&self.install_dir, "SuperCopy.exe")
        }
    }

    /// Opens the registry the installer writes to.
    fn store(&self) -> Box<dyn RegistryStore + '_> {
        match &self.registry {
            RegistryBackend::Live { root, classes_root } => {
                Box::new(HiveRegistry::new(*root, classes_root))
            }
            RegistryBackend::Memory(registry) => Box::new(SharedMemoryStore(registry.clone())),
        }
    }
}

/// Explorer integration (port of `class ShellIntegration`).
pub struct ShellIntegration;

impl ShellIntegration {
    /// Number of registry targets (4).
    pub fn target_count() -> i32 {
        TARGET_COUNT
    }

    /// Explorer placeholder for `target_index` (`%1` or `%V`); `%1` for out-of-range indices.
    pub fn placeholder_for_target(target_index: i32) -> String {
        TARGET_PLACEHOLDERS
            .get(target_index as usize)
            .copied()
            .unwrap_or("%1")
            .to_owned()
    }

    /// `HKCU\Software\Classes\<target>\shell\SuperCopy|SuperMove`.
    pub fn build_verb_key_path(move_mode: bool, target_index: i32) -> String {
        let Some(target) = TARGET_KEYS.get(target_index as usize) else {
            return String::new();
        };
        let verb = if move_mode { MOVE_LEAF } else { COPY_LEAF };
        format!("{target}\\shell\\{verb}")
    }

    /// Builds the `"<exe>" [--move ]--sources "<placeholder>"` command line.
    pub fn build_verb_command_line(
        executable_path: &str,
        move_mode: bool,
        placeholder: &str,
    ) -> String {
        let mode = if move_mode { "--move " } else { "" };
        format!("\"{executable_path}\" {mode}--sources \"{placeholder}\"")
    }

    /// Full verb set (file, directory, directory background, drive; copy and move) for `exe_path`.
    ///
    /// This is the settings-less legacy set used by `--install-shell` (and by `install.ps1`); the
    /// Settings-driven set is [`Self::build_menu_with_settings`].
    pub fn build_verbs(executable_path: &str) -> Vec<ShellVerb> {
        let mut verbs = Vec::with_capacity((TARGET_COUNT * 2) as usize);
        for target in 0..TARGET_COUNT {
            let placeholder = Self::placeholder_for_target(target);

            verbs.push(ShellVerb {
                key_path: Self::build_verb_key_path(false, target),
                display_name: "SuperCopy to...".to_owned(),
                command_line: Self::build_verb_command_line(executable_path, false, &placeholder),
                menu: VerbMenu::Both,
            });

            verbs.push(ShellVerb {
                key_path: Self::build_verb_key_path(true, target),
                display_name: "SuperMove to...".to_owned(),
                command_line: Self::build_verb_command_line(executable_path, true, &placeholder),
                menu: VerbMenu::DragDrop,
            });
        }
        verbs
    }

    /// The Settings-driven verb set (flat when no sub-menu switch is on).
    ///
    /// Kept as the convenience wrapper around [`Self::build_menu_with_settings`]; returns an empty
    /// list when the `shellEnabled` master switch is off.
    pub fn build_verbs_with_settings(
        executable_path: &str,
        settings: &crate::platform::Settings,
    ) -> Vec<ShellVerb> {
        Self::build_menu_with_settings(executable_path, settings).verbs
    }

    /// Builds the complete Explorer menu from the current Settings (DESIGN.md subsection 10,
    /// FastCopy Shell Extension parity).
    ///
    /// The returned [`ShellMenu`] is pure data: nothing is written to any registry. It honours the
    /// master switch, the verb switches, both "Use sub menu" switches, the Win11 top-level switch,
    /// the shell copy mode, the two confirmation switches and reports the one capability a
    /// registry-only integration cannot provide (`shell_hook_default_dd`).
    pub fn build_menu_with_settings(
        executable_path: &str,
        settings: &crate::platform::Settings,
    ) -> ShellMenu {
        let mut menu = ShellMenu {
            enabled: settings.shell_enabled,
            ..ShellMenu::default()
        };

        // Master switch: nothing is registered (and nothing pretends to be).
        if !settings.shell_enabled {
            menu.notes.push(
                "Explorer integration is disabled in Settings (shellEnabled=false): no context-menu verbs and no SendTo shortcut were registered."
                    .to_owned(),
            );
            return menu;
        }

        let copy_mode = Self::shell_copy_mode(settings, &mut menu.notes);
        let copy_mode_flag = format!("--copy-mode=\"{}\"", copy_mode.label());
        let grouping = MenuGrouping {
            right_click: settings.shell_sub_menu,
            drag_drop: settings.shell_dd_sub_menu,
            all: settings.shell_no_top_win11,
        };

        for target in 0..TARGET_COUNT {
            let placeholder = Self::placeholder_for_target(target);
            let target_key = TARGET_KEYS[target as usize];

            // Leaf verbs for this target, before sub-menu grouping is applied.
            let mut leaves: Vec<(&str, &str, String, VerbMenu)> = Vec::with_capacity(4);

            if settings.shell_right_click_copy || settings.shell_dd_copy {
                leaves.push((
                    COPY_LEAF,
                    "SuperCopy to...",
                    Self::build_transfer_command(
                        executable_path,
                        "",
                        Some(&copy_mode_flag),
                        settings,
                        settings.shell_dd_confirm_every_time,
                        &placeholder,
                    ),
                    VerbMenu::Both,
                ));
            }

            if settings.shell_dd_move {
                let move_flag = if settings.shell_move_no_overwrite {
                    "--move-no-overwrite"
                } else {
                    "--move"
                };
                leaves.push((
                    MOVE_LEAF,
                    "SuperMove to...",
                    Self::build_transfer_command(
                        executable_path,
                        move_flag,
                        None,
                        settings,
                        settings.shell_dd_confirm_every_time,
                        &placeholder,
                    ),
                    VerbMenu::DragDrop,
                ));
            }

            if settings.shell_right_click_delete {
                let mut command = format!("\"{executable_path}\" --delete");
                if settings.shell_no_confirm_del {
                    command.push_str(" --no-confirm-del");
                }
                command.push_str(&Self::common_flags(settings));
                command.push_str(&format!(" --sources \"{placeholder}\""));
                leaves.push((DELETE_LEAF, "SuperDelete", command, VerbMenu::RightClick));
            }

            if settings.shell_right_click_paste {
                let mut command = format!("\"{executable_path}\" --paste");
                command.push_str(&Self::common_flags(settings));
                if settings.shell_no_confirm_ops {
                    command.push_str(" --no-confirm");
                }
                command.push_str(&format!(" --dest \"{placeholder}\""));
                leaves.push((PASTE_LEAF, "SuperPaste", command, VerbMenu::RightClick));
            }

            // Apply the sub-menu switches: every grouped verb moves under one SuperCopy cascade.
            let mut container_added = false;
            for (leaf, display_name, command_line, verb_menu) in leaves {
                let grouped = grouping.includes(verb_menu);
                if grouped && !container_added {
                    menu.containers.push(ShellContainer {
                        key_path: format!("{target_key}\\shell\\{CONTAINER_LEAF}"),
                        display_name: CONTAINER_DISPLAY_NAME.to_owned(),
                    });
                    container_added = true;
                }
                let key_path = if grouped {
                    format!("{target_key}\\shell\\{CONTAINER_LEAF}\\shell\\{leaf}")
                } else {
                    format!("{target_key}\\shell\\{leaf}")
                };
                menu.verbs.push(ShellVerb {
                    key_path,
                    display_name: display_name.to_owned(),
                    command_line,
                    menu: verb_menu,
                });
            }
        }

        // "Hook default D&D" needs the shell-extension DLL's IDropTarget; a registry-only
        // integration cannot take over Windows' drop handling. Say so instead of faking it.
        if settings.shell_hook_default_dd {
            menu.notes.push(
                "Hook default D&D (shellHookDefaultDd) requires the optional shell-extension DLL (SuperCopyShell.dll) to be installed."
                    .to_owned(),
            );
        }

        menu
    }

    /// Flag shared by every shell command (`--auto-close`, `--tray`).
    fn common_flags(settings: &crate::platform::Settings) -> String {
        let mut flags = String::new();
        if settings.shell_auto_close {
            flags.push_str(" --auto-close");
        }
        if settings.shell_run_in_tasktray {
            flags.push_str(" --tray");
        }
        flags
    }

    /// `"<exe>" [mode] [--copy-mode="..."] [--auto-close] [--tray] [--confirm|--no-confirm] --sources "<placeholder>"`.
    ///
    /// `shell_dd_confirm_every_time` ("Confirm every time") wins over `shell_no_confirm_ops`:
    /// asking for a confirmation and for no confirmation at once must not silently drop the
    /// confirmation the user explicitly requested.
    fn build_transfer_command(
        executable_path: &str,
        mode_flag: &str,
        copy_mode_flag: Option<&str>,
        settings: &crate::platform::Settings,
        confirm: bool,
        placeholder: &str,
    ) -> String {
        let mut command = format!("\"{executable_path}\"");
        if !mode_flag.is_empty() {
            command.push(' ');
            command.push_str(mode_flag);
        }
        if let Some(flag) = copy_mode_flag {
            command.push(' ');
            command.push_str(flag);
        }
        command.push_str(&Self::common_flags(settings));
        if confirm {
            command.push_str(" --confirm");
        } else if settings.shell_no_confirm_ops {
            command.push_str(" --no-confirm");
        }
        command.push_str(&format!(" --sources \"{placeholder}\""));
        command
    }

    /// Resolves `shell_copy_mode` to a non-destructive [`TransferMode`].
    ///
    /// A persisted label may be stale or hand-edited; the Copy verb must never become a Move,
    /// Delete or Verify. An unknown or destructive label falls back to `Diff (Size/Date)` and the
    /// fallback is reported in `notes`.
    fn shell_copy_mode(settings: &crate::platform::Settings, notes: &mut Vec<String>) -> TransferMode {
        let wanted = settings.shell_copy_mode.trim();
        let resolved = TransferMode::ALL
            .iter()
            .copied()
            .find(|mode| mode.label().eq_ignore_ascii_case(wanted));
        match resolved {
            Some(mode) if !mode.is_move() && !mode.is_delete() && !mode.is_verify() => mode,
            Some(mode) => {
                notes.push(format!(
                    "Shell copy mode \"{}\" is destructive and cannot be used by the Copy verb; the Copy verb uses \"{}\".",
                    mode.label(),
                    TransferMode::DiffSizeDate.label()
                ));
                TransferMode::DiffSizeDate
            }
            None => {
                notes.push(format!(
                    "Shell copy mode \"{wanted}\" is not a known transfer mode; the Copy verb uses \"{}\".",
                    TransferMode::DiffSizeDate.label()
                ));
                TransferMode::DiffSizeDate
            }
        }
    }

    /// `Software\Classes` (the HKCU registry root for per-user file associations).
    pub fn registry_root() -> String {
        "Software\\Classes".to_owned()
    }

    /// Full command key path (`<verb key>\command`).
    pub fn command_key_path(move_mode: bool, target_index: i32) -> String {
        let verb_key = Self::build_verb_key_path(move_mode, target_index);
        if verb_key.is_empty() {
            String::new()
        } else {
            format!("{verb_key}\\command")
        }
    }

    /// `%APPDATA%\Microsoft\Windows\SendTo`.
    pub fn send_to_directory() -> String {
        let app_data = std::env::var("APPDATA").unwrap_or_default();
        if app_data.is_empty() {
            String::new()
        } else {
            format!("{app_data}\\Microsoft\\Windows\\SendTo")
        }
    }

    /// `%APPDATA%\Microsoft\Windows\SendTo\SuperCopy.lnk`.
    pub fn send_to_shortcut_path() -> String {
        let dir = Self::send_to_directory();
        if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}\\SuperCopy.lnk")
        }
    }

    /// Arguments stored in the SendTo shortcut (`--sources`).
    pub fn build_send_to_arguments() -> String {
        "--sources".to_owned()
    }

    /// Registers the legacy copy/move verb set and the SendTo shortcut through an injectable
    /// registry store.
    pub fn install_with_options(
        store: &mut dyn RegistryStore,
        executable_path: &str,
        shortcut_path: Option<&str>,
    ) -> Result<(), String> {
        let verbs = Self::build_verbs(executable_path);
        Self::install_custom_verbs(store, executable_path, &verbs, &[], shortcut_path)
    }

    /// Writes a custom verb set (and its cascading submenus) plus the SendTo shortcut through an
    /// injectable registry store. Rolls every written key back when a step fails.
    pub fn install_custom_verbs(
        store: &mut dyn RegistryStore,
        executable_path: &str,
        verbs: &[ShellVerb],
        containers: &[ShellContainer],
        shortcut_path: Option<&str>,
    ) -> Result<(), String> {
        if executable_path.is_empty() {
            return Err("shell: cannot determine the executable path.".to_owned());
        }

        let write = |store: &mut dyn RegistryStore| -> Result<(), String> {
            for container in containers {
                store.set_string(&container.key_path, "MUIVerb", &container.display_name)?;
                store.set_string(&container.key_path, "SubCommands", "")?;
                store.set_string(&container.key_path, "Icon", executable_path)?;
            }

            for verb in verbs {
                store.set_string(&verb.key_path, "", &verb.display_name)?;
                store.set_string(&verb.key_path, "Icon", executable_path)?;
                store.set_string(&verb.key_path, "MultiSelectModel", "Player")?;
                store.set_string(
                    &format!("{}\\command", verb.key_path),
                    "",
                    &verb.command_line,
                )?;
            }

            if let Some(sc) = shortcut_path {
                create_send_to_shortcut(executable_path, sc)?;
            }
            Ok(())
        };

        if let Err(error) = write(store) {
            // Best-effort rollback: remove every key this install would have owned.
            for container in containers {
                let _ = store.delete_tree(&container.key_path);
            }
            for verb in verbs {
                let _ = store.delete_tree(&verb.key_path);
            }
            if let Some(sc) = shortcut_path {
                let _ = remove_file_retrying(sc);
            }
            notify_shell_association_changed();
            return Err(error);
        }

        notify_shell_association_changed();
        Ok(())
    }

    /// Writes the complete Settings-driven menu through an injectable registry store.
    ///
    /// A disabled menu (master switch off) writes nothing and returns its notes so the caller can
    /// report the honest reason. Notes also explain switches that cannot be applied.
    pub fn install_menu(
        store: &mut dyn RegistryStore,
        executable_path: &str,
        menu: &ShellMenu,
        shortcut_path: Option<&str>,
    ) -> Result<Vec<String>, String> {
        if !menu.enabled {
            return Ok(menu.notes.clone());
        }
        Self::install_custom_verbs(
            store,
            executable_path,
            &menu.verbs,
            &menu.containers,
            shortcut_path,
        )?;
        Ok(menu.notes.clone())
    }

    /// Removes every registered verb (including the grouping cascade) and the SendTo shortcut
    /// through an injectable registry store.
    pub fn uninstall_with_options(
        store: &mut dyn RegistryStore,
        shortcut_path: Option<&str>,
    ) -> Result<(), String> {
        let mut ok = true;
        let mut err_msg = String::new();

        for target in TARGET_KEYS {
            for leaf in [CONTAINER_LEAF, COPY_LEAF, MOVE_LEAF, DELETE_LEAF, PASTE_LEAF] {
                if store.delete_tree(&format!("{target}\\shell\\{leaf}")).is_err() {
                    ok = false;
                }
            }
        }

        if let Some(sc) = shortcut_path {
            let p = Path::new(sc);
            if p.exists() {
                if let Err(e) = remove_file_retrying(sc) {
                    ok = false;
                    err_msg = format!("shell: cannot remove the SendTo shortcut: {e}");
                }
            }
        }

        // Remove the shell parents only when our verbs left them completely empty.
        for target in TARGET_KEYS {
            let parent = format!("{target}\\shell");
            if store.key_is_empty(&parent) {
                let _ = store.delete_tree(&parent);
            }
        }

        notify_shell_association_changed();

        if !ok {
            if err_msg.is_empty() {
                Err("shell: some Explorer entries could not be removed.".to_owned())
            } else {
                Err(err_msg)
            }
        } else {
            Ok(())
        }
    }

    /// True when any per-user context-menu verb (or the grouping cascade) is present in an
    /// injectable registry store.
    pub fn is_installed_with_options(
        store: &dyn RegistryStore,
        shortcut_path: Option<&str>,
    ) -> bool {
        let mut found = false;
        'outer: for target in TARGET_KEYS {
            for leaf in [CONTAINER_LEAF, COPY_LEAF, MOVE_LEAF, DELETE_LEAF, PASTE_LEAF] {
                if store.key_exists(&format!("{target}\\shell\\{leaf}")) {
                    found = true;
                    break 'outer;
                }
            }
        }
        if !found {
            return false;
        }

        if let Some(sc) = shortcut_path {
            Path::new(sc).exists()
        } else {
            true
        }
    }

    /// Registers the Settings-driven verbs and the SendTo shortcut on the live per-user registry.
    ///
    /// Returns the menu notes (disabled integration, clamped copy mode, unavailable switches) so
    /// the caller can report them. When the `shellEnabled` master switch is off nothing is written
    /// and the returned notes explain why.
    pub fn install_with_settings(
        settings: &crate::platform::Settings,
    ) -> Result<Vec<String>, String> {
        let exe_path = get_executable_path()?;
        let sc_path = Self::send_to_shortcut_path();
        let notes = Self::install_with_settings_store(
            &mut HiveRegistry::live(),
            &exe_path,
            settings,
            if sc_path.is_empty() {
                None
            } else {
                Some(sc_path.as_str())
            },
        )?;
        if right_drag_installed() {
            let enable_dd = settings.shell_enabled && settings.shell_hook_default_dd;
            let _ = set_default_drop_handler(enable_dd);
        }
        Ok(notes)
    }

    /// Testable form of [`Self::install_with_settings`]: the registry store is injected so the
    /// same Settings-to-registry mapping is verified without touching the live hive.
    pub fn install_with_settings_store(
        store: &mut dyn RegistryStore,
        executable_path: &str,
        settings: &crate::platform::Settings,
        shortcut_path: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let menu = Self::build_menu_with_settings(executable_path, settings);
        Self::install_menu(store, executable_path, &menu, shortcut_path)
    }

    /// Registers the context-menu verbs and the SendTo shortcut for a specific target executable
    /// path (used by `SuperCopySetup.exe` so context menus launch the installed `SuperCopy.exe`).
    pub fn install_for_executable(executable_path: &str) -> Result<(), String> {
        let sc_path = Self::send_to_shortcut_path();
        Self::install_with_options(
            &mut HiveRegistry::live(),
            executable_path,
            if sc_path.is_empty() {
                None
            } else {
                Some(sc_path.as_str())
            },
        )
    }

    /// Registers the context-menu verbs and the SendTo shortcut. Returns a display-ready error.
    ///
    /// Port of `ShellIntegration::Install`. This is the settings-less entry point used by
    /// `--install-shell`; the Settings-driven one is [`Self::install_with_settings`].
    pub fn install() -> Result<(), String> {
        let exe_path = get_executable_path()?;
        let sc_path = Self::send_to_shortcut_path();
        Self::install_with_options(
            &mut HiveRegistry::live(),
            &exe_path,
            if sc_path.is_empty() {
                None
            } else {
                Some(sc_path.as_str())
            },
        )
    }

    /// Removes every registered verb and the SendTo shortcut.
    ///
    /// Port of `ShellIntegration::Uninstall`.
    pub fn uninstall() -> Result<(), String> {
        let sc_path = Self::send_to_shortcut_path();
        let _ = set_default_drop_handler(false);
        Self::uninstall_with_options(
            &mut HiveRegistry::live(),
            if sc_path.is_empty() {
                None
            } else {
                Some(sc_path.as_str())
            },
        )
    }

    /// True when the per-user context-menu verbs are present.
    ///
    /// Port of `ShellIntegration::IsInstalled`.
    pub fn is_installed() -> bool {
        let sc_path = Self::send_to_shortcut_path();
        Self::is_installed_with_options(
            &HiveRegistry::live(),
            if sc_path.is_empty() {
                None
            } else {
                Some(sc_path.as_str())
            },
        )
    }

    // ---- Self-installation (`--install` / `--uninstall`) -------------------------------------

    /// `%LOCALAPPDATA%\Programs\SuperCopy` (empty when the environment variable is missing).
    pub fn installed_directory() -> String {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_default();
        if base.is_empty() {
            String::new()
        } else {
            format!("{base}\\Programs\\SuperCopy")
        }
    }

    /// `%LOCALAPPDATA%\Programs\SuperCopy\SuperCopy.exe`.
    pub fn installed_executable_path() -> String {
        let dir = Self::installed_directory();
        if dir.is_empty() {
            String::new()
        } else {
            crate::core::path_utils::combine_path(&dir, "SuperCopy.exe")
        }
    }

    /// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\SuperCopy.lnk`.
    pub fn start_menu_shortcut_path() -> String {
        let app_data = std::env::var("APPDATA").unwrap_or_default();
        if app_data.is_empty() {
            String::new()
        } else {
            format!("{app_data}\\Microsoft\\Windows\\Start Menu\\Programs\\SuperCopy.lnk")
        }
    }

    /// `%USERPROFILE%\Desktop\SuperCopy.lnk`, falling back to `OneDrive\Desktop` when the profile's
    /// Desktop folder is redirected.
    pub fn desktop_shortcut_path() -> String {
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        if profile.is_empty() {
            return String::new();
        }
        let desktop = format!("{profile}\\Desktop");
        if crate::core::path_utils::directory_exists(&desktop) {
            return format!("{desktop}\\SuperCopy.lnk");
        }
        let redirected = format!("{profile}\\OneDrive\\Desktop");
        if crate::core::path_utils::directory_exists(&redirected) {
            format!("{redirected}\\SuperCopy.lnk")
        } else {
            format!("{desktop}\\SuperCopy.lnk")
        }
    }

    /// `--install`: copy the running executable into the per-user Programs folder, register the
    /// Explorer verbs described by the CURRENT Settings, and create Start Menu (+ Desktop, when the
    /// Explorer integration master switch `shellEnabled` allows it) shortcuts pointing at the
    /// installed copy.
    ///
    /// Settings and jobs live under `%APPDATA%\SuperCopy` and are never moved or recreated here, so
    /// an install next to an existing settings file keeps the user's configuration.
    pub fn install_application(settings: &crate::platform::Settings) -> MaintenanceReport {
        Self::install_application_with_layout(&ApplicationLayout::live(), settings)
    }

    /// Testable form of [`Self::install_application`]: every path and the registry backend are
    /// injected so tests never touch the live registry, Start Menu, Desktop or SendTo folder.
    pub fn install_application_with_layout(
        layout: &ApplicationLayout,
        settings: &crate::platform::Settings,
    ) -> MaintenanceReport {
        let mut report = MaintenanceReport::new("install");

        // 1. Copy the executable first: without it no verb or shortcut can point anywhere real.
        let installed_exe = match Self::install_executable(&layout.source_exe, &layout.install_dir) {
            Ok(target) => {
                report.succeeded.push(format!(
                    "Copied \"{}\" to \"{target}\".",
                    layout.source_exe
                ));
                target
            }
            Err(error) => {
                report.errors.push(error);
                return report;
            }
        };

        // 2. Explorer verbs from the current Settings (not the settings-less copy/move set).
        let menu = Self::build_menu_with_settings(&installed_exe, settings);
        if menu.enabled {
            let mut store = layout.store();
            match Self::install_with_settings_store(
                store.as_mut(),
                &installed_exe,
                settings,
                layout.send_to_shortcut.as_deref(),
            ) {
                Ok(notes) => {
                    report.succeeded.push(format!(
                        "Registered {} Explorer entries from the current Settings ({} sub-menu group(s); SendTo shortcut {}).",
                        menu.verbs.len(),
                        menu.containers.len(),
                        if layout.send_to_shortcut.is_some() {
                            "created"
                        } else {
                            "skipped"
                        }
                    ));
                    report.notes.extend(notes);
                }
                Err(error) => report.errors.push(error),
            }
        } else {
            // Master switch off: the install is honest and leaves the registry untouched.
            report.notes.extend(menu.notes.clone());
        }

        // 3. The Start Menu shortcut is always created.
        match layout.start_menu_shortcut.as_deref() {
            Some(path) if !path.is_empty() => {
                match Self::create_application_shortcut(&installed_exe, path) {
                    Ok(()) => report
                        .succeeded
                        .push(format!("Created Start Menu shortcut \"{path}\".")),
                    Err(error) => report.errors.push(error),
                }
            }
            _ => report
                .errors
                .push("install: cannot determine the Start Menu shortcut path.".to_owned()),
        }

        // 4. Desktop shortcut only when the Explorer integration master switch allows it.
        if menu.enabled {
            match layout.desktop_shortcut.as_deref() {
                Some(path) if !path.is_empty() => {
                    match Self::create_application_shortcut(&installed_exe, path) {
                        Ok(()) => report
                            .succeeded
                            .push(format!("Created Desktop shortcut \"{path}\".")),
                        Err(error) => report.errors.push(error),
                    }
                }
                _ => report
                    .errors
                    .push("install: cannot determine the Desktop shortcut path.".to_owned()),
            }
        } else {
            report.notes.push(
                "Desktop shortcut skipped: Explorer integration (shellEnabled) is disabled in the current Settings."
                    .to_owned(),
            );
        }

        report.notes.push(
            "Settings and jobs under \"%APPDATA%\\SuperCopy\" were left untouched.".to_owned(),
        );
        report
    }

    /// Copies `source_exe` to `<install_dir>\SuperCopy.exe`.
    ///
    /// Copying the installed file over itself (running `--install` from the installed copy) is a
    /// successful no-op. A locked or read-only installed executable fails with a clear message that
    /// names the file and the likely cause instead of a bare OS error.
    pub fn install_executable(source_exe: &str, install_dir: &str) -> Result<String, String> {
        if source_exe.trim().is_empty() {
            return Err("install: cannot determine the running executable path.".to_owned());
        }
        if install_dir.trim().is_empty() {
            return Err("install: cannot determine %LOCALAPPDATA%\\Programs\\SuperCopy.".to_owned());
        }
        let target = crate::core::path_utils::combine_path(install_dir, "SuperCopy.exe");
        if crate::core::path_utils::is_same_path(source_exe, &target) {
            return Ok(target);
        }
        if let Err(error) = std::fs::create_dir_all(install_dir) {
            return Err(format!(
                "install: cannot create \"{install_dir}\": {error}"
            ));
        }
        if let Err(error) = std::fs::copy(source_exe, &target) {
            return Err(describe_write_failure(&target, &error));
        }
        Ok(target)
    }

    /// `--uninstall`: remove the Explorer verbs, the SendTo shortcut, the Start Menu and Desktop
    /// shortcuts, the installed executable and its folder.
    ///
    /// `%APPDATA%\SuperCopy` (settings, jobs, licence/activation state and logs) is deliberately
    /// left in place so a reinstall keeps the user's configuration; the report says so explicitly.
    pub fn uninstall_application() -> MaintenanceReport {
        Self::uninstall_application_with_layout(&ApplicationLayout::live())
    }

    /// Testable form of [`Self::uninstall_application`] with injected paths and registry backend.
    pub fn uninstall_application_with_layout(layout: &ApplicationLayout) -> MaintenanceReport {
        let mut report = MaintenanceReport::new("uninstall");

        // 1. Explorer verbs (including the grouping cascade) + SendTo shortcut.
        {
            let mut store = layout.store();
            match Self::uninstall_with_options(
                store.as_mut(),
                layout.send_to_shortcut.as_deref(),
            ) {
                Ok(()) => report.succeeded.push(
                    "Removed the Explorer context-menu verbs and the SendTo shortcut.".to_owned(),
                ),
                Err(error) => report.errors.push(error),
            }
        }

        // 2. Start Menu / Desktop shortcuts.
        for (label, path) in [
            ("Start Menu", layout.start_menu_shortcut.as_deref()),
            ("Desktop", layout.desktop_shortcut.as_deref()),
        ] {
            match path {
                Some(path) if !path.is_empty() => {
                    if !crate::core::path_utils::file_exists(path) {
                        report
                            .notes
                            .push(format!("{label} shortcut was not present (\"{path}\")."));
                    } else {
                        match remove_file_retrying(path) {
                            Ok(()) => report.succeeded.push(format!(
                                "Removed the {label} shortcut \"{path}\"."
                            )),
                            Err(error) => report.errors.push(format!(
                                "uninstall: cannot remove the {label} shortcut \"{path}\": {error}"
                            )),
                        }
                    }
                }
                _ => report
                    .notes
                    .push(format!("{label} shortcut path is unavailable; skipped.")),
            }
        }

        // 3. The installed executable and its folder.
        let exe = layout.installed_executable();
        if exe.is_empty() || layout.install_dir.is_empty() {
            report
                .errors
                .push("uninstall: cannot determine the installed application folder.".to_owned());
        } else if !crate::core::path_utils::file_exists(&exe)
            && !crate::core::path_utils::directory_exists(&layout.install_dir)
        {
            report
                .notes
                .push("The installed application folder was already absent.".to_owned());
        } else {
            let mut exe_failed = false;
            if crate::core::path_utils::file_exists(&exe) {
                match remove_file_retrying(&exe) {
                    Ok(()) => report
                        .succeeded
                        .push(format!("Removed the installed executable \"{exe}\".")),
                    Err(error) => {
                        report.errors.push(describe_remove_failure(&exe, &error));
                        exe_failed = true;
                    }
                }
            }
            if crate::core::path_utils::directory_exists(&layout.install_dir) {
                match std::fs::remove_dir_all(&layout.install_dir) {
                    Ok(()) => report.succeeded.push(format!(
                        "Removed the install folder \"{}\".",
                        layout.install_dir
                    )),
                    Err(error) => {
                        if !exe_failed {
                            report.errors.push(format!(
                                "uninstall: cannot remove \"{}\": {error}",
                                layout.install_dir
                            ));
                        }
                    }
                }
            }
        }

        report.notes.push(
            "Settings and jobs under \"%APPDATA%\\SuperCopy\" were left untouched (reinstalling keeps your configuration)."
                .to_owned(),
        );
        report
    }

    /// Creates (or replaces) a Start Menu/Desktop shortcut that launches `executable_path`.
    pub fn create_application_shortcut(
        executable_path: &str,
        shortcut_path: &str,
    ) -> Result<(), String> {
        create_shortcut_file(executable_path, shortcut_path, "", "SuperCopy")
    }

    /// Reads the target path stored in a `.lnk` file (used to verify installed shortcuts).
    pub fn shortcut_target(shortcut_path: &str) -> Result<String, String> {
        if shortcut_path.trim().is_empty() {
            return Err("shell: empty shortcut path.".to_owned());
        }
        // SAFETY: COM is initialized by the process entry point (and by the tests); every call
        // below follows the COM contract and the string buffers outlive their calls.
        unsafe {
            let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|error| format!("shell: cannot read \"{shortcut_path}\" (COM {error:?})."))?;
            let persist: IPersistFile = shell_link
                .cast()
                .map_err(|error| format!("shell: cannot query IPersistFile (COM {error:?})."))?;
            let wide = to_wide_null(shortcut_path);
            persist
                .Load(PCWSTR(wide.as_ptr()), STGM_READ)
                .map_err(|error| format!("shell: cannot load \"{shortcut_path}\" (COM {error:?})."))?;
            let mut buffer = [0u16; 32768];
            shell_link
                .GetPath(&mut buffer, std::ptr::null_mut(), 0)
                .map_err(|error| format!("shell: cannot read the target of \"{shortcut_path}\" (COM {error:?})."))?;
            let length = buffer
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(buffer.len());
            Ok(String::from_utf16_lossy(&buffer[..length]))
        }
    }

    /// Prints a maintenance report to the launching terminal (when there is one) and mirrors every
    /// line into the in-app debug console; returns the report's exit code so callers can return it.
    ///
    /// A GUI-subsystem process has no console of its own, so `--install`/`--uninstall` attach to the
    /// parent terminal when launched from one. Redirected stdout/stderr keep working for scripts.
    pub fn report_maintenance(report: &MaintenanceReport) -> i32 {
        let text = report.summary();
        for line in text.lines() {
            crate::platform::console::log_event("MAINTAIN", line);
        }
        // SAFETY: AttachConsole only affects this process; failure means there is no parent console.
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
        if report.is_ok() {
            println!("{text}");
        } else {
            eprintln!("{text}");
            println!("{text}");
        }
        report.exit_code()
    }
}

/// Which sub-menu switches are active.
#[derive(Debug, Clone, Copy)]
struct MenuGrouping {
    /// `shell_sub_menu`: group the right-click verbs.
    right_click: bool,
    /// `shell_dd_sub_menu`: group the drag/drop verbs.
    drag_drop: bool,
    /// `shell_no_top_win11`: group everything (the only way a registry-only build can keep the
    /// entries off the classic menu's top level).
    all: bool,
}

impl MenuGrouping {
    fn includes(&self, menu: VerbMenu) -> bool {
        if self.all {
            return true;
        }
        match menu {
            VerbMenu::RightClick => self.right_click,
            VerbMenu::DragDrop => self.drag_drop,
            VerbMenu::Both => self.right_click || self.drag_drop,
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Removes a file, retrying the transient "in use" failures an antivirus/indexer can cause while
/// it scans a freshly written `.lnk` or executable. Permanent errors are returned immediately.
fn remove_file_retrying(path: &str) -> Result<(), std::io::Error> {
    const ATTEMPTS: u32 = 10;
    let mut last_error = None;
    for attempt in 0..ATTEMPTS {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if matches!(error.raw_os_error(), Some(5) | Some(32) | Some(33)) => {
                last_error = Some(error);
                std::thread::sleep(std::time::Duration::from_millis(
                    50 * u64::from(attempt + 1),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::other("the file could not be removed")))
}

fn get_executable_path() -> Result<String, String> {
    let mut buffer = [0u16; 1024];
    // SAFETY: the buffer is live and its length is passed through the slice.
    let len = unsafe { GetModuleFileNameW(HMODULE(core::ptr::null_mut()), &mut buffer) };
    if len == 0 || len as usize >= buffer.len() {
        return Err("shell: cannot determine the executable path.".to_owned());
    }
    String::from_utf16(&buffer[..len as usize])
        .map_err(|_| "shell: executable path contains invalid UTF-16".to_owned())
}

fn registry_key_exists(root: HKEY, sub_key: &str) -> bool {
    let wide_sub_key = to_wide_null(sub_key);
    let mut key = HKEY::default();
    // SAFETY: the wide string and out-parameter live for the call.
    let status =
        unsafe { RegOpenKeyExW(root, PCWSTR(wide_sub_key.as_ptr()), 0, KEY_READ, &mut key) };
    if status != ERROR_SUCCESS {
        return false;
    }
    // SAFETY: `key` was opened by this function.
    unsafe {
        let _ = RegCloseKey(key);
    }
    true
}

fn write_registry_string(
    root: HKEY,
    sub_key: &str,
    value_name: &str,
    value: &str,
) -> Result<(), String> {
    let wide_sub_key = to_wide_null(sub_key);
    let mut key = HKEY::default();

    // SAFETY: the wide string and out-parameter live for the call.
    let status = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(wide_sub_key.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    };

    if status != ERROR_SUCCESS {
        return Err(format!("shell: cannot create '{sub_key}': {status:?}"));
    }

    let wide_val = to_wide_null(value);
    let wide_val_bytes = wide_val.len() * std::mem::size_of::<u16>();
    let wide_name = to_wide_null(value_name);
    let name_ptr = if value_name.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(wide_name.as_ptr())
    };

    // SAFETY: both buffers are live and their byte lengths match `wide_val_bytes`.
    let set_status = unsafe {
        RegSetValueExW(
            key,
            name_ptr,
            0,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                wide_val.as_ptr() as *const u8,
                wide_val_bytes,
            )),
        )
    };

    // SAFETY: `key` is owned by this function.
    unsafe {
        let _ = RegCloseKey(key);
    }

    if set_status != ERROR_SUCCESS {
        return Err(format!("shell: cannot write '{sub_key}': {set_status:?}"));
    }

    Ok(())
}

fn delete_registry_tree(root: HKEY, sub_key: &str) -> bool {
    let wide_sub_key = to_wide_null(sub_key);
    // SAFETY: the wide string lives for the call.
    let status = unsafe { RegDeleteTreeW(root, PCWSTR(wide_sub_key.as_ptr())) };
    status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND
}

pub const DRAG_DROP_DLL: &str = "SuperCopyShell.dll";
pub(crate) const DRAG_DROP_CLASS: &str = r"CLSID\{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}";
pub(crate) const DRAG_DROP_SERVER: &str = r"Software\Classes\CLSID\{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}\InprocServer32";
const DRAG_DROP_HANDLER: &str = r"Directory\shellex\DragDropHandlers\SuperCopy";
const DEFAULT_DROP_HANDLER: &str = r"Directory\shellex\DropHandler";

const RIGHT_DRAG_CLSID: &str = "{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}";

fn valid_right_drag_registration(handler: Option<&str>, server: Option<&std::path::Path>) -> bool {
    handler.is_some_and(|id| id.eq_ignore_ascii_case(RIGHT_DRAG_CLSID))
        && server.is_some_and(|dll| {
            dll.is_absolute()
                && dll.file_name().is_some_and(|name| name.eq_ignore_ascii_case(DRAG_DROP_DLL))
                && dll.is_file()
        })
}

/// Read the native Explorer registration even when Settings is a 32-bit process.
pub fn right_drag_installed() -> bool {
    use crate::platform::self_check::read_string_with_access;
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, KEY_READ, KEY_WOW64_64KEY};
    // Avoid registry and filesystem I/O on every Settings animation frame.
    thread_local! {
        static CACHE: std::cell::Cell<Option<(std::time::Instant, bool)>> = const { std::cell::Cell::new(None) };
    }
    CACHE.with(|cache| {
        if let Some((checked, installed)) = cache.get() {
            if checked.elapsed() < std::time::Duration::from_secs(5) {
                return installed;
            }
        }
        let read = |key: &str| read_string_with_access(HKEY_CLASSES_ROOT, key, "", KEY_READ | KEY_WOW64_64KEY);
        let handler = read(DRAG_DROP_HANDLER);
        let server = read(&format!(r"{DRAG_DROP_CLASS}\InprocServer32"));
        let installed = valid_right_drag_registration(handler.as_deref(), server.as_deref().map(std::path::Path::new));
        cache.set(Some((std::time::Instant::now(), installed)));
        installed
    })
}

pub fn register_drag_drop(dll: &std::path::Path) -> Result<(), String> {
    let dll = dll.to_str().filter(|_| dll.is_absolute() && dll.is_file())
        .ok_or("Invalid SuperCopy Explorer extension path")?;
    let mut registry = HiveRegistry::live();
    let server = format!("{DRAG_DROP_CLASS}\\InprocServer32");
    registry.set_string(&server, "ThreadingModel", "Apartment")?;
    registry.set_string(&server, "", dll)?;
    registry.set_string(DRAG_DROP_HANDLER, "", RIGHT_DRAG_CLSID)?;
    notify_shell_association_changed();
    Ok(())
}

pub fn set_default_drop_handler(enabled: bool) -> Result<(), String> {
    if enabled && !right_drag_installed() {
        return Err("SuperCopyShell.dll is not installed.".to_owned());
    }
    let mut registry = HiveRegistry::live();
    set_default_drop_handler_with_store(&mut registry, enabled)?;
    notify_shell_association_changed();
    Ok(())
}

pub fn set_default_drop_handler_with_store(
    store: &mut dyn RegistryStore,
    enabled: bool,
) -> Result<(), String> {
    if enabled {
        store.set_string(DEFAULT_DROP_HANDLER, "", RIGHT_DRAG_CLSID)?;
    } else if store
        .get_string(DEFAULT_DROP_HANDLER, "")
        .is_some_and(|val| val.eq_ignore_ascii_case(RIGHT_DRAG_CLSID))
    {
        store.delete_tree(DEFAULT_DROP_HANDLER)?;
    }
    Ok(())
}

pub(crate) fn unregister_drag_drop() -> Result<(), String> {
    let mut registry = HiveRegistry::live();
    let _ = set_default_drop_handler_with_store(&mut registry, false);
    registry.delete_tree(DRAG_DROP_HANDLER)?;
    registry.delete_tree(DRAG_DROP_CLASS)?;
    notify_shell_association_changed();
    Ok(())
}

fn notify_shell_association_changed() {
    // SAFETY: no preconditions; the notification only tells the shell to refresh its menu cache.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

/// Builds a display-ready message for a failed executable copy: names the file and the likely
/// Win32 cause (read-only/access denied vs. in use) instead of a bare OS error.
fn describe_write_failure(path: &str, error: &std::io::Error) -> String {
    let hint = match error.raw_os_error() {
        Some(5) => {
            "access denied ??the installed executable may be read-only or owned by another user"
        }
        Some(32) | Some(33) => {
            "the installed executable is in use ??close any running SuperCopy window and retry"
        }
        _ => "check that the file exists and is neither read-only nor in use",
    };
    format!("install: cannot write \"{path}\": {error} ({hint}).")
}

/// Same as [`describe_write_failure`], for the uninstall removal path.
fn describe_remove_failure(path: &str, error: &std::io::Error) -> String {
    let hint = match error.raw_os_error() {
        Some(5) => "access denied ??the installed executable may be read-only or owned by another user",
        Some(32) | Some(33) => {
            "the installed executable is in use ??close any running SuperCopy window (including this one) and retry"
        }
        _ => "check that the file is not read-only or in use",
    };
    format!("uninstall: cannot remove \"{path}\": {error} ({hint}).")
}

/// Creates (or replaces) a `.lnk` file at `shortcut_path` that launches `executable_path` with
/// `arguments` (an empty string for a plain application shortcut). Shared by the SendTo shortcut and
/// the `--install` Start Menu/Desktop shortcuts.
fn create_shortcut_file(
    executable_path: &str,
    shortcut_path: &str,
    arguments: &str,
    description: &str,
) -> Result<(), String> {
    if executable_path.trim().is_empty() {
        return Err("shell: cannot create a shortcut without a target executable.".to_owned());
    }
    if shortcut_path.trim().is_empty() {
        return Err("shell: cannot create a shortcut without a path.".to_owned());
    }
    if let Some(parent) = Path::new(shortcut_path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "shell: cannot create the shortcut folder \"{}\": {e}",
                    parent.display()
                )
            })?;
        }
    }

    // SAFETY: COM is initialized by the process entry point (and by the tests); every call below
    // follows the COM contract and the string buffers outlive their calls.
    unsafe {
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("shell: cannot create the shortcut (COM {e:?})."))?;

        let exe_wide = to_wide_null(executable_path);
        let args_wide = to_wide_null(arguments);
        let desc_wide = to_wide_null(description);

        shell_link
            .SetPath(PCWSTR(exe_wide.as_ptr()))
            .map_err(|e| format!("shell: SetPath failed: {e:?}"))?;
        shell_link
            .SetArguments(PCWSTR(args_wide.as_ptr()))
            .map_err(|e| format!("shell: SetArguments failed: {e:?}"))?;

        if let Some(parent) = Path::new(executable_path).parent() {
            if let Some(parent_str) = parent.to_str() {
                let parent_wide = to_wide_null(parent_str);
                let _ = shell_link.SetWorkingDirectory(PCWSTR(parent_wide.as_ptr()));
            }
        }

        let _ = shell_link.SetDescription(PCWSTR(desc_wide.as_ptr()));
        let _ = shell_link.SetIconLocation(PCWSTR(exe_wide.as_ptr()), 0);

        let persist: IPersistFile = shell_link
            .cast()
            .map_err(|e| format!("shell: cannot query IPersistFile (COM {e:?})."))?;

        let sc_wide = to_wide_null(shortcut_path);
        persist
            .Save(PCWSTR(sc_wide.as_ptr()), true)
            .map_err(|e| format!("shell: cannot save \"{shortcut_path}\" (COM {e:?})."))?;
    }

    Ok(())
}

fn create_send_to_shortcut(exe_path: &str, shortcut_path: &str) -> Result<(), String> {
    create_shortcut_file(exe_path, shortcut_path, "--sources", "SuperCopy")
}

// ---------------------------------------------------------------------------
// Unit tests (no live registry: MemoryRegistry only)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_drag_status_requires_matching_handler_and_existing_extension() {
        let dir = std::env::temp_dir().join(format!("sc-right-drag-test-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let dll = dir.join(DRAG_DROP_DLL);
        assert!(!valid_right_drag_registration(Some(RIGHT_DRAG_CLSID), Some(&dll)));
        std::fs::write(&dll, b"test fixture").unwrap();
        assert!(valid_right_drag_registration(Some(RIGHT_DRAG_CLSID), Some(&dll)));
        assert!(!valid_right_drag_registration(Some("other-handler"), Some(&dll)));
        assert!(!valid_right_drag_registration(None, Some(&dll)));
        assert!(!valid_right_drag_registration(Some(RIGHT_DRAG_CLSID), None));
        std::fs::remove_file(dll).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    use crate::platform::Settings;

    fn enabled_settings() -> Settings {
        let mut settings = Settings::defaults();
        settings.shell_enabled = true;
        settings
    }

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
        let root = ShellIntegration::registry_root();
        assert_eq!(root, "Software\\Classes");
        assert_eq!(ShellIntegration::target_count(), 4);
        assert_eq!(ShellIntegration::placeholder_for_target(2), "%V");
        assert_eq!(
            ShellIntegration::build_verb_key_path(false, 0),
            "*\\shell\\SuperCopy"
        );
        assert_eq!(
            ShellIntegration::build_verb_key_path(false, 2),
            "Directory\\Background\\shell\\SuperCopy"
        );
        assert_eq!(
            ShellIntegration::build_verb_key_path(true, 3),
            "Drive\\shell\\SuperMove"
        );
        assert_eq!(
            ShellIntegration::command_key_path(false, 0),
            "*\\shell\\SuperCopy\\command"
        );
        assert!(ShellIntegration::send_to_shortcut_path().contains("SuperCopy.lnk"));
        assert_eq!(ShellIntegration::build_send_to_arguments(), "--sources");
    }

    #[test]
    fn shell_verb_set_contains_both_copy_and_move_verbs_for_every_target() {
        let verbs = ShellIntegration::build_verbs("C:\\Tools\\SuperCopy.exe");
        assert_eq!(verbs.len(), 8);
        assert_eq!(
            verbs.iter().filter(|verb| verb.menu == VerbMenu::Both).count(),
            4
        );
        assert_eq!(
            verbs.iter().filter(|verb| verb.menu == VerbMenu::DragDrop).count(),
            4
        );
    }

    #[test]
    fn the_master_switch_disables_the_whole_menu() {
        let settings = Settings::defaults();
        assert!(!settings.shell_enabled);
        let menu = ShellIntegration::build_menu_with_settings("C:\\Tools\\SuperCopy.exe", &settings);
        assert!(!menu.enabled);
        assert!(menu.verbs.is_empty());
        assert!(menu.containers.is_empty());
        assert!(
            menu.notes.iter().any(|note| note.contains("shellEnabled=false")),
            "{:?}",
            menu.notes
        );
    }

    #[test]
    fn install_and_uninstall_round_trip_through_the_memory_store() {
        let mut store = MemoryRegistry::new();
        let exe = "C:\\Tools\\SuperCopy.exe";
        let settings = enabled_settings();

        let notes = ShellIntegration::install_with_settings_store(&mut store, exe, &settings, None)
            .expect("install through the in-memory store must succeed");
        assert!(notes.is_empty(), "{notes:?}");
        assert!(ShellIntegration::is_installed_with_options(&store, None));
        let command = store
            .value("*\\shell\\SuperCopy\\command", "")
            .expect("the copy verb command must be written");
        assert!(command.contains(exe));

        ShellIntegration::uninstall_with_options(&mut store, None).expect("uninstall must succeed");
        assert!(!ShellIntegration::is_installed_with_options(&store, None));
        assert_eq!(store.key_count(), 0);
    }

    #[test]
    fn a_disabled_menu_writes_nothing_at_all() {
        let mut store = MemoryRegistry::new();
        let mut settings = Settings::defaults();
        settings.shell_enabled = false;

        let notes = ShellIntegration::install_with_settings_store(
            &mut store,
            "C:\\Tools\\SuperCopy.exe",
            &settings,
            None,
        )
        .expect("a disabled install is not an error");
        assert!(!notes.is_empty());
        assert_eq!(store.key_count(), 0);
    }

    #[test]
    fn normalize_explorer_path_strips_verbatim_and_rejects_remote() {
        assert_eq!(
            normalize_explorer_path(r"\\?\C:\Users\test\file.txt"),
            Some(r"C:\Users\test\file.txt".to_owned())
        );
        assert_eq!(
            normalize_explorer_path(r"\\?\UNC\server\share\dir\"),
            Some(r"\\server\share\dir".to_owned())
        );
        assert_eq!(
            normalize_explorer_path("C:/Users/test/folder/"),
            Some(r"C:\Users\test\folder".to_owned())
        );
        assert_eq!(
            normalize_explorer_path("C:\\"),
            Some(r"C:\".to_owned())
        );
        assert_eq!(normalize_explorer_path("ftps://user@host/path"), None);
        assert_eq!(normalize_explorer_path("[分享碼傳送 (WAN)]"), None);
        assert_eq!(normalize_explorer_path("   "), None);
    }
}

/// Normalizes a raw local/UNC filesystem path for Windows Explorer (`/select` / `SHOpenFolderAndSelectItems`).
/// Returns `None` for empty strings, remote URLs, or display labels that are not filesystem paths.
pub fn normalize_explorer_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || crate::core::path_utils::is_remote_url(trimmed) {
        return None;
    }
    let stripped = if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        trimmed.to_owned()
    };
    let mut normalized = stripped.replace('/', "\\");
    // Must look like a drive path (`C:...`) or UNC path (`\\server\...`).
    let bytes = normalized.as_bytes();
    let is_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let is_unc = normalized.starts_with(r"\\") && normalized.len() > 2;
    if !is_drive && !is_unc {
        return None;
    }
    // Trim trailing backslashes except for drive root `C:\`.
    while normalized.ends_with('\\') && !(is_drive && normalized.len() == 3) {
        normalized.pop();
    }
    if is_drive && normalized.len() == 2 {
        normalized.push('\\');
    }
    Some(normalized)
}

/// Opens Windows Explorer and selects the target file or folder using `SHOpenFolderAndSelectItems`
/// (with `ShellExecuteW` fallback). Never falls back to Desktop on invalid/non-existent paths:
/// if the exact item no longer exists, opens the nearest existing ancestor directory; if no
/// valid local path exists, returns `false`.
pub fn reveal_in_explorer(
    hwnd: windows::Win32::Foundation::HWND,
    raw_path: &str,
) -> bool {
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let Some(clean) = normalize_explorer_path(raw_path) else {
        return false;
    };
    let pb = Path::new(&clean);

    // Drive root (e.g. `C:\`): open the drive directly.
    let is_drive_root = clean.len() == 3
        && clean.as_bytes()[0].is_ascii_alphabetic()
        && clean.as_bytes()[1] == b':'
        && clean.as_bytes()[2] == b'\\';
    if is_drive_root {
        if !pb.exists() {
            return false;
        }
        let exe: Vec<u16> = "explorer.exe\0".encode_utf16().collect();
        let arg: Vec<u16> = format!("\"{clean}\"\0").encode_utf16().collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        unsafe {
            let _ = ShellExecuteW(
                hwnd,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(exe.as_ptr()),
                PCWSTR::from_raw(arg.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
        return true;
    }

    // Existing file or folder: highlight it in its parent folder via SHOpenFolderAndSelectItems.
    if pb.exists() {
        let wide: Vec<u16> = clean.encode_utf16().chain(std::iter::once(0)).collect();
        let selected = unsafe {
            let pidl = ILCreateFromPathW(PCWSTR::from_raw(wide.as_ptr()));
            if !pidl.is_null() {
                let ok = SHOpenFolderAndSelectItems(pidl, None, 0).is_ok();
                ILFree(Some(pidl));
                ok
            } else {
                false
            }
        };
        if selected {
            return true;
        }
        // Fallback to ShellExecuteW with clean `/select,"<path>"`
        let exe: Vec<u16> = "explorer.exe\0".encode_utf16().collect();
        let arg: Vec<u16> = format!("/select,\"{clean}\"\0").encode_utf16().collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        unsafe {
            let _ = ShellExecuteW(
                hwnd,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(exe.as_ptr()),
                PCWSTR::from_raw(arg.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
        return true;
    }

    // Target no longer exists: walk up to nearest existing ancestor directory.
    let mut cur = pb.parent();
    while let Some(dir) = cur {
        if dir.is_dir() {
            let dir_str = dir.to_string_lossy();
            let exe: Vec<u16> = "explorer.exe\0".encode_utf16().collect();
            let arg: Vec<u16> = format!("\"{dir_str}\"\0").encode_utf16().collect();
            let verb: Vec<u16> = "open\0".encode_utf16().collect();
            unsafe {
                let _ = ShellExecuteW(
                    hwnd,
                    PCWSTR::from_raw(verb.as_ptr()),
                    PCWSTR::from_raw(exe.as_ptr()),
                    PCWSTR::from_raw(arg.as_ptr()),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
            return true;
        }
        cur = dir.parent();
    }

    false
}
