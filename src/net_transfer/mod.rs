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
pub mod discovery;
pub mod engine;
pub mod firewall;
pub mod mmap_cache;
pub mod nat;
pub mod protocol;
pub mod share_code;
pub mod tunnel;
pub mod udp_transport;
pub mod web_remote;
