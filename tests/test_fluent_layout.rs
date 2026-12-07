//! Geometry guards for the Fluent shell.
//!
//! These assertions exist because the first Fluent pass painted the sparkline across the "Queue"
//! header and the footer across the last queue row at the default window size. Every check below
//! is a rectangle relationship that the screenshot showed broken once.

use supercopy::ui::layout::Layout;
use supercopy::ui::theme;

/// Window sizes worth guarding: the 800x540 minimum, the persisted 880x620 default and the
/// 1240x860 of the Figma frame.
const SIZES: [(f32, f32); 3] = [(800.0, 540.0), (880.0, 620.0), (1240.0, 860.0)];

#[test]
fn the_footer_never_covers_the_queue() {
    for (width, height) in SIZES {
        let layout = Layout::compute(width, height, 96);
        assert!(
            layout.footer_status.bottom <= height + 0.01,
            "footer escapes the client at {width}x{height}"
        );
        if !theme::is_empty(layout.queue_card) {
            assert!(
                layout.queue_card.bottom <= layout.footer_status.top + 0.01,
                "queue card overlaps the footer at {width}x{height}"
            );
        }
        assert!(
            layout.active_card.bottom <= layout.queue_header.top + 0.01,
            "active card overlaps the queue header at {width}x{height}"
        );
    }
}

#[test]
fn the_sparkline_stays_inside_the_active_card() {
    for (width, height) in SIZES {
        let layout = Layout::compute(width, height, 96);
        if theme::is_empty(layout.active_card_chart) {
            continue;
        }
        assert!(
            layout.active_card_chart.top >= layout.active_card.top,
            "chart starts above the card at {width}x{height}"
        );
        assert!(
            layout.active_card_chart.bottom <= layout.active_card_stats_col1.top + 0.01,
            "chart runs into the statistics row at {width}x{height}"
        );
        assert!(
            layout.active_card_chart.bottom <= layout.queue_header.top + 0.01,
            "chart runs into the queue header at {width}x{height}"
        );
    }
}

#[test]
fn the_queue_keeps_only_whole_rows_that_fit() {
    for (width, height) in SIZES {
        let layout = Layout::compute(width, height, 96);
        assert!(
            (0..=3).contains(&layout.queue_rows_visible),
            "unexpected row count {} at {width}x{height}",
            layout.queue_rows_visible
        );
        if layout.queue_rows_visible == 0 {
            assert!(theme::is_empty(layout.queue_card));
        } else {
            let expected = layout.queue_card.top
                + layout.queue_rows_visible as f32 * theme::K_FLUENT_QUEUE_ROW_HEIGHT;
            assert!(
                (layout.queue_card.bottom - expected).abs() < 0.01,
                "queue card height does not match the visible rows at {width}x{height}"
            );
        }
    }
}

#[test]
fn caption_buttons_and_search_never_collide() {
    for (width, height) in SIZES {
        let layout = Layout::compute(width, height, 96);
        assert!(
            (layout.caption_close.right - width).abs() < 0.01,
            "close button is not flush with the right edge at {width}x{height}"
        );
        assert!(
            layout.caption_close.bottom <= theme::K_FLUENT_TITLE_BAR_HEIGHT + 0.01,
            "caption escapes the title bar at {width}x{height}"
        );
        assert!(layout.caption_minimize.left < layout.caption_maximize.left);
        assert!(layout.caption_maximize.right <= layout.caption_close.left);
        assert!(
            layout.search_box.right <= layout.caption_minimize.left,
            "search box collides with the caption cluster at {width}x{height}"
        );
        assert!(
            layout.search_box.left >= layout.sidebar.right,
            "search box overlaps the sidebar at {width}x{height}"
        );
    }
}

#[test]
fn the_composer_sheet_stays_between_the_title_bar_and_the_footer() {
    for (width, height) in SIZES {
        let layout = Layout::compute(width, height, 96);
        assert!(
            layout.composer_sheet.top >= theme::K_FLUENT_TITLE_BAR_HEIGHT,
            "composer sheet starts under the caption at {width}x{height}"
        );
        assert!(
            layout.composer_sheet.bottom <= layout.footer_status.top + 0.01,
            "composer sheet runs into the footer at {width}x{height}"
        );
        assert!(
            layout.composer_sheet.left >= layout.sidebar.right,
            "composer sheet covers the sidebar at {width}x{height}"
        );
        assert!(
            layout.composer_close.right <= layout.composer_sheet.right,
            "composer close button escapes its sheet at {width}x{height}"
        );
    }
}

#[test]
fn the_startup_layer_is_centred_and_inside_the_client() {
    for (width, height) in SIZES {
        let layout = Layout::compute(width, height, 96);
        let centre = (layout.startup_title.left + layout.startup_title.right) * 0.5;
        assert!(
            (centre - width * 0.5).abs() < 0.01,
            "startup wordmark is not centred at {width}x{height}"
        );
        for rect in [
            layout.startup_title,
            layout.startup_subtitle,
            layout.startup_spinner,
            layout.startup_status,
        ] {
            assert!(rect.left >= 0.0 && rect.right <= width + 0.01);
            assert!(rect.top >= 0.0 && rect.bottom <= height + 0.01);
        }
    }
}

/// The hamburger is a pane toggle: with the sidebar collapsed every sidebar rectangle is empty and
/// the content column starts at the window's padding edge. The title bar keeps its controls.
#[test]
fn a_collapsed_sidebar_does_not_leave_a_pane_behind() {
    for (width, height) in SIZES {
        let layout = Layout::compute_with_sidebar(width, height, 96, false);
        assert!(!layout.sidebar_visible);
        assert!(theme::is_empty(layout.sidebar));
        assert!(theme::is_empty(layout.sidebar_settings));
        assert!((layout.content_area.left - 24.0).abs() < 0.01);
        assert!(layout.search_box.left >= 24.0);
        assert!(
            layout.composer_sheet.left >= 12.0,
            "composer sheet starts left of the window padding at {width}x{height}"
        );
        assert!(!theme::is_empty(layout.sidebar_hamburger));
        assert!(!theme::is_empty(layout.app_menu_button));
    }
}

/// The `⋯` button sits between the centred search field and the caption cluster, in both sidebar
/// states, and never leaves the title bar.
#[test]
fn the_overflow_button_stays_between_the_search_box_and_the_caption_cluster() {
    for (width, height) in SIZES {
        for sidebar_visible in [true, false] {
            let layout = Layout::compute_with_sidebar(width, height, 96, sidebar_visible);
            assert!(
                layout.search_box.right <= layout.app_menu_button.left + 0.01,
                "search box runs under the overflow button at {width}x{height}"
            );
            assert!(
                layout.app_menu_button.right <= layout.caption_minimize.left + 0.01,
                "overflow button overlaps the caption cluster at {width}x{height}"
            );
            assert!(
                layout.app_menu_button.top >= 0.0
                    && layout.app_menu_button.bottom <= theme::K_FLUENT_TITLE_BAR_HEIGHT + 0.01,
                "overflow button escapes the title bar at {width}x{height}"
            );
        }
    }
}

#[test]
fn search_panel_and_rows_fit_inside_client() {
    for (width, height) in SIZES {
        for sidebar_visible in [true, false] {
            let layout = Layout::compute_with_sidebar(width, height, 96, sidebar_visible);
            assert!(
                !theme::is_empty(layout.search_panel),
                "search panel empty at {width}x{height} sidebar={sidebar_visible}"
            );
            assert!(
                layout.search_panel.left >= 0.0 && layout.search_panel.right <= width + 0.01,
                "search panel escapes horizontal bounds at {width}x{height}"
            );
            assert!(
                layout.search_panel.top >= layout.search_box.bottom - 0.01
                    && layout.search_panel.bottom <= height + 0.01,
                "search panel escapes vertical bounds at {width}x{height}"
            );
            let mut prev_bottom = layout.search_panel.top;
            for (idx, row) in layout.search_rows.iter().enumerate() {
                assert!(!theme::is_empty(*row), "search row {idx} empty at {width}x{height}");
                assert!(
                    row.left >= layout.search_panel.left - 0.01
                        && row.right <= layout.search_panel.right + 0.01,
                    "search row {idx} escapes panel horizontally at {width}x{height}"
                );
                assert!(
                    row.top >= prev_bottom - 0.01 && row.bottom <= layout.search_panel.bottom + 0.01,
                    "search row {idx} escapes panel vertically or overlaps previous row at {width}x{height}"
                );
                prev_bottom = row.bottom;
            }
        }
    }
}

#[test]
fn browser_page_geometry_never_overlaps_footer() {
    for (width, height) in SIZES {
        for sidebar_visible in [true, false] {
            let layout = Layout::compute_with_sidebar(width, height, 96, sidebar_visible);
            assert!(
                layout.browser_visible_rows > 0
                    && layout.browser_visible_rows <= layout.browser_rows.len(),
                "unexpected browser_visible_rows {} at {width}x{height}",
                layout.browser_visible_rows
            );
            for rect in [
                layout.browser_crumbs,
                layout.browser_up,
                layout.browser_refresh,
                layout.browser_add_transfer,
                layout.browser_set_dest,
                layout.browser_header,
                layout.browser_status,
            ] {
                assert!(!theme::is_empty(rect), "browser chrome rect empty at {width}x{height}");
                assert!(
                    rect.left >= layout.content_area.left - 0.01
                        && rect.right <= width - 24.0 + 0.01,
                    "browser rect escapes content column at {width}x{height}"
                );
                assert!(
                    rect.top >= theme::K_FLUENT_TITLE_BAR_HEIGHT - 0.01
                        && rect.bottom <= layout.footer_status.top + 0.01,
                    "browser rect collides with title bar or footer at {width}x{height}"
                );
            }
            assert!(layout.browser_up.right <= layout.browser_refresh.left + 0.01);
            assert!(layout.browser_refresh.right <= layout.browser_add_transfer.left + 0.01);
            assert!(layout.browser_add_transfer.right <= layout.browser_set_dest.left + 0.01);

            let mut prev_bottom = layout.browser_header.bottom;
            for idx in 0..layout.browser_visible_rows {
                let row = layout.browser_rows[idx];
                assert!(!theme::is_empty(row), "browser row {idx} empty at {width}x{height}");
                assert!(
                    row.left >= layout.content_area.left - 0.01
                        && row.right <= layout.content_area.right + 0.01,
                    "browser row {idx} escapes horizontally at {width}x{height}"
                );
                assert!(
                    row.top >= prev_bottom - 0.01 && row.bottom <= layout.browser_status.top + 0.01,
                    "browser row {idx} overlaps header/prev/status at {width}x{height}"
                );
                prev_bottom = row.bottom;
            }
        }
    }
}

#[test]
fn sidebar_mounts_stay_inside_sidebar() {
    for (width, height) in SIZES {
        let layout = Layout::compute_with_sidebar(width, height, 96, true);
        assert!(layout.sidebar_visible);
        assert!(!theme::is_empty(layout.sidebar_mounts_label));
        assert!(!theme::is_empty(layout.sidebar_add_mount));
        assert!(!theme::is_empty(layout.sidebar_manage_sites));
        assert!(
            layout.sidebar_add_mount.right <= layout.sidebar_manage_sites.left + 0.01,
            "mount action pills overlap at {width}x{height}"
        );
        for rect in [
            layout.sidebar_mounts_label,
            layout.sidebar_add_mount,
            layout.sidebar_manage_sites,
            layout.sidebar_devices_region,
        ] {
            assert!(
                rect.left >= layout.sidebar.left - 0.01
                    && rect.right <= layout.sidebar.right + 0.01,
                "sidebar mount control escapes sidebar horizontally at {width}x{height}"
            );
            assert!(
                rect.top >= layout.sidebar.top - 0.01
                    && rect.bottom <= layout.sidebar_settings.top + 0.01,
                "sidebar mount control overlaps settings or escapes top at {width}x{height}"
            );
        }
        let non_empty_rows = layout
            .sidebar_mount_rows
            .iter()
            .filter(|r| !theme::is_empty(**r))
            .count();
        assert!(
            non_empty_rows >= 1,
            "no sidebar mount rows fit at {width}x{height}"
        );
        for (idx, row) in layout.sidebar_mount_rows.iter().enumerate() {
            if theme::is_empty(*row) {
                continue;
            }
            assert!(
                row.left >= layout.sidebar_devices_region.left - 0.01
                    && row.right <= layout.sidebar_devices_region.right + 0.01,
                "mount row {idx} escapes region horizontally at {width}x{height}"
            );
            assert!(
                row.top >= layout.sidebar_devices_region.top - 0.01
                    && row.bottom <= layout.sidebar_devices_region.bottom + 0.01,
                "mount row {idx} escapes region vertically at {width}x{height}"
            );
            assert!(
                row.bottom <= layout.sidebar_settings.top + 0.01,
                "mount row {idx} overlaps settings button at {width}x{height}"
            );
        }
    }
}

#[test]
fn lan_page_zero_clipping_flex_wrap_tabs_and_consistent_dropdown_heights() {
    use supercopy::ui::i18n::{current_language, set_current_language, t, tf, Language};
    use supercopy::ui::layout::measure_text_width_at_px;

    let saved = current_language();
    for lang in [Language::TraditionalChineseTw, Language::English] {
        set_current_language(lang);
        for (width, height) in [(880.0, 620.0), (1024.0, 700.0), (1440.0, 900.0)] {
            let layout = Layout::compute_with_sidebar(width, height, 96, true);
            let card = layout.lan_send_card;
            assert!(!theme::is_empty(card), "lan_send_card empty at {width}x{height}");

            // Segmented tabs stay inside the card and do not overlap each other.
            assert!(layout.lan_tab_send.left >= card.left);
            assert!(layout.lan_tab_receive.right <= card.right + 0.01);
            assert!(layout.lan_tab_send.right <= layout.lan_tab_receive.left + 0.01);

            // Every button keeps its full natural 13px + 14px-padding width (Zero Clipping).
            let send_inner_w = (card.right - card.left - 32.0).max(180.0);
            let checks = [
                ("add_files", layout.lan_btn_add_files, tf("fluent.empty.add_files"), 92.0),
                ("add_folder", layout.lan_btn_add_folder, tf("fluent.empty.add_folder"), 104.0),
                ("clear", layout.lan_btn_clear_files, t("ui.clear"), 56.0),
                ("send", layout.lan_btn_send, t("lan.send_btn"), 104.0),
                ("share", layout.lan_btn_share_code, t("lan.generate_share_code"), 132.0),
            ];
            for (name, rc, label, min_w) in checks {
                let expected_w = measure_text_width_at_px(label, 13.0, 14.0, min_w).min(send_inner_w);
                assert!(
                    theme::width(rc) + 0.5 >= expected_w,
                    "LAN button '{name}' clipped ({} < {expected_w}) at {width}x{height} ({lang:?})",
                    theme::width(rc)
                );
                assert!(
                    rc.left >= card.left + 15.0 && rc.right <= card.right - 15.0,
                    "LAN button '{name}' escapes card horizontally at {width}x{height}"
                );
            }

            // Dropzone sits strictly between top toolbar and primary action bar.
            assert!(layout.lan_drop_area.top >= layout.lan_btn_clear_files.bottom + 8.0);
            assert!(layout.lan_drop_area.bottom <= layout.lan_btn_send.top - 8.0);

            // Bottom path container never collides with Open Folder / Browse.
            assert!(layout.lan_dest_path_rect.right <= layout.lan_btn_open_dest.left + 0.01);
            assert!(layout.lan_btn_open_dest.right <= layout.lan_btn_pick_dest.left + 0.01);

            // Consistent 34px height across top mode dropdown and bottom speed limit dropdown.
            assert!(
                (theme::height(layout.lan_btn_mode_toggle) - 34.0).abs() <= 0.5,
                "mode dropdown height = {}",
                theme::height(layout.lan_btn_mode_toggle)
            );
            assert!(
                (theme::height(layout.footer_speed_pill) - 34.0).abs() <= 0.5,
                "speed dropdown height = {}",
                theme::height(layout.footer_speed_pill)
            );
        }
    }
    set_current_language(saved);
}
