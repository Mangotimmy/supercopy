//! Graceful shutdown on Ctrl-C (Windows console control event) or SIGINT /
//! SIGTERM (Unix), without pulling in a signal-handling crate.
//!
//! The OS handler only flips an atomic flag (async-signal-safe). A watcher
//! thread copies that into the `Arc<AtomicBool>` the server loop owns, which
//! then stops accepting, drains connections and releases the data-directory
//! lock.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

static SIGNAL_RECEIVED: AtomicBool = AtomicBool::new(false);

/// Install the platform handler and start the watcher thread. Returns an error
/// if the OS refuses the handler; the server keeps running either way.
pub fn install(flag: Arc<AtomicBool>) -> io::Result<()> {
    install_platform()?;
    std::thread::Builder::new()
        .name("supercopy-license-shutdown".to_string())
        .spawn(move || loop {
            if SIGNAL_RECEIVED.load(Ordering::SeqCst) {
                flag.store(true, Ordering::SeqCst);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        })?;
    Ok(())
}

/// Test hook: simulate the signal without touching the OS handler.
pub fn request_shutdown() {
    SIGNAL_RECEIVED.store(true, Ordering::SeqCst);
}

#[cfg(windows)]
fn install_platform() -> io::Result<()> {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }

    extern "system" fn handler(_ctrl_type: u32) -> i32 {
        SIGNAL_RECEIVED.store(true, Ordering::SeqCst);
        1 // handled: skip the default termination and let main drain
    }

    let ok = unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn install_platform() -> io::Result<()> {
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    const SIG_ERR: usize = usize::MAX;

    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }

    extern "C" fn handler(_signum: i32) {
        SIGNAL_RECEIVED.store(true, Ordering::SeqCst);
    }

    let address = handler as usize;
    unsafe {
        if signal(SIGINT, address) == SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        if signal(SIGTERM, address) == SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
