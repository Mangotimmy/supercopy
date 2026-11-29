//! Shared tokio runtime for the WAN share-code NAT pipeline and the multi-path TCP handshake
//! race (`src/net_transfer/async_rt.rs`).
//!
//! The rest of SuperCopy (copy engine, LAN service, UI) stays synchronous: this runtime only hosts
//! the small network helpers that benefit from timers and concurrent connection attempts.

use std::future::Future;
use std::sync::OnceLock;
use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Process-wide multi-threaded runtime (`supercopy-net` workers).
///
/// Two workers are enough: the runtime runs at most one receiver race plus one share-code NAT
/// session at a time, and all protocol work is delegated to `spawn_blocking`.
pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("supercopy-net")
            .enable_all()
            .build()
            .expect("failed to start the SuperCopy network runtime")
    })
}

/// Runs a future to completion on the shared runtime.
///
/// Must not be called from inside a runtime thread (the NAT/tunnel tasks never do; the sync
/// sender/receiver/UI threads are the only callers).
pub fn block_on<F: Future>(future: F) -> F::Output {
    runtime().block_on(future)
}
