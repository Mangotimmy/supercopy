//! Pure command-palette and target-file search logic for the shell's top search bar.

use crate::ui::i18n::{t, tf};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchHitKind {
    Function,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchAction {
    NavigateTab(u8),
    OpenSettingsPage { page: i32, control_id: i32 },
    MenuCommand(u32),
    SelectFile { in_composer: bool, index: usize },
    SelectBrowserEntry { pane: usize, index: usize, is_dir: bool },
}

#[derive(Debug, Clone)]
pub struct SearchCommand {
    pub label: String,
    pub keywords: String,
    pub detail: String,
    pub action: SearchAction,
}

#[derive(Debug, Clone)]
pub struct SearchFileItem {
    pub name: String,
    pub path: String,
    pub in_composer: bool,
    pub index: usize,
    /// When `Some((pane, is_dir))`, this item came from the active drive/mount browser pane.
    pub browser_entry: Option<(usize, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub kind: SearchHitKind,
    pub label: String,
    pub detail: String,
    pub action: SearchAction,
}

fn match_score(query: &str, primary: &str, secondary: &str) -> Option<u8> {
    if query.is_empty() {
        return None;
    }
    let p = primary.to_lowercase();
    if p.starts_with(query) {
        return Some(0);
    }
    if p.contains(query) {
        return Some(1);
    }
    let s = secondary.to_lowercase();
    if s.starts_with(query) {
        return Some(2);
    }
    if s.contains(query) {
        return Some(3);
    }
    None
}

/// Searches commands (app functions / settings) and target files, returning up to `limit` hits.
/// Functions are ranked first (prefix match before substring), followed by matching files.
pub fn search(
    query: &str,
    files: &[SearchFileItem],
    commands: &[SearchCommand],
    limit: usize,
) -> Vec<SearchHit> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut fn_matches: Vec<(u8, usize, &SearchCommand)> = commands
        .iter()
        .enumerate()
        .filter_map(|(idx, cmd)| {
            let score = match_score(&q, &cmd.label, &cmd.keywords)?;
            Some((score, idx, cmd))
        })
        .collect();
    fn_matches.sort_by_key(|(score, idx, _)| (*score, *idx));

    let mut file_matches: Vec<(u8, usize, &SearchFileItem)> = files
        .iter()
        .enumerate()
        .filter_map(|(idx, file)| {
            let score = match_score(&q, &file.name, &file.path)?;
            Some((score, idx, file))
        })
        .collect();
    file_matches.sort_by_key(|(score, idx, _)| (*score, *idx));

    let fn_cap = if file_matches.is_empty() {
        limit
    } else {
        (limit / 2).max(1)
    };
    let mut out = Vec::with_capacity(limit);
    let mut seen_labels: HashSet<String> = HashSet::new();

    for (_, _, cmd) in fn_matches.into_iter().take(fn_cap) {
        let key = format!("fn:{}", cmd.label);
        if seen_labels.insert(key) {
            out.push(SearchHit {
                kind: SearchHitKind::Function,
                label: cmd.label.clone(),
                detail: cmd.detail.clone(),
                action: cmd.action.clone(),
            });
        }
    }

    for (_, _, file) in file_matches {
        if out.len() >= limit {
            break;
        }
        let key = format!("file:{}", file.path);
        if seen_labels.insert(key) {
            let action = if let Some((pane, is_dir)) = file.browser_entry {
                SearchAction::SelectBrowserEntry {
                    pane,
                    index: file.index,
                    is_dir,
                }
            } else {
                SearchAction::SelectFile {
                    in_composer: file.in_composer,
                    index: file.index,
                }
            };
            out.push(SearchHit {
                kind: SearchHitKind::File,
                label: file.name.clone(),
                detail: file.path.clone(),
                action,
            });
        }
    }

    // If files didn't fill the remaining slots, top up with extra function hits.
    if out.len() < limit {
        for cmd in commands {
            if out.len() >= limit {
                break;
            }
            if match_score(&q, &cmd.label, &cmd.keywords).is_some() {
                let key = format!("fn:{}", cmd.label);
                if seen_labels.insert(key) {
                    out.push(SearchHit {
                        kind: SearchHitKind::Function,
                        label: cmd.label.clone(),
                        detail: cmd.detail.clone(),
                        action: cmd.action.clone(),
                    });
                }
            }
        }
    }

    out
}

/// Builds the command registry for the shell's search palette.
fn strip_mnemonic(s: &str) -> String {
    s.replace('&', "")
}

pub fn default_commands() -> Vec<SearchCommand> {
    let settings_label = tf("fluent.nav.settings").to_string();
    let option_detail = strip_mnemonic(t("menu.option"));
    let help_detail = strip_mnemonic(t("menu.help"));
    vec![
        SearchCommand {
            label: tf("fluent.nav.transfers").to_string(),
            keywords: "transfers queue dashboard 傳輸 佇列 傳送".to_string(),
            detail: tf("fluent.workspace").to_string(),
            action: SearchAction::NavigateTab(0),
        },
        SearchCommand {
            label: tf("fluent.nav.history").to_string(),
            keywords: "history log recent 歷史 記錄".to_string(),
            detail: tf("fluent.workspace").to_string(),
            action: SearchAction::NavigateTab(1),
        },
        SearchCommand {
            label: settings_label.clone(),
            keywords: "settings preferences options 設定 偏好".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 0,
                control_id: 0,
            },
        },
        SearchCommand {
            label: t("ftp.title").to_string(),
            keywords: "ftp ftps sftp webdav nfs remote site manager 遠端 站點 掛載 mount".to_string(),
            detail: option_detail.clone(),
            action: SearchAction::MenuCommand(40006), // MENU_FILE_ADD_FTP
        },
        SearchCommand {
            label: t("job.title").to_string(),
            keywords: "job manager schedule 任務 排程".to_string(),
            detail: strip_mnemonic(t("menu.jobmng")),
            action: SearchAction::MenuCommand(40301), // MENU_JOBMNG_MANAGE
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.tools.filter")),
            keywords: "filter include exclude wildcard 篩選 過濾".to_string(),
            detail: option_detail.clone(),
            action: SearchAction::MenuCommand(40107), // MENU_TOOLS_FILTER
        },
        SearchCommand {
            label: t("font.title").to_string(),
            keywords: "font size text 字型 字體".to_string(),
            detail: option_detail.clone(),
            action: SearchAction::MenuCommand(40113), // MENU_TOOLS_FONT
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.option.theme.dark")),
            keywords: "theme dark mode 深色 主題".to_string(),
            detail: option_detail.clone(),
            action: SearchAction::MenuCommand(40112), // MENU_THEME_DARK
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.option.theme.light")),
            keywords: "theme light mode 淺色 主題".to_string(),
            detail: option_detail.clone(),
            action: SearchAction::MenuCommand(40111), // MENU_THEME_LIGHT
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.tools.always_on_top")),
            keywords: "always on top pin 置頂".to_string(),
            detail: option_detail.clone(),
            action: SearchAction::MenuCommand(40105), // MENU_TOOLS_ALWAYS_ON_TOP
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.tools.elevate")),
            keywords: "admin elevate administrator 管理員".to_string(),
            detail: option_detail,
            action: SearchAction::MenuCommand(40104), // MENU_TOOLS_ELEVATE
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.help.updates")),
            keywords: "update check version 更新".to_string(),
            detail: help_detail.clone(),
            action: SearchAction::MenuCommand(40201), // MENU_HELP_CHECK_UPDATES
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.help.about")),
            keywords: "about version 關於 版本".to_string(),
            detail: help_detail.clone(),
            action: SearchAction::MenuCommand(40202), // MENU_HELP_ABOUT
        },
        SearchCommand {
            label: strip_mnemonic(t("menu.help.activation")),
            keywords: "license pro activate 授權".to_string(),
            detail: help_detail,
            action: SearchAction::MenuCommand(40203), // MENU_HELP_LICENSE
        },
        // Settings pages (0..=6) matching settings_dialog::PAGE_*
        SearchCommand {
            label: format!("{} · {}", settings_label, t("settings.tab.general")),
            keywords: "settings general language workers buffer 語言 一般 背景工作 緩衝".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 0,
                control_id: 1000, // ID_LANGUAGE
            },
        },
        SearchCommand {
            label: format!("{} · {}", settings_label, t("settings.tab.transfer")),
            keywords: "settings transfer verify hash retry timeout 傳輸 驗證 雜湊 重試".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 1,
                control_id: 1005, // ID_VERIFY
            },
        },
        SearchCommand {
            label: t("settings.transfer.verify").to_string(),
            keywords: "verify checksum hash 驗證 雜湊".to_string(),
            detail: format!("{} · {}", settings_label, t("settings.tab.transfer")),
            action: SearchAction::OpenSettingsPage {
                page: 1,
                control_id: 1005, // ID_VERIFY
            },
        },
        SearchCommand {
            label: format!("{} · {}", settings_label, t("settings.tab.filters")),
            keywords: "settings filter include exclude size date 篩選 過濾".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 2,
                control_id: 1034, // ID_FILTER_INCLUDE
            },
        },
        SearchCommand {
            label: t("settings.filter.include_files").to_string(),
            keywords: "filter include files wildcard 篩選 包含".to_string(),
            detail: format!("{} · {}", settings_label, t("settings.tab.filters")),
            action: SearchAction::OpenSettingsPage {
                page: 2,
                control_id: 1034, // ID_FILTER_INCLUDE
            },
        },
        SearchCommand {
            label: format!("{} · {}", settings_label, t("settings.tab.filesystem")),
            keywords: "settings filesystem timestamps attributes acl owner symlink sparse 檔案系統 時間戳 權限 符號連結".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 3,
                control_id: 1006, // ID_TIMESTAMPS
            },
        },
        SearchCommand {
            label: t("settings.transfer.timestamps").to_string(),
            keywords: "timestamps time date 時間戳".to_string(),
            detail: format!("{} · {}", settings_label, t("settings.tab.filesystem")),
            action: SearchAction::OpenSettingsPage {
                page: 3,
                control_id: 1006, // ID_TIMESTAMPS
            },
        },
        SearchCommand {
            label: t("settings.advanced.acl").to_string(),
            keywords: "acl permissions security 權限".to_string(),
            detail: format!("{} · {}", settings_label, t("settings.tab.filesystem")),
            action: SearchAction::OpenSettingsPage {
                page: 3,
                control_id: 1008, // ID_ACL
            },
        },
        SearchCommand {
            label: format!("{} · {}", settings_label, t("settings.tab.behavior")),
            keywords: "settings behavior tray minimize close notifications automation 行為 系統匣 最小化 通知".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 4,
                control_id: 1010, // ID_MINIMIZE
            },
        },
        SearchCommand {
            label: t("settings.behavior.minimize").to_string(),
            keywords: "tray minimize notification 系統匣 最小化".to_string(),
            detail: format!("{} · {}", settings_label, t("settings.tab.behavior")),
            action: SearchAction::OpenSettingsPage {
                page: 4,
                control_id: 1010, // ID_MINIMIZE
            },
        },
        SearchCommand {
            label: format!("{} · {}", settings_label, t("settings.tab.integration")),
            keywords: "settings integration shell context menu explorer 整合 右鍵 選單".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 5,
                control_id: 1019, // ID_INSTALL_SHELL
            },
        },
        SearchCommand {
            label: format!("{} · {}", settings_label, t("settings.tab.advanced")),
            keywords: "settings advanced log update always on top hdd defender 進階 日誌 更新 置頂".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::OpenSettingsPage {
                page: 6,
                control_id: 1013, // ID_LOG_PATH
            },
        },
        SearchCommand {
            label: t("diag.title").to_string(),
            keywords: "diagnostics troubleshooter crash hang fix log 診斷 疑難排解 當機 修復".to_string(),
            detail: t("menu.tools").replace('&', ""),
            action: SearchAction::MenuCommand(40195),
        },
        SearchCommand {
            label: t("mini.toggle_tooltip").to_string(),
            keywords: "mini mode compact pip floating always on top 迷你 精簡 懸浮".to_string(),
            detail: t("menu.view").replace('&', ""),
            action: SearchAction::MenuCommand(40196),
        },
        SearchCommand {
            label: t("theme.popover_title").to_string(),
            keywords: "theme holiday christmas cny easter sakura halloween mid autumn hat 主題 節日 聖誕 春節 帽子".to_string(),
            detail: settings_label.clone(),
            action: SearchAction::MenuCommand(40197),
        },
        SearchCommand {
            label: t("shortcuts.title").to_string(),
            keywords: "keyboard shortcuts hotkeys help 快捷鍵 說明".to_string(),
            detail: t("menu.help").replace('&', ""),
            action: SearchAction::MenuCommand(40207),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_commands() -> Vec<SearchCommand> {
        vec![
            SearchCommand {
                label: "Remote Site Manager (FTP/SFTP)".to_string(),
                keywords: "ftp sftp webdav".to_string(),
                detail: "Tools".to_string(),
                action: SearchAction::MenuCommand(40006),
            },
            SearchCommand {
                label: "保留時間戳記".to_string(),
                keywords: "timestamps 時間戳".to_string(),
                detail: "Settings".to_string(),
                action: SearchAction::OpenSettingsPage {
                    page: 1,
                    control_id: 1006,
                },
            },
            SearchCommand {
                label: "FTP Quick Connect".to_string(),
                keywords: "ftp".to_string(),
                detail: "Tools".to_string(),
                action: SearchAction::MenuCommand(40006),
            },
        ]
    }

    #[test]
    fn empty_query_returns_no_hits() {
        let cmds = sample_commands();
        assert!(search("", &[], &cmds, 8).is_empty());
        assert!(search("   ", &[], &cmds, 8).is_empty());
    }

    #[test]
    fn prefix_match_ranks_before_substring_and_respects_limit() {
        let cmds = sample_commands();
        let files = vec![
            SearchFileItem {
                name: "ftp_backup.zip".to_string(),
                path: "C:\\Data\\ftp_backup.zip".to_string(),
                in_composer: true,
                index: 0,
                browser_entry: None,
            },
            SearchFileItem {
                name: "notes.txt".to_string(),
                path: "C:\\Data\\notes.txt".to_string(),
                in_composer: true,
                index: 1,
                browser_entry: None,
            },
        ];
        let hits = search("ftp", &files, &cmds, 8);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].kind, SearchHitKind::Function);
        assert_eq!(hits[0].label, "FTP Quick Connect");
        assert_eq!(hits[2].kind, SearchHitKind::File);
        assert_eq!(hits[2].label, "ftp_backup.zip");

        let capped = search("ftp", &files, &cmds, 2);
        assert_eq!(capped.len(), 2);
    }

    #[test]
    fn chinese_keywords_match_settings() {
        let cmds = sample_commands();
        let hits = search("時間戳", &[], &cmds, 8);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].action,
            SearchAction::OpenSettingsPage {
                page: 1,
                control_id: 1006
            }
        );
    }

    #[test]
    fn default_commands_have_non_empty_labels_and_valid_settings_pages() {
        let cmds = default_commands();
        assert!(!cmds.is_empty());
        let has_accelerator = |s: &str| {
            s.as_bytes()
                .windows(2)
                .any(|w| w[0] == b'&' && w[1].is_ascii_alphanumeric())
        };
        for cmd in cmds {
            assert!(!cmd.label.trim().is_empty());
            assert!(!cmd.detail.trim().is_empty());
            assert!(!has_accelerator(&cmd.label));
            assert!(!has_accelerator(&cmd.detail));
            if let SearchAction::OpenSettingsPage { page, .. } = cmd.action {
                assert!((0..=6).contains(&page));
            }
        }
    }
}
