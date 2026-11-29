//! Integration tests for FTP resumable uploads with `.scpart` sidecar safety (P0-3 / M6).

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use supercopy::core::remote::ftp::{format_scpart_marker, FtpClient};
use supercopy::net_transfer::protocol::CngSha256;

fn sha256_file(path: &Path) -> [u8; 32] {
    let mut f = File::open(path).unwrap();
    let mut hasher = CngSha256::new().unwrap();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]).unwrap();
    }
    hasher.finalize().unwrap()
}

struct MiniFtpServer {
    port: u16,
    #[allow(dead_code)]
    root: PathBuf,
    rest_calls: Arc<AtomicU64>,
    dele_calls: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MiniFtpServer {
    fn start(root: PathBuf, reject_rest: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback FTP");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).ok();

        let rest_calls = Arc::new(AtomicU64::new(0));
        let dele_calls = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let root_c = root.clone();
        let rest_c = Arc::clone(&rest_calls);
        let dele_c = Arc::clone(&dele_calls);
        let stop_c = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let r = root_c.clone();
                        let rc = Arc::clone(&rest_c);
                        let dc = Arc::clone(&dele_c);
                        thread::spawn(move || {
                            handle_ftp_client(stream, &r, reject_rest, &rc, &dc);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            root,
            rest_calls,
            dele_calls,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MiniFtpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn resolve_remote(root: &Path, remote: &str) -> PathBuf {
    let trimmed = remote.trim().trim_start_matches('/');
    root.join(trimmed.replace('/', "\\"))
}

fn handle_ftp_client(
    mut ctrl: TcpStream,
    root: &Path,
    reject_rest: bool,
    rest_calls: &AtomicU64,
    dele_calls: &AtomicU64,
) {
    let _ = ctrl.set_nonblocking(false);
    let _ = ctrl.write_all(b"220 MiniFtpServer Ready\r\n");
    let mut reader = BufReader::new(ctrl.try_clone().unwrap());
    let mut pasv_listener: Option<TcpListener> = None;
    let mut rest_offset: u64 = 0;

    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let cmd_line = line.trim();
        let (cmd, arg) = match cmd_line.split_once(' ') {
            Some((c, a)) => (c.to_ascii_uppercase(), a.trim()),
            None => (cmd_line.to_ascii_uppercase(), ""),
        };
        match cmd.as_str() {
            "USER" => {
                let _ = ctrl.write_all(b"331 Password required\r\n");
            }
            "PASS" => {
                let _ = ctrl.write_all(b"230 Logged in\r\n");
            }
            "SYST" => {
                let _ = ctrl.write_all(b"215 UNIX Type: L8\r\n");
            }
            "FEAT" => {
                let _ = ctrl.write_all(b"211-Features:\r\n SIZE\r\n REST STREAM\r\n211 End\r\n");
            }
            "OPTS" | "TYPE" => {
                let _ = ctrl.write_all(b"200 OK\r\n");
            }
            "MKD" | "CWD" | "PWD" => {
                let _ = ctrl.write_all(b"250 OK\r\n");
            }
            "PASV" => {
                let dl = TcpListener::bind("127.0.0.1:0").unwrap();
                let p = dl.local_addr().unwrap().port();
                let p1 = p / 256;
                let p2 = p % 256;
                pasv_listener = Some(dl);
                let resp = format!("227 Entering Passive Mode (127,0,0,1,{p1},{p2})\r\n");
                let _ = ctrl.write_all(resp.as_bytes());
            }
            "SIZE" => {
                let path = resolve_remote(root, arg);
                if let Ok(meta) = fs::metadata(&path) {
                    let resp = format!("213 {}\r\n", meta.len());
                    let _ = ctrl.write_all(resp.as_bytes());
                } else {
                    let _ = ctrl.write_all(b"550 File not found\r\n");
                }
            }
            "REST" => {
                rest_calls.fetch_add(1, Ordering::Relaxed);
                if reject_rest {
                    let _ = ctrl.write_all(b"502 REST not supported\r\n");
                } else if let Ok(off) = arg.parse::<u64>() {
                    rest_offset = off;
                    let _ = ctrl.write_all(b"350 Restarting at offset\r\n");
                } else {
                    let _ = ctrl.write_all(b"501 Invalid offset\r\n");
                }
            }
            "RETR" => {
                let path = resolve_remote(root, arg);
                if let (Ok(mut f), Some(dl)) = (File::open(&path), pasv_listener.take()) {
                    let _ = ctrl.write_all(b"150 Opening data connection\r\n");
                    if let Ok((mut ds, _)) = dl.accept() {
                        let _ = std::io::copy(&mut f, &mut ds);
                    }
                    let _ = ctrl.write_all(b"226 Transfer complete\r\n");
                } else {
                    let _ = ctrl.write_all(b"550 File not found\r\n");
                }
                rest_offset = 0;
            }
            "STOR" => {
                let path = resolve_remote(root, arg);
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if let Some(dl) = pasv_listener.take() {
                    let _ = ctrl.write_all(b"150 Opening data connection\r\n");
                    if let Ok((mut ds, _)) = dl.accept() {
                        let mut f = if rest_offset > 0 {
                            let mut file = OpenOptions::new()
                                .create(true)
                                .write(true)
                                .open(&path)
                                .unwrap();
                            file.seek(SeekFrom::Start(rest_offset)).unwrap();
                            file
                        } else {
                            File::create(&path).unwrap()
                        };
                        let mut buf = [0u8; 64 * 1024];
                        loop {
                            match ds.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    let _ = f.write_all(&buf[..n]);
                                }
                            }
                        }
                    }
                    let _ = ctrl.write_all(b"226 Transfer complete\r\n");
                } else {
                    let _ = ctrl.write_all(b"425 Use PASV first\r\n");
                }
                rest_offset = 0;
            }
            "DELE" => {
                dele_calls.fetch_add(1, Ordering::Relaxed);
                let path = resolve_remote(root, arg);
                let _ = fs::remove_file(&path);
                let _ = ctrl.write_all(b"250 Deleted\r\n");
            }
            "QUIT" => {
                let _ = ctrl.write_all(b"221 Bye\r\n");
                break;
            }
            _ => {
                let _ = ctrl.write_all(b"500 Unknown command\r\n");
            }
        }
    }
}

fn local_mtime_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[test]
fn ftp_resume_skips_rest_for_unrelated_existing_remote_file() {
    let base = std::env::temp_dir().join(format!("sc_ftp_unrelated_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let srv_root = base.join("srv");
    fs::create_dir_all(&srv_root).unwrap();

    // Unrelated smaller remote file with NO .scpart sidecar.
    fs::write(srv_root.join("report.bin"), b"OLD-UNRELATED-BYTES").unwrap();

    let local_file = base.join("report.bin");
    let local_data: Vec<u8> = (0..128 * 1024).map(|i| ((i * 31) % 251) as u8).collect();
    fs::write(&local_file, &local_data).unwrap();

    let srv = MiniFtpServer::start(srv_root.clone(), false);
    let client = FtpClient::new().unwrap();
    let session = client
        .connect("127.0.0.1", srv.port, Some("u"), Some("p"), true, false, false)
        .unwrap();
    let cancel = AtomicBool::new(false);
    let uploaded = session
        .resume_upload_streaming(
            &local_file.to_string_lossy(),
            "/report.bin",
            &cancel,
            None,
            |_| {},
        )
        .unwrap();
    assert_eq!(uploaded, local_data.len() as u64);
    assert_eq!(srv.rest_calls.load(Ordering::Relaxed), 0, "REST must not be used without matching .scpart");
    assert_eq!(fs::read(srv_root.join("report.bin")).unwrap(), local_data);
    assert!(!srv_root.join("report.bin.scpart").exists());

    drop(srv);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ftp_resume_uses_rest_when_scpart_marker_matches_and_deletes_marker() {
    let base = std::env::temp_dir().join(format!("sc_ftp_resume_ok_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let srv_root = base.join("srv");
    fs::create_dir_all(&srv_root).unwrap();

    let local_file = base.join("archive.bin");
    let local_data: Vec<u8> = (0..256 * 1024).map(|i| ((i * 17 + 5) % 253) as u8).collect();
    fs::write(&local_file, &local_data).unwrap();

    // Simulate interrupted upload: first 96 KiB already on server + matching .scpart sidecar.
    let partial_len = 96 * 1024;
    fs::write(srv_root.join("archive.bin"), &local_data[..partial_len]).unwrap();
    let marker = format_scpart_marker(local_data.len() as u64, local_mtime_secs(&local_file));
    fs::write(srv_root.join("archive.bin.scpart"), marker).unwrap();

    let srv = MiniFtpServer::start(srv_root.clone(), false);
    let client = FtpClient::new().unwrap();
    let session = client
        .connect("127.0.0.1", srv.port, Some("u"), Some("p"), true, false, false)
        .unwrap();
    let cancel = AtomicBool::new(false);
    let total = session
        .resume_upload_streaming(
            &local_file.to_string_lossy(),
            "/archive.bin",
            &cancel,
            None,
            |_| {},
        )
        .unwrap();
    assert_eq!(total, local_data.len() as u64);
    assert_eq!(srv.rest_calls.load(Ordering::Relaxed), 1, "REST must be used when .scpart matches");
    assert!(srv.dele_calls.load(Ordering::Relaxed) >= 1, ".scpart marker must be deleted on completion");
    assert!(!srv_root.join("archive.bin.scpart").exists());

    let local_hash = sha256_file(&local_file);
    let remote_hash = sha256_file(&srv_root.join("archive.bin"));
    assert_eq!(local_hash, remote_hash);

    drop(srv);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ftp_resume_reports_error_when_server_rejects_rest() {
    let base = std::env::temp_dir().join(format!("sc_ftp_rest_rej_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let srv_root = base.join("srv");
    fs::create_dir_all(&srv_root).unwrap();

    let local_file = base.join("clip.bin");
    let local_data = vec![0xABu8; 64 * 1024];
    fs::write(&local_file, &local_data).unwrap();
    fs::write(srv_root.join("clip.bin"), &local_data[..16 * 1024]).unwrap();
    let marker = format_scpart_marker(local_data.len() as u64, local_mtime_secs(&local_file));
    fs::write(srv_root.join("clip.bin.scpart"), marker).unwrap();

    let srv = MiniFtpServer::start(srv_root.clone(), true);
    let client = FtpClient::new().unwrap();
    let session = client
        .connect("127.0.0.1", srv.port, Some("u"), Some("p"), true, false, false)
        .unwrap();
    let cancel = AtomicBool::new(false);
    let res = session.resume_upload_streaming(
        &local_file.to_string_lossy(),
        "/clip.bin",
        &cancel,
        None,
        |_| {},
    );
    assert!(res.is_err(), "rejected REST must return an explicit error");

    drop(srv);
    let _ = fs::remove_dir_all(&base);
}

#[test]
#[ignore = "writes >1 GiB temporary files; run explicitly with -- --ignored"]
fn ftp_resume_over_1gb_streaming_matches_sha256() {
    let base = std::env::temp_dir().join(format!("sc_ftp_1gb_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let srv_root = base.join("srv");
    fs::create_dir_all(&srv_root).unwrap();

    let local_file = base.join("big_1gb.bin");
    let total_size: u64 = 1_080 * 1024 * 1024; // ~1.05 GiB
    let partial_size: u64 = 512 * 1024 * 1024;
    let chunk = vec![0x5Au8; 4 * 1024 * 1024];
    {
        let mut lf = File::create(&local_file).unwrap();
        let mut rf = File::create(srv_root.join("big_1gb.bin")).unwrap();
        let mut written = 0u64;
        while written < total_size {
            let take = ((total_size - written) as usize).min(chunk.len());
            lf.write_all(&chunk[..take]).unwrap();
            if written < partial_size {
                let rtake = ((partial_size - written) as usize).min(take);
                rf.write_all(&chunk[..rtake]).unwrap();
            }
            written += take as u64;
        }
    }
    let marker = format_scpart_marker(total_size, local_mtime_secs(&local_file));
    fs::write(srv_root.join("big_1gb.bin.scpart"), marker).unwrap();

    let srv = MiniFtpServer::start(srv_root.clone(), false);
    let client = FtpClient::new().unwrap();
    let session = client
        .connect("127.0.0.1", srv.port, Some("u"), Some("p"), true, false, false)
        .unwrap();
    let cancel = AtomicBool::new(false);
    let uploaded = session
        .resume_upload_streaming(
            &local_file.to_string_lossy(),
            "/big_1gb.bin",
            &cancel,
            None,
            |_| {},
        )
        .unwrap();
    assert_eq!(uploaded, total_size);
    assert_eq!(srv.rest_calls.load(Ordering::Relaxed), 1);

    let local_hash = sha256_file(&local_file);
    let remote_hash = sha256_file(&srv_root.join("big_1gb.bin"));
    assert_eq!(local_hash, remote_hash);

    drop(srv);
    let _ = fs::remove_dir_all(&base);
}
