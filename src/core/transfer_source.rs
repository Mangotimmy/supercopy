//! Serial archive readers. The visitor borrows only the current entry, so a solid
//! decoder cannot be advanced while a consumer is still reading the previous one.
use super::{archive::ZipEntryInfo, preflight::validate_filename};
use crate::platform::file_history::{pin_directory, VERSION_DIRECTORY};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct ExtractionLimits {
    pub entries: usize,
    pub bytes: u64,
}
impl Default for ExtractionLimits {
    fn default() -> Self {
        Self {
            entries: 1_000_000,
            bytes: 1 << 40,
        }
    }
}

type Visitor<'a> = dyn FnMut(ZipEntryInfo, bool, &mut dyn Read) -> Result<(), String> + 'a;
pub trait TransferSource {
    fn visit(&self, limits: ExtractionLimits, visit: &mut Visitor<'_>) -> Result<(), String>;
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn entry(name: String, size: u64) -> ZipEntryInfo {
    ZipEntryInfo {
        name,
        uncompressed_size: size,
        compressed_size: 0,
        crc32: 0,
        method: 0,
    }
}

impl TransferSource for Path {
    fn visit(&self, limits: ExtractionLimits, visit: &mut Visitor<'_>) -> Result<(), String> {
        let file = File::open(self).map_err(error)?;
        let lower = self.to_string_lossy().to_ascii_lowercase();
        if lower.ends_with(".7z") {
            use sevenz_rust2::{ArchiveReader, Error, Password};
            let mut archive =
                ArchiveReader::new_with_memory_limit(file, Password::empty(), 128 * 1024)
                    .map_err(error)?;
            if archive.archive().files.len() > limits.entries {
                return Err("Too many entries".into());
            }
            for i in 0..archive.archive().files.len() {
                if archive.archive().is_file_encrypted(i) {
                    return Err("Encrypted 7z is unsupported".into());
                }
            }
            archive
                .for_each_entries(|item, reader| {
                    if item.is_anti_item() || item.windows_attributes() & 0x400 != 0 {
                        return Err(Error::Other("Unsafe 7z item".into()));
                    }
                    visit(
                        entry(item.name().to_owned(), item.size()),
                        item.is_directory(),
                        reader,
                    )
                    .map_err(|e| Error::Other(e.into()))?;
                    Ok(true)
                })
                .map_err(error)
        } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
            let mut decoder = zstd::stream::read::Decoder::new(file).map_err(error)?;
            decoder.window_log_max(27).map_err(error)?;
            let mut archive = tar::Archive::new(decoder);
            for raw in archive.entries().map_err(error)? {
                let mut item = raw.map_err(error)?;
                let kind = item.header().entry_type();
                if !(kind.is_dir() || kind.is_file()) {
                    return Err("Unsafe TAR link or special entry".into());
                }
                let name = String::from_utf8(item.path_bytes().into_owned()).map_err(error)?;
                if name == "./" && kind.is_dir() {
                    continue;
                }
                let name = name.strip_prefix("./").unwrap_or(&name).to_owned();
                visit(entry(name, item.size()), kind.is_dir(), &mut item)?;
            }
            Ok(())
        } else {
            let mut archive = zip::ZipArchive::new(file).map_err(error)?;
            if archive.len() > limits.entries {
                return Err("Too many ZIP entries".into());
            }
            for i in 0..archive.len() {
                let mut item = archive.by_index(i).map_err(error)?;
                if item.encrypted() || item.is_symlink() || item.enclosed_name().is_none() {
                    return Err(format!("Unsafe or encrypted ZIP entry {}", item.name()));
                }
                let method = match item.compression() {
                    zip::CompressionMethod::Stored => 0,
                    zip::CompressionMethod::Deflated => 8,
                    _ => return Err("Unsupported ZIP compression method".into()),
                };
                let info = ZipEntryInfo {
                    name: item.name().to_owned(),
                    method,
                    crc32: item.crc32(),
                    compressed_size: item.compressed_size(),
                    uncompressed_size: item.size(),
                };
                visit(info, item.is_dir(), &mut item)?;
            }
            Ok(())
        }
    }
}

fn components(name: &str, directory: bool) -> Result<Vec<&str>, String> {
    let clean = if directory {
        name.trim_end_matches(['/', '\\'])
    } else {
        name
    };
    let parts: Vec<_> = clean.split(['/', '\\']).collect();
    if parts.len() > 256
        || parts.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || p.eq_ignore_ascii_case(VERSION_DIRECTORY)
                || !validate_filename(p).is_empty()
                || p.encode_utf16().count() > 255
                || p.contains(':')
        })
    {
        return Err(format!("Unsafe archive path {name:?}"));
    }
    Ok(parts)
}

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// No overwrite by default. Commit each entry only after its decoder has reached
/// EOF (including its CRC check) and the exact declared byte count was written.
pub fn extract_archive(
    source: &Path,
    dest: &Path,
    limits: ExtractionLimits,
) -> Result<Vec<ZipEntryInfo>, String> {
    extract_archive_with_cancel(source, dest, limits, &|| false)
}

pub fn extract_archive_with_cancel(
    source: &Path, dest: &Path, limits: ExtractionLimits, cancelled: &dyn Fn() -> bool,
) -> Result<Vec<ZipEntryInfo>, String> {
    fs::create_dir_all(dest).map_err(error)?;
    let _root = pin_directory(dest)?;
    let mut reserved = HashSet::new();
    let mut total = 0u64;
    let mut entries = Vec::new();
    let mut buffer = vec![0u8; 128 * 1024];
    source.visit(limits, &mut |info, directory, reader| {
        if cancelled() { return Err("Extraction cancelled".into()); }
        total = total
            .checked_add(info.uncompressed_size)
            .ok_or("Archive size overflow")?;
        if total > limits.bytes || entries.len() >= limits.entries {
            return Err("Extraction limit exceeded".into());
        }
        let parts = components(&info.name, directory)?;
        if !reserved.insert(parts.join("/").to_uppercase()) {
            return Err(format!("Duplicate archive name {}", info.name));
        }
        let mut parent = dest.to_path_buf();
        let mut pins = Vec::new();
        for part in parts.iter().take(parts.len() - usize::from(!directory)) {
            parent.push(part);
            match fs::create_dir(&parent) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(error(e)),
                _ => {}
            }
            pins.push(pin_directory(&parent)?);
        }
        if directory {
            if info.uncompressed_size != 0 {
                return Err("Nonempty directory payload".into());
            }
        } else {
            let final_path = parent.join(parts.last().unwrap());
            if super::path_utils::get_available_disk_space(&parent.to_string_lossy())
                .is_some_and(|(free, _)| free < info.uncompressed_size)
            {
                return Err("Insufficient extraction space".into());
            }
            let mut nonce = [0; 16];
            super::remote::ssh::cng::random_bytes(&mut nonce)?;
            let tmp = parent.join(format!(".sc-{:032x}.part", u128::from_ne_bytes(nonce)));
            let mut out = File::create_new(&tmp).map_err(error)?;
            let guard = Temporary(tmp);
            let mut remaining = info.uncompressed_size;
            let result = (|| -> io::Result<()> {
                loop {
                    if cancelled() { return Err(io::Error::other("Extraction cancelled")); }
                    let max = remaining.saturating_add(1).min(buffer.len() as u64) as usize;
                    let n = reader.read(&mut buffer[..max])?;
                    if n == 0 {
                        break;
                    }
                    if n as u64 > remaining {
                        return Err(io::Error::other("Oversized entry"));
                    }
                    out.write_all(&buffer[..n])?;
                    remaining -= n as u64;
                }
                if remaining != 0 {
                    return Err(io::Error::other("Truncated entry"));
                }
                out.flush()
            })();
            drop(out);
            result.map_err(error)?;
            let from = super::path_utils::to_wide(&guard.0.to_string_lossy());
            let to = super::path_utils::to_wide(&final_path.to_string_lossy());
            use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
            unsafe {
                MoveFileExW(
                    super::path_utils::wide_ptr(&from),
                    super::path_utils::wide_ptr(&to),
                    MOVE_FILE_FLAGS(0),
                )
            }
            .map_err(error)?;
        }
        entries.push(info);
        Ok(())
    })?;
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cannot_project_unsafe_windows_names() {
        for name in [
            "../x",
            "C:/x",
            "/x",
            r"\\server\file",
            "file:ads",
            "CON.txt",
            "foo./x",
            ".supercopy_versions/a",
            "a//b",
        ] {
            assert!(components(name, false).is_err(), "{name}");
        }
        assert_eq!(components("測試/子目錄/", true).unwrap().len(), 2);
    }
}

#[cfg(test)]
mod zip_checks {
    use super::*;
    use crate::core::{
        archive::{ZipArchiveWriter, ZipCompression},
        handle::test_support::TestDir,
    };

    #[test]
    fn zip_streams_store_and_deflate_and_never_replaces_an_existing_file() {
        let temp = TestDir::new("zip-streaming");
        let input = temp.path().join("in.zip");
        let dest = temp.path().join("destination");
        let mut writer = ZipArchiveWriter::create(&input).unwrap();
        let content = vec![b'A'; 300_000];
        writer
            .add_bytes("folder/a.txt", &content, ZipCompression::Deflate)
            .unwrap();
        writer
            .add_bytes("folder/b.txt", b"small", ZipCompression::Stored)
            .unwrap();
        writer.finish().unwrap();
        let limit = ExtractionLimits {
            bytes: 4,
            entries: 3,
        };
        assert!(extract_archive(&input, &dest, limit).is_err());
        assert_eq!(
            extract_archive(&input, &dest, Default::default())
                .unwrap()
                .len(),
            2
        );
        let a = dest.join("folder/a.txt");
        assert_eq!(fs::read(&a).unwrap(), content);
        fs::write(&a, b"changed").unwrap();
        assert!(extract_archive(&input, &dest, Default::default()).is_err());
        assert_eq!(fs::read(&a).unwrap(), b"changed");
        assert_eq!(fs::read_dir(dest.join("folder")).unwrap().count(), 2);
    }
}
