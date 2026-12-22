//! Full SuperCopy Main App (macOS & Linux + Windows preview) with optional headless CLI flags.

mod app;
mod copy_engine;
mod volumes;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use supercopy_peer::{
    format_pin, host_authenticate, receive_files, DeviceIdentity, DiscoveryService, PinGuard,
    TrustedPeerStore,
};

fn build_supercopy_icon() -> eframe::egui::IconData {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let fx = x as f32 / (size - 1) as f32;
            let fy = y as f32 / (size - 1) as f32;
            // Rounded square mask (radius ~14px)
            let dx = (x as f32 - 31.5).abs() - 18.0;
            let dy = (y as f32 - 31.5).abs() - 18.0;
            let corner = dx.max(0.0).hypot(dy.max(0.0));
            if corner > 13.5 {
                continue;
            }
            // Fluent blue-cyan gradient
            let r = (24.0 + fx * 32.0) as u8;
            let g = (118.0 + fy * 76.0) as u8;
            let b = (224.0 + fx * 28.0) as u8;
            // White transfer double-arrow chevron motif in center
            let in_top_bar = y >= 21 && y <= 26 && x >= 18 && x <= 44;
            let in_bot_bar = y >= 37 && y <= 42 && x >= 20 && x <= 46;
            let in_top_tip = x >= 36 && x <= 47 && ((y as i32 - 23).abs() <= (47 - x as i32));
            let in_bot_tip = x >= 17 && x <= 28 && ((y as i32 - 39).abs() <= (x as i32 - 17));
            if in_top_bar || in_bot_bar || in_top_tip || in_bot_tip {
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = 255;
            }
        }
    }
    eframe::egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "SuperCopy v{} (macOS / Linux / Windows)\n\
             Usage:\n  supercopy-app                  Launch full SuperCopy Main App\n  \
             supercopy-app --discover       List nearby SuperCopy PCs\n  \
             supercopy-app --receive [DIR]  Headless discoverable receiver with 6-digit PIN\n  \
             supercopy-app --trusted        List remembered PCs\n  \
             supercopy-app --forget <ID>    Forget a remembered PC",
            env!("CARGO_PKG_VERSION")
        );
        return;
    }

    if args.iter().any(|a| a == "--trusted") {
        let store = TrustedPeerStore::load_default();
        let list = store.list();
        if list.is_empty() {
            println!("No remembered PCs.");
        } else {
            for p in list {
                println!(
                    "{}  [{}]  {}  ({})",
                    p.display_name,
                    p.os.display_label(),
                    p.device_id,
                    p.last_transport
                );
            }
        }
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--forget") {
        if let Some(id) = args.get(pos + 1) {
            let mut store = TrustedPeerStore::load_default();
            match store.forget(id) {
                Ok(true) => println!("Forgot PC {id}."),
                Ok(false) => println!("PC {id} was not in remembered list."),
                Err(e) => eprintln!("Error: {e}"),
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--discover") {
        let local = DeviceIdentity::load_or_create();
        let store = TrustedPeerStore::load_default();
        if let Ok(svc) = DiscoveryService::start(&local, None) {
            println!("Scanning for nearby SuperCopy PCs...");
            std::thread::sleep(std::time::Duration::from_secs(4));
            for p in svc.snapshot(|id| store.is_remembered(id)) {
                let star = if p.remembered { " [Remembered]" } else { "" };
                println!(
                    "{} [{}] {:?}:{} ({}){}",
                    p.display_name,
                    p.os.display_label(),
                    p.ip,
                    p.port,
                    p.transport.label(),
                    star
                );
            }
        }
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--receive") {
        let dest = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(app::default_receive_dir);
        run_headless_receiver(dest);
        return;
    }

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(format!("SuperCopy v{}", env!("CARGO_PKG_VERSION")))
            .with_icon(Arc::new(build_supercopy_icon()))
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([780.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    let _ = eframe::run_native(
        "SuperCopy",
        native_options,
        Box::new(|cc| Ok(Box::new(app::SuperCopyApp::new(cc)))),
    );
}

fn run_headless_receiver(dest: PathBuf) {
    let local = DeviceIdentity::load_or_create();
    let pin_guard = PinGuard::new();
    let listener = std::net::TcpListener::bind("0.0.0.0:0").expect("bind receiver port");
    let port = listener.local_addr().unwrap().port();
    let _mdns = DiscoveryService::start(&local, Some(port)).ok();
    println!(
        "SuperCopy Receiver ready on port {port}\n  PC Name: {}\n  6-Digit PIN: {}\n  Save to: {}",
        local.hostname,
        format_pin(&pin_guard.current_pin()),
        dest.display()
    );
    let mut trusted = TrustedPeerStore::load_default();
    let cancel = Arc::new(AtomicBool::new(false));
    for incoming in listener.incoming().flatten() {
        let mut stream = incoming;
        match host_authenticate(&mut stream, &local, &pin_guard, &mut trusted, "lan") {
            Ok(auth) => {
                println!(
                    "Connected: {} [{}]{}",
                    auth.peer_name,
                    auth.peer_os.display_label(),
                    if auth.used_trusted_token { " (Remembered)" } else { "" }
                );
                match receive_files(&mut stream, &auth.session_key, &dest, &cancel, |_| {}) {
                    Ok(sum) => println!(
                        "Done: {} files ({} bytes) saved to {}",
                        sum.files_transferred,
                        sum.bytes_transferred,
                        dest.display()
                    ),
                    Err(e) => eprintln!("Transfer error: {e}"),
                }
            }
            Err(e) => {
                eprintln!(
                    "Auth rejected: {e} (current PIN: {})",
                    format_pin(&pin_guard.current_pin())
                );
            }
        }
    }
}
