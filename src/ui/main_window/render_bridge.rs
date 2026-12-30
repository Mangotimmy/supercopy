use super::*;

fn cached_is_elevated() -> bool {
    static ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ELEVATED.get_or_init(crate::platform::security::is_process_elevated)
}

fn cached_trusted_peers() -> Vec<String> {
    use std::cell::RefCell;
    use std::time::{Duration, Instant};
    thread_local! {
        static CACHE: RefCell<Option<(Instant, Vec<String>)>> = const { RefCell::new(None) };
    }
    CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some((at, ref list)) = *guard {
            if at.elapsed() < Duration::from_secs(2) {
                return list.clone();
            }
        }
        let fresh = crate::net_transfer::engine::load_trusted_peers();
        *guard = Some((Instant::now(), fresh.clone()));
        fresh
    })
}

fn cached_is_same_physical_drive(src: &str, dst: &str) -> bool {
    use std::cell::RefCell;
    thread_local! {
        static CACHE: RefCell<Option<(String, String, bool)>> = const { RefCell::new(None) };
    }
    let src_key: String = src.chars().take(32).collect();
    let dst_key: String = dst.chars().take(32).collect();
    CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some((ref a, ref b, val)) = *guard {
            if a == &src_key && b == &dst_key {
                return val;
            }
        }
        let val = crate::platform::topology::is_same_physical_drive(src, dst);
        *guard = Some((src_key, dst_key, val));
        val
    })
}

impl MainWindow {
    /// Fills a list row (port of `MainWindow::GetRow` / `IRowSource::GetRow`).
    pub fn get_row(&self, index: usize, out: &mut RowView) {
        *out = RowView::default();
        if index >= self.entries.len() {
            return;
        }
        let entry = &self.entries[index];
        let is_remote = path_utils::is_remote_url(&entry.path);
        if is_remote {
            out.name = entry.path.clone();
        } else {
            out.name = path_utils::get_file_name(&entry.path);
            if out.name.is_empty() {
                out.name = entry.path.clone();
            }
        }
        out.is_directory = entry.is_directory;
        out.selected = entry.selected;
        // Contract 3.8: directory names carry a trailing backslash and their Size cell is an
        // em dash (the renderer falls back when sizeText is empty).
        if entry.is_directory && !is_remote && !out.name.ends_with('\\') {
            out.name.push('\\');
        }
        if !entry.is_directory && entry.size > 0 {
            out.size_text = format_bytes_for_ui(entry.size);
        }
        out.full_path = entry.path.clone();

        let state = self
            .entry_states
            .get(index)
            .copied()
            .unwrap_or(ItemState::Pending);
        out.status = item_state_text(state).to_owned();

        if state == ItemState::Copying || state == ItemState::Paused {
            if let Some(counters) = self.entry_counters.get(index) {
                let total = counters.total();
                let finished = counters.done + counters.skipped;
                out.progress = if total > 0 {
                    finished as f32 / total as f32
                } else {
                    0.0
                };
            } else {
                out.progress = 0.0;
            }
        }
    }
    /// Builds the renderer snapshot for the next frame.
    pub fn build_ui_model(&self, model: &mut UiModel) {
        *model = UiModel::default();
        let running = self.running;
        let paused = self.paused;
        let is_delete = self.transfer_mode.is_delete();
        let is_verify = self.transfer_mode.is_verify();
        let is_sync = self.transfer_mode.is_sync();
        let is_move_mode = self.transfer_mode.is_move();
        let draft_mode = running && self.composer_open;
        let can_start = if draft_mode {
            !self.composer_draft_entries.is_empty()
                && (is_delete
                    || is_verify
                    || !trim_copy(&self.composer_draft_destination).is_empty())
        } else {
            !running
                && !self.entries.is_empty()
                && (is_delete
                    || is_verify
                    || (!trim_copy(&self.destination).is_empty()
                        && !self.destination_invalid
                        && self.destination_error.is_empty()))
        };

        // Legacy fields stay populated so older callers keep working.
        model.destination = if draft_mode {
            self.composer_draft_destination.clone()
        } else {
            self.destination.clone()
        };
        model.selection_text = self.selection_summary();
        model.status_text = self.files_pair();
        model.speed_text = if running && !self.scanning && !self.waiting_for_slot {
            self.current_speed_text()
        } else {
            String::new()
        };
        model.eta_text = if running {
            format_eta(self.progress.eta_seconds)
        } else {
            String::new()
        };
        model.state_text = self.state_text_for_model();
        model.item_count = self.entries.len();
        model.total_bytes = self.entries.iter().map(|entry| entry.size).sum();
        model.progress01 = self.display_progress;
        model.running = running;
        model.paused = paused;
        model.advanced_open = false;
        model.advanced_enabled = !running || draft_mode;
        model.row_count = if draft_mode {
            self.composer_draft_entries.len()
        } else if self.filter_query.is_empty() {
            self.entries.len()
        } else {
            self.filtered_indices.len()
        };
        model.scroll_offset = self.scroll_offset;
        model.can_add = !running || draft_mode;
        model.can_remove = if draft_mode {
            self.composer_draft_entries.iter().any(|e| e.selected)
        } else {
            !running && self.any_selected()
        };
        model.can_clear = if draft_mode {
            !self.composer_draft_entries.is_empty()
        } else {
            !running && !self.entries.is_empty()
        };
        model.can_browse = (!running || draft_mode) && !is_delete;
        model.can_start = can_start;
        model.is_delete = is_delete;
        model.is_verify = is_verify;
        model.is_sync = is_sync;
        model.is_move_mode = is_move_mode;
        let is_cancelling = running
            && self
                .engine
                .as_ref()
                .map(|e| e.is_cancelled())
                .unwrap_or(false);
        model.can_swap = if draft_mode {
            !self.composer_draft_destination.is_empty() || !self.composer_draft_entries.is_empty()
        } else {
            !running && (!self.destination.is_empty() || !self.entries.is_empty())
        };
        model.can_pause =
            running && !paused && !is_cancelling && !self.scanning && !self.waiting_for_slot;
        model.can_resume = running && paused && !is_cancelling;
        model.can_cancel = running && !is_cancelling;
        model.has_verify = self.options.verify || is_verify;
        model.has_timestamps = self.options.preserve_timestamps;
        model.has_attributes = self.options.preserve_attributes;
        model.has_acl = self.options.preserve_acl;
        model.policy_index = self.policy_index;
        model.workers = self.worker_setting;

        // Design-contract fields (02 section 9).
        model.source_summary = self.source_summary();
        model.source_hint = crate::ui::i18n::t("ui.source_hint").to_owned();
        model.destination_hint = if is_delete {
            crate::ui::i18n::t("ui.no_destination_needed").to_owned()
        } else if is_verify {
            crate::ui::i18n::t("ui.verify_dest_hint").to_owned()
        } else {
            crate::ui::i18n::t("ui.dest_hint").to_owned()
        };
        model.selection_summary = self.selection_summary();
        if !self.filter_query.is_empty() {
            let filter_badge = format!(
                " · [Filter: \"{}\" ({}/{} shown)]",
                self.filter_query,
                self.filtered_indices.len(),
                self.entries.len()
            );
            model.selection_text.push_str(&filter_badge);
            model.selection_summary.push_str(&filter_badge);
        }
        model.progress_detail =
            self.progress_detail_for_model(theme::width(self.layout.state_text));
        model.empty_title = crate::ui::i18n::t("ui.empty_title").to_owned();
        model.empty_body = crate::ui::i18n::t("ui.empty_body").to_owned();
        let effective_theme = match self.theme_mode {
            ThemeMode::System => {
                if self.cached_system_dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                }
            }
            other => other,
        };
        model.theme = effective_theme;
        {
            static LAST_DWM_DARK: std::sync::atomic::AtomicI8 =
                std::sync::atomic::AtomicI8::new(-1);
            let want = i8::from(effective_theme == ThemeMode::Dark);
            if LAST_DWM_DARK.swap(want, std::sync::atomic::Ordering::Relaxed) != want {
                update_window_dark_mode(self.hwnd, effective_theme == ThemeMode::Dark);
            }
        }

        let file_frac = if self.progress.current_file_size > 0 {
            (self.progress.current_file_bytes as f32 / self.progress.current_file_size as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        model.file_progress01 = file_frac;

        model.reduced_motion = self.reduced_motion;
        model.high_contrast = self.high_contrast;
        model.hovered = self.hovered;
        model.focused = self.focused;
        model.focus_visible = self.focus_visible;
        model.destination_valid = !self.destination_invalid || (running && self.composer_open);
        model.destination_enabled = (!running || self.composer_open) && !is_delete;
        model.pressed = self.pressed;
        model.hovered_row = self.hovered_row;
        model.focused_row = self.focused_row;
        model.mode_index = self.mode_index;
        model.transfer_mode_label = Self::transfer_mode_display_name(self.transfer_mode).to_owned();
        let job_status = self.current_job_status();
        model.active_status = job_status.clone();
        model.active_count = u32::from(job_status.is_active());
        model.failed = job_status.is_failed();
        model.cancelled = matches!(job_status, JobStatus::Canceled);

        // Fluent shell model: every value below is read from the engine, the queue, the settings
        // or the enumerated volumes. Nothing is defaulted to a plausible-looking sample.
        model.is_loading = self.startup_preparing;
        model.loading_angle = self.startup_started.elapsed().as_secs_f32() * 5.0;
        model.sidebar_tab = self.fluent_sidebar_tab;
        model.jobs_selected = self.jobs_selected;
        model.jobs = self
            .jobs
            .iter()
            .map(|job| {
                let source_count = job
                    .source
                    .split([';', '\n', '\r'])
                    .filter(|part| !part.trim().is_empty())
                    .count();
                let source_text = source_count.to_string();
                crate::ui::renderer::JobRowModel {
                    name: job.name.clone(),
                    detail: crate::ui::i18n::fill_template(
                        crate::ui::i18n::tf("jobs.detail"),
                        &[source_text.as_str(), job.destination.as_str()],
                    ),
                    schedule: if job.schedule.trim().is_empty() {
                        crate::ui::i18n::tf("jobs.unscheduled").to_string()
                    } else {
                        job.schedule.clone()
                    },
                    running: false,
                }
            })
            .collect();
        model.search_query = self.search_query.clone();
        model.search_edit_visible = unsafe { GetFocus() == self.search_edit && !self.search_edit.is_invalid() };
        model.search_open = self.search_open;
        model.search_selected = self.search_selected;
        model.search_hits = self.search_hits.clone();
        model.composer_open = self.composer_open;
        model.sidebar_transfers_sub_visible = self.composer_open;
        model.sidebar_lan_sub_label = if self.lan_ws.p2p_live {
            if self.lan_ws.p2p_peer_name.is_empty() {
                crate::ui::i18n::t("lan.p2p.wan_peer").to_string()
            } else {
                self.lan_ws.p2p_peer_name.clone()
            }
        } else {
            String::new()
        };
        model.lan_peer_drop_page_open = self.lan_peer_drop_page_open && self.lan_ws.p2p_live;
        model.speed_samples = self.speed_samples.clone();
        model.queue_rows = self.fluent_queue_rows();
        model.queued_count = match &job_status {
            JobStatus::Queued => self.entries.len() as u32,
            _ => model.queue_rows.len() as u32,
        };
        model.devices = self.fluent_devices();
        model.mounts = self.fluent_mounts();
        model.mount_scroll = self.mount_scroll;
        let active_pane_idx = self.active_browser_pane();
        model.browser_dual_pane = self.browser_dual_pane;
        model.browser_dest_text = self.destination.clone();
        model.show_hidden_files = self.show_hidden_files;
        model.empty_drop_hover = self.empty_drop_hover;
        model.browser_splitter_dragging = self.browser_splitter_dragging;
        model.browser_panes = [
            self.build_browser_pane_model(0),
            self.build_browser_pane_model(1),
        ];
        if let Some(drag) = &self.browser_drag {
            model.browser_drag_active = drag.active;
            model.browser_drag_pos = drag.current_dip;
            model.browser_drag_target_pane = drag.target_pane;
            model.browser_drag_target_tab = drag.target_sidebar_tab;
            if drag.active {
                let count = self.selected_entries_in_pane(drag.source_pane).len().max(1);
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;
                let key = if shift {
                    "browser.drag.move"
                } else {
                    "browser.drag.copy"
                };
                model.browser_drag_label = crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf(key),
                    &[&count.to_string()],
                );
            }
        }
        let active_model = &model.browser_panes[active_pane_idx];
        model.browser_title = active_model.title.clone();
        model.browser_subtitle = active_model.subtitle.clone();
        model.browser_disabled_reason = active_model.disabled_reason.clone();
        model.browser_path = active_model.path.clone();
        model.browser_entries = Arc::clone(&active_model.entries);
        model.browser_scroll = active_model.scroll;
        model.browser_selected = active_model.selected;
        model.browser_selected_set = Arc::clone(&active_model.selected_set);
        model.browser_sort_col = active_model.sort_col;
        model.browser_sort_asc = active_model.sort_asc;
        model.browser_loading = active_model.loading;
        model.browser_error = active_model.error.clone();
        model.browser_truncated = active_model.truncated;
        model.browser_can_up = self.pane_can_go_up(active_pane_idx);
        model.footer_selection_text = if !running {
            self.format_selection_footer()
        } else {
            String::new()
        };
        model.console_open = self.console_open;
        model.console_lines = Arc::clone(&self.console_lines);
        model.console_scroll = self.console_scroll;
        if self.fluent_sidebar_tab == TAB_REMOTE_SITES {
            model.remote_sites = self.build_remote_sites_view_model();
        }
        if self.fluent_sidebar_tab == TAB_LAN_TRANSFER {
            model.lan = self.build_lan_view_model();
        }
        if self.fluent_sidebar_tab == TAB_SETTINGS {
            model.settings_view = self.d2d_settings.last_snapshot.clone();
        if matches!(self.settings.backdrop_material.as_str(), "acrylic" | "mica" | "mica_alt")
            && !self.renderer.system_backdrop_active()
        {
            use crate::ui::settings_view::{SettingId, SettingRowKind};
            for row in &mut model.settings_view.rows {
                if let SettingRowKind::Dropdown { id: SettingId::BackdropMaterial, desc, .. } = &mut row.kind {
                    *desc = crate::ui::i18n::t("backdrop.solid_fallback").to_owned();
                }
            }
        }
        }
        model.transfer_anim_phase = self.transfer_anim_phase;
        model.seasonal_theme = theme::active_seasonal_theme(&self.settings.color_theme_preset);
        model.seasonal_anim_phase = self.seasonal_anim_phase;
        model.seasonal_decorations_enabled = self.settings.seasonal_decorations_enabled;
        model.seasonal_backdrop_enabled = self.settings.seasonal_backdrop_enabled;
        model.title_accessory_theme = theme::resolve_title_accessory_theme(
            &self.settings.title_accessory_mode,
            &self.settings.color_theme_preset,
        );
        model.seasonal_ambient = self.seasonal_particles.ambient.clone();
        model.seasonal_bursts = self.seasonal_particles.bursts.clone();
        model.centerpiece_pose = self.centerpiece_anim.pose();
        model.empty_clipboard_count = if self.settings.clipboard_quick_paste_prompt {
            self.clipboard_file_count
        } else {
            0
        };
        model.nav_pill_y = self.nav_pill_y;
        model.page_anim_t = self.page_anim_t;
        model.cursor_x = self.cursor_x;
        model.cursor_y = self.cursor_y;
        model.cursor_inside = self.cursor_inside;
        model.onboarding_open = self.onboarding_open;
        model.onboarding_step = self.onboarding_step;
        model.onboarding_spotlight = self.onboarding_spotlight;
        model.onboarding_pulse_phase = self.onboarding_pulse_phase;
        model.onboarding_hover = self.onboarding_hover;
        model.onboarding_pressed = self.onboarding_pressed;
        let puppet_source =
            crate::ui::puppet::PuppetSource::from_setting(&self.settings.background_image);
        model.live_girl_active = puppet_source.is_some();
        model.live_puppet_source = puppet_source;
        model.live_girl_phase = self.live_girl_phase;
        model.live_girl_cursor = (self.live_girl_nx, self.live_girl_ny);
        model.live_girl_transfer_t = self.live_girl_transfer_t;
        model.live_girl_complete_t = self.completion_flash_t;
        model.live_girl_reduced_motion = self.reduced_motion;
        let win_focused = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow()
        } == self.hwnd;
        model.live_girl_freeze =
            self.reduced_motion || (!win_focused && self.settings.glass_freeze_unfocused);
        model.sidebar_devices_scroll = self.sidebar_devices_scroll;
        model.modal_kind = self.modal_kind;
        model.modal_anim_t = self.modal_anim_t;
        model.modal_share_code = self.modal_share_code.clone();
        if self.modal_kind == crate::ui::renderer::FluentModalKind::DirectCodeShow {
            model.modal_direct_status = match self.lan_ws.direct.as_ref().map(|session| &session.state) {
                Some(crate::p2p::State::HotspotReady(invite)) => fill_template(
                    crate::ui::i18n::t("direct.hotspot_credentials"),
                    &[
                        invite.ssid.clone(),
                        crate::p2p::format_password_for_display(&invite.password),
                    ],
                ),
                _ => self.lan_ws.direct_badge.clone(),
            };
        }
        model.modal_hotspot_password = self.lan_ws.hotspot_password.clone();
        model.modal_hotspot_pw_copied = self.lan_ws.hotspot_pw_copied;
        model.modal_hotspot_mobile_qr = self.lan_ws.hotspot_mobile_qr.clone();
        model.modal_hotspot_qr_tab = self.lan_ws.hotspot_qr_tab;
        model.modal_direct_pin_peer = self
            .lan_ws
            .pin_modal_peer
            .as_ref()
            .map(|p| format!("{} [{}]", p.display_name, p.os.display_label()))
            .unwrap_or_default();
        model.modal_direct_pin_remember = self.lan_ws.pin_modal_remember;
        model.modal_share_meta = self.modal_share_meta.clone();
        model.modal_share_status = self.modal_share_status.clone();
        model.modal_share_copied = self.modal_share_copied;
        model.modal_share_qr = if self.modal_kind == crate::ui::renderer::FluentModalKind::DirectCodeShow {
            self.lan_ws.hotspot_wifi_qr.clone()
        } else {
            self.modal_share_qr.clone()
        };
        model.modal_share_url = self.modal_share_url.clone();
        model.modal_share_url_private = self.modal_share_url_private;
        model.modal_share_url_copied = self.modal_share_url_copied;
        model.modal_share_skip_cache = self.modal_share_skip_cache;
        model.modal_share_clipboard_sync = self.modal_share_clipboard_sync;
        model.modal_share_visitors = self
            .wan_share_sender
            .as_ref()
            .map(|h| h.connected_visitors())
            .unwrap_or_default();
        model.modal_input_text = self.modal_input_text.clone();
        model.modal_input_error = self.modal_input_error.clone();
        model.modal_speed_mb = self.modal_speed_mb;
        model.modal_focused_btn = self.modal_focused_btn;
        model.modal_about_specs = self.modal_about_specs.clone();
        model.modal_about_copied = self.modal_about_copied;
        model.modal_confirm_prompt = self.modal_confirm_prompt.clone();
        model.modal_list_editor = self.modal_list_editor.clone();
        model.modal_smb_picker = self.modal_smb_picker.clone();
        model.modal_job_manager = self.modal_job_manager.clone();
        model.modal_quick_mount = self.modal_quick_mount.clone();
        model.modal_phone_remote = self.modal_phone_remote.clone();
        model.modal_phone_remote.clients = self
            .web_remote
            .as_ref()
            .map(|srv| srv.connected_clients())
            .unwrap_or_default();
        model.modal_quick_folders = self.modal_quick_folders.clone();
        model.modal_qs_qr = self.modal_qs_qr.clone();
        model.modal_google_account = self.modal_google_account.clone();
        model.modal_diagnostics = self.modal_diagnostics.clone();
        model.p2p_hint = crate::ui::renderer::P2pFallbackHintView {
            visible: self.p2p_hint.visible && !self.p2p_hint.dismiss_session,
            detail: self.p2p_hint.detail.clone(),
            expanded: self.p2p_hint.expanded,
            dismiss_session: self.p2p_hint.dismiss_session,
            actions: self.p2p_hint.actions.clone(),
        };
        model.snackbar = if let Some(ref sb) = self.snackbar {
            crate::ui::renderer::SnackbarView {
                visible: true,
                message: sb.message.clone(),
                action_label: sb.action_label.clone(),
                is_error: sb.is_error,
                progress01: if sb.duration_secs > 0.01 {
                    (sb.remaining_secs / sb.duration_secs).clamp(0.0, 1.0)
                } else {
                    0.0
                },
            }
        } else {
            crate::ui::renderer::SnackbarView::default()
        };
        model.recovery_banner = if let Some(ref rec) = self.abnormal_exit {
            crate::ui::renderer::RecoveryBannerView {
                visible: true,
                summary: rec.summary.clone(),
            }
        } else {
            crate::ui::renderer::RecoveryBannerView::default()
        };
        model.theme_popover_open = self.theme_popover_open;
        model.visible_seasonal_themes = self.visible_seasonal_themes();
        model.seasonal_easter_egg_unlocked = self.seasonal_easter_egg_unlocked;
        model.title_hat_wiggle_t = self.title_hat_wiggle_t;
        model.title_hat_bounce_t = self.title_hat_bounce_t;
        model.mini_mode = self.mini_mode;
        model.history_filter = self.history_filter;
        // Build up to 3 unique recent/pinned destination chips for Transfers Empty Dropzone
        {
            let mut chips: Vec<String> = Vec::new();
            for p in &self.settings.pinned_destinations {
                let t = p.trim();
                if !t.is_empty() && !chips.iter().any(|c| c.eq_ignore_ascii_case(t)) {
                    chips.push(t.to_owned());
                    if chips.len() >= 3 {
                        break;
                    }
                }
            }
            if chips.len() < 3 {
                for rec in self.history_rows.iter() {
                    let t = rec.target_path.trim();
                    if !t.is_empty() && !chips.iter().any(|c| c.eq_ignore_ascii_case(t)) {
                        chips.push(t.to_owned());
                        if chips.len() >= 3 {
                            break;
                        }
                    }
                }
            }
            model.recent_dest_chips = chips;
        }
        // Compute live Home KPI stats from transfer history
        {
            let total_count = self.history_rows.len() as u32;
            let completed_count = self
                .history_rows
                .iter()
                .filter(|r| !r.status.to_ascii_lowercase().contains("fail"))
                .count();
            let latest_size = self
                .history_rows
                .first()
                .map(|r| r.size_text.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "0 B".to_owned());
            model.home_stats_today = total_count;
            model.home_stats_bytes_text = latest_size;
            model.home_stats_peak_text = if total_count > 0 {
                format!("{completed_count}/{total_count}")
            } else {
                "—".to_owned()
            };
        }
        model.browser_inspector_open = self.browser_inspector_open;
        model.browser_inspector_title = self.browser_inspector_title.clone();
        model.browser_inspector_meta = self.browser_inspector_meta.clone();
        model.browser_inspector_preview = self.browser_inspector_preview.clone();
        model.browser_inspector_hash = self.browser_inspector_hash.clone();
        model.runway_text = self.runway_text.clone();
        model.runway_used01 = self.runway_used01;
        model.runway_transfer01 = self.runway_transfer01;
        model.runway_insufficient = self.runway_insufficient;
        model.bottleneck_label = self.bottleneck_label.clone();
        model.active_graph_expanded = self.active_graph_expanded;
        if let Some(offer) = &self.lan_ws.incoming_offer {
            model.modal_offer_sender = offer.sender_hostname.clone();
            model.modal_offer_ip = offer.sender_ip.clone();
            model.modal_offer_pin = offer.pin.clone();
            model.modal_offer_count = offer.files.len();
            model.modal_offer_bytes = offer.total_bytes;
            model.modal_offer_dir = offer.receive_dir.to_string_lossy().into_owned();
            model.modal_offer_files = offer
                .files
                .iter()
                .map(|file| {
                    (
                        file.relative_path.clone(),
                        crate::core::browser::format_bytes(file.size),
                    )
                })
                .collect();
        }
        model.queue_scroll = self.queue_scroll;
        model.clear_anim_active = self.clear_anim_active;
        model.clear_anim_t = self.clear_anim_t;
        model.removing_rows = self.removing_rows.clone();
        model.history_clear_anim_active = self.history_clear_anim_active;
        model.history_clear_anim_t = self.history_clear_anim_t;
        model.history_clear_mode = self.history_clear_mode;
        model.completion_flash_t = self.completion_flash_t;
        model.history_removing_rows = self.history_removing_rows.clone();
        model.developer_mode = self.settings.developer_mode;
        model.window_glass = self.settings.window_glass;
        model.glass_strength = self.settings.glass_strength.clamp(0.0, 1.0);
        model.glass_params = crate::ui::background::glass_params_detailed(
            self.settings.glass_blur,
            self.settings.glass_tint,
            self.settings.glass_refraction,
            self.settings.glass_saturation,
            self.settings.glass_surface_opacity,
        );
        model.backdrop_material = self.settings.backdrop_material.clone();
        model.hud_pos = self.hud_pos;
        model.history_rows = self.history_rows.clone();
        model.selected_history_row = self.selected_history_row;
        model.use_windows_file_icons = self.settings.use_windows_file_icons;
        model.show_transfer_arrival_effect = self.settings.show_transfer_arrival_effect;
        model.window_maximized = self.is_maximized();
        let base_title = if self.is_pro() {
            "SuperCopy Pro"
        } else {
            "SuperCopy"
        };
        model.app_title = if cached_is_elevated() {
            format!("{base_title} {}", crate::ui::i18n::t("app.title.admin_suffix"))
        } else {
            base_title.to_string()
        };
        model.speed_limit_text = if self.settings.speed_limit_bytes_per_sec > 0 {
            crate::platform::speed::format_speed_value(
                self.settings.speed_limit_bytes_per_sec as f64,
                self.settings.decimal_speed_units,
            )
        } else {
            String::new()
        };

        // Active card.
        model.active_visible = !self.entries.is_empty();
        let leaf = self
            .entries
            .first()
            .map(|entry| leaf_name(&entry.path))
            .unwrap_or_default();
        model.active_is_dir = self
            .entries
            .first()
            .map(|entry| entry.is_directory)
            .unwrap_or(false);
        model.active_name = if leaf.is_empty() {
            self.transfer_mode.label().to_owned()
        } else {
            leaf
        };
        let display_count = if self.progress.total_files > 0 {
            self.progress.total_files as usize
        } else {
            self.entries.len()
        };
        let display_total_bytes = self.progress.total_bytes.max(model.total_bytes);
        let count_str = display_count.to_string();
        let total_size_str = format_bytes_for_ui(display_total_bytes);
        let mode_label = Self::transfer_mode_display_name(self.transfer_mode);
        model.active_current_label = crate::ui::i18n::tf(if self.transfer_mode.is_verify() {
            "fluent.stat.current_verify"
        } else if self.transfer_mode.is_delete() {
            "fluent.stat.current_delete"
        } else if self.transfer_mode.is_sync() {
            "fluent.stat.current_sync"
        } else if self.transfer_mode.is_move() || self.current_kind == JobKind::Move {
            "fluent.stat.current_move"
        } else {
            "fluent.stat.current"
        })
        .to_owned();
        model.active_items_text = if self.running && self.cancel_pending {
            crate::ui::i18n::tf("fluent.active.cancelling").to_owned()
        } else if self.running && self.scanning {
            let scanned_str = self.progress.total_files.max(self.entries.len() as u64).to_string();
            format!(
                "{} · {}",
                crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("fluent.active.scanning"),
                    &[&scanned_str],
                ),
                mode_label
            )
        } else {
            let base = match &job_status {
                JobStatus::Running => crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf(if self.transfer_mode.is_verify() {
                        "fluent.active.verifying"
                    } else if self.transfer_mode.is_delete() {
                        "fluent.active.deleting"
                    } else if self.transfer_mode.is_sync() {
                        "fluent.active.syncing"
                    } else if self.transfer_mode.is_move() || self.current_kind == JobKind::Move {
                        "fluent.active.moving"
                    } else {
                        "fluent.active.items"
                    }),
                    &[&count_str, &total_size_str],
                ),
                JobStatus::Paused => crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("fluent.active.paused"),
                    &[&count_str, &total_size_str],
                ),
                JobStatus::Completed => crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("fluent.active.completed"),
                    &[&count_str, &total_size_str],
                ),
                JobStatus::Canceled => crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("fluent.active.canceled"),
                    &[&count_str, &total_size_str],
                ),
                JobStatus::Failed { failed_items, .. } => {
                    let fail_n = (self.progress.failed_files as usize)
                        .max(failed_items.len())
                        .max(1);
                    crate::ui::i18n::fill_template(
                        crate::ui::i18n::tf("fluent.active.failed"),
                        &[&fail_n.to_string(), &count_str],
                    )
                }
                JobStatus::Queued => crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("fluent.active.queued"),
                    &[&count_str, &total_size_str],
                ),
            };
            if matches!(job_status, JobStatus::Failed { .. }) || mode_label.is_empty() {
                base
            } else {
                format!("{base} · {mode_label}")
            }
        };
        model.active_source_path = self
            .entries
            .first()
            .map(|entry| entry.path.clone())
            .unwrap_or_default();
        model.active_dest_path = self.destination.clone();
        model.active_percent = (model.progress01 * 100.0).round().clamp(0.0, 100.0) as i32;
        if let Some(remote) = &self.web_remote {
            remote.update_status(crate::net_transfer::web_remote::WebRemoteStatus {
                running: self.running,
                paused: self.paused,
                percent: model.active_percent.clamp(0, 100) as u8,
                active_name: model.active_name.clone(),
                speed_text: model.speed_text.clone(),
                eta_text: model.eta_text.clone(),
                state_text: model.state_text.clone(),
                items_text: model.active_items_text.clone(),
                dest_path: model.active_dest_path.clone(),
                queue_count: self.pending_batches.len(),
            });
        }
        model.active_detail_text = if self.progress.total_bytes == 0 && self.progress.skipped_files > 0 {
            format!("{} / {} {}", self.progress.completed_files.saturating_add(self.progress.skipped_files),
                self.progress.total_files, crate::ui::i18n::t("lan.work.files"))
        } else { crate::ui::i18n::fill_template(
            crate::ui::i18n::tf("fluent.active.progress"),
            &[
                &format_bytes_for_ui(self.progress.completed_bytes),
                &format_bytes_for_ui(self.progress.total_bytes.max(model.total_bytes)),
            ],
        ) };
        model.active_eta_text = if self.progress.eta_seconds >= 0.0 && job_status.is_active() {
            crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("fluent.eta.remaining"),
                &[&format_duration_seconds(self.progress.eta_seconds as u64)],
            )
        } else {
            String::new()
        };
        model.active_failed_count = match &job_status {
            JobStatus::Failed { failed_items, .. } => {
                (self.progress.failed_files as usize).max(failed_items.len())
            }
            _ => self.last_failed_sources.len(),
        };
        model.active_speed_text = if job_status.is_terminal() {
            format_duration_seconds(self.run_elapsed_seconds())
        } else if job_status.is_active()
            && !self.paused
            && !self.scanning
            && !self.waiting_for_slot
            && self.progress.current_speed_bps > 0.0
        {
            crate::platform::speed::format_speed_value(
                self.progress.current_speed_bps,
                self.settings.decimal_speed_units,
            )
        } else {
            "\u{2014}".to_owned()
        };
        model.active_remaining_text = match &job_status {
            JobStatus::Completed => self.progress.skipped_files.to_string(),
            JobStatus::Failed { failed_items, .. } => {
                let fail_n = (self.progress.failed_files as usize)
                    .max(failed_items.len())
                    .max(1);
                crate::ui::i18n::fill_template(
                    crate::ui::i18n::t("ui.failed_count"),
                    &[&fail_n.to_string()],
                )
            }
            JobStatus::Running | JobStatus::Paused => {
                let rem_files = self
                    .progress
                    .total_files
                    .saturating_sub(self.progress.completed_files)
                    .saturating_sub(self.progress.skipped_files)
                    .saturating_sub(self.progress.failed_files);
                let rem_bytes = self
                    .progress
                    .total_bytes
                    .saturating_sub(self.progress.completed_bytes);
                crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("fluent.queue.detail"),
                    &[&rem_files.to_string(), &format_bytes_for_ui(rem_bytes)],
                )
            }
            _ => "\u{2014}".to_owned(),
        };
        model.active_file_text = match &job_status {
            JobStatus::Running => {
                if self.progress.current_file_name.trim().is_empty() {
                    "\u{2014}".to_owned()
                } else {
                    self.progress.current_file_name.clone()
                }
            }
            JobStatus::Paused => crate::ui::i18n::tf("fluent.active.status_paused").to_owned(),
            JobStatus::Completed => crate::ui::i18n::tf("fluent.active.status_completed").to_owned(),
            JobStatus::Canceled => crate::ui::i18n::tf("fluent.active.status_canceled").to_owned(),
            JobStatus::Failed { .. } => crate::ui::i18n::tf("fluent.active.status_failed").to_owned(),
            JobStatus::Queued => crate::ui::i18n::tf("fluent.active.status_queued").to_owned(),
        };
        if let JobStatus::Failed { reason, .. } = &job_status {
            model.active_error_reason = crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("fluent.active.error_reason"),
                &[reason],
            );
            model.active_error_hint = self.failure_troubleshooting_hint(reason);
            model.active_error_expanded = self.active_error_expanded;
        }

        // Sidebar storage card follows the volume the destination points at, else the first one.
        let drive_letter = self
            .destination
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_uppercase());
        let drive = drive_letter
            .and_then(|letter| self.drives_cache.iter().find(|drive| drive.letter == letter))
            .or_else(|| self.drives_cache.iter().find(|drive| drive.ready));
        if let Some(drive) = drive {
            let free = self.drive_free.get(&drive.letter).copied().unwrap_or(0);
            model.drive_visible = drive.ready && drive.total_bytes > 0;
            model.drive_title = if drive.label.is_empty() {
                format!("{}:", drive.letter)
            } else {
                format!("{} ({})", format!("{}:", drive.letter), drive.label)
            };
            model.drive_detail = crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("fluent.drive.free_only"),
                &[&format_bytes_for_ui(free)],
            );
            model.drive_total = crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("fluent.drive.total"),
                &[&format_bytes_for_ui(drive.total_bytes)],
            );
            model.drive_used01 = if drive.total_bytes > 0 {
                1.0 - crate::ui::theme::clamp01(free as f32 / drive.total_bytes as f32)
            } else {
                0.0
            };
        }
    }

    /// Computes the DIP layout for the current client size and DPI.
    pub fn compute_layout(&mut self, layout: &mut Layout) {
        self.compute_layout_internal();
        *layout = self.layout.clone();
    }

    pub(super) fn on_paint(&mut self) {
        if self.paint_count < 3 {
            let mut client = RECT::default();
            // SAFETY: the window is live; RECT is an out-parameter.
            unsafe {
                let _ = GetClientRect(self.hwnd, &mut client);
            }
        }
        // SAFETY: BeginPaint/EndPaint are balanced; the DC is only used inside.
        let paint = unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut paint);
            let _ = dc;
            paint
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.ensure_snapshot_posts();
            if self.console_open {
                self.sync_console_drawer();
            }
            self.compute_layout_internal();
            // Keep `destination` in sync with the edit control even when the text was set
            // programmatically (Browse, paste, tests): EN_CHANGE is not guaranteed for WM_SETTEXT.
            self.read_edit_destination();
            let mut model = UiModel::default();
            self.build_ui_model(&mut model);

            let draft_mode = self.running && self.composer_open;
            let rows = if draft_mode {
                RowSnapshot {
                    entries: &self.composer_draft_entries,
                    states: &[],
                    counters: &[],
                    indices: &[],
                }
            } else {
                RowSnapshot {
                    entries: &self.entries,
                    states: &self.entry_states,
                    counters: &self.entry_counters,
                    indices: if self.filter_query.is_empty() { &[] } else { &self.filtered_indices },
                }
            };
            let layout = self.layout.clone();
            // The composer draws the legacy layout translated into its sheet.
            self.renderer.set_composer_layout(if self.composer_open {
                Some(self.composer_layout.clone())
            } else {
                None
            });
            // If Win32 invalidated the full client rect (e.g. via `self.invalidate()`, resize,
            // or activation), override any previously queued partial hover dirty rect so a full
            // frame is painted and presented without stale clipping.
            let mut client_rc = RECT::default();
            if unsafe { GetClientRect(self.hwnd, &mut client_rc) }.is_ok() {
                let pr = paint.rcPaint;
                if (pr.left <= client_rc.left
                    && pr.top <= client_rc.top
                    && pr.right >= client_rc.right
                    && pr.bottom >= client_rc.bottom)
                    || pr.right <= pr.left
                    || pr.bottom <= pr.top
                {
                    self.renderer.set_dirty_rect(None);
                }
            }
            let draw_result =
                self.renderer
                    .draw_with_hdc(self.hwnd, paint.hdc, &layout, &model, &rows);
            self.last_draw_result = draw_result;
            if draw_result == windows::Win32::Foundation::D2DERR_RECREATE_TARGET {
                // SAFETY: the window is live; a device loss repaint is requested.
                unsafe {
                    let _ = InvalidateRect(self.hwnd, None, BOOL(0));
                }
            } else if draw_result == windows::Win32::Foundation::S_OK {
                self.paint_count += 1;
                // The startup layer has had a frame of its own; the timer may now retire it.
                self.startup_frame_done = true;
            } else if draw_result.is_err() {
                // Renderer errors are sticky only until a later successful frame clears them.
                self.ui_exception = self.ui_exception || self.self_test_mode;
            }
        }));
        if result.is_err() {
            self.ui_exception = true;
        }
        // SAFETY: balances the BeginPaint above.
        unsafe {
            let _ = EndPaint(self.hwnd, &paint);
        }
    }

    fn format_selection_footer(&self) -> String {
        if self.fluent_sidebar_tab == TAB_BROWSER && !self.composer_open {
            let entries = self.selected_entries_in_pane(self.active_browser_pane());
            if entries.is_empty() {
                let pane = &self.browser_panes[self.active_browser_pane()];
                if pane.entries.is_empty() || pane.loading {
                    return String::new();
                }
                return crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("footer.ready_count"),
                    &[&pane.entries.len().to_string()],
                );
            }
            let total_bytes: u64 = entries
                .iter()
                .filter(|e| !e.is_dir)
                .map(|e| e.size)
                .fold(0u64, u64::saturating_add);
            if total_bytes > 0 {
                return crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("footer.selected"),
                    &[&entries.len().to_string(), &format_bytes_for_ui(total_bytes)],
                );
            }
            return crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("footer.selected_no_size"),
                &[&entries.len().to_string()],
            );
        }
        let mut selected_count = 0usize;
        let mut selected_bytes = 0u64;
        for entry in &self.entries {
            if entry.selected {
                selected_count += 1;
                selected_bytes = selected_bytes.saturating_add(entry.size);
            }
        }
        if selected_count == 0 {
            return String::new();
        }
        if selected_bytes > 0 {
            crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("footer.selected"),
                &[&selected_count.to_string(), &format_bytes_for_ui(selected_bytes)],
            )
        } else {
            crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("footer.selected_no_size"),
                &[&selected_count.to_string()],
            )
        }
    }

    fn build_remote_sites_view_model(&self) -> crate::ui::renderer::RemoteSitesViewModel {
        use crate::ui::i18n::t;
        use crate::ui::remote_protocol_ui::protocol_label;
        use crate::ui::renderer::{RemoteSiteRowModel, RemoteSitesViewModel};

        let rows = self
            .saved_mounts_cache
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                let title = if s.name.trim().is_empty() {
                    if s.protocol == "unc" {
                        s.remote_path.clone()
                    } else {
                        s.host.clone()
                    }
                } else {
                    s.name.clone()
                };
                let subtitle = if s.protocol == "unc" {
                    s.remote_path.clone()
                } else {
                    format!("{}:{}", s.host, s.port)
                };
                let badge = match s.protocol.as_str() {
                    "ftps_explicit" | "ftps_implicit" | "ftps" => "FTPS",
                    "sftp" => "SFTP",
                    "webdav" => "DAV",
                    "webdavs" => "DAVS",
                    "nfs" => "NFS",
                    "unc" => "UNC",
                    _ => "FTP",
                }
                .to_string();
                RemoteSiteRowModel {
                    title,
                    subtitle,
                    protocol_badge: badge,
                    selected: self.site_ws.selected_idx == idx as i32,
                }
            })
            .collect();

        let d = &self.site_ws.draft;
        let ip_lbl = match d.ip_version {
            1 => crate::ui::i18n::tf("ftp.adv.ip_ver.v4"),
            2 => crate::ui::i18n::tf("ftp.adv.ip_ver.v6"),
            _ => crate::ui::i18n::tf("ftp.adv.ip_ver.auto"),
        };
        let min_tls_lbl = match d.min_tls_version {
            0 => crate::ui::i18n::tf("ftp.adv.tls10_compat"),
            1 => "TLS 1.1",
            3 => "TLS 1.3",
            _ => crate::ui::i18n::tf("ftp.adv.tls12_default"),
        };
        let max_tls_lbl = match d.max_tls_version {
            0 => "TLS 1.2",
            _ => crate::ui::i18n::tf("ftp.adv.tls13_default"),
        };
        let hk_lbl = match d.host_key_policy {
            1 => t("ftp.adv.hostkey.accept_new"),
            2 => t("ftp.adv.hostkey.strict"),
            _ => t("ftp.adv.hostkey.ask"),
        };
        let cs_lbl = match d.charset_encoding.to_uppercase().as_str() {
            "AUTO" => crate::ui::i18n::tf("ftp.adv.charset.auto"),
            "ANSI" => crate::ui::i18n::tf("ftp.adv.charset.ansi"),
            "ISO-8859-1" => "ISO-8859-1 (Latin-1)",
            "GBK" | "BIG5" => crate::ui::i18n::tf("ftp.adv.charset.cjk"),
            _ => crate::ui::i18n::tf("ftp.adv.charset.utf8"),
        };
        let xfer_lbl = if d.transfer_mode == 1 {
            crate::ui::i18n::tf("ftp.adv.xfer.ascii")
        } else {
            crate::ui::i18n::tf("ftp.adv.xfer.binary")
        };
        let buf_lbl = match d.buffer_size_kb {
            64 => crate::ui::i18n::tf("ftp.adv.buf.64k"),
            256 => "256 KB",
            4096 => crate::ui::i18n::tf("ftp.adv.buf.4m"),
            16384 => crate::ui::i18n::tf("ftp.adv.buf.16m"),
            _ => crate::ui::i18n::tf("ftp.adv.buf.1m"),
        };

        RemoteSitesViewModel {
            rows,
            selected_index: self.site_ws.selected_idx,
            active_tab: self.site_ws.active_tab,
            protocol: d.protocol.clone(),
            protocol_label: protocol_label(&d.protocol).to_string(),
            passive: d.passive,
            accept_untrusted: d.accept_untrusted_certs,
            anonymous: self.site_ws.anonymous,
            unc_custom_auth: self.site_ws.unc_custom_auth,
            show_password: self.site_ws.show_password,
            keepalive_enabled: d.keepalive_enabled,
            ip_version_label: ip_lbl.to_string(),
            min_tls_label: min_tls_lbl.to_string(),
            max_tls_label: max_tls_lbl.to_string(),
            reuse_tls_session: d.reuse_tls_session,
            host_key_label: hk_lbl.to_string(),
            use_user_known_hosts: d.use_user_known_hosts,
            charset_label: cs_lbl.to_string(),
            cache_directory: d.cache_directory,
            transfer_mode_label: xfer_lbl.to_string(),
            buffer_size_label: buf_lbl.to_string(),
            status_text: self.site_ws.status_text.clone(),
            status_recovery: self.site_ws.status_recovery,
            testing: self.site_ws.testing,
            pro_active: self.is_pro(),
            smb_scanning: self.site_ws.smb_scanning,
            smb_hosts: self
                .site_ws
                .smb_hosts
                .iter()
                .map(|h| (h.name.clone(), h.address.clone(), h.port))
                .collect(),
            field_texts: {
                let raw_pass = Self::get_child_edit_text(self.site_ws.pass_edit);
                let pass_display = if self.site_ws.show_password {
                    raw_pass
                } else {
                    "•".repeat(raw_pass.chars().count())
                };
                [
                    Self::get_child_edit_text(self.site_ws.name_edit),
                    Self::get_child_edit_text(self.site_ws.host_edit),
                    Self::get_child_edit_text(self.site_ws.port_edit),
                    Self::get_child_edit_text(self.site_ws.user_edit),
                    pass_display,
                    Self::get_child_edit_text(self.site_ws.path_edit),
                    Self::get_child_edit_text(self.site_ws.timeout_edit),
                    Self::get_child_edit_text(self.site_ws.keepalive_edit),
                ]
            },
            focused_field: self.site_ws.focused_field,
            path_suggestions: self
                .site_ws
                .path_suggestions
                .iter()
                .map(|s| (s.path.clone(), crate::ui::i18n::t(s.source.badge_i18n_key()).to_string()))
                .collect(),
            path_suggest_selected: self.site_ws.path_suggest_selected,
            path_suggest_open: self.site_ws.path_suggest_open,
            autocorrect_notice: self
                .site_ws
                .autocorrect_notice
                .as_ref()
                .map(|(reason, _)| reason.clone()),
        }
    }

    fn build_lan_view_model(&self) -> crate::ui::renderer::LanTransferViewModel {
        use crate::ui::renderer::{LanOfferViewModel, LanPeerRowModel, LanTransferViewModel};
        let trusted = cached_trusted_peers();
        let local_ips_text = {
            // Never show 127.0.0.1 as this PC's LAN address: a friend cannot reach it and the
            // shipped build looked "connected" while advertising loopback.
            let usable: Vec<&std::net::Ipv4Addr> = self
                .lan_ws
                .local_ips
                .iter()
                .filter(|ip| !ip.is_loopback())
                .collect();
            if usable.is_empty() {
                crate::ui::i18n::tf("lan.no_nic").to_string()
            } else {
                usable
                    .iter()
                    .map(|ip| ip.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        let mut peers: Vec<LanPeerRowModel> = self
            .lan_ws
            .peers
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let ip_s = p.ip.to_string();
                let is_tr = trusted.iter().any(|t| t.eq_ignore_ascii_case(&ip_s));
                LanPeerRowModel {
                    hostname: p.hostname.clone(),
                    ip: ip_s,
                    port: p.tcp_port,
                    trusted: is_tr,
                    selected: self.lan_ws.selected_peer == i as i32,
                    checked: self.lan_ws.checked_peers.contains(&std::net::SocketAddrV4::new(p.ip, p.tcp_port)),
                    protocol_badge: "SuperCopy".to_owned(),
                    protocol_kind: 0,
                }
            })
            .collect();
        let base_len = peers.len();
        for (j, p) in self.lan_ws.pin_peers.iter().enumerate() {
            let row_idx = base_len + j;
            let ip_txt = p
                .ip
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| p.transport.label().to_owned());
            let (protocol_badge, protocol_kind) = match p.transport {
                crate::p2p::TransportKind::QuickShare => ("Quick Share".to_owned(), 1u8),
                crate::p2p::TransportKind::LocalSend => ("LocalSend".to_owned(), 2u8),
                _ => (p.transport.label().to_owned(), 0u8),
            };
            // Omit redundant `(Android)` suffix when a dedicated protocol pill already identifies the device.
            let label = if protocol_kind == 1 || protocol_kind == 2 {
                p.display_name.clone()
            } else {
                format!("{} ({})", p.display_name, p.os.display_label())
            };
            peers.push(LanPeerRowModel {
                hostname: label,
                ip: ip_txt,
                port: p.port,
                trusted: p.remembered,
                selected: self.lan_ws.selected_peer == row_idx as i32,
                checked: false,
                protocol_badge,
                protocol_kind,
            });
        }
        if self.google_account_store.is_signed_in() {
            let gd_idx = peers.len();
            let email = self
                .google_account_store
                .profile()
                .map(|p| p.email.clone())
                .unwrap_or_default();
            peers.push(LanPeerRowModel {
                hostname: format!("Google Drive ({})", self.settings.google_drive_folder_name),
                ip: email,
                port: 443,
                trusted: true,
                selected: self.lan_ws.selected_peer == gd_idx as i32,
                checked: false,
                protocol_badge: "Google Drive".to_owned(),
                protocol_kind: 3,
            });
        }
        let queued_files: Vec<(String, String, bool)> = self
            .lan_ws
            .queued_paths
            .iter()
            .map(|p| {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.to_string_lossy().into_owned());
                let meta_txt = match std::fs::metadata(p) {
                    Ok(m) if m.is_dir() => crate::ui::i18n::tf("lan.item.folder").to_string(),
                    Ok(m) => format_bytes_for_ui(m.len()),
                    Err(_) => String::new(),
                };
                let checked = !self.lan_ws.queued_excluded.contains(p);
                (name, meta_txt, checked)
            })
            .collect();
        let incoming_offer = if let Some(ref off) = self.lan_ws.incoming_offer {
            LanOfferViewModel {
                active: true,
                sender_hostname: off.sender_hostname.clone(),
                sender_ip: off.sender_ip.clone(),
                file_count: off.file_count,
                total_bytes_text: format_bytes_for_ui(off.total_bytes),
                pin: off.pin.clone(),
            }
        } else {
            LanOfferViewModel::default()
        };
        let status_txt = if !self.lan_ws.transfer_status_text.is_empty() {
            self.lan_ws.transfer_status_text.clone()
        } else if !self.lan_ws.relay_warning_text.is_empty() {
            self.lan_ws.relay_warning_text.clone()
        } else {
            crate::ui::i18n::t("lan.status.idle").to_string()
        };

        let streams_txt = crate::ui::i18n::t("lan.streams_suffix")
            .replace("{}", &self.settings.lan_parallel_streams.to_string());
        let effective_mode = self
            .lan_ws
            .session_transport_mode
            .as_deref()
            .unwrap_or(self.settings.lan_transport_mode.as_str());
        let base_mode_label = match effective_mode {
            "duplex" => crate::ui::i18n::t("lan.mode.duplex").to_string(),
            "tcp" => format!("{} · {}", crate::ui::i18n::t("lan.mode.tcp"), streams_txt),
            "udp" => format!(
                "{} · {} · MTU {}",
                crate::ui::i18n::t("lan.mode.udp"),
                streams_txt,
                self.settings.lan_udp_mtu_payload
            ),
            _ => format!("{} · {}", crate::ui::i18n::t("lan.mode.auto"), streams_txt),
        };
        let mode_label = if self.lan_ws.session_transport_mode.is_some() {
            format!(
                "{} ({})",
                base_mode_label,
                crate::ui::i18n::tf("lan.mode.synced_suffix")
            )
        } else {
            base_mode_label
        };
        let (mobile_banner_text, mobile_banner_alpha) =
            if let Some((ref text, _, started)) = self.lan_ws.mobile_received_banner {
                let elapsed = started.elapsed().as_secs_f32();
                if elapsed < 12.0 {
                    let alpha = if elapsed > 10.8 {
                        ((12.0 - elapsed) / 1.2).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    (text.clone(), alpha)
                } else {
                    (String::new(), 0.0)
                }
            } else {
                (String::new(), 0.0)
            };
        let refresh_feedback = self
            .lan_ws
            .refresh_feedback
            .as_ref()
            .filter(|(_, shown_at)| shown_at.elapsed().as_secs_f32() < 4.0)
            .map(|(text, _)| text.clone())
            .unwrap_or_default();
        let refresh_phase = self
            .lan_ws
            .refresh_started
            .filter(|started| started.elapsed() < self.lan_ws.refresh_deadline)
            .map_or(0.0, |started| {
                (started.elapsed().as_secs_f32() / LAN_REFRESH_CYCLE_SECS).fract()
            });
        LanTransferViewModel {
            direct_session: self.lan_ws.direct.is_some(),
            wan_session: self.wan_share_sender.is_some() || self.lan_ws.share_recv_active,
            refresh_phase,
            refresh_feedback,
            direct_available: crate::p2p::wireless_available(),
            hotspot_session: self.lan_ws.direct.as_ref().is_some_and(|session| session.hotspot),
            mobile_share_active: self.lan_ws.mobile_share.is_some(),
            mobile_quick_save: self.settings.mobile_share_quick_save,
            official_quick_share_running: self.lan_ws.official_quick_share_running,
            google_signed_in: self.google_account_store.is_signed_in(),
            mobile_banner_text,
            mobile_banner_alpha,
            direct_label: if self.lan_ws.direct.is_some() {
                crate::ui::i18n::t("lan.drop.disconnect").to_owned()
            } else { crate::ui::i18n::t("direct.host").to_owned() },
            direct_badge: if !crate::p2p::wireless_available() {
                crate::ui::i18n::t("direct.unsupported_windows").to_owned()
            } else if self.lan_ws.direct_ble.is_empty() {
                self.lan_ws.direct_badge.clone()
            } else {
                format!("{} · {}", self.lan_ws.direct_badge, self.lan_ws.direct_ble)
            },
            local_ips_text,
            active_port: self.lan_ws.active_port,
            firewall_ok: self.lan_ws.firewall.allowed,
            firewall_status_text: self.lan_ws.firewall.detail.clone(),
            peers,
            selected_peer: self.lan_ws.selected_peer,
            queued_files,
            queued_summary: crate::ui::i18n::t("lan.empty_queue_hint").to_string(),
            receive_dir: self.lan_ws.receive_dir.to_string_lossy().into_owned(),
            incoming_offer,
            transfer_active: self.lan_ws.transfer_active,
            transfer_title: self.lan_ws.transfer_title.clone(),
            transfer_progress01: self.lan_ws.transfer_progress01,
            transfer_speed_text: self.lan_ws.transfer_speed_text.clone(),
            transfer_eta_text: self.lan_ws.transfer_eta_text.clone(),
            transfer_status_text: status_txt,
            sha256_verified: self.lan_ws.sha256_verified,
            has_resume_scpart: self.lan_ws.has_resume_scpart,
            transport_mode: self.settings.lan_transport_mode.clone(),
            transport_mode_label: mode_label,
            active_transport_mode: self.lan_ws.session_transport_mode.clone(),
            duplex_negotiated: self.lan_ws.duplex_negotiated
                || self
                    .lan_ws
                    .service
                    .as_ref()
                    .is_some_and(|s| s.has_active_duplex_session()),
            active_right_tab: self.lan_ws.active_right_tab,
            drag_over: self.lan_ws.drag_over,
            share_recv_active: self.lan_ws.share_recv_active,
            share_send_active: self.wan_share_sender.is_some(),
            phase: self.lan_ws.phase,
            file_rows: self.lan_ws.file_rows.iter().take(64).cloned().collect(),
            activity: self.lan_ws.activity[self.lan_ws.activity_dir].display(),
            target_rows: self.lan_ws.target_rows.clone(),
            completed_summary: self.lan_ws.completed_summary.clone(),
            p2p_live: self.lan_ws.p2p_live,
            p2p_local_name: self.lan_ws.p2p_local_name.clone(),
            p2p_peer_name: self.lan_ws.p2p_peer_name.clone(),
            p2p_payload_is_dir: self.lan_ws.p2p_payload_is_dir,
            p2p_current_item: self.lan_ws.p2p_current_item.clone(),
            p2p_incoming: self.lan_ws.p2p_incoming,
            peer_staged_files: self.lan_ws.peer_staged_files.clone(),
            recent_received_files: self.lan_ws.recent_received_files.iter().rev().take(64).cloned().collect(),
        }
    }

    fn state_text_for_model(&self) -> String {
        if self.waiting_for_slot {
            // The run is queued behind other SuperCopy instances (`maxProcs`).
            return crate::ui::i18n::t("ui.state.waiting_slot").to_owned();
        }
        if self.scanning {
            // The item list is being built off-thread; the transfer has not started yet.
            return crate::ui::i18n::t("ui.state.listing").to_owned();
        }
        if self.running {
            if self.paused {
                return crate::ui::i18n::t("ui.state.paused").to_owned();
            }
            return if self.current_kind == JobKind::Move {
                crate::ui::i18n::t("ui.state.moving").to_owned()
            } else {
                crate::ui::i18n::t("ui.state.copying").to_owned()
            };
        }
        match self.engine_state {
            EngineState::Completed => {
                if self.progress.failed_files > 0 {
                    let tmpl = if self.progress.failed_files == 1 {
                        crate::ui::i18n::t("ui.state.completed_error")
                    } else {
                        crate::ui::i18n::t("ui.state.completed_errors")
                    };
                    if tmpl.contains("{}") {
                        tmpl.replace("{}", &self.progress.failed_files.to_string())
                    } else {
                        tmpl.to_owned()
                    }
                } else {
                    crate::ui::i18n::t("ui.state.completed").to_owned()
                }
            }
            EngineState::Cancelled => crate::ui::i18n::t("ui.state.cancelled").to_owned(),
            EngineState::Failed => crate::ui::i18n::t("ui.state.failed").to_owned(),
            _ => {
                if self.self_test_mode {
                    crate::ui::i18n::t("ui.state.ready").to_owned()
                } else {
                    format!(
                        "{} \u{00B7} [{}]",
                        crate::ui::i18n::t("ui.state.ready"),
                        Self::transfer_mode_display_name(self.transfer_mode)
                    )
                }
            }
        }
    }

    fn files_pair(&self) -> String {
        if self.progress.total_files == 0 {
            return String::new();
        }
        let tmpl = crate::ui::i18n::t("ui.files_pair");
        let comp = self.progress.completed_files.to_string();
        let tot = self.progress.total_files.to_string();
        if tmpl.contains("{}") {
            let once = tmpl.replacen("{}", &comp, 1);
            once.replacen("{}", &tot, 1)
        } else {
            format!("{comp}/{tot} files")
        }
    }

    fn format_bytes_pair(&self, compact: bool) -> String {
        let completed = self.progress.completed_bytes;
        let total = self.progress.total_bytes;
        if !compact {
            return format!(
                "{} / {}",
                format_bytes_for_ui(completed),
                format_bytes_for_ui(total)
            );
        }
        let (completed_value, completed_unit) = split_bytes(completed);
        let (total_value, total_unit) = split_bytes(total);
        if completed_unit == total_unit {
            format!("{completed_value:.1}/{total_value:.1} {total_unit}")
        } else {
            format!("{completed_value:.1} {completed_unit}/{total_value:.1} {total_unit}")
        }
    }

    pub(super) fn progress_detail_for_model(&self, state_width: f32) -> String {
        // URLs can carry credentials in older entry paths; never paint a password.
        crate::core::remote::mask_url_password(&self.progress_detail_raw(state_width))
    }

    /// Adds the live transfer readout the status strip shows while work is running:
    /// `45% · 12.3 MB / 45.6 MB` so the percentage, the bytes completed ("success MB") and the
    /// expected total are all visible during the transfer, not only after it.
    fn transfer_progress_prefix(&self) -> String {
        let completed = self.progress.completed_bytes;
        let total = self.progress.total_bytes;
        let mut prefix = String::new();
        let fraction = if total > 0 {
            (completed as f64 / total as f64).clamp(0.0, 1.0)
        } else {
            self.display_progress as f64
        };
        if total > 0 || completed > 0 {
            prefix.push_str(&format!("{:.0}% \u{00B7} ", fraction * 100.0));
        }
        prefix.push_str(&self.format_bytes_pair(false));
        prefix.push_str(" \u{00B7} ");
        prefix
    }

    pub(super) fn progress_detail_raw(&self, state_width: f32) -> String {
        if self.running {
            if self.progress.total_bytes == 0 && self.progress.total_files == 0 {
                // Unknown total: static helper text, no indeterminate spinner (contract 2.7).
                return crate::ui::i18n::t("ui.calculating").to_owned();
            }
            let files = self.files_pair();
            if self.paused {
                let mut detail = self.transfer_progress_prefix();
                if !files.is_empty() {
                    detail.push_str(&files);
                }
                if !self.entries.is_empty() && !self.destination.is_empty() {
                    let hdd_label = match self.settings.hdd_mode.as_str() {
                        "same_hdd" => crate::ui::i18n::t("topology.same_hdd"),
                        "diff_hdd" => crate::ui::i18n::t("topology.diff_hdd"),
                        _ => {
                            if cached_is_same_physical_drive(&self.entries[0].path, &self.destination) {
                                crate::ui::i18n::t("topology.same_hdd")
                            } else {
                                crate::ui::i18n::t("topology.diff_hdd")
                            }
                        }
                    };
                    detail.push_str(&format!(" \u{00B7} [{}]", hdd_label));
                }
                return detail;
            }
            if state_width >= 600.0 {
                let mut detail = self.transfer_progress_prefix();
                let speed = self.current_speed_text();
                if !speed.is_empty() {
                    detail.push_str(&speed);
                }
                let remaining = format_remaining_seconds(self.progress.eta_seconds);
                if !remaining.is_empty() {
                    detail.push_str(" \u{00B7} ");
                    detail.push_str(&remaining);
                }
                if !files.is_empty() {
                    detail.push_str(" \u{00B7} ");
                    detail.push_str(&files);
                }
                if !self.entries.is_empty() && !self.destination.is_empty() {
                    let hdd_label = match self.settings.hdd_mode.as_str() {
                        "same_hdd" => crate::ui::i18n::t("topology.same_hdd"),
                        "diff_hdd" => crate::ui::i18n::t("topology.diff_hdd"),
                        _ => {
                            if cached_is_same_physical_drive(&self.entries[0].path, &self.destination) {
                                crate::ui::i18n::t("topology.same_hdd")
                            } else {
                                crate::ui::i18n::t("topology.diff_hdd")
                            }
                        }
                    };
                    detail.push_str(&format!(" \u{00B7} [{}]", hdd_label));
                }
                return detail;
            }
            // Narrow strip: keep the percentage and byte pair, drop the decorations.
            let mut detail = String::new();
            if self.progress.total_bytes > 0 {
                let fraction =
                    (self.progress.completed_bytes as f64 / self.progress.total_bytes as f64)
                        .clamp(0.0, 1.0);
                detail.push_str(&format!("{:.0}% \u{00B7} ", fraction * 100.0));
            }
            detail.push_str(&self.format_bytes_pair(true));
            let speed = self.current_speed_text();
            if !speed.is_empty() {
                detail.push_str(" \u{00B7} ");
                detail.push_str(&speed);
            }
            if !files.is_empty() {
                detail.push_str(" \u{00B7} ");
                detail.push_str(&files);
            }
            return detail;
        }

        match self.engine_state {
            EngineState::Completed => {
                let mut detail = self.files_pair();
                // Show the transferred bytes next to the expected total so the outcome is explicit.
                let bytes = self.format_bytes_pair(false);
                if !bytes.is_empty() {
                    if !detail.is_empty() {
                        detail.push_str(" \u{00B7} ");
                    }
                    detail.push_str(&bytes);
                }
                detail.push_str(" \u{00B7} ");
                detail.push_str(&format_duration_seconds(self.run_elapsed_seconds()));
                if self.progress.failed_files > 0 {
                    detail.push_str(&self.failure_suffix());
                }
                detail
            }
            EngineState::Failed => {
                let mut detail = self.files_pair();
                if self.progress.failed_files > 0 {
                    if !detail.is_empty() {
                        detail.push_str(" \u{00B7} ");
                    }
                    detail.push_str(&crate::ui::i18n::fill_template(
                        crate::ui::i18n::t("ui.failed_count"),
                        &[&self.progress.failed_files.to_string()],
                    ));
                }
                detail.push_str(&self.failure_suffix());
                detail
            }
            EngineState::Cancelled => {
                let mut detail = self.files_pair();
                if !detail.is_empty() {
                    detail.push_str(" \u{00B7} ");
                }
                detail.push_str(crate::ui::i18n::t("ui.state.cancelled"));
                detail
            }
            _ => {
                if !self.destination_error.is_empty() {
                    return self.destination_error.clone();
                }
                if !self.result_text.is_empty() {
                    return self.result_text.clone();
                }
                self.source_summary()
            }
        }
    }

}

/// Borrow-only row view used while the renderer holds a mutable borrow of `renderer`.
struct RowSnapshot<'a> {
    entries: &'a [SourceEntry],
    states: &'a [ItemState],
    counters: &'a [EntryCounters],
    indices: &'a [usize],
}

impl RowSource for RowSnapshot<'_> {
    fn get_row(&self, index: usize, out: &mut RowView) {
        *out = RowView::default();
        let actual_index = if self.indices.is_empty() {
            index
        } else {
            match self.indices.get(index) {
                Some(&i) => i,
                None => return,
            }
        };
        let Some(entry) = self.entries.get(actual_index) else {
            return;
        };
        let is_remote = path_utils::is_remote_url(&entry.path);
        if is_remote {
            out.name = entry.path.clone();
        } else {
            out.name = path_utils::get_file_name(&entry.path);
            if out.name.is_empty() {
                out.name = entry.path.clone();
            }
        }
        out.is_directory = entry.is_directory;
        out.selected = entry.selected;
        if entry.is_directory && !is_remote && !out.name.ends_with('\\') {
            out.name.push('\\');
        }
        if !entry.is_directory && entry.size > 0 {
            out.size_text = format_bytes_for_ui(entry.size);
        }
        out.full_path = entry.path.clone();
        let state = self
            .states
            .get(actual_index)
            .copied()
            .unwrap_or(ItemState::Pending);
        out.status = item_state_text(state).to_owned();
        if state == ItemState::Copying || state == ItemState::Paused {
            if let Some(counters) = self.counters.get(actual_index) {
                let total = counters.total();
                let finished = counters.done + counters.skipped;
                out.progress = if total > 0 {
                    finished as f32 / total as f32
                } else {
                    0.0
                };
            } else {
                out.progress = 0.0;
            }
        }
    }
}

fn format_remaining_seconds(seconds: f64) -> String {
    if !(0.0..=359999.0).contains(&seconds) {
        return String::new();
    }
    let total = seconds.round() as u64;
    if total >= 60 {
        let mins = (total + 59) / 60;
        let tmpl = crate::ui::i18n::t("ui.remaining_min");
        if tmpl.contains("{}") {
            tmpl.replace("{}", &mins.to_string())
        } else {
            format!("{mins} min remaining")
        }
    } else {
        let secs = total.max(1);
        let tmpl = crate::ui::i18n::t("ui.remaining_sec");
        if tmpl.contains("{}") {
            tmpl.replace("{}", &secs.to_string())
        } else {
            format!("{secs} s remaining")
        }
    }
}

fn split_bytes(bytes: u64) -> (f64, &'static str) {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;
    if bytes < KB {
        (bytes as f64, "B")
    } else if bytes < MB {
        (bytes as f64 / KB as f64, "KB")
    } else if bytes < GB {
        (bytes as f64 / MB as f64, "MB")
    } else {
        (bytes as f64 / GB as f64, "GB")
    }
}

fn item_state_text(state: ItemState) -> &'static str {
    match state {
        ItemState::Pending => crate::ui::i18n::t("ui.item_state.pending"),
        ItemState::Queued => crate::ui::i18n::t("ui.item_state.queued"),
        ItemState::Copying => crate::ui::i18n::t("ui.item_state.copying"),
        ItemState::Paused => crate::ui::i18n::t("ui.item_state.paused"),
        ItemState::Done => crate::ui::i18n::t("ui.item_state.done"),
        ItemState::Failed => crate::ui::i18n::t("ui.item_state.failed"),
        ItemState::Skipped => crate::ui::i18n::t("ui.item_state.skipped"),
        ItemState::Cancelled => crate::ui::i18n::t("ui.item_state.cancelled"),
    }
}
