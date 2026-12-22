//! Native bidirectional LocalSend v2 implementation (iPhone / iPad / Mac / Android / Linux).
//!
//! Zero external crates: uses UDP multicast `224.0.0.167:53317` + HTTP/1.1 over native
//! Windows Schannel self-signed HTTPS (with automatic same-port HTTP fallback).

pub mod client;
pub mod protocol;
pub mod server;

pub use client::{cancel_session, register_with_peer, send_files_to_localsend_peer};
pub use protocol::{
    LocalSendDeviceInfo, LocalSendFileInfo, LocalSendPeer, LOCALSEND_DEFAULT_PORT,
    LOCALSEND_MULTICAST_ADDR,
};
pub use server::{
    LocalSendApprovalFn, LocalSendEvent, LocalSendEventFn, LocalSendIncomingOffer, LocalSendServer,
};
