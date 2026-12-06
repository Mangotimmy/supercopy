use crate::core::types::ItemState;

/// Per-state counters for one source entry (port of `MainWindow::EntryCounters`).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct EntryCounters {
    queued: usize,
    copying: usize,
    paused: usize,
    pub(super) done: usize,
    failed: usize,
    pub(super) skipped: usize,
    cancelled: usize,
}

impl EntryCounters {
    pub(super) fn total(&self) -> usize {
        self.queued
            + self.copying
            + self.paused
            + self.done
            + self.failed
            + self.skipped
            + self.cancelled
    }

    pub(super) fn adjust(&mut self, state: ItemState, delta: i32) {
        let slot = match state {
            ItemState::Pending | ItemState::Queued => &mut self.queued,
            ItemState::Copying => &mut self.copying,
            ItemState::Paused => &mut self.paused,
            ItemState::Done => &mut self.done,
            ItemState::Failed => &mut self.failed,
            ItemState::Skipped => &mut self.skipped,
            ItemState::Cancelled => &mut self.cancelled,
        };
        if delta >= 0 {
            *slot += delta as usize;
        } else {
            let amount = (-delta) as usize;
            *slot = slot.saturating_sub(amount);
        }
    }

    pub(super) fn aggregate(&self) -> ItemState {
        if self.total() == 0 {
            return ItemState::Pending;
        }
        if self.copying > 0 {
            return ItemState::Copying;
        }
        if self.paused > 0 {
            return ItemState::Paused;
        }
        if self.failed > 0 {
            return ItemState::Failed;
        }
        if self.cancelled > 0 {
            return ItemState::Cancelled;
        }
        if self.done + self.skipped == self.total() {
            return if self.skipped > 0 {
                ItemState::Skipped
            } else {
                ItemState::Done
            };
        }
        ItemState::Queued
    }
}

/// Advances the transfer illustration phase. Paused transfers keep moving at a calmer rate so the
/// flying-file illustration never freezes while its card is visible.
pub(super) fn advance_transfer_anim(
    phase: f32,
    dt: f32,
    running: bool,
    paused: bool,
    lan_active: bool,
    reduced_motion: bool,
) -> (f32, bool) {
    if reduced_motion {
        return (phase, false);
    }
    if (running && !paused) || lan_active {
        return ((phase + dt * 0.92).rem_euclid(1.0), true);
    }
    if running && paused {
        return ((phase + dt * 0.32).rem_euclid(1.0), true);
    }
    (phase, false)
}

#[cfg(test)]
mod phase1_state_machine_tests {
    use super::*;
    use crate::core::state_machine::EngineState;
    use crate::core::types::JobStatus;
    use crate::ui::main_window::{MainWindow, SourceEntry};
    use crate::ui::renderer::UiModel;

    #[test]
    fn transfer_anim_advances_when_running() {
        let (phase, alive) = advance_transfer_anim(0.0, 0.1, true, false, false, false);
        assert!(phase > 0.0);
        assert!(alive);
    }

    #[test]
    fn transfer_anim_advances_while_paused_and_never_resets_to_midpoint() {
        let (phase, alive) = advance_transfer_anim(0.0, 0.1, true, true, false, false);
        assert!(phase > 0.0 && phase < 0.05, "paused phase was {phase}");
        assert!(alive);
        let (phase2, _) = advance_transfer_anim(0.8, 0.1, true, true, false, false);
        assert!(phase2 > 0.8, "paused must continue, not jump to 0.35: {phase2}");
    }

    #[test]
    fn transfer_anim_advances_for_lan_active() {
        let (phase, alive) = advance_transfer_anim(0.0, 0.1, false, false, true, false);
        assert!(phase > 0.0);
        assert!(alive);
    }

    #[test]
    fn transfer_anim_is_static_without_card_or_with_reduced_motion() {
        assert_eq!(advance_transfer_anim(0.4, 0.1, false, false, false, false), (0.4, false));
        assert_eq!(advance_transfer_anim(0.4, 0.1, true, false, false, true), (0.4, false));
    }

    #[test]
    fn failed_job_eliminates_duplicate_queue_and_contradictory_copy_state() {
        let mut window = MainWindow::new();
        window.entries.push(SourceEntry {
            path: r"\\NAS\Share\video.mkv".to_owned(),
            is_directory: false,
            size: 1_024 * 1_024,
            selected: false,
        });
        window.destination = r"C:\Temp".to_owned();
        window.running = false;
        window.engine_state = EngineState::Failed;
        window.progress.total_files = 1;
        window.progress.failed_files = 1;
        window.last_failure_reason = "存取被拒 (os error 5)".to_owned();
        window.last_failed_sources = vec![r"\\NAS\Share\video.mkv".to_owned()];

        let status = window.current_job_status();
        assert!(matches!(status, JobStatus::Failed { .. }));

        let mut model = UiModel::default();
        window.build_ui_model(&mut model);

        assert!(model.queue_rows.is_empty(), "failed job must not duplicate into pending queue");
        assert_eq!(model.queued_count, 0, "footer queued_count must be 0 when job failed");
        assert_eq!(model.active_count, 0);
        assert!(model.failed);
        assert!(!model.active_items_text.contains("正在複製"));
        assert!(!model.active_items_text.contains("Copying"));
        assert_eq!(model.active_speed_text, "\u{2014}");
        assert!(!model.active_file_text.trim().is_empty());
        assert!(!model.active_error_hint.is_empty());

        let detail = window.progress_detail_raw(700.0);
        assert!(!detail.is_empty());
    }

    #[test]
    fn footer_browser_selection_and_ready_text_have_no_leaked_i18n_keys() {
        let selected_no_size = crate::ui::i18n::fill_template(
            crate::ui::i18n::tf("footer.selected_no_size"),
            &["2"],
        );
        assert!(!selected_no_size.contains("footer."));

        let ready_count = crate::ui::i18n::fill_template(
            crate::ui::i18n::tf("footer.ready_count"),
            &["42"],
        );
        assert!(!ready_count.contains("footer."));
        assert!(!crate::ui::i18n::t("menu.file.remove").contains("menu."));
    }
}
