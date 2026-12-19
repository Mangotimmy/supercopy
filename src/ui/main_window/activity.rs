//! UI-side per-direction snapshots. Keep paths out of the per-paint model except visible rows.
use super::*;
use crate::net_transfer::duplex_session::{DuplexPhase as Phase, DuplexProgress};
use crate::ui::i18n::t;
use crate::ui::renderer::{LanFileRow, LanFileState};

#[derive(Default)]
pub(super) struct Activity {
    snapshot: Option<DuplexProgress>,
    started: Option<Instant>,
    elapsed: Duration,
    files: Vec<LanFileRow>,
    finished_folders: Vec<String>,
    offset: usize,
}

pub(super) fn label(p: &DuplexProgress) -> &'static str {
    t(match p.phase {
        Phase::Preparing => "lan.work.prepare",
        Phase::WaitingForPeer => "lan.work.wait",
        Phase::Hashing => "lan.work.hash",
        Phase::Packing => "lan.work.pack",
        Phase::Verifying => "lan.work.verify",
        Phase::Extracting => "lan.work.extract",
        Phase::Finalizing => "lan.work.finish",
        Phase::Completed => "lan.file.done",
        _ if p.sending => "lan.work.send",
        _ => "lan.work.receive",
    })
}

impl Activity {
    pub(super) fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    fn update(&mut self, p: DuplexProgress) {
        if self
            .snapshot
            .as_ref()
            .is_none_or(|old| old.batch_id != p.batch_id || old.phase == Phase::Completed)
        {
            *self = Self {
                started: Some(Instant::now()),
                ..Default::default()
            };
        }
        if p.phase == Phase::FileCompleted {
            self.files.push(LanFileRow {
                name: p.current_file.clone(),
                size_text: format_bytes_for_ui(p.file_size),
                state: LanFileState::Done,
                progress01: 1.0,
            });
            if self.offset > 0 {
                self.offset += 1;
            }
        }
        if p.phase == Phase::Completed {
            let folders: std::collections::BTreeSet<_> = self.files.iter().filter_map(|row| {
                let (root, _) = row.name.split_once(['/', '\\'])?;
                (!root.is_empty()).then_some(root)
            }).collect();
            self.finished_folders = folders.into_iter().map(str::to_owned).collect();
        }
        self.elapsed = self.started.map(|v| v.elapsed()).unwrap_or_default();
        self.snapshot = Some(p);
    }

    pub(super) fn summary(&self) -> (String, String) {
        match &self.snapshot {
            Some(p) if p.phase == Phase::Completed => (
                format!("{} {}", p.files_completed, t("lan.work.files")),
                format!(
                    "{} {}",
                    t("lan.work.time"),
                    format_duration_seconds(self.elapsed.as_secs())
                ),
            ),
            _ => Default::default(),
        }
    }

    pub(super) fn scroll(&mut self, delta: i32) -> bool {
        if self.files.is_empty() || delta == 0 {
            return false;
        }
        self.offset = self
            .offset
            .saturating_add_signed(3 * delta.signum() as isize)
            .min(self.files.len().saturating_sub(1));
        true
    }

    pub(super) fn display(&self) -> (String, String, Vec<LanFileRow>) {
        let Some(p) = &self.snapshot else {
            return Default::default();
        };
        let seconds = if p.phase == Phase::Completed {
            self.elapsed.as_secs()
        } else {
            self.started.map_or(0, |start| start.elapsed().as_secs())
        };
        let direction = if p.sending { "↑" } else { "↓" };
        let stage = label(p);
        let elapsed = format!("{} {}", t("lan.work.time"), format_duration_seconds(seconds));
        let headline = if p.files_total == 0 {
            format!("{direction} {stage}  ·  {elapsed}")
        } else {
            let count = if matches!(p.phase, Phase::Hashing | Phase::Packing) {
                p.phase_files_completed
            } else {
                p.files_completed
            };
            format!("{direction} {stage}  ·  {count}/{}  ·  {elapsed}", p.files_total)
        };
        let mut rows = Vec::with_capacity(32);
        if !p.current_file.is_empty()
            && !matches!(
                p.phase,
                Phase::Completed | Phase::FileCompleted | Phase::Finalizing
            )
        {
            rows.push(LanFileRow {
                name: p.current_file.clone(),
                size_text: format_bytes_for_ui(p.file_size),
                state: if matches!(p.phase, Phase::Hashing | Phase::Packing) { LanFileState::Waiting } else { LanFileState::Transferring },
                progress01: (p.file_bytes as f64 / p.file_size.max(1) as f64).min(1.) as f32,
            });
        }
        if self.offset == 0 {
            rows.extend(self.finished_folders.iter().take(8).map(|name| LanFileRow {
                name: format!("{name}/"),
                size_text: String::new(),
                state: LanFileState::Done,
                progress01: 1.0,
            }));
        }
        rows.extend(self.files.iter().rev().skip(self.offset).take(32 - rows.len()).cloned());
        (headline, p.current_file.clone(), rows)
    }
}

impl LanWorkspaceState {
    pub(super) fn receive_progress(&mut self, p: DuplexProgress) {
        self.activity_dir = usize::from(!p.sending);
        self.p2p_incoming = !p.sending;
        if !p.sending && p.phase == Phase::FileCompleted {
            self.received_items
                .push(self.receive_dir.join(&p.current_file));
            self.recent_received_files.push((
                p.current_file.clone(),
                format_bytes_for_ui(p.file_size),
                false,
            ));
        }
        self.render_snapshot(&p);
        self.activity[self.activity_dir].update(p);
    }

    fn render_snapshot(&mut self, p: &DuplexProgress) {
        if p.phase != Phase::Completed {
            self.phase = crate::ui::renderer::P2pPhase::Transferring;
            self.transfer_active = true;
            self.p2p_live = true;
            self.completed_summary = None;
        }
        self.transfer_progress01 = if p.phase == Phase::Completed {
            1.0
        } else if p.total_bytes > 0 {
            (p.bytes_transferred as f64 / p.total_bytes as f64).min(0.999) as f32
        } else {
            p.files_completed as f32 / p.files_total.max(1) as f32
        };
        self.transfer_speed_text = if p.bytes_per_sec > 0 {
            format!("{}/s", format_bytes_for_ui(p.bytes_per_sec))
        } else {
            String::new()
        };
        self.transfer_eta_text = if p.eta_seconds > 0 {
            format_duration_seconds(p.eta_seconds)
        } else {
            String::new()
        };
        self.transfer_status_text = label(p).to_owned();
        self.p2p_current_item.clone_from(&p.current_file);
    }

    // Simultaneous transfers can finish independently. Restore the other direction
    // after a terminal notification rather than freezing its progress at 100%.
    pub(super) fn restore_active_direction(&mut self) {
        if self.transfer_active || self.phase != crate::ui::renderer::P2pPhase::Completed {
            return;
        }
        if let Some(p) = self.activity[1 - self.activity_dir]
            .snapshot
            .as_ref()
            .filter(|p| p.phase != Phase::Completed)
            .cloned()
        {
            self.activity_dir = usize::from(!p.sending);
            self.p2p_incoming = !p.sending;
            self.render_snapshot(&p);
        }
    }
}
