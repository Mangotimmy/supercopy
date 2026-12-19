//! Staged archive output for browser downloads and opt-in duplex transfer.
use super::protocol::{sanitize_relative_path, ManifestFileEntry};
use crate::core::transfer_source::{extract_archive_with_cancel, ExtractionLimits};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

static DEDUPE_FILES: AtomicBool = AtomicBool::new(false);
static PACK_FOLDERS: AtomicBool = AtomicBool::new(false);
static EXTRACT_ARCHIVES: AtomicBool = AtomicBool::new(false);

pub(super) fn configured() -> (bool, bool) {
    (
        PACK_FOLDERS.load(Ordering::Acquire),
        EXTRACT_ARCHIVES.load(Ordering::Acquire),
    )
}

pub(super) fn dedupe_enabled() -> bool {
    DEDUPE_FILES.load(Ordering::Acquire)
}

pub(crate) fn configure(pack: bool, extract: bool, dedupe: bool) {
    DEDUPE_FILES.store(dedupe, Ordering::Release);
    PACK_FOLDERS.store(pack, Ordering::Release);
    EXTRACT_ARCHIVES.store(extract, Ordering::Release);
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    Zip,
    SevenZip,
}

impl Format {
    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZip => "7z",
        }
    }
}

pub(super) struct PackedArchive {
    dir: PathBuf,
    pub(super) path: PathBuf,
}

impl Drop for PackedArchive {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.dir);
    }
}

fn nonce() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    crate::core::remote::ssh::cng::random_bytes(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(bytes)))
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

struct CheckedReader<'a> {
    input: File,
    left: u64,
    cancelled: &'a dyn Fn() -> bool,
}

impl Read for CheckedReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("Archive preparation cancelled"));
        }
        if self.left == 0 || buffer.is_empty() {
            return Ok(0);
        }
        let limit = self.left.min(buffer.len() as u64) as usize;
        let n = self.input.read(&mut buffer[..limit])?;
        if n == 0 {
            return Err(io::Error::other(
                "Archive source changed during preparation",
            ));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

fn archive_input<'a>(
    entry: &ManifestFileEntry,
    source: &Path,
    cancelled: &'a dyn Fn() -> bool,
) -> Result<CheckedReader<'a>, String> {
    let input = File::open(source).map_err(error)?;
    let metadata = input.metadata().map_err(error)?;
    if !metadata.is_file() || metadata.len() != entry.size {
        return Err("Archive source changed before preparation".into());
    }
    Ok(CheckedReader {
        input,
        left: entry.size,
        cancelled,
    })
}

pub(super) fn pack(
    files: &[(ManifestFileEntry, PathBuf)],
    parent: &Path,
    name: &str,
    format: Format,
    cancelled: &dyn Fn() -> bool,
) -> Result<PackedArchive, String> {
    let mut reserved = HashSet::new();
    if files.is_empty() || files.len() > ExtractionLimits::default().entries {
        return Err("Archive file count is outside the allowed range".into());
    }
    let mut total = 0u64;
    for (entry, _) in files {
        let rel = sanitize_relative_path(&entry.relative_path)?;
        if !reserved.insert(rel.to_string_lossy().to_uppercase()) {
            return Err("Duplicate archive paths".into());
        }
        total = total
            .checked_add(entry.size)
            .ok_or("Archive size overflow")?;
    }
    if total > ExtractionLimits::default().bytes {
        return Err("Archive size limit exceeded".into());
    }
    let dir = parent.join(format!("supercopy-pack-{}", nonce()?));
    fs::create_dir(&dir).map_err(error)?;
    let output = PackedArchive {
        path: dir.join(format!("{name}.{}", format.extension())),
        dir,
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&output.path)
        .map_err(error)?;
    match format {
        Format::Zip => {
            let mut archive = zip::ZipWriter::new(file);
            for (entry, source) in files {
                let settings = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .large_file(entry.size >= u32::MAX as u64);
                archive
                    .start_file(entry.relative_path.replace('\\', "/"), settings)
                    .map_err(error)?;
                io::copy(&mut archive_input(entry, source, cancelled)?, &mut archive)
                    .map_err(error)?;
            }
            archive.finish().map_err(error)?;
        }
        Format::SevenZip => {
            let mut archive = sevenz_rust2::ArchiveWriter::new(file).map_err(error)?;
            for (entry, source) in files {
                let name = entry.relative_path.replace('\\', "/");
                archive
                    .push_archive_entry(
                        sevenz_rust2::ArchiveEntry::new_file(&name),
                        Some(archive_input(entry, source, cancelled)?),
                    )
                    .map_err(error)?;
            }
            archive.finish().map_err(error)?;
        }
    }
    Ok(output)
}

pub(super) fn is_archive(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            [".tar.zst", ".zip", ".7z", ".tzst"]
                .iter()
                .any(|suffix| lower.ends_with(suffix))
        })
}

pub(super) fn extract_sibling(archive: &Path, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    let name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Invalid archive name")?;
    let lower = name.to_ascii_lowercase();
    let Some(extension) = [".tar.zst", ".zip", ".7z", ".tzst"]
        .into_iter()
        .find(|e| lower.ends_with(e))
    else {
        return Ok(());
    };
    let parent = archive.parent().ok_or("Archive has no containing folder")?;
    let destination = parent.join(&name[..name.len() - extension.len()]);
    if destination.exists() || destination == parent {
        return Err("Extraction destination already exists".into());
    }
    let meta = fs::symlink_metadata(archive).map_err(error)?;
    if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
        return Err("Archive source is not a regular file".into());
    }
    let staging = parent.join(format!(".supercopy-extract-{}", nonce()?));
    fs::create_dir(&staging).map_err(error)?;
    let result =
        extract_archive_with_cancel(archive, &staging, ExtractionLimits::default(), cancelled)
            .and_then(|_| {
                if cancelled() {
                    return Err("Extraction cancelled".into());
                }
                use crate::core::path_utils::{to_extended_path, to_wide, wide_ptr};
                use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
                let source = to_wide(&to_extended_path(&staging.to_string_lossy()));
                let target = to_wide(&to_extended_path(&destination.to_string_lossy()));
                unsafe { MoveFileExW(wide_ptr(&source), wide_ptr(&target), MOVE_FILE_FLAGS(0)) }
                    .map_err(error)
            });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_and_extracts_zip_and_seven_zip_without_overwriting() {
        struct TestDir(PathBuf);
        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let temp = TestDir(
            std::env::temp_dir().join(format!("supercopy-archive-test-{}", nonce().unwrap())),
        );
        fs::create_dir(&temp.0).unwrap();
        let source = temp.0.join("file.txt");
        let contents = b"SuperCopy archive round trip";
        fs::write(&source, contents).unwrap();
        let entries = [(
            ManifestFileEntry {
                file_id: 1,
                relative_path: "nested/file.txt".into(),
                size: contents.len() as u64,
                last_write_time_100ns: 0,
            },
            source,
        )];
        for format in [Format::Zip, Format::SevenZip] {
            let archive = pack(&entries, &temp.0, "transfer", format, &|| false).unwrap();
            assert!(extract_sibling(&archive.path, &|| true).is_err());
            assert!(!archive.dir.join("transfer").exists());
            assert_eq!(fs::read_dir(&archive.dir).unwrap().count(), 1);
            extract_sibling(&archive.path, &|| false).unwrap();
            let extracted = archive.dir.join("transfer/nested/file.txt");
            assert_eq!(fs::read(&extracted).unwrap(), contents);
            fs::write(&extracted, b"local edits").unwrap();
            assert!(extract_sibling(&archive.path, &|| false).is_err());
            assert_eq!(fs::read(&extracted).unwrap(), b"local edits");
        }
    }
}
