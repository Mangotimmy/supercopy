//! Same-name conflict policy and auto-rename — port of `src/core/ConflictResolver.cpp`.

use crate::core::path_utils::{
    combine_path, directory_exists, file_exists, get_file_extension, get_parent_directory, get_stem,
};
use crate::core::types::{
    ConflictCallback, ConflictPolicy, ConflictResolution, ItemState, JobItem,
};

/// Generates the first collision-free `name (N).ext` path for `destination_path` where `N`
/// starts at 1. If the stem already ends in ` (K)` with `K > 0`, numbering continues at `K + 1`.
///
/// Port of `ConflictResolver::GenerateRenamedPath`.
pub fn generate_renamed_path(destination_path: &str) -> String {
    let dir = get_parent_directory(destination_path);
    let extension = get_file_extension(destination_path);
    let stem = get_stem(destination_path);

    let mut prefix = stem.clone();
    let mut start_index: u64 = 1;

    // Check whether the stem ends with " (N)".
    if stem.chars().count() > 3 && stem.ends_with(')') {
        if let Some(open_paren) = stem.rfind(" (") {
            let before = &stem[..open_paren];
            let digits = &stem[open_paren + 2..stem.len() - 1];
            if !digits.is_empty()
                && digits.chars().all(|character| character.is_ascii_digit())
                && stem[open_paren + 2..].chars().count() >= 2
            {
                if let Ok(parsed) = digits.parse::<u64>() {
                    if let Some(next) = parsed.checked_add(1) {
                        if parsed > 0 {
                            prefix = before.to_owned();
                            start_index = next;
                        }
                    }
                }
            }
        }
    }

    for offset in 0..100_000u64 {
        let Some(index) = start_index.checked_add(offset) else {
            break;
        };
        let new_name = format!("{prefix} ({index}){extension}");
        let candidate = combine_path(&dir, &new_name);
        if !file_exists(&candidate) && !directory_exists(&candidate) {
            return candidate;
        }
    }

    // Fallback: append a timestamped suffix that does not collide.
    let copy_candidate = combine_path(&dir, &format!("{prefix} (copy){extension}"));
    if !file_exists(&copy_candidate) && !directory_exists(&copy_candidate) {
        return copy_candidate;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    combine_path(&dir, &format!("{prefix} (copy {nanos}){extension}"))
}

/// Applies `policy` (and the optional UI callback for [`ConflictPolicy::Ask`]) to an item whose
/// destination already exists. On [`ConflictResolution::Rename`] the item's destination is
/// rewritten to the generated unique path.
///
/// Port of `ConflictResolver::ResolveConflict`.
pub fn resolve_conflict(
    item: &mut JobItem,
    policy: ConflictPolicy,
    ask_callback: Option<&ConflictCallback>,
) -> ConflictResolution {
    resolve_conflict_ext(item, policy, ask_callback, "")
}

/// Extended conflict resolution supporting custom rename templates.
pub fn resolve_conflict_ext(
    item: &mut JobItem,
    policy: ConflictPolicy,
    ask_callback: Option<&ConflictCallback>,
    rename_template: &str,
) -> ConflictResolution {
    if !file_exists(&item.destination) && !directory_exists(&item.destination) {
        return ConflictResolution::Overwrite;
    }

    match policy {
        ConflictPolicy::Overwrite => ConflictResolution::Overwrite,
        ConflictPolicy::OverwriteIfOlderOrDiff => {
            let same_or_newer_dest = match (
                std::fs::metadata(&item.source),
                std::fs::metadata(&item.destination),
            ) {
                (Ok(src_m), Ok(dst_m)) if !src_m.is_dir() && !dst_m.is_dir() => {
                    src_m.len() == dst_m.len()
                        && match (src_m.modified(), dst_m.modified()) {
                            (Ok(st), Ok(dt)) => st <= dt,
                            _ => false,
                        }
                }
                _ => false,
            };
            if same_or_newer_dest {
                item.state = ItemState::Skipped;
                ConflictResolution::Skip
            } else {
                ConflictResolution::Overwrite
            }
        }
        ConflictPolicy::Skip => {
            item.state = ItemState::Skipped;
            ConflictResolution::Skip
        }
        ConflictPolicy::Rename => {
            if !rename_template.is_empty() && rename_template != "{name} ({num})" {
                let dir = get_parent_directory(&item.destination);
                item.destination = crate::core::rename::generate_unique_renamed_path(
                    &item.source,
                    &dir,
                    rename_template,
                    item.size,
                );
            } else {
                item.destination = generate_renamed_path(&item.destination);
            }
            ConflictResolution::Rename
        }
        ConflictPolicy::Ask => {
            if let Some(callback) = ask_callback {
                let resolution = callback(item, &item.destination);
                match resolution {
                    ConflictResolution::Rename => {
                        if !rename_template.is_empty() && rename_template != "{name} ({num})" {
                            let dir = get_parent_directory(&item.destination);
                            item.destination = crate::core::rename::generate_unique_renamed_path(
                                &item.source,
                                &dir,
                                rename_template,
                                item.size,
                            );
                        } else {
                            item.destination = generate_renamed_path(&item.destination);
                        }
                    }
                    ConflictResolution::Skip => {
                        item.state = ItemState::Skipped;
                    }
                    ConflictResolution::Cancel => {
                        item.state = ItemState::Cancelled;
                    }
                    ConflictResolution::Overwrite => {}
                }
                resolution
            } else {
                // Fallback if no callback is provided: default to Skip.
                item.state = ItemState::Skipped;
                ConflictResolution::Skip
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::handle::test_support::TestDir;
    use crate::core::path_utils::get_file_name;

    fn create_empty(path: &str) {
        std::fs::write(path, b"").expect("create empty test file");
    }

    #[test]
    fn unique_rename_numbering() {
        let temp = TestDir::new("conflict_rename");
        let original = temp.join("sample.txt");
        create_empty(&original);

        let renamed1 = generate_renamed_path(&original);
        assert_eq!(get_file_name(&renamed1), "sample (1).txt");

        let first = temp.join("sample (1).txt");
        create_empty(&first);
        let renamed2 = generate_renamed_path(&original);
        assert_eq!(get_file_name(&renamed2), "sample (2).txt");

        let second = temp.join("sample (2).txt");
        create_empty(&second);
        let renamed3 = generate_renamed_path(&original);
        assert_eq!(get_file_name(&renamed3), "sample (3).txt");

        // Collision on a file already named (1) continues at (2).
        let renamed_from_first = generate_renamed_path(&first);
        assert_eq!(get_file_name(&renamed_from_first), "sample (3).txt");

        let no_extension = temp.join("sample_noext");
        create_empty(&no_extension);
        assert_eq!(
            get_file_name(&generate_renamed_path(&no_extension)),
            "sample_noext (1)"
        );
    }

    #[test]
    fn policy_application() {
        let temp = TestDir::new("conflict_policy");
        let existing = temp.join("existing_policy.txt");
        create_empty(&existing);

        let mut item = JobItem {
            destination: existing.clone(),
            ..JobItem::default()
        };
        assert_eq!(
            resolve_conflict(&mut item, ConflictPolicy::Overwrite, None),
            ConflictResolution::Overwrite
        );
        assert_eq!(item.destination, existing);

        let mut item = JobItem {
            destination: existing.clone(),
            ..JobItem::default()
        };
        assert_eq!(
            resolve_conflict(&mut item, ConflictPolicy::Skip, None),
            ConflictResolution::Skip
        );
        assert_eq!(item.state, ItemState::Skipped);

        let mut item = JobItem {
            destination: existing.clone(),
            ..JobItem::default()
        };
        assert_eq!(
            resolve_conflict(&mut item, ConflictPolicy::Rename, None),
            ConflictResolution::Rename
        );
        assert_eq!(get_file_name(&item.destination), "existing_policy (1).txt");

        let mut item = JobItem {
            destination: existing.clone(),
            ..JobItem::default()
        };
        let callback_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let callback_flag = callback_called.clone();
        let callback: ConflictCallback = std::sync::Arc::new(move |_item, destination| {
            assert_eq!(destination, existing);
            callback_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            ConflictResolution::Rename
        });
        assert_eq!(
            resolve_conflict(&mut item, ConflictPolicy::Ask, Some(&callback)),
            ConflictResolution::Rename
        );
        assert!(callback_called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(get_file_name(&item.destination), "existing_policy (1).txt");
    }
}
