//! Cross-platform parallel local/mounted-network Copy / Move / Sync engine with adaptive
//! small-file turbo (16–24 workers + shared DirCache), BLAKE3 verify, speed limiter, history & jobs.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    Copy,
    Move,
    Sync,
}

impl TransferMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::Move => "Move",
            Self::Sync => "Sync",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictMode {
    DiffSizeDate,
    Overwrite,
    Skip,
    AutoRename,
}

impl ConflictMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::DiffSizeDate => "Diff (Size/Date)",
            Self::Overwrite => "Overwrite All",
            Self::Skip => "Skip Existing",
            Self::AutoRename => "Auto Rename",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CopyJobConfig {
    pub sources: Vec<PathBuf>,
    pub destination: PathBuf,
    pub mode: TransferMode,
    pub conflict: ConflictMode,
    pub verify_blake3: bool,
    pub speed_limit_mb: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ActiveTransferState {
    pub running: bool,
    pub paused: bool,
    pub total_files: u64,
    pub completed_files: u64,
    pub failed_files: u64,
    pub skipped_files: u64,
    pub total_bytes: u64,
    pub completed_bytes: u64,
    pub speed_mb_s: f32,
    pub current_file: String,
    pub speed_history: VecDeque<f32>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HistoryRecord {
    pub timestamp_unix: u64,
    pub mode: String,
    pub destination: String,
    pub files: u64,
    pub bytes: u64,
    pub avg_mb_s: f32,
    pub failed: u64,
}

#[derive(Debug, Clone)]
pub struct SavedJob {
    pub name: String,
    pub source: String,
    pub destination: String,
    pub mode: String,
}

#[derive(Debug, Clone)]
pub struct SavedMount {
    pub name: String,
    pub protocol: String,
    pub address: String,
}

fn config_file(name: &str) -> PathBuf {
    supercopy_peer::identity::config_dir().join(name)
}

pub fn load_history() -> Vec<HistoryRecord> {
    let mut out = Vec::new();
    if let Ok(raw) = fs::read_to_string(config_file("app_history.tsv")) {
        for line in raw.lines() {
            let p: Vec<&str> = line.split('\t').collect();
            if p.len() >= 7 {
                out.push(HistoryRecord {
                    timestamp_unix: p[0].parse().unwrap_or(0),
                    mode: p[1].to_owned(),
                    destination: p[2].to_owned(),
                    files: p[3].parse().unwrap_or(0),
                    bytes: p[4].parse().unwrap_or(0),
                    avg_mb_s: p[5].parse().unwrap_or(0.0),
                    failed: p[6].parse().unwrap_or(0),
                });
            }
        }
    }
    out.reverse();
    out
}

pub fn append_history(rec: &HistoryRecord) {
    let path = config_file("app_history.tsv");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(
            f,
            "{}\t{}\t{}\t{}\t{}\t{:.2}\t{}",
            rec.timestamp_unix,
            rec.mode.replace('\t', " "),
            rec.destination.replace('\t', " "),
            rec.files,
            rec.bytes,
            rec.avg_mb_s,
            rec.failed
        );
    }
}

pub fn clear_history() {
    let _ = fs::remove_file(config_file("app_history.tsv"));
}

pub fn load_jobs() -> Vec<SavedJob> {
    let mut out = Vec::new();
    if let Ok(raw) = fs::read_to_string(config_file("app_jobs.tsv")) {
        for line in raw.lines() {
            let p: Vec<&str> = line.split('\t').collect();
            if p.len() >= 4 {
                out.push(SavedJob {
                    name: p[0].to_owned(),
                    source: p[1].to_owned(),
                    destination: p[2].to_owned(),
                    mode: p[3].to_owned(),
                });
            }
        }
    }
    out
}

pub fn save_jobs(jobs: &[SavedJob]) {
    let path = config_file("app_jobs.tsv");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut buf = String::new();
    for j in jobs {
        buf.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            j.name.replace('\t', " "),
            j.source.replace('\t', " "),
            j.destination.replace('\t', " "),
            j.mode.replace('\t', " ")
        ));
    }
    let _ = fs::write(&path, buf);
}

pub fn load_mounts() -> Vec<SavedMount> {
    let mut out = Vec::new();
    if let Ok(raw) = fs::read_to_string(config_file("app_mounts.tsv")) {
        for line in raw.lines() {
            let p: Vec<&str> = line.split('\t').collect();
            if p.len() >= 3 {
                out.push(SavedMount {
                    name: p[0].to_owned(),
                    protocol: p[1].to_owned(),
                    address: p[2].to_owned(),
                });
            }
        }
    }
    out
}

pub fn save_mounts(mounts: &[SavedMount]) {
    let path = config_file("app_mounts.tsv");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut buf = String::new();
    for m in mounts {
        buf.push_str(&format!(
            "{}\t{}\t{}\n",
            m.name.replace('\t', " "),
            m.protocol.replace('\t', " "),
            m.address.replace('\t', " ")
        ));
    }
    let _ = fs::write(&path, buf);
}

fn enumerate_items(sources: &[PathBuf], dest_root: &Path) -> Vec<(PathBuf, PathBuf, u64)> {
    let mut out = Vec::new();
    for src in sources {
        if src.is_file() {
            let size = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            if let Some(name) = src.file_name() {
                out.push((src.clone(), dest_root.join(name), size));
            }
        } else if src.is_dir() {
            let folder_name = src
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("folder"));
            walk_dir(src, &dest_root.join(folder_name), &mut out);
        }
    }
    out
}

fn walk_dir(src_dir: &Path, dst_dir: &Path, out: &mut Vec<(PathBuf, PathBuf, u64)>) {
    let Ok(entries) = fs::read_dir(src_dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        let dst = dst_dir.join(entry.file_name());
        if meta.is_dir() {
            walk_dir(&p, &dst, out);
        } else if meta.is_file() {
            out.push((p, dst, meta.len()));
        }
    }
}

fn auto_rename_path(dst: &Path) -> PathBuf {
    let stem = dst.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = dst.extension().and_then(|s| s.to_str()).unwrap_or("");
    for i in 1..10_000 {
        let name = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        let cand = dst.with_file_name(name);
        if !cand.exists() {
            return cand;
        }
    }
    dst.to_path_buf()
}

/// Runs a parallel copy/move/sync job with adaptive small-file worker scaling and live telemetry.
pub fn run_copy_job(
    cfg: CopyJobConfig,
    state: Arc<Mutex<ActiveTransferState>>,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    on_tick: impl Fn() + Send + Sync + 'static,
) -> HistoryRecord {
    let started = Instant::now();
    let items = enumerate_items(&cfg.sources, &cfg.destination);
    let total_files = items.len() as u64;
    let total_bytes: u64 = items.iter().map(|(_, _, s)| *s).sum();
    let small_count = items.iter().filter(|(_, _, s)| *s <= 256 * 1024).count();
    let small_turbo = items.len() >= 16 && small_count * 10 >= items.len() * 7;
    let cpu = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let worker_count = if small_turbo {
        (cpu * 2).clamp(8, 24)
    } else {
        cpu.clamp(2, 8)
    }
    .min(items.len().max(1));

    if let Ok(mut st) = state.lock() {
        *st = ActiveTransferState {
            running: true,
            paused: false,
            total_files,
            total_bytes,
            speed_history: VecDeque::with_capacity(64),
            ..Default::default()
        };
    }
    on_tick();

    let items_arc = Arc::new(items);
    let cursor = Arc::new(AtomicUsize::new(0));
    let completed_files = Arc::new(AtomicU64::new(0));
    let failed_files = Arc::new(AtomicU64::new(0));
    let skipped_files = Arc::new(AtomicU64::new(0));
    let completed_bytes = Arc::new(AtomicU64::new(0));
    // Pre-create all unique destination parent directories before spawning workers
    // to avoid concurrent create_dir_all races and remove mutex contention in the hot loop.
    {
        let mut unique_dirs = HashSet::new();
        for (_, dst, _) in items_arc.iter() {
            if let Some(parent) = dst.parent() {
                if unique_dirs.insert(parent.to_path_buf()) {
                    let _ = fs::create_dir_all(parent);
                }
            }
        }
    }
    let on_tick = Arc::new(on_tick);

    // Telemetry sampler thread (updates speed & speed_history every 250ms)
    let sampler_done = Arc::new(AtomicBool::new(false));
    let s_done = Arc::clone(&sampler_done);
    let s_state = Arc::clone(&state);
    let s_bytes = Arc::clone(&completed_bytes);
    let s_files = Arc::clone(&completed_files);
    let s_fail = Arc::clone(&failed_files);
    let s_skip = Arc::clone(&skipped_files);
    let s_tick = Arc::clone(&on_tick);
    let sampler = thread::spawn(move || {
        let mut prev_bytes = 0u64;
        let mut prev_t = Instant::now();
        while !s_done.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(250));
            let now_bytes = s_bytes.load(Ordering::Relaxed);
            let dt = prev_t.elapsed().as_secs_f32().max(0.05);
            let mb_s = ((now_bytes.saturating_sub(prev_bytes)) as f32 / (1024.0 * 1024.0)) / dt;
            prev_bytes = now_bytes;
            prev_t = Instant::now();
            if let Ok(mut st) = s_state.lock() {
                st.completed_bytes = now_bytes;
                st.completed_files = s_files.load(Ordering::Relaxed);
                st.failed_files = s_fail.load(Ordering::Relaxed);
                st.skipped_files = s_skip.load(Ordering::Relaxed);
                st.speed_mb_s = mb_s;
                if st.speed_history.len() >= 60 {
                    st.speed_history.pop_front();
                }
                st.speed_history.push_back(mb_s);
            }
            s_tick();
        }
    });

    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let items_ref = Arc::clone(&items_arc);
        let cur = Arc::clone(&cursor);
        let c_files = Arc::clone(&completed_files);
        let f_files = Arc::clone(&failed_files);
        let s_files = Arc::clone(&skipped_files);
        let c_bytes = Arc::clone(&completed_bytes);
        let st_ref = Arc::clone(&state);
        let cancel_ref = Arc::clone(&cancel);
        let pause_ref = Arc::clone(&pause);
        let mode = cfg.mode;
        let conflict = cfg.conflict;
        let verify = cfg.verify_blake3;
        let limit_mb = cfg.speed_limit_mb;

        handles.push(thread::spawn(move || {
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                if cancel_ref.load(Ordering::Relaxed) {
                    break;
                }
                while pause_ref.load(Ordering::Relaxed) && !cancel_ref.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }
                let idx = cur.fetch_add(1, Ordering::Relaxed);
                let Some((src, dst_orig, size)) = items_ref.get(idx) else {
                    break;
                };
                if let Ok(mut st) = st_ref.lock() {
                    st.current_file = src
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                }
                let mut dst = dst_orig.clone();
                if dst.exists() {
                    match conflict {
                        ConflictMode::Skip => {
                            s_files.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        ConflictMode::DiffSizeDate => {
                            if let (Ok(sm), Ok(dm)) = (fs::metadata(src), fs::metadata(&dst)) {
                                if sm.len() == dm.len()
                                    && sm.modified().ok() == dm.modified().ok()
                                {
                                    s_files.fetch_add(1, Ordering::Relaxed);
                                    continue;
                                }
                            }
                        }
                        ConflictMode::AutoRename => dst = auto_rename_path(&dst),
                        ConflictMode::Overwrite => {}
                    }
                }
                let res = copy_one_file(
                    src,
                    &dst,
                    *size,
                    &mut buf,
                    verify,
                    limit_mb,
                    &c_bytes,
                    &cancel_ref,
                );
                match res {
                    Ok(()) => {
                        if mode == TransferMode::Move {
                            let _ = fs::remove_file(src);
                        }
                        c_files.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        f_files.fetch_add(1, Ordering::Relaxed);
                        if let Ok(mut st) = st_ref.lock() {
                            st.last_error = Some(e);
                        }
                    }
                }
            }
        }));
    }

    for h in handles {
        let _ = h.join();
    }
    sampler_done.store(true, Ordering::Relaxed);
    let _ = sampler.join();

    let done_files = completed_files.load(Ordering::Relaxed);
    let done_bytes = completed_bytes.load(Ordering::Relaxed);
    let fail = failed_files.load(Ordering::Relaxed);
    let elapsed = started.elapsed().as_secs_f32().max(0.01);
    let avg_mb_s = (done_bytes as f32 / (1024.0 * 1024.0)) / elapsed;

    if let Ok(mut st) = state.lock() {
        st.running = false;
        st.paused = false;
        st.completed_files = done_files;
        st.completed_bytes = done_bytes;
        st.failed_files = fail;
        st.skipped_files = skipped_files.load(Ordering::Relaxed);
        st.speed_mb_s = 0.0;
    }
    on_tick();

    let rec = HistoryRecord {
        timestamp_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        mode: cfg.mode.label().to_owned(),
        destination: cfg.destination.to_string_lossy().into_owned(),
        files: done_files,
        bytes: done_bytes,
        avg_mb_s,
        failed: fail,
    };
    append_history(&rec);
    rec
}

#[allow(clippy::too_many_arguments)]
fn copy_one_file(
    src: &Path,
    dst: &Path,
    size: u64,
    buf: &mut [u8],
    verify: bool,
    limit_mb: u32,
    completed_bytes: &AtomicU64,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut reader = File::open(src).map_err(|e| format!("Open {:?}: {e}", src))?;
    let mut writer = File::create(dst).map_err(|e| format!("Create {:?}: {e}", dst))?;
    let mut src_hasher = verify.then(blake3::Hasher::new);

    if size <= buf.len() as u64 {
        let n = reader.read(buf).map_err(|e| format!("Read {:?}: {e}", src))?;
        if let Some(ref mut h) = src_hasher {
            h.update(&buf[..n]);
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("Write {:?}: {e}", dst))?;
        completed_bytes.fetch_add(n as u64, Ordering::Relaxed);
    } else {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".to_owned());
            }
            let n = reader.read(buf).map_err(|e| format!("Read {:?}: {e}", src))?;
            if n == 0 {
                break;
            }
            if let Some(ref mut h) = src_hasher {
                h.update(&buf[..n]);
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("Write {:?}: {e}", dst))?;
            completed_bytes.fetch_add(n as u64, Ordering::Relaxed);
            if limit_mb > 0 {
                let sleep_us = (n as u64 * 1_000_000) / ((limit_mb as u64) * 1024 * 1024).max(1);
                if sleep_us > 1000 {
                    thread::sleep(Duration::from_micros(sleep_us.min(200_000)));
                }
            }
        }
    }
    drop(writer);
    if let Some(h) = src_hasher {
        let expected = h.finalize();
        let mut check_f = File::open(dst).map_err(|e| format!("Verify open {:?}: {e}", dst))?;
        let mut dst_h = blake3::Hasher::new();
        loop {
            let n = check_f.read(buf).map_err(|e| format!("Verify read: {e}"))?;
            if n == 0 {
                break;
            }
            dst_h.update(&buf[..n]);
        }
        if dst_h.finalize() != expected {
            return Err(format!("BLAKE3 verification mismatch on {:?}", dst));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_small_file_copy_and_blake3_verify() {
        let root = std::env::temp_dir().join(format!("sc_app_copy_test_{}", std::process::id()));
        let src = root.join("src");
        let dst = root.join("dst");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(src.join("sub")).unwrap();
        for i in 0..24u8 {
            fs::write(src.join(format!("sub/f_{i}.bin")), vec![i; 4096]).unwrap();
        }
        let state = Arc::new(Mutex::new(ActiveTransferState::default()));
        let rec = run_copy_job(
            CopyJobConfig {
                sources: vec![src.clone()],
                destination: dst.clone(),
                mode: TransferMode::Copy,
                conflict: ConflictMode::Overwrite,
                verify_blake3: true,
                speed_limit_mb: 0,
            },
            Arc::clone(&state),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            || {},
        );
        assert_eq!(rec.files, 24);
        assert_eq!(rec.failed, 0);
        assert_eq!(rec.bytes, 24 * 4096);
        for i in 0..24u8 {
            assert_eq!(fs::read(dst.join(format!("src/sub/f_{i}.bin"))).unwrap(), vec![i; 4096]);
        }
        let _ = fs::remove_dir_all(&root);
    }
}
