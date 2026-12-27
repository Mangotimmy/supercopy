//! Resilient Native Win32 Point-to-Point (P2P) LAN File Transfer (`src/net_transfer/`).
//!
//! 100% Native Rust `std` + `windows = "0.58"` implementation with zero external crates:
//! - [`protocol`]: 16-byte little-endian binary packet framing (`"SC"` v1), Win32 CNG SHA-256,
//!   zero-allocation 64 KiB streaming, and hand-written JSON manifest serialization.
//! - [`discovery`]: Dynamic TCP port binding (`53318..=53350`), Win32 `GetAdaptersAddresses`
//!   virtual adapter filtering, and UDP multicast (`224.0.0.167:53318`) discovery.
//! - [`firewall`]: COM `INetFwPolicy2` inbound firewall status check and UAC one-click `netsh` fix.
//! - [`engine`]: Multi-stream parallel TCP transfer pool (`4..=8` workers), 4-digit PIN pairing,
//!   `.scpart` breakpoint resume, sleep prevention (`SetThreadExecutionState`), and AV lock retry.

pub mod async_rt;
pub mod birthday_nat;
pub mod clipboard_portal;
pub mod discovery;
pub mod duplex_session;
pub(crate) mod transfer_archive;
mod remote_sources;
pub mod engine;
pub mod firewall;
pub mod google_account;
pub mod google_drive;
pub mod http_fallback;
pub mod local_tls;
pub mod localsend;
pub mod mesh_swarm;
pub mod mobile_share;
pub mod mmap_cache;
pub mod multipath_nic;
pub mod nat;
pub mod ntdll_compress;
pub mod protocol;
pub mod quick_share;
pub mod share_code;
pub mod small_file_batch;
pub mod striped_transport;
pub mod tcp_tuning;
pub mod tunnel;
pub mod udp_transport;
pub mod v3_session;
pub mod wan_crypto;
pub mod web_remote;
pub mod webdav_mount;
