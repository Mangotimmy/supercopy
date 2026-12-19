//! Read back negotiated socket settings. Congestion control is managed by Windows.
use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;
use windows::Win32::Networking::WinSock::{getsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF};

#[derive(Debug, Clone, Copy, Default)]
pub struct TcpTuningReport {
    pub nodelay: bool,
    pub send_bytes: Option<i32>,
    pub receive_bytes: Option<i32>,
}

pub fn apply_optimal_tcp_socket_tuning(stream: &TcpStream) -> TcpTuningReport {
    use super::striped_transport::{configure_high_bdp_tcp_stream, MAX_HIGH_BDP_SOCKET_BUF_BYTES};
    configure_high_bdp_tcp_stream(stream, 30, MAX_HIGH_BDP_SOCKET_BUF_BYTES);
    let sock = SOCKET(stream.as_raw_socket() as usize);
    let query = |option| {
        let mut value = 0i32;
        let mut size = 4;
        // SAFETY: optval points at a writable i32 for the duration of getsockopt.
        let rc = unsafe { getsockopt(sock, SOL_SOCKET, option,
            windows::core::PSTR((&mut value as *mut i32).cast()), &mut size) };
        (rc == 0 && size == 4).then_some(value)
    };
    TcpTuningReport {
        nodelay: stream.nodelay().unwrap_or(false),
        send_bytes: query(SO_SNDBUF),
        receive_bytes: query(SO_RCVBUF),
    }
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
        assert!(report.send_bytes.unwrap_or(0) > 0 && report.receive_bytes.unwrap_or(0) > 0);
    }
}
