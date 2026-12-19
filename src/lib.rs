//! SuperCopy — native Windows file copy/move tool (Rust port of the Win32 + Direct2D original).
//!
//! Layer contract (mirrors DESIGN.md section 6 and the C++ tree):
//!
//! ```text
//! src/core/     UI-free engine: types, RAII handles, path/metadata helpers, conflict policy,
//!               job queue, parallel copy engine, engine state machine. No HWND/D2D/UI calls.
//! src/platform/ Win32 platform services: settings persistence, Explorer integration, updater,
//!               notification-area icon.
//! src/ui/       Win32 + Direct2D: theme tokens, layout, renderer, dialogs, settings dialog,
//!               main window and the process entry point (`ui::main_window::run`).
//! ```
//!
//! The `mod` declarations in this file and in each `mod.rs` are fixed by the Phase 0 scaffold.
//! Module implementations live in the individual files and may be filled in without changing the
//! module tree or the public re-exports.

pub mod core;
pub mod net_transfer;
pub mod p2p;
pub mod platform;
pub mod ui;
