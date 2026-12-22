//! Full 7-Workspace SuperCopy Main App UI (macOS & Linux) built with `eframe`/`egui`.

use crate::copy_engine::{
    self, ActiveTransferState, ConflictMode, CopyJobConfig, HistoryRecord, SavedJob, SavedMount,
    TransferMode,
};
use crate::volumes::{self, VolumeInfo};
use eframe::egui::{self, Color32, Pos2, RichText, Rounding, Stroke, Vec2};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use supercopy_peer::{
    client_authenticate, format_pin, host_authenticate, receive_files, send_files, ClientAuthMode,
    DeviceIdentity, DiscoveredPeer, DiscoveryService, PinGuard, TransferProgress, TrustedPeerStore,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceTab {
    Home,
    Transfers,
    History,
    RemoteSites,
    LanDirect,
    Jobs,
    Settings,
}

pub fn default_receive_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Ok(home) = std::env::var("USERPROFILE") {
        return PathBuf::from(home).join("Downloads").join("SuperCopy");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join("Downloads").join("SuperCopy");
    }
    std::env::temp_dir().join("SuperCopy")
}

struct P2pStatus {
    banner: String,
    progress: TransferProgress,
    busy: bool,
    last_error: Option<String>,
}

pub struct SuperCopyApp {
    local: DeviceIdentity,
    tab: WorkspaceTab,
    search_query: String,
    dark_mode: bool,

    // Local / mounted copy workspace
    staged_sources: Vec<PathBuf>,
    destination_dir: PathBuf,
    transfer_mode: TransferMode,
    conflict_mode: ConflictMode,
    verify_blake3: bool,
    speed_limit_mb: u32,
    active_transfer: Arc<Mutex<ActiveTransferState>>,
    copy_cancel: Arc<AtomicBool>,
    copy_pause: Arc<AtomicBool>,

    // Devices, History, Remote Mounts, Jobs
    volumes: Vec<VolumeInfo>,
    history: Vec<HistoryRecord>,
    mounts: Vec<SavedMount>,
    new_mount_name: String,
    new_mount_proto: String,
    new_mount_addr: String,
    jobs: Vec<SavedJob>,
    new_job_name: String,
    new_job_src: String,
    new_job_dst: String,

    // LAN & Direct P2P (6-digit PIN + Remember PC)
    receive_dir: PathBuf,
    pin_guard: Arc<PinGuard>,
    listen_port: u16,
    discovery: Option<DiscoveryService>,
    trusted: TrustedPeerStore,
    pin_modal_peer: Option<DiscoveredPeer>,
    pin_input: String,
    remember_checkbox: bool,
    p2p_status: Arc<Mutex<P2pStatus>>,
    p2p_cancel: Arc<AtomicBool>,
}

impl SuperCopyApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let local = DeviceIdentity::load_or_create();
        let pin_guard = Arc::new(PinGuard::new());
        let receive_dir = default_receive_dir();
        let trusted = TrustedPeerStore::load_default();
        let p2p_status = Arc::new(Mutex::new(P2pStatus {
            banner: "Transfers continue in background · Discoverable on local network".to_owned(),
            progress: TransferProgress::default(),
            busy: false,
            last_error: None,
        }));
        let p2p_cancel = Arc::new(AtomicBool::new(false));

        let (listen_port, discovery) = match TcpListener::bind("0.0.0.0:0") {
            Ok(listener) => {
                let port = listener.local_addr().map(|a| a.port()).unwrap_or(53320);
                let disc = DiscoveryService::start(&local, Some(port)).ok();
                spawn_p2p_receiver(
                    listener,
                    local.clone(),
                    Arc::clone(&pin_guard),
                    receive_dir.clone(),
                    Arc::clone(&p2p_status),
                    Arc::clone(&p2p_cancel),
                    cc.egui_ctx.clone(),
                );
                (port, disc)
            }
            Err(e) => {
                if let Ok(mut st) = p2p_status.lock() {
                    st.last_error = Some(format!("Receiver bind failed: {e}"));
                }
                (0, DiscoveryService::start(&local, None).ok())
            }
        };

        Self {
            local,
            tab: WorkspaceTab::Transfers,
            search_query: String::new(),
            dark_mode: true,
            staged_sources: Vec::new(),
            destination_dir: receive_dir.clone(),
            transfer_mode: TransferMode::Copy,
            conflict_mode: ConflictMode::DiffSizeDate,
            verify_blake3: false,
            speed_limit_mb: 0,
            active_transfer: Arc::new(Mutex::new(ActiveTransferState::default())),
            copy_cancel: Arc::new(AtomicBool::new(false)),
            copy_pause: Arc::new(AtomicBool::new(false)),
            volumes: volumes::list_volumes(),
            history: copy_engine::load_history(),
            mounts: copy_engine::load_mounts(),
            new_mount_name: String::new(),
            new_mount_proto: "SMB".to_owned(),
            new_mount_addr: String::new(),
            jobs: copy_engine::load_jobs(),
            new_job_name: String::new(),
            new_job_src: String::new(),
            new_job_dst: String::new(),
            receive_dir,
            pin_guard,
            listen_port,
            discovery,
            trusted,
            pin_modal_peer: None,
            pin_input: String::new(),
            remember_checkbox: true,
            p2p_status,
            p2p_cancel,
        }
    }

    fn start_local_transfer(&mut self, ctx: &egui::Context) {
        if self.staged_sources.is_empty() {
            return;
        }
        let cfg = CopyJobConfig {
            sources: self.staged_sources.clone(),
            destination: self.destination_dir.clone(),
            mode: self.transfer_mode,
            conflict: self.conflict_mode,
            verify_blake3: self.verify_blake3,
            speed_limit_mb: self.speed_limit_mb,
        };
        self.copy_cancel.store(false, Ordering::Relaxed);
        self.copy_pause.store(false, Ordering::Relaxed);
        let state = Arc::clone(&self.active_transfer);
        let cancel = Arc::clone(&self.copy_cancel);
        let pause = Arc::clone(&self.copy_pause);
        let egui_ctx = ctx.clone();
        std::thread::spawn(move || {
            copy_engine::run_copy_job(cfg, state, cancel, pause, move || {
                egui_ctx.request_repaint();
            });
        });
    }

    fn trigger_p2p_send(
        &mut self,
        ctx: &egui::Context,
        peer: DiscoveredPeer,
        pin: Option<String>,
        remember: bool,
    ) {
        if self.staged_sources.is_empty() {
            if let Some(files) = rfd::FileDialog::new().pick_files() {
                self.staged_sources = files;
            }
        }
        if self.staged_sources.is_empty() {
            return;
        }
        let Some(ip) = peer.ip else {
            if let Ok(mut st) = self.p2p_status.lock() {
                st.last_error = Some("Selected peer has no reachable IP address.".to_owned());
            }
            return;
        };

        let files = self.staged_sources.clone();
        let local = self.local.clone();
        let status = Arc::clone(&self.p2p_status);
        let cancel = Arc::clone(&self.p2p_cancel);
        cancel.store(false, Ordering::Relaxed);
        let egui_ctx = ctx.clone();
        let auth_mode = if let Some(tp) = self.trusted.get(&peer.device_id) {
            ClientAuthMode::Trusted {
                trust_key: tp.trust_key,
            }
        } else {
            ClientAuthMode::Pin {
                pin: pin.unwrap_or_default(),
                remember,
            }
        };

        if let Ok(mut st) = status.lock() {
            st.busy = true;
            st.last_error = None;
            st.banner = format!("Connecting to {}...", peer.display_name);
        }

        std::thread::spawn(move || {
            let mut trusted = TrustedPeerStore::load_default();
            let addr = SocketAddr::new(ip, peer.port);
            let res = (|| -> Result<String, String> {
                let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
                    .map_err(|e| format!("Connect to {addr} failed: {e}"))?;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
                let auth = client_authenticate(
                    &mut stream,
                    &local,
                    auth_mode,
                    &mut trusted,
                    peer.transport.label(),
                )?;
                let sum = send_files(&mut stream, &auth.session_key, &files, &cancel, |p| {
                    if let Ok(mut st) = status.lock() {
                        st.progress = p.clone();
                        st.banner = format!(
                            "Sending to {}: {}/{} files ({:.1} MB)",
                            auth.peer_name,
                            p.files_done,
                            p.total_files,
                            p.bytes_done as f64 / (1024.0 * 1024.0)
                        );
                    }
                    egui_ctx.request_repaint();
                })?;
                Ok(format!(
                    "Sent {} files ({:.2} MB) to {}",
                    sum.files_transferred,
                    sum.bytes_transferred as f64 / (1024.0 * 1024.0),
                    auth.peer_name
                ))
            })();
            if let Ok(mut st) = status.lock() {
                st.busy = false;
                match res {
                    Ok(msg) => st.banner = msg,
                    Err(e) => st.last_error = Some(e),
                }
            }
            egui_ctx.request_repaint();
        });
    }
}

fn spawn_p2p_receiver(
    listener: TcpListener,
    local: DeviceIdentity,
    pin_guard: Arc<PinGuard>,
    dest: PathBuf,
    status: Arc<Mutex<P2pStatus>>,
    cancel: Arc<AtomicBool>,
    egui_ctx: egui::Context,
) {
    std::thread::spawn(move || {
        for incoming in listener.incoming().flatten() {
            let mut stream = incoming;
            let mut trusted = TrustedPeerStore::load_default();
            match host_authenticate(&mut stream, &local, &pin_guard, &mut trusted, "lan") {
                Ok(auth) => {
                    if let Ok(mut st) = status.lock() {
                        st.busy = true;
                        st.last_error = None;
                        st.banner = format!("Receiving from {}...", auth.peer_name);
                    }
                    egui_ctx.request_repaint();
                    let res = receive_files(&mut stream, &auth.session_key, &dest, &cancel, |p| {
                        if let Ok(mut st) = status.lock() {
                            st.progress = p.clone();
                            st.banner = format!(
                                "Receiving from {}: {} files ({:.1} MB)",
                                auth.peer_name,
                                p.files_done,
                                p.bytes_done as f64 / (1024.0 * 1024.0)
                            );
                        }
                        egui_ctx.request_repaint();
                    });
                    if let Ok(mut st) = status.lock() {
                        st.busy = false;
                        match res {
                            Ok(sum) => {
                                st.banner = format!(
                                    "Received {} files ({:.2} MB) from {}",
                                    sum.files_transferred,
                                    sum.bytes_transferred as f64 / (1024.0 * 1024.0),
                                    auth.peer_name
                                );
                            }
                            Err(e) => st.last_error = Some(e),
                        }
                    }
                    egui_ctx.request_repaint();
                }
                Err(e) => {
                    if let Ok(mut st) = status.lock() {
                        st.last_error = Some(format!("Auth rejected: {e}"));
                    }
                    egui_ctx.request_repaint();
                }
            }
        }
    });
}

impl eframe::App for SuperCopyApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut visuals = if self.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        if self.dark_mode {
            visuals.panel_fill = Color32::from_rgb(20, 24, 32);
            visuals.window_fill = Color32::from_rgb(24, 29, 39);
            visuals.selection.bg_fill = Color32::from_rgb(38, 120, 198);
        }
        ctx.set_visuals(visuals);
        ctx.request_repaint_after(Duration::from_millis(500));

        // OS Drag-and-drop files/folders onto window
        for f in ctx.input(|i| i.raw.dropped_files.clone()) {
            if let Some(p) = f.path {
                if !self.staged_sources.contains(&p) {
                    self.staged_sources.push(p);
                }
            }
        }
        self.trusted = TrustedPeerStore::load_default();

        // Top Bar (matches Windows Main App search header)
        egui::TopBottomPanel::top("top_bar")
            .exact_height(46.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("SuperCopy v{}", env!("CARGO_PKG_VERSION")))
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(24.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .hint_text("Search transfers, history, jobs, settings...")
                            .desired_width(360.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                self.local.hostname,
                                self.local.os.display_label()
                            ))
                            .weak()
                            .size(12.0),
                        );
                    });
                });
            });

        // Left Sidebar (Workspaces + Devices + Mounts + Settings)
        egui::SidePanel::left("sidebar")
            .resizable(false)
            .exact_width(236.0)
            .show(ctx, |ui| {
                ui.add_space(8.0);
                ui.label(RichText::new("WORKSPACES").weak().size(11.0));
                ui.add_space(4.0);
                for (tab, label) in [
                    (WorkspaceTab::Home, "Home"),
                    (WorkspaceTab::Transfers, "Transfers"),
                    (WorkspaceTab::History, "History"),
                    (WorkspaceTab::RemoteSites, "Remote Sites"),
                    (WorkspaceTab::LanDirect, "LAN & Direct (P2P)"),
                    (WorkspaceTab::Jobs, "Jobs"),
                ] {
                    ui.selectable_value(&mut self.tab, tab, RichText::new(label).size(14.0));
                }

                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("DEVICES").weak().size(11.0));
                    if ui.small_button("↻").clicked() {
                        self.volumes = volumes::list_volumes();
                    }
                });
                ui.add_space(4.0);
                for vol in &self.volumes {
                    ui.label(RichText::new(&vol.label).strong().size(12.5));
                    if vol.total_gb > 0.1 {
                        ui.label(
                            RichText::new(format!("{:.1} GB / {:.1} GB", vol.used_gb, vol.total_gb))
                                .weak()
                                .size(11.0),
                        );
                        ui.add(
                            egui::ProgressBar::new(vol.ratio())
                                .desired_height(4.0)
                                .fill(Color32::from_rgb(70, 175, 245)),
                        );
                    }
                    ui.add_space(4.0);
                }

                if !self.mounts.is_empty() {
                    ui.add_space(10.0);
                    ui.label(RichText::new("MOUNTS").weak().size(11.0));
                    for m in &self.mounts {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&m.name).size(12.5));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.colored_label(Color32::from_rgb(80, 180, 250), &m.protocol);
                            });
                        });
                    }
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(8.0);
                    ui.selectable_value(
                        &mut self.tab,
                        WorkspaceTab::Settings,
                        RichText::new("Settings").size(14.0),
                    );
                });
            });

        // Bottom Status Bar (matches Windows Main App footer + speed limit pill)
        egui::TopBottomPanel::bottom("footer_bar")
            .exact_height(38.0)
            .show(ctx, |ui| {
                let (banner, err, p2p_busy) = self
                    .p2p_status
                    .lock()
                    .map(|s| (s.banner.clone(), s.last_error.clone(), s.busy))
                    .unwrap_or_default();
                ui.horizontal_centered(|ui| {
                    if let Some(e) = err {
                        ui.colored_label(Color32::from_rgb(240, 96, 96), e);
                    } else {
                        ui.label(RichText::new(banner).weak().size(12.0));
                    }
                    if p2p_busy && ui.small_button("Cancel P2P").clicked() {
                        self.p2p_cancel.store(true, Ordering::Relaxed);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lim_label = if self.speed_limit_mb == 0 {
                            "No speed limit".to_owned()
                        } else {
                            format!("Limit: {} MB/s", self.speed_limit_mb)
                        };
                        egui::ComboBox::from_id_salt("speed_limit_combo")
                            .selected_text(lim_label)
                            .show_ui(ui, |ui| {
                                for &(v, lbl) in &[
                                    (0, "No speed limit"),
                                    (10, "10 MB/s"),
                                    (25, "25 MB/s"),
                                    (50, "50 MB/s"),
                                    (100, "100 MB/s"),
                                    (250, "250 MB/s"),
                                ] {
                                    ui.selectable_value(&mut self.speed_limit_mb, v, lbl);
                                }
                            });
                    });
                });
            });

        // Main Workspace Area
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            WorkspaceTab::Home => self.draw_home(ui),
            WorkspaceTab::Transfers => self.draw_transfers(ctx, ui),
            WorkspaceTab::History => self.draw_history(ui),
            WorkspaceTab::RemoteSites => self.draw_remote_sites(ui),
            WorkspaceTab::LanDirect => self.draw_lan_direct(ctx, ui),
            WorkspaceTab::Jobs => self.draw_jobs(ctx, ui),
            WorkspaceTab::Settings => self.draw_settings(ui),
        });

        // 6-Digit PIN Modal (with "Remember this PC")
        if let Some(peer) = self.pin_modal_peer.clone() {
            let mut open = true;
            let mut submit = false;
            egui::Window::new(format!("Connect to {}", peer.display_name))
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Enter the 6-digit PIN shown on {} [{}]:",
                        peer.display_name,
                        peer.os.display_label()
                    ));
                    ui.add_space(6.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.pin_input)
                            .hint_text("e.g. 482 917")
                            .desired_width(200.0),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    ui.add_space(6.0);
                    ui.checkbox(&mut self.remember_checkbox, "Remember this PC (skip PIN next time)");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Connect & Send").clicked() {
                            submit = true;
                        }
                        if ui.button("Cancel").clicked() {
                            self.pin_modal_peer = None;
                        }
                    });
                });
            if submit {
                let pin = self.pin_input.clone();
                let remember = self.remember_checkbox;
                self.pin_modal_peer = None;
                self.pin_input.clear();
                self.trigger_p2p_send(ctx, peer, Some(pin), remember);
            } else if !open {
                self.pin_modal_peer = None;
            }
        }
    }
}

impl SuperCopyApp {
    fn draw_home(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Home").size(24.0).strong());
        ui.label(RichText::new("Fast parallel file transfer across local disks, network shares, and nearby PCs.").weak());
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            if ui.add_sized(Vec2::new(160.0, 44.0), egui::Button::new("+ New Transfer")).clicked() {
                self.tab = WorkspaceTab::Transfers;
            }
            if ui.add_sized(Vec2::new(180.0, 44.0), egui::Button::new("LAN & Direct (6-Digit PIN)")).clicked() {
                self.tab = WorkspaceTab::LanDirect;
            }
            if ui.add_sized(Vec2::new(150.0, 44.0), egui::Button::new("Remote Sites")).clicked() {
                self.tab = WorkspaceTab::RemoteSites;
            }
        });
        ui.add_space(18.0);
        ui.label(RichText::new("Recent Transfers").strong().size(15.0));
        ui.add_space(6.0);
        if self.history.is_empty() {
            ui.label(RichText::new("No transfers recorded yet.").weak());
        } else {
            for rec in self.history.iter().take(5) {
                ui.label(format!(
                    "{} → {}  ·  {} files ({:.2} MB)  ·  {:.1} MB/s",
                    rec.mode,
                    rec.destination,
                    rec.files,
                    rec.bytes as f64 / (1024.0 * 1024.0),
                    rec.avg_mb_s
                ));
            }
        }
    }

    fn draw_transfers(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading(RichText::new("Transfers").size(24.0).strong());
                ui.label(RichText::new("Keep files flowing at full bandwidth.").weak());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_sized(Vec2::new(130.0, 34.0), egui::Button::new("+ Add Files")).clicked() {
                    if let Some(files) = rfd::FileDialog::new().pick_files() {
                        for f in files {
                            if !self.staged_sources.contains(&f) {
                                self.staged_sources.push(f);
                            }
                        }
                    }
                }
            });
        });
        ui.add_space(12.0);

        let st = self
            .active_transfer
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        if st.running {
            egui::Frame::group(ui.style())
                .rounding(Rounding::same(10.0))
                .inner_margin(16.0)
                .show(ui, |ui| {
                    let frac = if st.total_bytes > 0 {
                        (st.completed_bytes as f32 / st.total_bytes as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{:.1} MB/s  ·  {}/{} files  ·  {:.1}/{:.1} MB",
                                st.speed_mb_s,
                                st.completed_files,
                                st.total_files,
                                st.completed_bytes as f64 / (1024.0 * 1024.0),
                                st.total_bytes as f64 / (1024.0 * 1024.0)
                            ))
                            .strong()
                            .size(16.0),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Cancel").clicked() {
                                self.copy_cancel.store(true, Ordering::Relaxed);
                            }
                            let p_lbl = if self.copy_pause.load(Ordering::Relaxed) {
                                "Resume"
                            } else {
                                "Pause"
                            };
                            if ui.button(p_lbl).clicked() {
                                let prev = self.copy_pause.load(Ordering::Relaxed);
                                self.copy_pause.store(!prev, Ordering::Relaxed);
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ui.add(egui::ProgressBar::new(frac).show_percentage());
                    ui.label(RichText::new(&st.current_file).weak().size(12.0));
                    ui.add_space(8.0);
                    // Live speed graph
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(ui.available_width(), 90.0), egui::Sense::hover());
                    let painter = ui.painter();
                    painter.rect_filled(rect, 6.0, Color32::from_rgb(16, 22, 32));
                    let max_v = st.speed_history.iter().copied().fold(10.0f32, f32::max);
                    if st.speed_history.len() >= 2 {
                        let pts: Vec<Pos2> = st
                            .speed_history
                            .iter()
                            .enumerate()
                            .map(|(i, &v)| {
                                let x = rect.left()
                                    + (i as f32 / (st.speed_history.len() - 1) as f32) * rect.width();
                                let y = rect.bottom() - (v / max_v).clamp(0.0, 1.0) * (rect.height() - 10.0) - 5.0;
                                Pos2::new(x, y)
                            })
                            .collect();
                        painter.add(egui::Shape::line(
                            pts,
                            Stroke::new(2.0_f32, Color32::from_rgb(72, 185, 255)),
                        ));
                    }
                });
            return;
        }

        // Empty / Drop-Zone Card (matching Windows Main App)
        egui::Frame::group(ui.style())
            .rounding(Rounding::same(12.0))
            .inner_margin(24.0)
            .stroke(Stroke::new(1.2_f32, Color32::from_rgb(56, 138, 200)))
            .show(ui, |ui| {
                if self.staged_sources.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.label(RichText::new("No items added yet").strong().size(18.0));
                        ui.label(RichText::new("Drop files/folders here or choose an option below.").weak());
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            if ui.button("+ Add Files").clicked() {
                                if let Some(files) = rfd::FileDialog::new().pick_files() {
                                    self.staged_sources.extend(files);
                                }
                            }
                            if ui.button("+ Add Folder").clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    self.staged_sources.push(dir);
                                }
                            }
                            if ui.button("LAN & Direct (6-Digit PIN)").clicked() {
                                self.tab = WorkspaceTab::LanDirect;
                            }
                        });
                        ui.add_space(40.0);
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} staged item(s)", self.staged_sources.len())).strong());
                        if ui.small_button("Clear").clicked() {
                            self.staged_sources.clear();
                        }
                    });
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                        for p in &self.staged_sources {
                            ui.label(p.to_string_lossy().as_ref());
                        }
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(format!("Destination: {}", self.destination_dir.display()));
                        if ui.button("Browse...").clicked() {
                            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                                self.destination_dir = d;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("mode_combo")
                            .selected_text(self.transfer_mode.label())
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.transfer_mode, TransferMode::Copy, "Copy");
                                ui.selectable_value(&mut self.transfer_mode, TransferMode::Move, "Move");
                                ui.selectable_value(&mut self.transfer_mode, TransferMode::Sync, "Sync");
                            });
                        egui::ComboBox::from_id_salt("conflict_combo")
                            .selected_text(self.conflict_mode.label())
                            .show_ui(ui, |ui| {
                                for m in [
                                    ConflictMode::DiffSizeDate,
                                    ConflictMode::Overwrite,
                                    ConflictMode::Skip,
                                    ConflictMode::AutoRename,
                                ] {
                                    ui.selectable_value(&mut self.conflict_mode, m, m.label());
                                }
                            });
                        ui.checkbox(&mut self.verify_blake3, "Verify (BLAKE3)");
                        if ui.add_sized(Vec2::new(130.0, 32.0), egui::Button::new("Start Transfer")).clicked() {
                            self.start_local_transfer(ctx);
                            self.history = copy_engine::load_history();
                        }
                    });
                }
            });
    }

    fn draw_history(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("History").size(24.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Clear History").clicked() {
                    copy_engine::clear_history();
                    self.history.clear();
                }
                if ui.button("Refresh").clicked() {
                    self.history = copy_engine::load_history();
                }
            });
        });
        ui.add_space(10.0);
        if self.history.is_empty() {
            ui.label(RichText::new("No transfer history yet.").weak());
            return;
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for rec in &self.history {
                egui::Frame::group(ui.style()).rounding(Rounding::same(8.0)).inner_margin(10.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&rec.mode).strong());
                        ui.label(format!("→ {}", rec.destination));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(format!(
                                "{} files · {:.2} MB · {:.1} MB/s",
                                rec.files,
                                rec.bytes as f64 / (1024.0 * 1024.0),
                                rec.avg_mb_s
                            ));
                        });
                    });
                });
                ui.add_space(4.0);
            }
        });
    }

    fn draw_remote_sites(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Remote Sites & Mounts").size(24.0).strong());
        ui.label(RichText::new("Save SMB, FTPS, SFTP, and WebDAV endpoints for quick access.").weak());
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.new_mount_name).hint_text("Name").desired_width(120.0));
            egui::ComboBox::from_id_salt("mount_proto")
                .selected_text(&self.new_mount_proto)
                .show_ui(ui, |ui| {
                    for p in ["SMB", "FTPS", "SFTP", "WebDAV", "NFS"] {
                        ui.selectable_value(&mut self.new_mount_proto, p.to_owned(), p);
                    }
                });
            ui.add(egui::TextEdit::singleline(&mut self.new_mount_addr).hint_text("e.g. smb://100.73.53.46/photo").desired_width(260.0));
            if ui.button("+ Add Site").clicked() && !self.new_mount_name.trim().is_empty() {
                self.mounts.push(SavedMount {
                    name: self.new_mount_name.trim().to_owned(),
                    protocol: self.new_mount_proto.clone(),
                    address: self.new_mount_addr.trim().to_owned(),
                });
                copy_engine::save_mounts(&self.mounts);
                self.new_mount_name.clear();
                self.new_mount_addr.clear();
            }
        });
        ui.add_space(12.0);
        let mut remove_idx = None;
        for (i, m) in self.mounts.iter().enumerate() {
            egui::Frame::group(ui.style()).rounding(Rounding::same(8.0)).inner_margin(10.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&m.name).strong());
                    ui.colored_label(Color32::from_rgb(80, 180, 250), &m.protocol);
                    ui.label(RichText::new(&m.address).weak());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Remove").clicked() {
                            remove_idx = Some(i);
                        }
                    });
                });
            });
            ui.add_space(4.0);
        }
        if let Some(idx) = remove_idx {
            self.mounts.remove(idx);
            copy_engine::save_mounts(&self.mounts);
        }
    }

    fn draw_lan_direct(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.heading(RichText::new("LAN & Direct Transfer (6-Digit PIN)").size(24.0).strong());
        ui.add_space(8.0);

        egui::Frame::group(ui.style())
            .rounding(Rounding::same(8.0))
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("This PC is Discoverable").strong());
                        ui.label(
                            RichText::new(format!(
                                "Port {} · Save to: {}",
                                self.listen_port,
                                self.receive_dir.display()
                            ))
                            .weak()
                            .size(12.0),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("New PIN").clicked() {
                            self.pin_guard.rotate();
                        }
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("PIN: {}", format_pin(&self.pin_guard.current_pin())))
                                .strong()
                                .size(22.0)
                                .color(Color32::from_rgb(96, 184, 255)),
                        );
                    });
                });
            });

        ui.add_space(12.0);
        ui.label(RichText::new("Discovered Nearby PCs (Click to Enter PIN or 1-Click Send)").strong().size(15.0));
        ui.add_space(4.0);

        let peers = self
            .discovery
            .as_ref()
            .map(|d| d.snapshot(|id| self.trusted.is_remembered(id)))
            .unwrap_or_default();

        if peers.is_empty() {
            ui.label(RichText::new("Scanning local network for SuperCopy PCs (Windows / macOS / Linux)...").weak());
        } else {
            for peer in peers {
                egui::Frame::group(ui.style()).rounding(Rounding::same(8.0)).inner_margin(10.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&peer.display_name).strong().size(15.0));
                                ui.label(RichText::new(format!("[{}]", peer.os.display_label())).weak().size(12.0));
                                if peer.remembered {
                                    ui.colored_label(Color32::from_rgb(96, 210, 140), "★ Remembered");
                                }
                            });
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}:{}",
                                    peer.transport.label(),
                                    peer.ip.map(|i| i.to_string()).unwrap_or_default(),
                                    peer.port
                                ))
                                .weak()
                                .size(12.0),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let lbl = if peer.remembered { "Send (1-Click)" } else { "Enter PIN & Send" };
                            if ui.add_sized(Vec2::new(135.0, 30.0), egui::Button::new(lbl)).clicked() {
                                if peer.remembered {
                                    self.trigger_p2p_send(ctx, peer, None, false);
                                } else {
                                    self.pin_input.clear();
                                    self.remember_checkbox = true;
                                    self.pin_modal_peer = Some(peer);
                                }
                            }
                        });
                    });
                });
                ui.add_space(4.0);
            }
        }

        ui.add_space(14.0);
        ui.label(RichText::new(format!("Remembered PCs ({})", self.trusted.list().len())).strong().size(14.0));
        for tp in self.trusted.list() {
            ui.horizontal(|ui| {
                ui.label(format!("{} [{}]", tp.display_name, tp.os.display_label()));
                if ui.small_button("Forget").clicked() {
                    let _ = self.trusted.forget(&tp.device_id);
                }
            });
        }
    }

    fn draw_jobs(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Jobs").size(24.0).strong());
        ui.label(RichText::new("Save recurring Copy / Sync jobs and run them in 1 click.").weak());
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.new_job_name).hint_text("Job name").desired_width(120.0));
            ui.add(egui::TextEdit::singleline(&mut self.new_job_src).hint_text("Source path").desired_width(200.0));
            ui.add(egui::TextEdit::singleline(&mut self.new_job_dst).hint_text("Destination path").desired_width(200.0));
            if ui.button("+ Save Job").clicked() && !self.new_job_name.trim().is_empty() {
                self.jobs.push(SavedJob {
                    name: self.new_job_name.trim().to_owned(),
                    source: self.new_job_src.trim().to_owned(),
                    destination: self.new_job_dst.trim().to_owned(),
                    mode: "Copy".to_owned(),
                });
                copy_engine::save_jobs(&self.jobs);
                self.new_job_name.clear();
                self.new_job_src.clear();
                self.new_job_dst.clear();
            }
        });
        ui.add_space(12.0);
        let mut run_job: Option<SavedJob> = None;
        let mut del_idx = None;
        for (i, j) in self.jobs.iter().enumerate() {
            egui::Frame::group(ui.style()).rounding(Rounding::same(8.0)).inner_margin(10.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&j.name).strong());
                    ui.label(RichText::new(format!("{} → {}", j.source, j.destination)).weak());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Delete").clicked() {
                            del_idx = Some(i);
                        }
                        if ui.button("Run Now").clicked() {
                            run_job = Some(j.clone());
                        }
                    });
                });
            });
            ui.add_space(4.0);
        }
        if let Some(idx) = del_idx {
            self.jobs.remove(idx);
            copy_engine::save_jobs(&self.jobs);
        }
        if let Some(j) = run_job {
            self.staged_sources = vec![PathBuf::from(j.source)];
            self.destination_dir = PathBuf::from(j.destination);
            self.tab = WorkspaceTab::Transfers;
            self.start_local_transfer(ctx);
        }
    }

    fn draw_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Settings").size(24.0).strong());
        ui.add_space(12.0);
        ui.checkbox(&mut self.dark_mode, "Dark Fluent theme");
        ui.checkbox(&mut self.verify_blake3, "Verify copied files with BLAKE3 by default");
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(format!("Default receive / destination folder: {}", self.receive_dir.display()));
            if ui.button("Browse...").clicked() {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.receive_dir = dir.clone();
                    self.destination_dir = dir;
                }
            }
        });
    }
}
