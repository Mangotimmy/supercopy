//! Native Windows TCP socket performance tuning (TCP_NODELAY, 4 MiB buffers, and Windows 11 BBRv2).
//!
//! 100% Win7 SP1 through Win11 safe: requesting BBRv2 via `WSAIoctl(SIO_TCP_SET_CONGESTION_ALGORITHM)`
//! gracefully falls back to the OS default congestion control (CUBIC / CTCP) on older Windows builds
//! without failing the connection.

use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;

use windows::Win32::Networking::WinSock::{
    setsockopt, WSAIoctl, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF,
};

/// Result of attempting to tune a P2P TCP socket.
#[derive(Debug, Clone, Copy, Default)]
pub struct TcpTuningReport {
    pub nodelay: bool,
    pub buffers_4mb: bool,
    pub bbr_enabled: bool,
}

/// Applies low-latency + high-throughput tuning to a P2P TCP stream:
/// - `TCP_NODELAY = true` (zero Nagle stall for small control frames / ACKs)
/// - `SO_SNDBUF` / `SO_RCVBUF = 4 MiB` (fills high-BDP WAN pipes)
/// - Windows 11 native `bbr2` / `bbr` congestion control via `WSAIoctl` (graceful fallback on Win7-10)
pub fn apply_optimal_tcp_socket_tuning(stream: &TcpStream) -> TcpTuningReport {
    let mut report = TcpTuningReport::default();
    report.nodelay = stream.set_nodelay(true).is_ok();

    let raw = stream.as_raw_socket();
    let sock = SOCKET(raw as usize);
    let buf_size: i32 = 4 * 1024 * 1024;
    let buf_bytes = buf_size.to_ne_bytes();
    let snd_ok = unsafe { setsockopt(sock, SOL_SOCKET, SO_SNDBUF, Some(&buf_bytes)) == 0 };
    let rcv_ok = unsafe { setsockopt(sock, SOL_SOCKET, SO_RCVBUF, Some(&buf_bytes)) == 0 };
    report.buffers_4mb = snd_ok && rcv_ok;

    // SIO_TCP_SET_CONGESTION_ALGORITHM (Windows 11 22H2+): try "bbr2" first, then "bbr".
    // Older Windows versions return WSAEOPNOTSUPP / WSAEINVAL and keep their default algorithm safely.
    const SIO_TCP_SET_CONGESTION_ALGORITHM: u32 = 0x9800_0016;
    for algo in [b"bbr2\0".as_slice(), b"bbr\0".as_slice()] {
        let mut bytes_returned: u32 = 0;
        let rc = unsafe {
            WSAIoctl(
                sock,
                SIO_TCP_SET_CONGESTION_ALGORITHM,
                Some(algo.as_ptr() as *const _),
                algo.len() as u32,
                None,
                0,
                &mut bytes_returned,
                None,
                None,
            )
        };
        if rc == 0 {
            report.bbr_enabled = true;
            break;
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn tcp_tuning_never_panics_on_loopback_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client = TcpStream::connect(addr).expect("connect");
        let report = apply_optimal_tcp_socket_tuning(&client);
        assert!(report.nodelay);
    }
}
