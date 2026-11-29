//! Network-Aware Auto-Pause Monitor (Feature #17).
//!
//! Monitors reachability of a remote endpoint (TCP host:port or UNC share) on a lightweight
//! background thread. When connectivity drops for `failure_threshold` consecutive probes, it
//! triggers the pause callback (`engine.pause()`); once connectivity returns, it automatically
//! triggers the resume callback (`engine.resume()`). RAII `Drop` cleanly stops and joins the
//! monitor thread with zero thread leaks.

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::core::path_utils::directory_exists;
use crate::core::remote::RemoteEndpoint;

/// Target that [`NetworkGuard`] periodically probes for reachability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkTarget {
    /// TCP host and port (FTP/FTPS, SFTP, WebDAV, NFSv3).
    Tcp { host: String, port: u16 },
    /// Windows UNC share root (`\\server\share`).
    UncShare { root: String },
}

impl NetworkTarget {
    /// Infers a probe target from a source or destination path/URL, returning `None` for local
    /// fixed/removable drives.
    pub fn from_path(path: &str) -> Option<Self> {
        match RemoteEndpoint::parse(path) {
            RemoteEndpoint::Ftp { host, port, .. }
            | RemoteEndpoint::WebDav { host, port, .. }
            | RemoteEndpoint::Sftp { host, port, .. }
            | RemoteEndpoint::Nfs3 { host, port, .. } => Some(Self::Tcp { host, port }),
            RemoteEndpoint::Local(_) | RemoteEndpoint::Nfs(_) => {
                let root = crate::core::fs_extra::volume_root(path);
                if root.starts_with("\\\\") {
                    Some(Self::UncShare { root })
                } else {
                    None
                }
            }
        }
    }

    /// Performs a single bounded reachability probe.
    pub fn probe(&self, timeout: Duration) -> bool {
        match self {
            Self::Tcp { host, port } => {
                let addr_str = format!("{host}:{port}");
                let Ok(mut addrs) = addr_str.to_socket_addrs() else {
                    return false;
                };
                if let Some(addr) = addrs.next() {
                    TcpStream::connect_timeout(&addr, timeout).is_ok()
                } else {
                    false
                }
            }
            Self::UncShare { root } => directory_exists(root),
        }
    }
}

/// Configuration for [`NetworkGuard`].
#[derive(Debug, Clone, Copy)]
pub struct NetworkMonitorConfig {
    pub poll_interval: Duration,
    pub probe_timeout: Duration,
    /// Number of consecutive failed probes before auto-pausing (prevents flapping).
    pub failure_threshold: u32,
}

impl Default for NetworkMonitorConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(2),
            probe_timeout: Duration::from_secs(2),
            failure_threshold: 2,
        }
    }
}

/// RAII background monitor that auto-pauses on network drop and auto-resumes on reconnect.
pub struct NetworkGuard {
    stop: Arc<AtomicBool>,
    paused_by_monitor: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl NetworkGuard {
    /// Starts monitoring with a custom `probe_fn` (used by both production targets and
    /// deterministic unit/integration tests).
    pub fn start_with_probe<P, FPause, FResume>(
        config: NetworkMonitorConfig,
        mut probe_fn: P,
        mut on_pause: FPause,
        mut on_resume: FResume,
    ) -> Self
    where
        P: FnMut() -> bool + Send + 'static,
        FPause: FnMut() + Send + 'static,
        FResume: FnMut() + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let paused_by_monitor = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let paused_bg = Arc::clone(&paused_by_monitor);
        let threshold = config.failure_threshold.max(1);

        let handle = thread::Builder::new()
            .name("supercopy-net-monitor".to_owned())
            .spawn(move || {
                let mut consecutive_failures = 0u32;
                while !stop_bg.load(Ordering::Acquire) {
                    let online = probe_fn();
                    if online {
                        consecutive_failures = 0;
                        if paused_bg.swap(false, Ordering::SeqCst) {
                            on_resume();
                        }
                    } else {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        if consecutive_failures >= threshold
                            && !paused_bg.swap(true, Ordering::SeqCst)
                        {
                            on_pause();
                        }
                    }

                    // Sleep in short slices so Drop stops the thread promptly.
                    let mut remaining = config.poll_interval;
                    let slice = Duration::from_millis(25);
                    while !remaining.is_zero() && !stop_bg.load(Ordering::Acquire) {
                        let step = remaining.min(slice);
                        thread::sleep(step);
                        remaining = remaining.saturating_sub(step);
                    }
                }
            })
            .ok();

        Self {
            stop,
            paused_by_monitor,
            handle,
        }
    }

    /// Starts monitoring a real [`NetworkTarget`].
    pub fn start<FPause, FResume>(
        target: NetworkTarget,
        config: NetworkMonitorConfig,
        on_pause: FPause,
        on_resume: FResume,
    ) -> Self
    where
        FPause: FnMut() + Send + 'static,
        FResume: FnMut() + Send + 'static,
    {
        let timeout = config.probe_timeout;
        Self::start_with_probe(config, move || target.probe(timeout), on_pause, on_resume)
    }

    /// True while the monitor currently holds the transfer paused due to a network drop.
    pub fn is_paused_by_network(&self) -> bool {
        self.paused_by_monitor.load(Ordering::SeqCst)
    }

    /// Stops and joins the monitor thread immediately.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for NetworkGuard {
    fn drop(&mut self) {
        self.stop_inner();
    }
}
