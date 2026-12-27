//! Native bidirectional Android Quick Share (Google Nearby Share) implementation.
//!
//! Clean-room MIT pure-Rust + Windows CNG/WinRT implementation:
//! - [`mdns`]: `_FC9F5ED42C8A._tcp.local.` service advertisement & discovery (`mdns-sd`)
//! - [`ble`]: Optional Windows 10+ BLE `0xFE2C` Fast Initiation wake trigger (Win7-safe guard)
//! - [`proto`]: Compact Protobuf codec for Nearby Connections & Sharing frames
//! - [`ukey2`]: UKEY2 P-256 ECDH handshake + `D2DConnectionContextV1` (`AES-256-CBC` + `HMAC-SHA256`)
//! - [`transfer`]: Receiver server + sender client with non-clobbering atomic staging

pub mod ble;
pub mod mdns;
pub mod proto;
pub mod transfer;
pub mod ukey2;

pub use ble::QuickShareBleWake;
pub use mdns::{QuickShareDeviceType, QuickSharePeer};
pub use proto::guess_mime_type as guess_mime_type_compat;
pub use transfer::{
    bind_quick_share_listener, safe_unique_dest_path, sanitize_incoming_filename,
    send_files_to_quick_share_peer, QuickShareApprovalFn, QuickShareEvent, QuickShareEventFn,
    QuickShareIncomingOffer, QuickShareQrSession, QuickShareServer, QUICK_SHARE_PORT_MAX,
    QUICK_SHARE_PORT_MIN,
};
