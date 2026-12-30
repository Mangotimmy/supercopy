//! Win32 platform services (no Direct2D/UI-thread code).
//!
//! The C++ tree keeps `Settings` under `src/core/` and `TrayIcon` under `src/ui/`; this port
//! groups both with the other OS integration points so `ui/` stays rendering/windowing only.
//! The module list is fixed by the Phase 0 scaffold.

pub mod activation;
pub mod agent_cli;
pub mod autostart;
pub mod block_clone;
pub mod console;
pub mod cpu_info;
pub mod crash_guard;
pub mod defender;
pub mod device_profiles;
pub mod diagnostics;
pub mod disk_space;
pub mod drives;
pub mod file_history;
pub mod folder_watch;
pub mod gpu_compute;
pub mod hotkey;
pub mod instance;
pub mod ioring_rio;
pub mod jobs;
pub mod jumplist;
pub mod license;
pub mod network_monitor;
pub mod portable;
pub mod recent_folders;
pub mod security;
pub mod self_check;
pub mod session;
pub mod settings;
pub mod setup_support;
pub mod shell;
pub mod smb_discovery;
pub mod speed;
pub mod taskbar_power;
pub mod topology;
pub mod toast;
pub mod tray;
pub mod troubleshooter;
pub mod uninstall;
pub mod updater;
pub mod virtual_dnd;
pub mod vss;
pub mod webhook;

pub use block_clone::{try_block_clone_file, volume_supports_block_cloning};
pub use console::{close_console, console_write, is_console_open, open_console, toggle_console};
pub use disk_space::{check_disk_space_sufficiency, get_available_free_space};
pub use jobs::{JobDefinition, load_jobs, save_jobs};
pub use security::{is_process_elevated, relaunch_elevated};
pub use settings::{Settings, SettingsResult};
pub use topology::{HddMode, is_same_physical_drive};
pub use updater::{UpdateInfo, Updater, UpdaterCancel};
