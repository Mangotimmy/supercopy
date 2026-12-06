//! Symmetric NAT Birthday-Paradox UDP Hole Punching + Low-TTL Probe Engine
//! (`src/net_transfer/birthday_nat.rs`) — Tier 3 Feature T3-6.
//!
//! Zero external crates, Windows 7 SP1+ compatible (standard WinSock2 `setsockopt(IPPROTO_IP, IP_TTL)`).
//!
//! When both peers sit behind symmetric NATs where external ports rotate per destination:
//! - Opens a bounded pool of local UDP sockets (`DEFAULT_BIRTHDAY_SOCKETS = 64`, configurable up to `256`)
//!   so by the Birthday Paradox the collision probability across a 64k port range rises sharply.
//! - Optionally fires low-TTL (`ttl = 3..=5`) outbound warm-up probes so local NAT mappings open
//!   without reaching (or tripping flood limits on) the remote peer's firewall.
//! - Runs authenticated `SCBP` punch/ack packet exchange (`[b"SCBP"][session_id: u32][kind: u8][tag: 16B]`)
//!   returning the winning `(UdpSocket, SocketAddrV4)` pair as soon as any socket collides!

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_TTL, SOCKET};

use crate::core::crypto_hash::hmac_sha256;

/// Wire magic for Birthday-Paradox UDP hole-punching packets.
pub const BIRTHDAY_MAGIC: &[u8; 4] = b"SCBP";
/// Fixed authenticated punch/ack datagram size (25 bytes).
pub const BIRTHDAY_PACKET_LEN: usize = 25;
/// Default socket spray pool size (safe for home routers; configurable up to 256).
pub const DEFAULT_BIRTHDAY_SOCKETS: usize = 64;
/// Hard safety cap on concurrent UDP punch sockets.
pub const MAX_BIRTHDAY_SOCKETS: usize = 256;

const KIND_PROBE: u8 = 0x01;
const KIND_ACK: u8 = 0x02;

/// Configuration for a Birthday-Paradox symmetric NAT punch attempt.
#[derive(Debug, Clone)]
pub struct BirthdayPunchConfig {
    /// Number of local UDP sockets to open (`1..=256`).
    pub socket_count: usize,
    /// Low IP TTL used during the initial local-NAT-mapping warm-up wave (`1..=16`, `0` disables).
    pub warmup_low_ttl: u32,
    /// Normal IP TTL restored for the real collision wave (default `64`).
    pub normal_ttl: u32,
    /// Total punch window before giving up and falling back to relay.
    pub timeout: Duration,
    /// Pacing interval between send waves to avoid tripping router/IDS flood limits.
    pub wave_interval: Duration,
}

impl Default for BirthdayPunchConfig {
    fn default() -> Self {
        Self {
            socket_count: DEFAULT_BIRTHDAY_SOCKETS,
            warmup_low_ttl: 4,
            normal_ttl: 64,
            timeout: Duration::from_secs(5),
            wave_interval: Duration::from_millis(60),
        }
    }
}

/// Sets the IPv4 `IP_TTL` socket option on a Windows [`UdpSocket`] (Win7 SP1+ WinSock2).
pub fn set_udp_ipv4_ttl(socket: &UdpSocket, ttl: u32) -> Result<(), String> {
    let ttl_i32 = ttl.clamp(1, 255) as i32;
    let raw = SOCKET(socket.as_raw_socket() as usize);
    let rc = unsafe {
        setsockopt(
            raw,
            IPPROTO_IP.0,
            IP_TTL,
            Some(&ttl_i32.to_ne_bytes()),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("setsockopt(IP_TTL={ttl_i32}) failed with rc={rc}"))
    }
}

/// Computes the deterministic birthday-paradox collision probability `1 - exp(-k1 * k2 / N)`.
pub fn estimate_collision_probability(local_sockets: usize, remote_probes: usize, port_space: usize) -> f64 {
    if port_space == 0 {
        return 0.0;
    }
    let exponent = -((local_sockets as f64) * (remote_probes as f64)) / (port_space as f64);
    (1.0 - exponent.exp()).clamp(0.0, 1.0)
}

/// Generates `count` deterministic candidate ports around `base_port` (useful for linear-delta
/// symmetric NATs) or spread across the ephemeral port range `1024..=65535`.
pub fn generate_birthday_candidate_ports(seed: u32, base_port: Option<u16>, count: usize) -> Vec<u16> {
    let mut ports = Vec::with_capacity(count);
    let mut seen = std::collections::HashSet::with_capacity(count);

    // First probe a tight neighborhood around base_port if STUN reported a recent mapped port
    // (many symmetric NATs allocate ports sequentially: +1, +2, +3...).
    if let Some(bp) = base_port {
        let local_window = (count / 2).min(32);
        for delta in 0..local_window {
            let p = bp.wrapping_add(delta as u16);
            if p >= 1024 && seen.insert(p) {
                ports.push(p);
            }
        }
    }

    let mut state = (seed as u64) ^ 0x9E37_79B9_7F4A_7C15;
    while ports.len() < count {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let p = 1024u16 + ((state >> 32) as u16 % (65535 - 1024));
        if seen.insert(p) {
            ports.push(p);
        }
    }
    ports
}

/// Encodes an authenticated 25-byte `SCBP` punch/ack packet using the session's `auth_key`.
pub fn encode_birthday_packet(session_id: u32, kind: u8, auth_key: &[u8; 32]) -> [u8; BIRTHDAY_PACKET_LEN] {
    let mut pkt = [0u8; BIRTHDAY_PACKET_LEN];
    pkt[0..4].copy_from_slice(BIRTHDAY_MAGIC);
    pkt[4..8].copy_from_slice(&session_id.to_be_bytes());
    pkt[8] = kind;
    let mac = hmac_sha256(auth_key, &pkt[0..9]);
    pkt[9..25].copy_from_slice(&mac[..16]);
    pkt
}

/// Verifies an incoming `SCBP` punch/ack packet and returns `Some(kind)` if authentic.
pub fn verify_birthday_packet(
    buf: &[u8],
    expected_session_id: u32,
    auth_key: &[u8; 32],
) -> Option<u8> {
    if buf.len() != BIRTHDAY_PACKET_LEN || &buf[0..4] != BIRTHDAY_MAGIC {
        return None;
    }
    let sid = u32::from_be_bytes(buf[4..8].try_into().unwrap());
    if sid != expected_session_id {
        return None;
    }
    let expected_mac = hmac_sha256(auth_key, &buf[0..9]);
    let mut diff = 0u8;
    for i in 0..16 {
        diff |= buf[9 + i] ^ expected_mac[i];
    }
    if diff == 0 {
        Some(buf[8])
    } else {
        None
    }
}

/// Executes a Birthday-Paradox UDP hole punch against `remote_ip` over `target_ports`, returning
/// the first colliding `(UdpSocket, SocketAddrV4)` pair once mutual authenticated packets exchange.
pub fn run_birthday_udp_punch(
    bind_ip: Ipv4Addr,
    remote_ip: Ipv4Addr,
    target_ports: &[u16],
    session_id: u32,
    auth_key: &[u8; 32],
    cfg: &BirthdayPunchConfig,
    cancel: &Arc<AtomicBool>,
) -> Result<(UdpSocket, SocketAddrV4), String> {
    if target_ports.is_empty() {
        return Err("Birthday NAT punch requires at least one target port".to_string());
    }
    let count = cfg.socket_count.clamp(1, MAX_BIRTHDAY_SOCKETS);
    let mut sockets = Vec::with_capacity(count);
    for _ in 0..count {
        let sock = UdpSocket::bind(SocketAddrV4::new(bind_ip, 0))
            .map_err(|e| format!("Birthday UDP bind failed: {e}"))?;
        let _ = sock.set_nonblocking(true);
        sockets.push(sock);
    }

    let probe_pkt = encode_birthday_packet(session_id, KIND_PROBE, auth_key);
    let ack_pkt = encode_birthday_packet(session_id, KIND_ACK, auth_key);

    // Optional low-TTL warm-up wave: opens local NAT mappings without reaching remote firewall.
    if cfg.warmup_low_ttl > 0 && !remote_ip.is_loopback() {
        for (i, sock) in sockets.iter().enumerate() {
            let _ = set_udp_ipv4_ttl(sock, cfg.warmup_low_ttl);
            let target = SocketAddrV4::new(remote_ip, target_ports[i % target_ports.len()]);
            let _ = sock.send_to(&probe_pkt, target);
            let _ = set_udp_ipv4_ttl(sock, cfg.normal_ttl);
        }
    }

    let deadline = Instant::now() + cfg.timeout;
    let mut recv_buf = [0u8; 64];
    let mut wave = 0usize;

    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            return Err("Birthday UDP punch cancelled".to_string());
        }

        // Spray one paced probe per socket into target_ports.
        for (i, sock) in sockets.iter().enumerate() {
            let target_port = target_ports[(i + wave) % target_ports.len()];
            let _ = sock.send_to(&probe_pkt, SocketAddrV4::new(remote_ip, target_port));
        }
        wave = wave.wrapping_add(1);

        // Poll all sockets for an authentic collision!
        let poll_until = Instant::now() + cfg.wave_interval;
        while Instant::now() < poll_until {
            for idx in 0..sockets.len() {
                if let Ok((n, SocketAddr::V4(peer_v4))) = sockets[idx].recv_from(&mut recv_buf) {
                    if let Some(kind) = verify_birthday_packet(&recv_buf[..n], session_id, auth_key) {
                        // Send multiple ACKs so the remote peer also locks onto this exact tuple.
                        for _ in 0..3 {
                            let _ = sockets[idx].send_to(&ack_pkt, peer_v4);
                        }
                        if kind == KIND_PROBE || kind == KIND_ACK {
                            let winner = sockets.swap_remove(idx);
                            let _ = winner.set_nonblocking(false);
                            return Ok((winner, peer_v4));
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    Err("Birthday-Paradox UDP punch timed out without port collision".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn birthday_packet_auth_ttl_and_collision_probability_work() {
        let key = [0x5Au8; 32];
        let pkt = encode_birthday_packet(0x11223344, KIND_PROBE, &key);
        assert_eq!(verify_birthday_packet(&pkt, 0x11223344, &key), Some(KIND_PROBE));
        assert_eq!(verify_birthday_packet(&pkt, 0x99999999, &key), None);

        let mut tampered = pkt;
        tampered[20] ^= 0x01;
        assert_eq!(verify_birthday_packet(&tampered, 0x11223344, &key), None);

        // 256 x 256 over 64512 ephemeral ports yields > 63% single-round collision probability.
        let p = estimate_collision_probability(256, 256, 64512);
        assert!(p > 0.63 && p < 0.65, "unexpected probability: {p}");

        // Verify real WinSock2 IP_TTL setsockopt works on Windows 7 SP1+.
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        set_udp_ipv4_ttl(&sock, 4).expect("set low TTL");
        set_udp_ipv4_ttl(&sock, 64).expect("restore normal TTL");
    }

    #[test]
    fn birthday_udp_punch_collides_over_loopback() {
        let key = [0xA5u8; 32];
        let sid = 0xDEADBEEF;

        // Peer B listens on one ephemeral port among a pool of decoys; Peer A sprays 16 sockets
        // across decoy ports + Peer B's real port until collision + authenticated ACK completes!
        let peer_b = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let peer_b_port = peer_b.local_addr().unwrap().port();
        let _ = peer_b.set_read_timeout(Some(Duration::from_secs(3)));

        let mut targets = generate_birthday_candidate_ports(42, None, 15);
        targets.push(peer_b_port);

        let cancel = Arc::new(AtomicBool::new(false));
        let b_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let (n, src) = peer_b.recv_from(&mut buf).expect("peer B recv probe");
            assert_eq!(verify_birthday_packet(&buf[..n], sid, &key), Some(KIND_PROBE));
            let ack = encode_birthday_packet(sid, KIND_ACK, &key);
            peer_b.send_to(&ack, src).expect("peer B send ack");
            src
        });

        let cfg = BirthdayPunchConfig {
            socket_count: 16,
            warmup_low_ttl: 0,
            normal_ttl: 64,
            timeout: Duration::from_secs(3),
            wave_interval: Duration::from_millis(30),
        };
        let (winner_sock, winner_peer) = run_birthday_udp_punch(
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::LOCALHOST,
            &targets,
            sid,
            &key,
            &cfg,
            &cancel,
        )
        .expect("birthday UDP collision must succeed");

        assert_eq!(winner_peer.port(), peer_b_port);
        let peer_b_saw = b_thread.join().unwrap();
        assert_eq!(winner_sock.local_addr().unwrap(), peer_b_saw);
    }
}
