//! Integration test: every translation key used by the UI exists in all six language tables.
//!
//! The bug this prevents: a developer writes `t("settings.filter.from_date")` but forgets the
//! catalog entry, so [`supercopy::ui::i18n::t`] falls through to `_ => key` and the raw key is
//! rendered in the dialog ("settings.filter.from_date" shown to the user).

use std::collections::BTreeSet;
use std::path::Path;

/// Extracts every `t("...")` literal from the source tree.
fn collect_keys(root: &Path) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            // Skip test modules: they legitimately reference synthetic keys.
            let rel = path.to_string_lossy().replace('\\', "/");
            if rel.contains("/tests/") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for key in extract_keys_from_source(&text) {
                keys.insert(key);
            }
        }
    }
    keys
}

/// Finds `t("key")`, `i18n::t("key")` and `crate::ui::i18n::t("key")` occurrences.
fn extract_keys_from_source(src: &str) -> Vec<String> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        // Look for `t("`.
        if bytes[i] == b't' && bytes[i + 1] == b'(' && bytes[i + 2] == b'"' {
            // Reject identifiers ending in other letters (e.g. `ft("`, `assert("`).
            let is_start_of_ident = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if !is_start_of_ident {
                i += 1;
                continue;
            }
            let mut j = i + 3;
            let mut key = String::new();
            while j < bytes.len() && bytes[j] != b'"' {
                key.push(bytes[j] as char);
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' && j + 1 < bytes.len() && bytes[j + 1] == b')' {
                // Only accept key-shaped literals (dotted lowercase identifiers with underscores).
                let key_shaped = !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.');
                if key_shaped {
                    out.push(key);
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

/// The language tables, in source order, with the function that defines each one.
const TABLES: [&str; 6] = [
    "fn translate_en(",
    "fn translate_zh_tw(",
    "fn translate_zh_hk(",
    "fn translate_zh_cn(",
    "fn translate_ja(",
    "fn translate_de(",
];

/// Splits the i18n module into its six per-language sections.
fn split_tables(i18n_source: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    for marker in TABLES {
        if let Some(pos) = i18n_source.find(marker) {
            starts.push(pos);
        }
    }
    starts.sort_unstable();
    let mut sections = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(i18n_source.len());
        sections.push(&i18n_source[*start..end]);
    }
    sections
}

/// Counts how many of the six language tables define `key`.
///
/// The tables are intentionally partial: `translate_zh_hk` falls back to Traditional Chinese, and
/// `translate_zh_cn` / `translate_ja` / `translate_de` fall back to English. Only the **English**
/// table must be complete — that is what the fallbacks land on.
fn tables_defining(i18n_source: &str, key: &str) -> usize {
    let needle = format!("\"{key}\" =>");
    split_tables(i18n_source)
        .iter()
        .filter(|section| section.contains(&needle))
        .count()
}

/// True when the key is defined in the English table (the base every other table falls back to).
fn defined_in_english(i18n_source: &str, key: &str) -> bool {
    let needle = format!("\"{key}\" =>");
    let sections = split_tables(i18n_source);
    sections
        .first()
        .map(|english| english.contains(&needle))
        .unwrap_or(false)
}

#[test]
fn every_translation_key_exists_in_the_base_language_table() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_path = root.join("src").join("ui").join("i18n.rs");
    let i18n_source =
        std::fs::read_to_string(&i18n_path).expect("the i18n module must be readable");

    let keys = collect_keys(&root.join("src"));
    assert!(
        keys.len() > 200,
        "expected the source to use many translation keys, found {}",
        keys.len()
    );

    // A key absent from the English table renders verbatim in the UI for every language that falls
    // back to English — that is the defect class this test exists to catch.
    let missing: Vec<&String> = keys
        .iter()
        .filter(|key| !defined_in_english(&i18n_source, key))
        .collect();
    assert!(
        missing.is_empty(),
        "translation keys used in the UI but missing from the catalog \
         (they render as raw keys): {missing:#?}"
    );
}

#[test]
fn the_reported_filter_date_labels_are_translated() {
    // Regression guard for the screenshot that showed the raw keys
    // "settings.filter.from_date" / "settings.filter.to_date" in the Filters page.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_source =
        std::fs::read_to_string(root.join("src").join("ui").join("i18n.rs")).expect("readable");

    // These shipped broken once, so they are held to the stricter bar: present in every table.
    for key in ["settings.filter.from_date", "settings.filter.to_date", "ui.app_name"] {
        assert_eq!(
            tables_defining(&i18n_source, key),
            6,
            "'{key}' must be defined in all six language tables"
        );
    }
}

#[test]
fn language_coverage_is_reported_and_never_silently_zero() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_source =
        std::fs::read_to_string(root.join("src").join("ui").join("i18n.rs")).expect("readable");
    let keys = collect_keys(&root.join("src"));
    let sections = split_tables(&i18n_source);
    assert_eq!(sections.len(), 6, "expected six language tables");

    for (marker, section) in TABLES.iter().zip(sections.iter()) {
        let covered = keys
            .iter()
            .filter(|key| section.contains(&format!("\"{key}\" =>")))
            .count();
        println!(
            "{marker:<22} {covered:>4}/{} keys translated ({:.0}%)",
            keys.len(),
            covered as f64 / keys.len() as f64 * 100.0
        );
        // Every table must translate a meaningful share; a table reduced to a stub by a bad merge
        // would fail here.
        assert!(
            covered >= keys.len() / 2,
            "{marker} translates only {covered}/{} keys — the table looks truncated",
            keys.len()
        );
    }
}

/// Every "this build does not apply it" reason must be translated in all six languages; falling
/// back to English is the policy for ordinary keys, but an honesty notice is exactly the text a
/// user must be able to read in their own language.
#[test]
fn inert_reasons_are_translated_in_all_six_languages() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_source =
        std::fs::read_to_string(root.join("src").join("ui").join("i18n.rs")).expect("readable");

    for key in [
        "settings.inert.network_timeout",
        "settings.inert.balloon_notify",
        "settings.inert.delete_dirs_filter",
        "settings.inert.hook_default_dd",
        "settings.inert.not_applied",
    ] {
        assert_eq!(
            tables_defining(&i18n_source, key),
            6,
            "'{key}' must be defined in all six language tables"
        );
    }

    // The settings these keys described are wired now (Direct I/O, symlink policy, NonStop, max
    // procs); a stale "not implemented" string must not survive in any table.
    for stale in [
        "settings.inert.direct_io",
        "settings.inert.symlink",
        "settings.inert.non_stop",
        "settings.inert.max_procs",
    ] {
        assert_eq!(
            tables_defining(&i18n_source, stale),
            0,
            "stale inert reason '{stale}' still exists"
        );
    }
}

/// The site manager's protocol list and its SFTP/NFS notices are part of the UI contract: the
/// protocols are now enabled (SFTP Pro-gated at connect/transfer, NFSv3 free), so their labels
/// must not fall back to another language.
#[test]
fn site_manager_protocol_and_status_labels_are_translated() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_source =
        std::fs::read_to_string(root.join("src").join("ui").join("i18n.rs")).expect("readable");

    for key in [
        "ftp.label.protocol",
        "ftp.proto.ftp",
        "ftp.proto.ftps_explicit",
        "ftp.proto.ftps_implicit",
        "ftp.proto.sftp",
        "ftp.proto.webdav",
        "ftp.proto.webdavs",
        "ftp.proto.nfs",
        "ftp.nfs.export_path",
        "ftp.status.sftp_ready",
        "ftp.status.sftp_pro",
        "ftp.status.nfs_ready",
        "ftp.status.pro_required",
    ] {
        assert_eq!(
            tables_defining(&i18n_source, key),
            6,
            "'{key}' must be defined in all six language tables"
        );
    }

    // The removed "transport missing" claim must not survive in any language.
    for stale in ["needs an SSH2 transport", "SSH2 傳輸層", "SSH2 传输层", "SSH2 伝送", "SSH2-Transport"] {
        assert!(
            !i18n_source.contains(stale),
            "stale not-implemented text still exists: '{stale}'"
        );
    }
}

/// The CPU-affinity wording must stay honest: one worker thread performs both the read and the
/// write, so no option may claim to split R/W across CPUs. The engine pins workers instead
/// (`OneCpu` = all workers on one logical CPU, `SeparateCpu` = spread across the process mask).
#[test]
fn cpu_affinity_labels_are_honest_and_translated() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_source =
        std::fs::read_to_string(root.join("src").join("ui").join("i18n.rs")).expect("readable");

    for key in [
        "settings.cpu.affinity",
        "settings.cpu.affinity_none",
        "settings.cpu.affinity_one",
        "settings.cpu.affinity_separate",
        "settings.cpu.affinity_hint",
    ] {
        assert_eq!(
            tables_defining(&i18n_source, key),
            6,
            "'{key}' must be defined in all six language tables"
        );
    }

    // The old wording claimed a read/write split that the engine cannot do.
    for claim in ["Assign R/W", "讀寫綁定", "讀寫分派", "读写绑定", "读写分派"] {
        assert!(
            !i18n_source.contains(claim),
            "the CPU-affinity labels still claim a read/write split ('{claim}')"
        );
    }
    assert!(
        i18n_source.contains("both the read and the write")
            && i18n_source.contains("読み取りと書き込みの両方"),
        "the affinity description must explain the one-worker read+write model"
    );
}

/// Extracts every `tf("...")` literal from the source tree.
fn collect_tf_keys(root: &Path) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let bytes = text.as_bytes();
            let mut i = 0usize;
            while i + 3 < bytes.len() {
                if bytes[i] == b't'
                    && bytes[i + 1] == b'f'
                    && bytes[i + 2] == b'('
                    && bytes[i + 3] == b'"'
                {
                    let is_start = i == 0
                        || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
                    if !is_start {
                        i += 1;
                        continue;
                    }
                    let mut j = i + 4;
                    let mut key = String::new();
                    while j < bytes.len() && bytes[j] != b'"' {
                        key.push(bytes[j] as char);
                        j += 1;
                    }
                    if j < bytes.len()
                        && bytes[j] == b'"'
                        && j + 1 < bytes.len()
                        && bytes[j + 1] == b')'
                        && !key.is_empty()
                        && key.chars().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.'
                        })
                    {
                        keys.insert(key);
                    }
                    i = j;
                    continue;
                }
                i += 1;
            }
        }
    }
    keys
}

/// Every `tf("...")` key used across `src/` must exist in `FLUENT_TEXTS` (or fall back to the
/// English table) so no raw key leaks into the UI.
#[test]
fn every_fluent_tf_key_exists_in_catalog() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let i18n_source =
        std::fs::read_to_string(root.join("src").join("ui").join("i18n.rs")).expect("readable");
    let keys = collect_tf_keys(&root.join("src"));
    assert!(keys.len() > 100, "expected many tf() keys, found {}", keys.len());

    let missing: Vec<&String> = keys
        .iter()
        .filter(|key| {
            // Skip the synthetic key in i18n.rs's own fallback unit test.
            key.as_str() != "fluent.does_not_exist"
                && !i18n_source.contains(&format!("key: \"{key}\""))
                && !defined_in_english(&i18n_source, key)
        })
        .collect();
    assert!(
        missing.is_empty(),
        "tf() keys missing from FLUENT_TEXTS / English table: {missing:#?}"
    );
}

/// Regression guard: no production UI source file under `src/ui/` (outside `i18n.rs`) may contain
/// hardcoded CJK UI string literals. All user-visible text must go through `i18n::t` / `i18n::tf`.
#[test]
fn no_hardcoded_cjk_literals_in_ui_outside_i18n() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("ui");
    let mut violations: Vec<String> = Vec::new();
    let mut paths = std::fs::read_dir(&root)
        .expect("src/ui must be readable")
        .flatten()
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    paths.push(root.join("main_window").join("mod.rs"));

    for path in paths {
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if fname == "i18n.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("readable");
        let is_main_window = path.ends_with(Path::new("main_window").join("mod.rs"));
        let mut in_tests = false;
        for (idx, raw_line) in text.lines().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed == "#[cfg(test)]" {
                in_tests = true;
            }
            if in_tests {
                continue;
            }
            // Strip single-line comments.
            let code = match raw_line.find("//") {
                Some(pos) => &raw_line[..pos],
                None => raw_line,
            };
            // Allow invisible multilingual search index keywords in `search.rs`.
            if fname == "search.rs" && code.trim_start().starts_with("keywords:") {
                continue;
            }
            // Allow non-display localized OS/error substring matchers.
            let is_matcher = code.contains(".contains(\"")
                || (is_main_window
                    && (code.trim() == "\"失敗\"," || code.trim() == "\"無法\","));
            if is_matcher {
                continue;
            }
            // Scan string literals on this line for CJK Unified Ideographs.
            let mut in_str = false;
            let mut escaped = false;
            let mut has_cjk_in_str = false;
            for ch in code.chars() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' && in_str {
                    escaped = true;
                    continue;
                }
                if ch == '"' {
                    in_str = !in_str;
                    continue;
                }
                if in_str && ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
                    has_cjk_in_str = true;
                    break;
                }
            }
            if has_cjk_in_str {
                violations.push(format!("{}:{}: {}", fname, idx + 1, code.trim()));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Hardcoded CJK string literals found in src/ui/ outside i18n.rs:\n{}",
        violations.join("\n")
    );
}
