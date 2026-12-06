//! 1-to-N P2P Mesh Swarm Piece Scheduler & Multi-Peer Relay (`src/net_transfer/mesh_swarm.rs`) — Tier 3 Feature T3-5.
//!
//! Zero external crates, Windows 7 SP1+ compatible.
//!
//! Distributes large files across `N` recipients without multiplying the seeder's upload bandwidth
//! by `N`:
//! - Divides the payload into fixed pieces (e.g. `256 KiB`–`1 MiB`) each authenticated by a
//!   32-byte CNG SHA-256 hash (`SwarmManifest`).
//! - Tracks per-peer piece availability (`PeerBitfield`) and selects missing pieces using
//!   **rarest-first** scheduling (`select_rarest_piece`) so every piece propagates rapidly across
//!   the swarm and peers serve each other (`SWARM_HAVE` / `SWARM_REQ` / `SWARM_PIECE` / `SWARM_PEX`).

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::core::crypto_hash::Sha256;

/// Default swarm piece size (256 KiB).
pub const DEFAULT_SWARM_PIECE_BYTES: usize = 256 * 1024;
/// Wire magic for swarm peer frames.
pub const SWARM_FRAME_MAGIC: &[u8; 4] = b"SCMS";

/// Swarm frame types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SwarmMsgKind {
    /// Request a peer's current piece bitfield (`payload = empty`).
    GetBitfield = 1,
    /// Reply with peer's piece bitfield (`payload = bitfield bytes`).
    Bitfield = 2,
    /// Request one piece by index (`payload = piece_index: u32 LE`).
    RequestPiece = 3,
    /// Deliver piece bytes (`payload = [piece_index: u32 LE][piece_bytes...]`).
    PieceData = 4,
    /// Piece not currently available on this peer (`payload = piece_index: u32 LE`).
    PieceMissing = 5,
    /// Peer exchange list of active peer endpoints (`payload = count: u16 + (ip:4, port:2)*count`).
    PeerExchange = 6,
}

impl SwarmMsgKind {
    pub fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            1 => Ok(Self::GetBitfield),
            2 => Ok(Self::Bitfield),
            3 => Ok(Self::RequestPiece),
            4 => Ok(Self::PieceData),
            5 => Ok(Self::PieceMissing),
            6 => Ok(Self::PeerExchange),
            other => Err(format!("Unknown swarm frame kind: {other}")),
        }
    }
}

/// Immutable content-addressed manifest describing a 1-to-N swarm payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmManifest {
    pub file_name: String,
    pub total_bytes: u64,
    pub piece_size: usize,
    pub piece_hashes: Vec<[u8; 32]>,
}

impl SwarmManifest {
    /// Splits `data` into verified pieces and builds a [`SwarmManifest`] + initial piece store.
    pub fn from_bytes(file_name: impl Into<String>, data: &[u8], piece_size: usize) -> (Self, Vec<Vec<u8>>) {
        let ps = piece_size.max(1024);
        let mut hashes = Vec::new();
        let mut pieces = Vec::new();
        for chunk in data.chunks(ps) {
            let mut h = Sha256::new();
            h.update(chunk);
            hashes.push(h.finalize());
            pieces.push(chunk.to_vec());
        }
        (
            Self {
                file_name: file_name.into(),
                total_bytes: data.len() as u64,
                piece_size: ps,
                piece_hashes: hashes,
            },
            pieces,
        )
    }

    pub fn piece_count(&self) -> usize {
        self.piece_hashes.len()
    }

    pub fn verify_piece(&self, idx: usize, bytes: &[u8]) -> bool {
        let Some(expected) = self.piece_hashes.get(idx) else {
            return false;
        };
        let mut h = Sha256::new();
        h.update(bytes);
        h.finalize() == *expected
    }
}

/// Compact bitfield of completed pieces for one swarm peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerBitfield {
    piece_count: usize,
    bits: Vec<u8>,
}

impl PeerBitfield {
    pub fn empty(piece_count: usize) -> Self {
        Self {
            piece_count,
            bits: vec![0u8; (piece_count + 7) / 8],
        }
    }

    pub fn full(piece_count: usize) -> Self {
        let mut bf = Self::empty(piece_count);
        for i in 0..piece_count {
            bf.set(i);
        }
        bf
    }

    pub fn from_bytes(piece_count: usize, raw: &[u8]) -> Self {
        let expected = (piece_count + 7) / 8;
        let mut bits = vec![0u8; expected];
        let n = raw.len().min(expected);
        bits[..n].copy_from_slice(&raw[..n]);
        Self { piece_count, bits }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bits
    }

    pub fn set(&mut self, idx: usize) {
        if idx < self.piece_count {
            self.bits[idx / 8] |= 1u8 << (idx % 8);
        }
    }

    pub fn has(&self, idx: usize) -> bool {
        idx < self.piece_count && (self.bits[idx / 8] & (1u8 << (idx % 8))) != 0
    }

    pub fn have_count(&self) -> usize {
        (0..self.piece_count).filter(|&i| self.has(i)).count()
    }

    pub fn is_complete(&self) -> bool {
        self.have_count() == self.piece_count
    }
}

/// Rarest-first piece scheduler: given `local` completed pieces, `in_flight` indices, and remote
/// peers' bitfields, picks `(piece_index, best_peer_index)` preferring the rarest available piece.
pub fn select_rarest_piece(
    local: &PeerBitfield,
    in_flight: &HashSet<usize>,
    peer_bitfields: &[(usize, &PeerBitfield)],
    tie_break_seed: usize,
) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize, usize)> = None; // (availability_count, piece_idx, peer_idx)
    for piece_idx in 0..local.piece_count {
        if local.has(piece_idx) || in_flight.contains(&piece_idx) {
            continue;
        }
        let mut holders = Vec::new();
        for &(peer_idx, bf) in peer_bitfields {
            if bf.has(piece_idx) {
                holders.push(peer_idx);
            }
        }
        if holders.is_empty() {
            continue;
        }
        let avail = holders.len();
        let chosen_peer = holders[(piece_idx + tie_break_seed) % holders.len()];
        let better = match best {
            None => true,
            Some((best_avail, best_piece, _)) => {
                avail < best_avail
                    || (avail == best_avail
                        && (piece_idx.wrapping_add(tie_break_seed) % local.piece_count.max(1))
                            < (best_piece.wrapping_add(tie_break_seed) % local.piece_count.max(1)))
            }
        };
        if better {
            best = Some((avail, piece_idx, chosen_peer));
        }
    }
    best.map(|(_, piece_idx, peer_idx)| (piece_idx, peer_idx))
}

fn write_swarm_frame(stream: &mut TcpStream, kind: SwarmMsgKind, payload: &[u8]) -> Result<(), String> {
    let mut hdr = [0u8; 9];
    hdr[0..4].copy_from_slice(SWARM_FRAME_MAGIC);
    hdr[4] = kind as u8;
    hdr[5..9].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    stream
        .write_all(&hdr)
        .and_then(|_| stream.write_all(payload))
        .map_err(|e| format!("Swarm write failed: {e}"))
}

fn read_swarm_frame(stream: &mut TcpStream, max_payload: usize) -> Result<(SwarmMsgKind, Vec<u8>), String> {
    let mut hdr = [0u8; 9];
    stream
        .read_exact(&mut hdr)
        .map_err(|e| format!("Swarm read header failed: {e}"))?;
    if &hdr[0..4] != SWARM_FRAME_MAGIC {
        return Err("Invalid swarm frame magic".to_string());
    }
    let kind = SwarmMsgKind::from_u8(hdr[4])?;
    let len = u32::from_le_bytes(hdr[5..9].try_into().unwrap()) as usize;
    if len > max_payload {
        return Err(format!("Swarm frame length {len} exceeds cap {max_payload}"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream
            .read_exact(&mut payload)
            .map_err(|e| format!("Swarm read payload failed: {e}"))?;
    }
    Ok((kind, payload))
}

/// One live mesh swarm node (acts simultaneously as a downloader and piece seeder to peer nodes).
pub struct SwarmNode {
    manifest: Arc<SwarmManifest>,
    port: u16,
    pieces: Arc<Mutex<Vec<Option<Vec<u8>>>>>,
    bitfield: Arc<Mutex<PeerBitfield>>,
    uploaded_pieces: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SwarmNode {
    /// Starts a swarm node listening on `127.0.0.1:0` (or `0.0.0.0:0`).
    /// Pass `Some(initial_pieces)` for the initial seeder, or `None` for a leecher/peer.
    pub fn start(
        manifest: SwarmManifest,
        initial_pieces: Option<Vec<Vec<u8>>>,
        bind_ip: Ipv4Addr,
    ) -> Result<Self, String> {
        let count = manifest.piece_count();
        let (store, bf) = match initial_pieces {
            Some(p) => (
                p.into_iter().map(Some).collect::<Vec<_>>(),
                PeerBitfield::full(count),
            ),
            None => (vec![None; count], PeerBitfield::empty(count)),
        };

        let listener = TcpListener::bind(SocketAddrV4::new(bind_ip, 0))
            .map_err(|e| format!("Swarm node bind failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Swarm local_addr failed: {e}"))?
            .port();
        let _ = listener.set_nonblocking(true);

        let manifest = Arc::new(manifest);
        let pieces = Arc::new(Mutex::new(store));
        let bitfield = Arc::new(Mutex::new(bf));
        let uploaded_pieces = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let pieces_bg = Arc::clone(&pieces);
        let bf_bg = Arc::clone(&bitfield);
        let up_bg = Arc::clone(&uploaded_pieces);
        let stop_bg = Arc::clone(&stop);
        let max_piece = manifest.piece_size + 64;

        let join = std::thread::Builder::new()
            .name("sc-mesh-swarm-node".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let p = Arc::clone(&pieces_bg);
                            let b = Arc::clone(&bf_bg);
                            let u = Arc::clone(&up_bg);
                            let _ = std::thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                                let _ = stream.set_nodelay(true);
                                while let Ok((kind, payload)) = read_swarm_frame(&mut stream, max_piece) {
                                    match kind {
                                        SwarmMsgKind::GetBitfield => {
                                            let raw = b
                                                .lock()
                                                .map(|g| g.as_bytes().to_vec())
                                                .unwrap_or_default();
                                            if write_swarm_frame(&mut stream, SwarmMsgKind::Bitfield, &raw)
                                                .is_err()
                                            {
                                                break;
                                            }
                                        }
                                        SwarmMsgKind::RequestPiece if payload.len() == 4 => {
                                            let idx =
                                                u32::from_le_bytes(payload[0..4].try_into().unwrap()) as usize;
                                            let piece_opt = p
                                                .lock()
                                                .ok()
                                                .and_then(|g| g.get(idx).cloned().flatten());
                                            match piece_opt {
                                                Some(data) => {
                                                    let mut resp = Vec::with_capacity(4 + data.len());
                                                    resp.extend_from_slice(&(idx as u32).to_le_bytes());
                                                    resp.extend_from_slice(&data);
                                                    if write_swarm_frame(
                                                        &mut stream,
                                                        SwarmMsgKind::PieceData,
                                                        &resp,
                                                    )
                                                    .is_err()
                                                    {
                                                        break;
                                                    }
                                                    u.fetch_add(1, Ordering::Relaxed);
                                                }
                                                None => {
                                                    if write_swarm_frame(
                                                        &mut stream,
                                                        SwarmMsgKind::PieceMissing,
                                                        &payload,
                                                    )
                                                    .is_err()
                                                    {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                        _ => break,
                                    }
                                }
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("Failed spawning swarm node thread: {e}"))?;

        Ok(Self {
            manifest,
            port,
            pieces,
            bitfield,
            uploaded_pieces,
            stop,
            join: Some(join),
        })
    }

    pub fn addr(&self) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port)
    }

    pub fn uploaded_piece_count(&self) -> u64 {
        self.uploaded_pieces.load(Ordering::Relaxed)
    }

    /// Downloads all missing pieces from `peers` using rarest-first scheduling and SHA-256 verification.
    pub fn sync_from_peers(&self, peers: &[SocketAddrV4], peer_seed: usize) -> Result<Vec<u8>, String> {
        let count = self.manifest.piece_count();
        let max_payload = self.manifest.piece_size + 64;
        let in_flight = HashSet::new();

        for _round in 0..(count * 4 + 16) {
            let local_bf = self
                .bitfield
                .lock()
                .map(|g| g.clone())
                .map_err(|_| "Bitfield lock poisoned".to_string())?;
            if local_bf.is_complete() {
                break;
            }

            // Query peer bitfields.
            let mut peer_bfs: Vec<(usize, PeerBitfield)> = Vec::new();
            for (idx, addr) in peers.iter().enumerate() {
                if let Ok(mut s) = TcpStream::connect_timeout(
                    &std::net::SocketAddr::V4(*addr),
                    Duration::from_secs(2),
                ) {
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
                    if write_swarm_frame(&mut s, SwarmMsgKind::GetBitfield, &[]).is_ok() {
                        if let Ok((SwarmMsgKind::Bitfield, raw)) = read_swarm_frame(&mut s, max_payload) {
                            peer_bfs.push((idx, PeerBitfield::from_bytes(count, &raw)));
                        }
                    }
                }
            }

            let refs: Vec<(usize, &PeerBitfield)> =
                peer_bfs.iter().map(|(i, bf)| (*i, bf)).collect();
            let Some((piece_idx, peer_idx)) =
                select_rarest_piece(&local_bf, &in_flight, &refs, peer_seed)
            else {
                std::thread::sleep(Duration::from_millis(15));
                continue;
            };

            // Fetch selected piece from chosen peer and verify SHA-256 immediately.
            let target = peers[peer_idx];
            if let Ok(mut s) =
                TcpStream::connect_timeout(&std::net::SocketAddr::V4(target), Duration::from_secs(2))
            {
                let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
                let req = (piece_idx as u32).to_le_bytes();
                if write_swarm_frame(&mut s, SwarmMsgKind::RequestPiece, &req).is_ok() {
                    if let Ok((SwarmMsgKind::PieceData, body)) = read_swarm_frame(&mut s, max_payload) {
                        if body.len() >= 4 {
                            let got_idx = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
                            let piece_data = &body[4..];
                            if got_idx == piece_idx && self.manifest.verify_piece(piece_idx, piece_data) {
                                if let Ok(mut store) = self.pieces.lock() {
                                    store[piece_idx] = Some(piece_data.to_vec());
                                }
                                if let Ok(mut bf) = self.bitfield.lock() {
                                    bf.set(piece_idx);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Reassemble verified complete payload.
        let store = self
            .pieces
            .lock()
            .map_err(|_| "Piece store lock poisoned".to_string())?;
        let mut out = Vec::with_capacity(self.manifest.total_bytes as usize);
        for (i, slot) in store.iter().enumerate() {
            let Some(bytes) = slot else {
                return Err(format!("Swarm incomplete: missing piece {i}"));
            };
            out.extend_from_slice(bytes);
        }
        Ok(out)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for SwarmNode {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_swarm_distributes_pieces_across_peers_with_sha256_verification() {
        let original: Vec<u8> = (0..160 * 1024usize)
            .map(|i| ((i.wrapping_mul(131) ^ (i >> 5)) & 0xFF) as u8)
            .collect();
        let (manifest, pieces) = SwarmManifest::from_bytes("game_patch.pak", &original, 16 * 1024);
        assert_eq!(manifest.piece_count(), 10);

        let seeder = SwarmNode::start(manifest.clone(), Some(pieces), Ipv4Addr::LOCALHOST)
            .expect("start seeder");
        let peer_a = Arc::new(
            SwarmNode::start(manifest.clone(), None, Ipv4Addr::LOCALHOST).expect("start peer A"),
        );
        let peer_b = Arc::new(
            SwarmNode::start(manifest.clone(), None, Ipv4Addr::LOCALHOST).expect("start peer B"),
        );

        let seeder_addr = seeder.addr();
        let a_addr = peer_a.addr();
        let b_addr = peer_b.addr();

        let pa = Arc::clone(&peer_a);
        let ta = std::thread::spawn(move || pa.sync_from_peers(&[seeder_addr, b_addr], 1));
        let pb = Arc::clone(&peer_b);
        let tb = std::thread::spawn(move || pb.sync_from_peers(&[seeder_addr, a_addr], 7));

        let got_a = ta.join().unwrap().expect("peer A complete");
        let got_b = tb.join().unwrap().expect("peer B complete");
        assert_eq!(got_a, original);
        assert_eq!(got_b, original);
        assert!(seeder.uploaded_piece_count() > 0);
    }

    #[test]
    fn rarest_first_scheduler_picks_least_replicated_piece() {
        let local = PeerBitfield::empty(4);
        let mut p1 = PeerBitfield::full(4);
        let mut p2 = PeerBitfield::empty(4);
        p2.set(0);
        p2.set(1);
        p2.set(3); // piece 2 is ONLY on p1 -> rarest!
        let _ = &mut p1;

        let chosen = select_rarest_piece(&local, &HashSet::new(), &[(0, &p1), (1, &p2)], 0);
        assert_eq!(chosen, Some((2, 0)));
    }
}
