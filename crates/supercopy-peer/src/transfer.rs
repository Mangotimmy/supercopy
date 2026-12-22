//! Pure-Rust encrypted high-bandwidth file & small-file batch (`SCFB`) transfer over TCP.
//!
//! Uses BLAKE3-XOF keyed stream encryption + BLAKE3 keyed MAC (AEAD) and LZ4 compression for
//! small-file batches, running identically on Windows, Linux, and macOS.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const FRAME_SMALL_BATCH: u8 = 1;
const FRAME_LARGE_FILE_HDR: u8 = 2;
const FRAME_LARGE_FILE_CHUNK: u8 = 3;
const FRAME_DONE: u8 = 4;

const SMALL_FILE_THRESHOLD: u64 = 256 * 1024;
const BATCH_TARGET_BYTES: usize = 2 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct TransferProgress {
    pub files_done: u64,
    pub total_files: u64,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub current_file: String,
}

#[derive(Debug, Clone, Default)]
pub struct TransferSummary {
    pub files_transferred: u64,
    pub bytes_transferred: u64,
}

struct AeadChannel {
    enc_key: [u8; 32],
    mac_key: [u8; 32],
    tx_seq: u64,
    rx_seq: u64,
}

impl AeadChannel {
    fn new(session_key: &[u8; 32]) -> Self {
        let enc_key = *blake3::Hasher::new_keyed(session_key)
            .update(b"SuperCopy-v4-EncKey")
            .finalize()
            .as_bytes();
        let mac_key = *blake3::Hasher::new_keyed(session_key)
            .update(b"SuperCopy-v4-MacKey")
            .finalize()
            .as_bytes();
        Self {
            enc_key,
            mac_key,
            tx_seq: 0,
            rx_seq: 0,
        }
    }

    fn xor_keystream(&self, seq: u64, data: &mut [u8]) {
        let mut xof = blake3::Hasher::new_keyed(&self.enc_key)
            .update(&seq.to_le_bytes())
            .finalize_xof();
        let mut ks = [0u8; 8192];
        let mut off = 0usize;
        while off < data.len() {
            let n = (data.len() - off).min(ks.len());
            xof.fill(&mut ks[..n]);
            for i in 0..n {
                data[off + i] ^= ks[i];
            }
            off += n;
        }
    }

    fn compute_mac(&self, seq: u64, kind: u8, ciphertext: &[u8]) -> [u8; 32] {
        let mut h = blake3::Hasher::new_keyed(&self.mac_key);
        h.update(&seq.to_le_bytes());
        h.update(&[kind]);
        h.update(&(ciphertext.len() as u32).to_le_bytes());
        h.update(ciphertext);
        *h.finalize().as_bytes()
    }

    fn write_frame<W: Write>(&mut self, w: &mut W, kind: u8, payload: &[u8]) -> Result<(), String> {
        if payload.len() > MAX_FRAME_BYTES {
            return Err("Frame exceeds 4 MiB cap".to_owned());
        }
        let seq = self.tx_seq;
        self.tx_seq += 1;
        let mut ct = payload.to_vec();
        self.xor_keystream(seq, &mut ct);
        let mac = self.compute_mac(seq, kind, &ct);
        w.write_all(&[kind]).map_err(|e| format!("Write frame kind: {e}"))?;
        w.write_all(&(ct.len() as u32).to_le_bytes())
            .map_err(|e| format!("Write frame len: {e}"))?;
        w.write_all(&ct).map_err(|e| format!("Write frame body: {e}"))?;
        w.write_all(&mac).map_err(|e| format!("Write frame mac: {e}"))?;
        Ok(())
    }

    fn read_frame<R: Read>(&mut self, r: &mut R) -> Result<(u8, Vec<u8>), String> {
        let mut hdr = [0u8; 5];
        r.read_exact(&mut hdr).map_err(|e| format!("Read frame header: {e}"))?;
        let kind = hdr[0];
        let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err("Incoming frame exceeds 4 MiB cap".to_owned());
        }
        let mut ct = vec![0u8; len];
        r.read_exact(&mut ct).map_err(|e| format!("Read frame body: {e}"))?;
        let mut mac = [0u8; 32];
        r.read_exact(&mut mac).map_err(|e| format!("Read frame mac: {e}"))?;
        let seq = self.rx_seq;
        self.rx_seq += 1;
        let expected = self.compute_mac(seq, kind, &ct);
        if !crate::ct_eq_32(&mac, &expected) {
            return Err("Frame authentication failed (corrupted or tampered stream)".to_owned());
        }
        self.xor_keystream(seq, &mut ct);
        Ok((kind, ct))
    }
}

fn sanitize_rel_path(rel: &str) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for comp in Path::new(&rel.replace('\\', "/")).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(format!("Rejected unsafe relative path: {rel}")),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("Empty relative path".to_owned());
    }
    Ok(clean)
}

fn collect_files(roots: &[PathBuf]) -> Result<Vec<(PathBuf, String, u64)>, String> {
    let mut out = Vec::new();
    for root in roots {
        if root.is_file() {
            let meta = fs::metadata(root).map_err(|e| format!("Stat {:?}: {e}", root))?;
            let name = root
                .file_name()
                .ok_or_else(|| format!("Invalid file name: {:?}", root))?
                .to_string_lossy()
                .into_owned();
            out.push((root.clone(), name, meta.len()));
        } else if root.is_dir() {
            let base = root.parent().unwrap_or(root);
            walk_dir(root, base, &mut out)?;
        }
    }
    Ok(out)
}

fn walk_dir(dir: &Path, base: &Path, out: &mut Vec<(PathBuf, String, u64)>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| format!("Read dir {:?}: {e}", dir))? {
        let entry = entry.map_err(|e| format!("Dir entry: {e}"))?;
        let path = entry.path();
        let meta = entry.metadata().map_err(|e| format!("Meta {:?}: {e}", path))?;
        if meta.is_dir() {
            walk_dir(&path, base, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((path, rel, meta.len()));
        }
    }
    Ok(())
}

/// Sends files/folders over an authenticated stream using LZ4-compressed small-file batches
/// (`<= 256 KiB`) and chunked streaming for larger files.
pub fn send_files<S: Read + Write>(
    stream: &mut S,
    session_key: &[u8; 32],
    roots: &[PathBuf],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&TransferProgress),
) -> Result<TransferSummary, String> {
    let files = collect_files(roots)?;
    let total_files = files.len() as u64;
    let total_bytes: u64 = files.iter().map(|(_, _, sz)| *sz).sum();
    let mut prog = TransferProgress {
        total_files,
        total_bytes,
        ..Default::default()
    };
    let mut aead = AeadChannel::new(session_key);
    let mut batch_buf: Vec<u8> = Vec::with_capacity(BATCH_TARGET_BYTES);
    let mut batch_count: u32 = 0;

    let flush_batch = |aead: &mut AeadChannel,
                       stream: &mut S,
                       buf: &mut Vec<u8>,
                       count: &mut u32|
     -> Result<(), String> {
        if *count == 0 {
            return Ok(());
        }
        let compressed = lz4_flex::compress_prepend_size(buf);
        let (flag, payload): (u8, &[u8]) = if compressed.len() + 16 < buf.len() {
            (1, &compressed)
        } else {
            (0, buf.as_slice())
        };
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.push(flag);
        frame.extend_from_slice(&(*count).to_le_bytes());
        frame.extend_from_slice(payload);
        aead.write_frame(stream, FRAME_SMALL_BATCH, &frame)?;
        buf.clear();
        *count = 0;
        Ok(())
    };

    for (path, rel, size) in files {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_owned());
        }
        prog.current_file = rel.clone();
        if size <= SMALL_FILE_THRESHOLD {
            let data = fs::read(&path).map_err(|e| format!("Read {:?}: {e}", path))?;
            let rel_b = rel.as_bytes();
            let entry_len = 2 + rel_b.len() + 4 + data.len();
            if batch_count > 0 && batch_buf.len() + entry_len > BATCH_TARGET_BYTES {
                flush_batch(&mut aead, stream, &mut batch_buf, &mut batch_count)?;
            }
            batch_buf.extend_from_slice(&(rel_b.len() as u16).to_le_bytes());
            batch_buf.extend_from_slice(rel_b);
            batch_buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            batch_buf.extend_from_slice(&data);
            batch_count += 1;
            prog.files_done += 1;
            prog.bytes_done += data.len() as u64;
            on_progress(&prog);
        } else {
            flush_batch(&mut aead, stream, &mut batch_buf, &mut batch_count)?;
            let rel_b = rel.as_bytes();
            let mut hdr = Vec::with_capacity(2 + rel_b.len() + 8);
            hdr.extend_from_slice(&(rel_b.len() as u16).to_le_bytes());
            hdr.extend_from_slice(rel_b);
            hdr.extend_from_slice(&size.to_le_bytes());
            aead.write_frame(stream, FRAME_LARGE_FILE_HDR, &hdr)?;

            let mut f = File::open(&path).map_err(|e| format!("Open {:?}: {e}", path))?;
            let mut chunk = vec![0u8; 512 * 1024];
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Transfer cancelled".to_owned());
                }
                let n = f.read(&mut chunk).map_err(|e| format!("Read {:?}: {e}", path))?;
                if n == 0 {
                    break;
                }
                aead.write_frame(stream, FRAME_LARGE_FILE_CHUNK, &chunk[..n])?;
                prog.bytes_done += n as u64;
                on_progress(&prog);
            }
            prog.files_done += 1;
            on_progress(&prog);
        }
    }

    flush_batch(&mut aead, stream, &mut batch_buf, &mut batch_count)?;
    aead.write_frame(stream, FRAME_DONE, &[])?;
    stream.flush().map_err(|e| format!("Flush done: {e}"))?;

    Ok(TransferSummary {
        files_transferred: prog.files_done,
        bytes_transferred: prog.bytes_done,
    })
}

/// Receives files/folders from an authenticated stream into `dest_dir` using a `DirCache`.
pub fn receive_files<S: Read + Write>(
    stream: &mut S,
    session_key: &[u8; 32],
    dest_dir: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&TransferProgress),
) -> Result<TransferSummary, String> {
    fs::create_dir_all(dest_dir).map_err(|e| format!("Create dest dir: {e}"))?;
    let mut aead = AeadChannel::new(session_key);
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let mut prog = TransferProgress::default();
    let mut active_large: Option<(File, u64)> = None;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_owned());
        }
        let (kind, body) = aead.read_frame(stream)?;
        match kind {
            FRAME_SMALL_BATCH => {
                if body.len() < 5 {
                    return Err("Truncated small-file batch".to_owned());
                }
                let compressed = body[0] != 0;
                let count = u32::from_le_bytes([body[1], body[2], body[3], body[4]]);
                let raw = if compressed {
                    lz4_flex::decompress_size_prepended(&body[5..])
                        .map_err(|e| format!("LZ4 decompress failed: {e}"))?
                } else {
                    body[5..].to_vec()
                };
                let mut cur = 0usize;
                for _ in 0..count {
                    if cur + 2 > raw.len() {
                        return Err("Corrupt batch path len".to_owned());
                    }
                    let plen = u16::from_le_bytes([raw[cur], raw[cur + 1]]) as usize;
                    cur += 2;
                    if cur + plen + 4 > raw.len() {
                        return Err("Corrupt batch entry".to_owned());
                    }
                    let rel = String::from_utf8_lossy(&raw[cur..cur + plen]).into_owned();
                    cur += plen;
                    let dlen = u32::from_le_bytes([raw[cur], raw[cur + 1], raw[cur + 2], raw[cur + 3]]) as usize;
                    cur += 4;
                    if cur + dlen > raw.len() {
                        return Err("Corrupt batch data".to_owned());
                    }
                    let target = dest_dir.join(sanitize_rel_path(&rel)?);
                    if let Some(parent) = target.parent() {
                        if created_dirs.insert(parent.to_path_buf()) {
                            fs::create_dir_all(parent)
                                .map_err(|e| format!("Create dir {:?}: {e}", parent))?;
                        }
                    }
                    fs::write(&target, &raw[cur..cur + dlen])
                        .map_err(|e| format!("Write {:?}: {e}", target))?;
                    cur += dlen;
                    prog.files_done += 1;
                    prog.bytes_done += dlen as u64;
                    prog.current_file = rel;
                }
                on_progress(&prog);
            }
            FRAME_LARGE_FILE_HDR => {
                if body.len() < 10 {
                    return Err("Truncated large-file header".to_owned());
                }
                let plen = u16::from_le_bytes([body[0], body[1]]) as usize;
                if body.len() < 2 + plen + 8 {
                    return Err("Corrupt large-file header".to_owned());
                }
                let rel = String::from_utf8_lossy(&body[2..2 + plen]).into_owned();
                let size = u64::from_le_bytes(body[2 + plen..10 + plen].try_into().unwrap());
                let target = dest_dir.join(sanitize_rel_path(&rel)?);
                if let Some(parent) = target.parent() {
                    if created_dirs.insert(parent.to_path_buf()) {
                        fs::create_dir_all(parent)
                            .map_err(|e| format!("Create dir {:?}: {e}", parent))?;
                    }
                }
                let f = File::create(&target).map_err(|e| format!("Create {:?}: {e}", target))?;
                prog.current_file = rel;
                if size == 0 {
                    prog.files_done += 1;
                    on_progress(&prog);
                } else {
                    active_large = Some((f, size));
                }
            }
            FRAME_LARGE_FILE_CHUNK => {
                if let Some((ref mut f, ref mut rem)) = active_large {
                    f.write_all(&body).map_err(|e| format!("Write chunk: {e}"))?;
                    prog.bytes_done += body.len() as u64;
                    *rem = rem.saturating_sub(body.len() as u64);
                    if *rem == 0 {
                        active_large = None;
                        prog.files_done += 1;
                    }
                    on_progress(&prog);
                } else {
                    return Err("Unexpected large-file chunk without header".to_owned());
                }
            }
            FRAME_DONE => break,
            _ => return Err(format!("Unknown transfer frame kind: {kind}")),
        }
    }

    Ok(TransferSummary {
        files_transferred: prog.files_done,
        bytes_transferred: prog.bytes_done,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn encrypted_small_file_batch_roundtrip() {
        let root = std::env::temp_dir().join(format!(
            "sc_peer_xfer_{}_{}",
            std::process::id(),
            crate::hex_encode(&crate::random_bytes::<4>().unwrap())
        ));
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(src.join("nested")).unwrap();
        for i in 0..32u8 {
            fs::write(src.join(format!("nested/f_{i}.bin")), vec![i; 4096]).unwrap();
        }
        let key = crate::random_bytes::<32>().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let dst_c = dst.clone();
        let r_th = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            receive_files(&mut s, &key, &dst_c, &AtomicBool::new(false), |_| {}).unwrap()
        });
        let mut cs = TcpStream::connect(addr).unwrap();
        let sent = send_files(&mut cs, &key, &[src.clone()], &AtomicBool::new(false), |_| {}).unwrap();
        let recv = r_th.join().unwrap();
        assert_eq!(sent.files_transferred, 32);
        assert_eq!(recv.files_transferred, 32);
        assert_eq!(recv.bytes_transferred, 32 * 4096);
        for i in 0..32u8 {
            let got = fs::read(dst.join(format!("src/nested/f_{i}.bin"))).unwrap();
            assert_eq!(got, vec![i; 4096]);
        }
        let _ = fs::remove_dir_all(&root);
    }
}
