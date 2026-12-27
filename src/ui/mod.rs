//! Win32 + Direct2D presentation layer (port of `src/ui/`).
//!
//! The module list is fixed by the Phase 0 scaffold. `theme`, `layout` and `renderer` mirror the
//! contract in `docs/ui-redesign/02-design-system.md`; `main_window` owns the native window and
//! the worker->UI `PostMessage` bridge; `dialogs`/`settings_dialog` own every modal surface.

pub mod accessibility;
pub mod background;
pub mod conflict_prompt;
pub mod liquid_glass;
pub mod d2d_backend;
pub mod dark_controls;
pub mod dialogs;
pub mod ffi_safety;
pub mod fluent_dialog;
pub mod fluent_menu;
pub mod fluent_pickers;
pub mod font_dialog;
pub mod ftp_advanced_dialog;
pub mod ftp_dialog;
pub mod host_key;
pub mod i18n;
pub mod job_dialog;
pub mod layout;
pub mod license_dialog;
pub mod list_editor_dialog;
pub mod live2d_cubism;
pub mod main_window;
pub mod mount_dialog;
pub mod mounts;
pub mod puppet;
pub mod remote_folder_picker;
pub mod remote_protocol_ui;
pub mod renderer;
pub mod seasonal_decor;
mod win_compat;
pub mod search;
pub mod settings_dialog;
pub mod settings_view;
pub mod sfx_window;
pub mod shell_icons;
pub mod text_fit;
pub mod theme;
pub mod welcome_wizard;
pub mod whats_new_dialog;

pub use layout::{HitResult, Layout, UiHit};
pub use main_window::{CommandLineOptions, MainWindow};
pub use renderer::{ButtonKind, Renderer, RowSource, RowView, ThemeMode, UiModel, UiState};
