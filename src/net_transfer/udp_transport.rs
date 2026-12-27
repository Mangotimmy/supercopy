//! Native Win32 Reliable-UDP (RUDP) High-Speed LAN Transport (`src/net_transfer/udp_transport.rs`).
//!
//! 100% Native Rust `std::net::UdpSocket` + `windows = "0.58"` WinSock (`SO_RCVBUF` / `SO_SNDBUF`)
//! and Win32 CNG SHA-256 verification. Zero external crates.
//!
//! Wire Protocol:
//! - [`UdpDataHeader`] (16 bytes, little-endian):
//!   - `magic: [u8; 2]` = `[0x53, 0x55]` (`"SU"`)
//!   - `flags: u8` (`FLAG_DATA = 0x01`, `FLAG_EOF = 0x02`, `FLAG_PROBE = 0x04`)
//!   - `reserved: u8` = `0`
//!   - `file_id: u32`
//!   - `seq_num: u32`
//!   - `payload_len: u16`
//!   - `window_hint: u16`
//! - [`UdpSackPacket`] (20 bytes, little-endian):
//!   - `magic: [u8; 2]` = `[0x53, 0x41]` (`"SA"`)
//!   - `flags: u8` (`FLAG_SACK = 0x01`, `FLAG_EOF_ACK = 0x02`, `FLAG_PROBE_ACK = 0x04`)
//!   - `window_free: u8`
//!   - `file_id: u32`
//!   - `base_seq: u32` (cumulative ACK: all packets with `seq < base_seq` are received and flushed)
//!   - `sack_bitmap: u64` (bit `k` in `0..64` is `1` if `base_seq + k` is already buffered)

use crate::net_transfer::protocol::CngSha256;
use crate::platform::settings::Settings;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Networking::WinSock::{
    setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF,
};

pub const UDP_DATA_MAGIC: [u8; 2] = [0x53, 0x55]; // "SU"
pub const UDP_SACK_MAGIC: [u8; 2] = [0x53, 0x41]; // "SA"
pub const UDP_DATA_HEADER_LEN: usize = 16;
pub const UDP_SACK_PACKET_LEN: usize = 20;

pub const UDP_FLAG_DATA: u8 = 0x01;
pub const UDP_FLAG_EOF: u8 = 0x02;
pub const UDP_FLAG_PROBE: u8 = 0x04;

pub const SACK_FLAG_ACK: u8 = 0x01;
pub const SACK_FLAG_EOF_ACK: u8 = 0x02;
pub const SACK_FLAG_PROBE_ACK: u8 = 0x04;

/// Maximum parallel worker connections supported across TCP, UDP (RUDP), and Hybrid TCP+UDP modes.
pub const MAX_PARALLEL_STREAMS: u32 = 128;
/// Aggregate kernel socket buffer budget across all concurrent streams (`64 MiB`) to prevent
/// exhausting Windows non-paged pool (`WSAENOBUFS`) when running up to 128 parallel sockets.
pub const MAX_AGGREGATE_SOCKET_BUF_BYTES: usize = 64 * 1024 * 1024;

/// Computes a safe per-socket `SO_SNDBUF` / `SO_RCVBUF` size (in bytes) for `stream_count`
/// concurrent sockets while respecting the `64 MiB` aggregate kernel buffer budget.
pub fn scaled_socket_buf_bytes(
    stream_count: usize,
    requested_per_stream: i32,
    min_per_stream: i32,
) -> i32 {
    let n = stream_count.max(1);
    let min_b = min_per_stream.max(64 * 1024);
    let req_b = requested_per_stream.max(min_b);
    let budget_per_stream = (MAX_AGGREGATE_SOCKET_BUF_BYTES / n).min(i32::MAX as usize) as i32;
    budget_per_stream.min(req_b).max(min_b)
}

/// Runtime configuration for P2P LAN & RUDP transfers, mapped from the 20 settings in `Settings`.
#[derive(Debug, Clone)]
pub struct LanTransferConfig {
    /// 1. `"auto"`, `"duplex"`, `"hybrid"` (simultaneous TCP+UDP), `"udp"`, or `"tcp"`.
    pub transport_mode: String,
    /// 2. Fall back to multi-stream TCP automatically when UDP is blocked.
    pub udp_fallback_tcp: bool,
    /// 3. Base listener port (`53318` default).
    pub base_port: u16,
    /// Fixed WAN share-code port reserved by the LAN listener (never bound by it).
    pub share_code_port: u16,
    /// 4. Number of parallel worker streams (`1..=128`).
    pub parallel_streams: u32,
    /// 5. RUDP MTU payload size in bytes (`1200..=8192`, default `1400`).
    pub udp_mtu_payload: u32,
    /// 6. RUDP sliding window size in packets (`16..=128`, default `64`).
    pub udp_window_size: u32,
    /// 7. Kernel UDP socket buffer size in MiB (`2..=32`, default `8`).
    pub udp_socket_buf_mb: u32,
    /// 8. RUDP SACK retransmission timeout in milliseconds (`10..=100`, default `25`).
    pub udp_sack_timeout_ms: u32,
    /// 9. RUDP maximum retransmission retries per window (`5..=50`, default `10`).
    pub udp_max_retries: u32,
    /// 10. Bandwidth cap in Mbps (`0` = unlimited).
    pub udp_rate_limit_mbps: u32,
    /// 11. Enable UDP multicast discovery (`224.0.0.167`).
    pub multicast_enable: bool,
    /// 12. Discovery beacon interval in seconds (`1..=10`, default `2`).
    pub beacon_interval_sec: u32,
    /// 13. Strictly exclude virtual network adapters (WSL, Hyper-V, Docker, VPN).
    pub filter_virtual_nic: bool,
    /// 14. Require 4-digit pairing PIN verification.
    pub require_pin: bool,
    /// 15. Auto-accept incoming transfers from trusted peers/matching PIN on local subnet.
    pub auto_accept_trusted: bool,
    /// 15b. Receive confirmation: `"ask"`, `"trusted"`, or `"auto"`.
    pub receive_confirm: String,
    /// 16. Enforce Win32 CNG SHA-256 verification after every file.
    pub sha256_verify: bool,
    /// 17. Enable `.scpart` atomic staging and breakpoint resume.
    pub resume_scpart: bool,
    /// 18. Pre-allocate destination file space before writing.
    pub preallocate_file: bool,
    /// 19. Prevent OS sleep/standby during active LAN transfers.
    pub prevent_sleep: bool,
    /// 20. Auto-check Windows Firewall status on startup.
    pub auto_firewall: bool,
}

impl Default for LanTransferConfig {
    fn default() -> Self {
        Self::from_settings(&Settings::defaults())
    }
}

impl LanTransferConfig {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            transport_mode: s.lan_transport_mode.clone(),
            udp_fallback_tcp: s.lan_udp_fallback_tcp,
            base_port: s.lan_tcp_port.clamp(1024, 65000),
            share_code_port: s.lan_share_code_port.clamp(1024, 65000),
            parallel_streams: s.lan_parallel_streams.clamp(1, MAX_PARALLEL_STREAMS),
            udp_mtu_payload: s.lan_udp_mtu_payload.clamp(512, 8192),
            udp_window_size: s.lan_udp_window_size.clamp(8, 128),
            udp_socket_buf_mb: s.lan_udp_socket_buf_mb.clamp(1, 64),
            udp_sack_timeout_ms: s.lan_udp_sack_timeout_ms.clamp(5, 500),
            udp_max_retries: s.lan_udp_max_retries.clamp(1, 100),
            udp_rate_limit_mbps: s.lan_udp_rate_limit_mbps,
            multicast_enable: s.lan_multicast_enable,
            beacon_interval_sec: s.lan_beacon_interval_sec.clamp(1, 60),
            filter_virtual_nic: s.lan_filter_virtual_nic,
            require_pin: s.lan_require_pin,
            auto_accept_trusted: s.lan_auto_accept_trusted,
            receive_confirm: s.lan_receive_confirm.clone(),
            sha256_verify: s.lan_sha256_verify,
            resume_scpart: s.lan_resume_scpart,
            preallocate_file: s.lan_preallocate_file,
            prevent_sleep: s.lan_prevent_sleep,
            auto_firewall: s.lan_auto_firewall,
        }
    }

    pub fn is_hybrid(&self) -> bool {
        self.transport_mode.eq_ignore_ascii_case("hybrid")
    }

    pub fn prefers_udp(&self) -> bool {
        matches!(self.transport_mode.as_str(), "udp" | "auto" | "hybrid")
    }

    /// Returns whether worker lane `worker_idx` should attempt RUDP (UDP) before TCP.
    /// In `"hybrid"` mode, even lanes (`0, 2, 4, ...`) stream over RUDP while odd lanes
    /// (`1, 3, 5, ...`) stream simultaneously over TCP from the shared work-stealing queue;
    /// if UDP is blocked on any even lane, that lane seamlessly falls back to TCP.
    pub fn prefers_udp_for_worker(&self, worker_idx: usize) -> bool {
        if self.is_hybrid() {
            worker_idx % 2 == 0
        } else {
            matches!(self.transport_mode.as_str(), "udp" | "auto")
        }
    }
}

/// Fixed 16-byte RUDP data packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpDataHeader {
    pub flags: u8,
    pub file_id: u32,
    pub seq_num: u32,
    pub payload_len: u16,
    pub window_hint: u16,
}

impl UdpDataHeader {
    pub fn to_bytes(self) -> [u8; UDP_DATA_HEADER_LEN] {
        let mut buf = [0u8; UDP_DATA_HEADER_LEN];
        buf[0..2].copy_from_slice(&UDP_DATA_MAGIC);
        buf[2] = self.flags;
        buf[3] = 0;
        buf[4..8].copy_from_slice(&self.file_id.to_le_bytes());
        buf[8..12].copy_from_slice(&self.seq_num.to_le_bytes());
        buf[12..14].copy_from_slice(&self.payload_len.to_le_bytes());
        buf[14..16].copy_from_slice(&self.window_hint.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < UDP_DATA_HEADER_LEN {
            return Err("UDP packet shorter than 16-byte header".to_string());
        }
        if buf[0..2] != UDP_DATA_MAGIC {
            return Err("Invalid RUDP data magic".to_string());
        }
        let flags = buf[2];
        let file_id = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let seq_num = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let payload_len = u16::from_le_bytes([buf[12], buf[13]]);
        let window_hint = u16::from_le_bytes([buf[14], buf[15]]);
        Ok(Self {
            flags,
            file_id,
            seq_num,
            payload_len,
            window_hint,
        })
    }
}

/// Fixed 20-byte RUDP Selective-ACK (SACK) packet with 64-bit reception bitmap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpSackPacket {
    pub flags: u8,
    pub window_free: u8,
    pub file_id: u32,
    pub base_seq: u32,
    pub sack_bitmap: u64,
}

impl UdpSackPacket {
    pub fn to_bytes(self) -> [u8; UDP_SACK_PACKET_LEN] {
        let mut buf = [0u8; UDP_SACK_PACKET_LEN];
        buf[0..2].copy_from_slice(&UDP_SACK_MAGIC);
        buf[2] = self.flags;
        buf[3] = self.window_free;
        buf[4..8].copy_from_slice(&self.file_id.to_le_bytes());
        buf[8..12].copy_from_slice(&self.base_seq.to_le_bytes());
        buf[12..20].copy_from_slice(&self.sack_bitmap.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < UDP_SACK_PACKET_LEN {
            return Err("UDP SACK packet shorter than 20 bytes".to_string());
        }
        if buf[0..2] != UDP_SACK_MAGIC {
            return Err("Invalid RUDP SACK magic".to_string());
        }
        let flags = buf[2];
        let window_free = buf[3];
        let file_id = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let base_seq = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let sack_bitmap = u64::from_le_bytes([
            buf[12], buf[13], buf[14], buf[15], buf[16], buf[17], buf[18], buf[19],
        ]);
        Ok(Self {
            flags,
            window_free,
            file_id,
            base_seq,
            sack_bitmap,
        })
    }

    /// Returns `true` if sequence number `seq` is acknowledged by either cumulative `base_seq`
    /// or the 64-bit `sack_bitmap`.
    pub fn is_acked(&self, seq: u32) -> bool {
        if seq < self.base_seq {
            return true;
        }
        let delta = seq - self.base_seq;
        if delta < 64 {
            (self.sack_bitmap & (1u64 << delta)) != 0
        } else {
            false
        }
    }
}

/// Configures kernel `SO_RCVBUF` and `SO_SNDBUF` on a `UdpSocket` to prevent micro-burst drops,
/// automatically scaling per-socket buffers when many parallel streams are active.
pub fn configure_udp_socket_buffers_scaled(sock: &UdpSocket, buf_mb: u32, stream_count: usize) {
    let requested: i32 = (buf_mb.clamp(1, 64) as i32) * 1024 * 1024;
    let bytes_val = scaled_socket_buf_bytes(stream_count, requested, 256 * 1024);
    unsafe {
        let raw = SOCKET(sock.as_raw_socket() as usize);
        let opt_bytes = std::slice::from_raw_parts(
            &bytes_val as *const i32 as *const u8,
            std::mem::size_of::<i32>(),
        );
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(opt_bytes));
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(opt_bytes));
    }
}

/// Configures kernel `SO_RCVBUF` and `SO_SNDBUF` on a `UdpSocket` to prevent micro-burst drops.
pub fn configure_udp_socket_buffers(sock: &UdpSocket, buf_mb: u32) {
    configure_udp_socket_buffers_scaled(sock, buf_mb, 1);
}

/// Statistics returned by an RUDP file transfer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RudpTransferStats {
    pub bytes_sent: u64,
    pub packets_sent: u64,
    pub packets_retransmitted: u64,
}

/// Probes whether the remote UDP endpoint responds to an RUDP probe packet within `timeout_ms`.
pub fn probe_udp_reachability(
    sock: &UdpSocket,
    target: SocketAddr,
    file_id: u32,
    timeout_ms: u64,
) -> bool {
    let hdr = UdpDataHeader {
        flags: UDP_FLAG_PROBE,
        file_id,
        seq_num: 0,
        payload_len: 0,
        window_hint: 64,
    };
    let pkt = hdr.to_bytes();
    let _ = sock.set_read_timeout(Some(Duration::from_millis(timeout_ms.max(15))));
    for _ in 0..2 {
        if sock.send_to(&pkt, target).is_err() {
            return false;
        }
        let mut rbuf = [0u8; 64];
        if let Ok((n, _)) = sock.recv_from(&mut rbuf) {
            if let Ok(sack) = UdpSackPacket::from_bytes(&rbuf[..n]) {
                if (sack.flags & SACK_FLAG_PROBE_ACK) != 0 && sack.file_id == file_id {
                    return true;
                }
            }
        }
    }
    false
}

/// Sends a file stream over RUDP with a sliding window, 64-bit SACK selective retransmission,
/// token-bucket rate limiting, and Win32 CNG SHA-256 computation.
pub fn send_reader_over_rudp<R, F>(
    sock: &UdpSocket,
    target: SocketAddr,
    file_id: u32,
    reader: &mut R,
    remaining_bytes: u64,
    hasher: &mut CngSha256,
    cfg: &LanTransferConfig,
    stop: &AtomicBool,
    mut on_progress: F,
) -> Result<RudpTransferStats, String>
where
    R: Read,
    F: FnMut(u64),
{
    configure_udp_socket_buffers_scaled(sock, cfg.udp_socket_buf_mb, cfg.parallel_streams as usize);
    let mtu = (cfg.udp_mtu_payload.clamp(512, 8192)) as usize;
    let window_cap = (cfg.udp_window_size.clamp(8, 64)) as usize;
    let rto = Duration::from_millis(cfg.udp_sack_timeout_ms.clamp(5, 500) as u64);
    let max_retries = cfg.udp_max_retries.clamp(1, 100);
    let _ = sock.set_read_timeout(Some(rto));

    // Map of unacknowledged in-flight packets: seq_num -> (wire_packet_bytes, payload_len, retries)
    let mut inflight: BTreeMap<u32, (Vec<u8>, usize, u32)> = BTreeMap::new();
    let mut next_seq: u32 = 0;
    let mut base_seq: u32 = 0;
    let mut bytes_left = remaining_bytes;
    let mut eof_seq: Option<u32> = None;
    let mut stats = RudpTransferStats::default();

    let rate_bps = if cfg.udp_rate_limit_mbps > 0 {
        (cfg.udp_rate_limit_mbps as f64) * 125_000.0 // 1 Mbps = 125,000 bytes/sec
    } else {
        0.0
    };
    let start_instant = Instant::now();

    let mut read_buf = vec![0u8; mtu];
    let mut sack_buf = [0u8; 64];

    loop {
        if stop.load(Ordering::Relaxed) {
            return Err("RUDP transfer cancelled".to_string());
        }

        // Fill the sliding window with new packets while space permits
        while inflight.len() < window_cap && eof_seq.is_none() {
            let to_read = (bytes_left.min(mtu as u64)) as usize;
            if to_read > 0 {
                reader
                    .read_exact(&mut read_buf[..to_read])
                    .map_err(|e| format!("RUDP read source error: {e}"))?;
                hasher.update(&read_buf[..to_read])?;
                bytes_left -= to_read as u64;
            }

            let is_eof = bytes_left == 0;
            let flags = if is_eof {
                UDP_FLAG_DATA | UDP_FLAG_EOF
            } else {
                UDP_FLAG_DATA
            };
            let hdr = UdpDataHeader {
                flags,
                file_id,
                seq_num: next_seq,
                payload_len: to_read as u16,
                window_hint: window_cap as u16,
            };
            let mut wire = Vec::with_capacity(UDP_DATA_HEADER_LEN + to_read);
            wire.extend_from_slice(&hdr.to_bytes());
            wire.extend_from_slice(&read_buf[..to_read]);

            sock.send_to(&wire, target)
                .map_err(|e| format!("RUDP send_to failed: {e}"))?;
            stats.packets_sent += 1;

            if is_eof {
                eof_seq = Some(next_seq);
            }
            inflight.insert(next_seq, (wire, to_read, 0));
            next_seq = next_seq.wrapping_add(1);

            // Optional rate limiting
            if rate_bps > 0.0 {
                let expected_secs = (stats.bytes_sent as f64) / rate_bps;
                let actual_secs = start_instant.elapsed().as_secs_f64();
                if expected_secs > actual_secs {
                    let sleep_ms = ((expected_secs - actual_secs) * 1000.0) as u64;
                    if sleep_ms > 1 {
                        std::thread::sleep(Duration::from_millis(sleep_ms.min(50)));
                    }
                }
            }
        }

        if inflight.is_empty() && eof_seq.is_some() {
            break;
        }

        // Wait for SACK response(s)
        let mut received_any_sack = false;
        let mut received_sack_gap = false;
        let wait_deadline = Instant::now() + rto;
        while Instant::now() < wait_deadline {
            match sock.recv_from(&mut sack_buf) {
                Ok((n, _src)) => {
                    let Ok(sack) = UdpSackPacket::from_bytes(&sack_buf[..n]) else {
                        continue;
                    };
                    if sack.file_id != file_id {
                        continue;
                    }
                    received_any_sack = true;
                    if sack.sack_bitmap != 0 {
                        received_sack_gap = true;
                    }

                    // Remove all packets acknowledged cumulatively (`< sack.base_seq`) or selectively
                    let keys: Vec<u32> = inflight.keys().copied().collect();
                    let mut newly_acked_bytes = 0u64;
                    for k in keys {
                        if sack.is_acked(k) {
                            if let Some((_, plen, _)) = inflight.remove(&k) {
                                newly_acked_bytes += plen as u64;
                            }
                        }
                    }
                    if sack.base_seq > base_seq {
                        base_seq = sack.base_seq;
                    }
                    if newly_acked_bytes > 0 {
                        stats.bytes_sent += newly_acked_bytes;
                        on_progress(newly_acked_bytes);
                    }
                    if (sack.flags & SACK_FLAG_EOF_ACK) != 0 {
                        for (_, (_, plen, _)) in std::mem::take(&mut inflight) {
                            stats.bytes_sent += plen as u64;
                            on_progress(plen as u64);
                        }
                        return Ok(stats);
                    }
                    if inflight.len() < window_cap / 2 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        // Selective retransmission of unacknowledged packets in the current window
        if !inflight.is_empty() && !received_any_sack {
            for (_seq, (wire, _plen, retries)) in inflight.iter_mut() {
                *retries += 1;
                if *retries > max_retries {
                    return Err(format!(
                        "RUDP packet retransmission limit exceeded ({max_retries} retries)"
                    ));
                }
                sock.send_to(wire, target)
                    .map_err(|e| format!("RUDP retransmit failed: {e}"))?;
                stats.packets_retransmitted += 1;
            }
        } else if !inflight.is_empty() && received_sack_gap {
            // Fast retransmit the oldest unacknowledged base packet only when newer packets
            // were selectively SACKed (actual out-of-order gap, not healthy in-order pipeline).
            let count = inflight.len();
            if let Some((&_oldest_seq, (wire, _plen, retries))) = inflight.iter_mut().next() {
                if count > 1 {
                    *retries += 1;
                    if *retries > max_retries {
                        return Err(format!(
                            "RUDP base packet retransmission limit exceeded ({max_retries})"
                        ));
                    }
                    let _ = sock.send_to(wire, target);
                    stats.packets_retransmitted += 1;
                }
            }
        }
    }

    Ok(stats)
}

/// Receives a single file over RUDP into `writer` with out-of-order reassembly, 64-bit SACK
/// generation, and Win32 CNG SHA-256 hashing.
///
/// If `drop_seq_once_for_test` is `Some(seq)`, the receiver intentionally drops the first arrival
/// of that sequence number to deterministically exercise 64-bit SACK selective recovery in tests.
pub fn receive_writer_over_rudp<W, F>(
    sock: &UdpSocket,
    expected_file_id: u32,
    writer: &mut W,
    hasher: Option<&mut CngSha256>,
    cfg: &LanTransferConfig,
    stop: &AtomicBool,
    mut drop_seq_once_for_test: Option<u32>,
    mut on_progress: F,
) -> Result<u64, String>
where
    W: Write,
    F: FnMut(u64),
{
    configure_udp_socket_buffers_scaled(sock, cfg.udp_socket_buf_mb, cfg.parallel_streams as usize);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));

    let mut base_seq: u32 = 0;
    let mut eof_seq: Option<u32> = None;
    let mut out_of_order: BTreeMap<u32, (Vec<u8>, bool)> = BTreeMap::new();
    let mut total_written: u64 = 0;
    let mut idle_timeouts: u32 = 0;
    let mut pkt_buf = vec![0u8; 9000];
    let mut hasher_opt = hasher;

    loop {
        if stop.load(Ordering::Relaxed) {
            return Err("RUDP receive cancelled".to_string());
        }

        match sock.recv_from(&mut pkt_buf) {
            Ok((n, sender_addr)) => {
                idle_timeouts = 0;
                let Ok(hdr) = UdpDataHeader::from_bytes(&pkt_buf[..n]) else {
                    continue;
                };
                if hdr.file_id != expected_file_id {
                    continue;
                }

                if (hdr.flags & UDP_FLAG_PROBE) != 0 {
                    let probe_ack = UdpSackPacket {
                        flags: SACK_FLAG_PROBE_ACK,
                        window_free: 64,
                        file_id: expected_file_id,
                        base_seq,
                        sack_bitmap: 0,
                    };
                    let _ = sock.send_to(&probe_ack.to_bytes(), sender_addr);
                    continue;
                }

                // Deterministic packet-drop hook for SACK recovery unit test
                if drop_seq_once_for_test == Some(hdr.seq_num) {
                    drop_seq_once_for_test = None;
                    continue;
                }

                let plen = hdr.payload_len as usize;
                if UDP_DATA_HEADER_LEN + plen > n {
                    continue;
                }
                let payload = &pkt_buf[UDP_DATA_HEADER_LEN..UDP_DATA_HEADER_LEN + plen];
                let is_eof = (hdr.flags & UDP_FLAG_EOF) != 0;
                if is_eof {
                    eof_seq = Some(hdr.seq_num);
                }

                if hdr.seq_num >= base_seq && !out_of_order.contains_key(&hdr.seq_num) {
                    out_of_order.insert(hdr.seq_num, (payload.to_vec(), is_eof));
                }

                // Flush all contiguous segments starting at `base_seq`
                let mut flushed_bytes = 0u64;
                while let Some((data, seg_eof)) = out_of_order.remove(&base_seq) {
                    if !data.is_empty() {
                        writer
                            .write_all(&data)
                            .map_err(|e| format!("RUDP disk write failed: {e}"))?;
                        if let Some(ref mut h) = hasher_opt {
                            h.update(&data)?;
                        }
                        flushed_bytes += data.len() as u64;
                    }
                    if seg_eof {
                        eof_seq = Some(base_seq);
                    }
                    base_seq = base_seq.wrapping_add(1);
                }

                if flushed_bytes > 0 {
                    total_written += flushed_bytes;
                    on_progress(flushed_bytes);
                }

                // Build 64-bit SACK bitmap for any remaining out-of-order packets
                let mut bitmap: u64 = 0;
                for &seq in out_of_order.keys() {
                    if seq >= base_seq {
                        let delta = seq - base_seq;
                        if delta < 64 {
                            bitmap |= 1u64 << delta;
                        }
                    }
                }

                let completed = eof_seq.map(|es| base_seq > es).unwrap_or(false);
                let sack = UdpSackPacket {
                    flags: if completed {
                        SACK_FLAG_ACK | SACK_FLAG_EOF_ACK
                    } else {
                        SACK_FLAG_ACK
                    },
                    window_free: (64usize.saturating_sub(out_of_order.len())) as u8,
                    file_id: expected_file_id,
                    base_seq,
                    sack_bitmap: bitmap,
                };
                let sack_bytes = sack.to_bytes();
                let _ = sock.send_to(&sack_bytes, sender_addr);

                if completed {
                    writer
                        .flush()
                        .map_err(|e| format!("RUDP flush failed: {e}"))?;
                    // Redundantly send spaced EOF_ACKs so a single lost UDP datagram
                    // cannot stall the sender waiting for completion confirmation.
                    for _ in 0..2 {
                        std::thread::sleep(Duration::from_millis(8));
                        let _ = sock.send_to(&sack_bytes, sender_addr);
                    }
                    return Ok(total_written);
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                idle_timeouts += 1;
                if idle_timeouts > 40 {
                    return Err("RUDP receive timed out waiting for data".to_string());
                }
            }
            Err(e) => {
                return Err(format!("RUDP socket error: {e}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::Arc;

    #[test]
    fn test_udp_header_and_sack_roundtrip() {
        let hdr = UdpDataHeader {
            flags: UDP_FLAG_DATA | UDP_FLAG_EOF,
            file_id: 42,
            seq_num: 1024,
            payload_len: 1400,
            window_hint: 64,
        };
        let bytes = hdr.to_bytes();
        let decoded = UdpDataHeader::from_bytes(&bytes).expect("decode header");
        assert_eq!(hdr, decoded);

        let sack = UdpSackPacket {
            flags: SACK_FLAG_ACK,
            window_free: 48,
            file_id: 42,
            base_seq: 100,
            sack_bitmap: (1u64 << 2) | (1u64 << 5) | (1u64 << 63),
        };
        let sbytes = sack.to_bytes();
        let sdecoded = UdpSackPacket::from_bytes(&sbytes).expect("decode sack");
        assert_eq!(sack, sdecoded);
        assert!(sdecoded.is_acked(99));
        assert!(!sdecoded.is_acked(100));
        assert!(sdecoded.is_acked(102));
        assert!(sdecoded.is_acked(105));
        assert!(sdecoded.is_acked(163));
        assert!(!sdecoded.is_acked(164));
    }

    #[test]
    fn test_udp_loopback_transfer_and_sack_recovery() {
        let recv_sock = UdpSocket::bind("127.0.0.1:0").expect("bind receiver");
        let recv_addr = recv_sock.local_addr().expect("local addr");
        let send_sock = UdpSocket::bind("127.0.0.1:0").expect("bind sender");

        // 256 KiB deterministic payload spanning ~188 RUDP packets at 1400-byte MTU
        let payload: Vec<u8> = (0..(256 * 1024))
            .map(|i| ((i * 31 + 17) & 0xFF) as u8)
            .collect();
        let expected_len = payload.len() as u64;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_r = Arc::clone(&stop);

        let cfg = LanTransferConfig {
            udp_mtu_payload: 1400,
            udp_window_size: 32,
            udp_sack_timeout_ms: 15,
            udp_max_retries: 10,
            ..LanTransferConfig::default()
        };
        let cfg_r = cfg.clone();

        // Spawn receiver that intentionally drops packet #7 once to verify SACK selective retransmit
        let handle = std::thread::spawn(move || {
            let mut out = Vec::with_capacity(expected_len as usize);
            let mut hasher = CngSha256::new().expect("cng sha256");
            let written = receive_writer_over_rudp(
                &recv_sock,
                77,
                &mut out,
                Some(&mut hasher),
                &cfg_r,
                &stop_r,
                Some(7),
                |_| {},
            )
            .expect("receive rudp");
            let digest = hasher.finalize().expect("finalize");
            (written, out, digest)
        });

        let mut cursor = Cursor::new(payload.clone());
        let mut send_hasher = CngSha256::new().expect("sender sha256");
        let stats = send_reader_over_rudp(
            &send_sock,
            recv_addr,
            77,
            &mut cursor,
            expected_len,
            &mut send_hasher,
            &cfg,
            &stop,
            |_| {},
        )
        .expect("send rudp");
        let send_digest = send_hasher.finalize().expect("sender finalize");

        let (written, received_bytes, recv_digest) = handle.join().expect("join receiver");
        assert_eq!(written, expected_len);
        assert_eq!(received_bytes, payload);
        assert_eq!(send_digest, recv_digest);
        assert!(
            stats.packets_retransmitted >= 1,
            "expected at least 1 selective retransmission for dropped seq #7"
        );
    }

    #[test]
    fn scaled_socket_buf_caps_aggregate_budget_up_to_128_streams() {
        // Low stream counts preserve full requested buffer
        assert_eq!(
            scaled_socket_buf_bytes(1, 16 * 1024 * 1024, 256 * 1024),
            16 * 1024 * 1024
        );
        assert_eq!(
            scaled_socket_buf_bytes(4, 8 * 1024 * 1024, 256 * 1024),
            8 * 1024 * 1024
        );
        // 128 streams scale cleanly to 512 KiB/socket (total <= 64 MiB aggregate)
        let per_128 = scaled_socket_buf_bytes(128, 16 * 1024 * 1024, 256 * 1024);
        assert_eq!(per_128, 512 * 1024);
        assert!((per_128 as usize) * 128 <= MAX_AGGREGATE_SOCKET_BUF_BYTES);
    }

    #[test]
    fn hybrid_mode_splits_lanes_50_50_between_udp_and_tcp_up_to_128() {
        let mut s = Settings::defaults();
        s.lan_transport_mode = "hybrid".to_string();
        s.lan_parallel_streams = 128;
        let cfg = LanTransferConfig::from_settings(&s);
        assert_eq!(cfg.parallel_streams, 128);
        assert!(cfg.is_hybrid());
        let udp_lanes = (0..128).filter(|&i| cfg.prefers_udp_for_worker(i)).count();
        let tcp_lanes = (0..128).filter(|&i| !cfg.prefers_udp_for_worker(i)).count();
        assert_eq!(udp_lanes, 64);
        assert_eq!(tcp_lanes, 64);
    }
}
