//! Build script: embeds `src/app.manifest` and `src/app.ico` into the executable.
//!
//! The build machine has no Windows SDK `rc.exe` and no GNU `windres.exe`, but the app needs
//! Common Controls v6 activation (the manifest dependency) and the executable icon. This script
//! therefore generates a COFF object with a single `.rsrc` section purely in Rust and adds it to
//! the link line with `cargo:rustc-link-arg`.
//!
//! The layout mirrors what `windres` emits for `src/resource.rc`:
//! - `.rsrc` directory tree: root -> type -> id -> language -> data entry;
//! - each data entry's `OffsetToData` is section-relative and carries an
//!   `IMAGE_REL_AMD64_ADDR32NB` relocation against the `.rsrc` section symbol, so the linker turns
//!   it into an RVA;
//! - one section symbol (`.rsrc`, storage class `C_STAT`) plus the empty string table.
//!
//! Failure is non-fatal: the object is skipped with a `cargo:warning` so `cargo build` never
//! breaks; the app then runs with the default DPI awareness and without Common Controls v6
//! theming (the runtime `InitCommonControlsEx` call in `main.rs` still initializes the standard
//! control classes). The manifest is the only source of DPI awareness on purpose: importing
//! `SetProcessDpiAwarenessContext` would make the exe fail to load on Windows 7 SP1.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

const IMAGE_FILE_MACHINE_I386: u16 = 0x014C;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_MACHINE_ARM64: u16 = 0xAA64;
const IMAGE_SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_REL_I386_DIR32NB: u16 = 0x0007;
const IMAGE_REL_AMD64_ADDR32NB: u16 = 0x0003;
const IMAGE_REL_ARM64_ADDR32NB: u16 = 0x0002;
const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const RT_MANIFEST: u32 = 24;
/// Neutral English (US), the language `windres` uses for the C++ resource script.
const LANG_EN_US: u32 = 0x0409;

const COFF_HEADER_SIZE: usize = 20;
const SECTION_HEADER_SIZE: usize = 40;
const COFF_RELOCATION_SIZE: usize = 10;
const COFF_SYMBOL_SIZE: usize = 18;

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=src/app.manifest");
    println!("cargo:rerun-if-changed=src/app.ico");
    println!("cargo:rerun-if-changed=dist/SuperCopy.exe");
    println!("cargo:rerun-if-changed=dist/SuperCopyUninstall.exe");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=GITHUB_REF_NAME");
    println!("cargo:rerun-if-env-changed=SUPERCOPY_BUILD_PAYLOAD");
    println!("cargo:rerun-if-env-changed=SUPERCOPY_BUILD_UNINSTALLER");

    // A local build may be ahead of the most recent published tag.
    println!("cargo:rustc-env=SUPERCOPY_VERSION={}", env!("CARGO_PKG_VERSION"));

    let shell_payload = env::var_os("SUPERCOPY_BUILD_SHELL").map(PathBuf::from);
    println!("cargo:rerun-if-env-changed=SUPERCOPY_BUILD_SHELL");
    if let Some(path) = shell_payload {
        assert_eq!(env::var("CARGO_CFG_TARGET_ARCH").as_deref(), Ok("x86_64"),
            "Only an x64 installer can embed the x64 Explorer extension");
        assert!(path.is_file(), "Missing Explorer extension payload: {}", path.display());
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-env=SUPERCOPY_SHELL_PATH={}", path.display());
    } else {
        let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("CARGO sets OUT_DIR"));
        let placeholder = out_dir.join("supercopy-shell.bin");
        fs::write(&placeholder, []).expect("Create placeholder for builds without the Explorer extension");
        println!("cargo:rustc-env=SUPERCOPY_SHELL_PATH={}", placeholder.display());
    }

    // Emit build date (YYYY-MM-DD UTC) for the About modal and Setup wizard.
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
        // Howard Hinnant civil_from_days algorithm (pure std, zero crates)
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        println!("cargo:rustc-env=SUPERCOPY_BUILD_DATE={y:04}-{m:02}-{d:02}");
    }

    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is always set by cargo"),
    );

    // Expose dist/SuperCopy.exe to `src/bin/setup.rs` (or a 0-byte placeholder during `cargo check`).
    {
        let dist_exe = env::var_os("SUPERCOPY_BUILD_PAYLOAD").map(PathBuf::from)
            .unwrap_or_else(|| manifest_dir.join("dist").join("SuperCopy.exe"));
        println!("cargo:rerun-if-changed={}", dist_exe.display());
        if dist_exe.is_file() {
            println!("cargo:rustc-env=SUPERCOPY_PAYLOAD_PATH={}", dist_exe.display());
        } else {
            let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));
            let placeholder = out_dir.join("supercopy-payload.bin");
            let _ = fs::write(&placeholder, &[]);
            println!("cargo:rustc-env=SUPERCOPY_PAYLOAD_PATH={}", placeholder.display());
        }
    }

    // Expose dist/SuperCopyUninstall.exe so the installer can embed the small uninstaller instead
    // of copying itself (a 0-byte placeholder keeps `cargo check` working on a clean tree).
    {
        let dist_uninstaller = env::var_os("SUPERCOPY_BUILD_UNINSTALLER").map(PathBuf::from)
            .unwrap_or_else(|| manifest_dir.join("dist").join("SuperCopyUninstall.exe"));
        println!("cargo:rerun-if-changed={}", dist_uninstaller.display());
        if dist_uninstaller.is_file() {
            println!(
                "cargo:rustc-env=SUPERCOPY_UNINSTALLER_PATH={}",
                dist_uninstaller.display()
            );
        } else {
            let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));
            let placeholder = out_dir.join("supercopy-uninstaller.bin");
            let _ = fs::write(&placeholder, &[]);
            println!(
                "cargo:rustc-env=SUPERCOPY_UNINSTALLER_PATH={}",
                placeholder.display()
            );
        }
    }

    if env::var_os("CARGO_CFG_TARGET_OS").as_deref() != Some(OsStr::new("windows")) {
        return;
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if arch != "x86" && arch != "x86_64" && arch != "aarch64" {
        println!(
            "cargo:warning=SuperCopy resource embedding skipped: unsupported COFF arch '{arch}'"
        );
        return;
    }

    match generate_resource_object(&manifest_dir) {
        Ok(Some(object_path)) => {
            println!("cargo:rustc-link-arg={}", object_path.display());
        }
        Ok(None) => {
            println!("cargo:warning=SuperCopy resource embedding skipped: src/app.manifest or src/app.ico is missing");
        }
        Err(error) => {
            println!("cargo:warning=SuperCopy resource embedding skipped: {error}");
        }
    }
}

/// One `RT_ICON` image extracted from the `.ico` file.
struct IconImage {
    width: u8,
    height: u8,
    color_count: u8,
    planes: u16,
    bit_count: u16,
    data: Vec<u8>,
}

/// Generates `<OUT_DIR>/supercopy-resource.o`; `None` when the source resources are absent.
fn generate_resource_object(manifest_dir: &Path) -> Result<Option<PathBuf>, String> {
    let manifest_path = manifest_dir.join("src").join("app.manifest");
    let icon_path = manifest_dir.join("src").join("app.ico");
    if !manifest_path.is_file() || !icon_path.is_file() {
        return Ok(None);
    }

    let manifest = fs::read(&manifest_path)
        .map_err(|error| format!("cannot read {}: {error}", manifest_path.display()))?;
    let icon_bytes = fs::read(&icon_path)
        .map_err(|error| format!("cannot read {}: {error}", icon_path.display()))?;
    let images = parse_ico(&icon_bytes)?;
    if images.is_empty() {
        return Err("app.ico contains no images".to_owned());
    }

    let group_icon = build_group_icon(&images);
    let version_info = build_version_info();
    let object = build_coff(&images, &group_icon, &version_info, &manifest)?;

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is always set by cargo"));
    fs::create_dir_all(&out_dir)
        .map_err(|error| format!("cannot create {}: {error}", out_dir.display()))?;
    let object_path = out_dir.join("supercopy-resource.o");
    fs::write(&object_path, object)
        .map_err(|error| format!("cannot write {}: {error}", object_path.display()))?;
    Ok(Some(object_path))
}

/// Parses the ICO directory and returns every image in file order.
fn parse_ico(bytes: &[u8]) -> Result<Vec<IconImage>, String> {
    if bytes.len() < 6 {
        return Err("app.ico is too short".to_owned());
    }
    let reserved = read_u16(bytes, 0);
    let icon_type = read_u16(bytes, 2);
    let count = read_u16(bytes, 4) as usize;
    if reserved != 0 || icon_type != 1 {
        return Err("app.ico does not start with a valid ICONDIR header".to_owned());
    }
    let entries_end = 6 + count * 16;
    if bytes.len() < entries_end {
        return Err("app.ico directory is truncated".to_owned());
    }

    let mut images = Vec::with_capacity(count);
    for index in 0..count {
        let entry = 6 + index * 16;
        let width = bytes[entry];
        let height = bytes[entry + 1];
        let color_count = bytes[entry + 2];
        // bytes[entry + 3] is reserved.
        let planes = read_u16(bytes, entry + 4);
        let bit_count = read_u16(bytes, entry + 6);
        let size = read_u32(bytes, entry + 8) as usize;
        let offset = read_u32(bytes, entry + 12) as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| "app.ico image offset overflows".to_owned())?;
        if size == 0 || end > bytes.len() {
            return Err("app.ico image data is out of bounds".to_owned());
        }
        images.push(IconImage {
            width,
            height,
            color_count,
            planes,
            bit_count,
            data: bytes[offset..end].to_vec(),
        });
    }
    Ok(images)
}

/// Builds the `RT_GROUP_ICON` payload (`GRPICONDIR` + one `GRPICONDIRENTRY` per image).
fn build_group_icon(images: &[IconImage]) -> Vec<u8> {
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    push_u16(&mut group, 0); // reserved
    push_u16(&mut group, 1); // type: icon
    push_u16(&mut group, images.len() as u16);
    for (index, image) in images.iter().enumerate() {
        group.push(image.width);
        group.push(image.height);
        group.push(image.color_count);
        group.push(0); // reserved
        push_u16(&mut group, image.planes);
        push_u16(&mut group, image.bit_count);
        push_u32(&mut group, image.data.len() as u32);
        push_u16(&mut group, (index + 1) as u16); // RT_ICON id
    }
    group
}

/// Encodes a null-terminated UTF-16LE string into `buf`.
fn push_utf16_z(buf: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16() {
        push_u16(buf, unit);
    }
    push_u16(buf, 0);
}

fn pad4(buf: &mut Vec<u8>) {
    while (buf.len() & 3) != 0 {
        buf.push(0);
    }
}

/// Builds a Win32 `String` child block inside `StringTable`.
fn build_vi_string(key: &str, value: &str) -> Vec<u8> {
    let mut b = Vec::new();
    let val_words = (value.encode_utf16().count() + 1) as u16;
    push_u16(&mut b, 0); // wLength placeholder
    push_u16(&mut b, val_words); // wValueLength (in UTF-16 words for wType=1)
    push_u16(&mut b, 1); // wType = 1 (text)
    push_utf16_z(&mut b, key);
    pad4(&mut b);
    push_utf16_z(&mut b, value);
    let len = b.len() as u16;
    write_u16(&mut b, 0, len);
    b
}

/// Builds a spec-compliant Win32 `RT_VERSION` (`VS_VERSIONINFO`) resource synced with `CARGO_PKG_VERSION`.
fn build_version_info() -> Vec<u8> {
    let pkg_ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.0".to_owned());
    let mut parts = pkg_ver.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(1);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let build = parts.next().unwrap_or(0);
    let ver_quad = format!("{major}.{minor}.{patch}.{build}");

    // 1. StringTable ("040904B0" = US English, Unicode UTF-16)
    let mut str_table = Vec::new();
    push_u16(&mut str_table, 0); // wLength
    push_u16(&mut str_table, 0); // wValueLength
    push_u16(&mut str_table, 1); // wType = 1
    push_utf16_z(&mut str_table, "040904B0");
    pad4(&mut str_table);
    let entries = [
        ("CompanyName", "SuperCopy Authors"),
        ("FileDescription", "SuperCopy — High-Speed Native File Transfer"),
        ("FileVersion", ver_quad.as_str()),
        ("InternalName", "SuperCopy"),
        ("LegalCopyright", "Copyright (c) 2026 SuperCopy Authors"),
        ("OriginalFilename", "SuperCopy.exe"),
        ("ProductName", "SuperCopy"),
        ("ProductVersion", ver_quad.as_str()),
    ];
    for (idx, (k, v)) in entries.iter().enumerate() {
        let child = build_vi_string(k, v);
        str_table.extend_from_slice(&child);
        if idx + 1 < entries.len() {
            pad4(&mut str_table);
        }
    }
    let st_len = str_table.len() as u16;
    write_u16(&mut str_table, 0, st_len);

    // 2. StringFileInfo
    let mut sfi = Vec::new();
    push_u16(&mut sfi, 0);
    push_u16(&mut sfi, 0);
    push_u16(&mut sfi, 1);
    push_utf16_z(&mut sfi, "StringFileInfo");
    pad4(&mut sfi);
    sfi.extend_from_slice(&str_table);
    let sfi_len = sfi.len() as u16;
    write_u16(&mut sfi, 0, sfi_len);

    // 3. Var ("Translation" = 0x0409, 0x04B0)
    let mut var_block = Vec::new();
    push_u16(&mut var_block, 0);
    push_u16(&mut var_block, 4); // wValueLength = 4 bytes
    push_u16(&mut var_block, 0); // wType = 0 (binary)
    push_utf16_z(&mut var_block, "Translation");
    pad4(&mut var_block);
    push_u16(&mut var_block, 0x0409); // US English
    push_u16(&mut var_block, 0x04B0); // Unicode (1200)
    let vb_len = var_block.len() as u16;
    write_u16(&mut var_block, 0, vb_len);

    // 4. VarFileInfo
    let mut vfi = Vec::new();
    push_u16(&mut vfi, 0);
    push_u16(&mut vfi, 0);
    push_u16(&mut vfi, 1);
    push_utf16_z(&mut vfi, "VarFileInfo");
    pad4(&mut vfi);
    vfi.extend_from_slice(&var_block);
    let vfi_len = vfi.len() as u16;
    write_u16(&mut vfi, 0, vfi_len);

    // 5. VS_VERSIONINFO root + VS_FIXEDFILEINFO (52 bytes)
    let mut root = Vec::new();
    push_u16(&mut root, 0); // wLength placeholder
    push_u16(&mut root, 52); // wValueLength = sizeof(VS_FIXEDFILEINFO)
    push_u16(&mut root, 0); // wType = 0 (binary)
    push_utf16_z(&mut root, "VS_VERSION_INFO");
    pad4(&mut root);

    let ver_ms = ((major as u32) << 16) | (minor as u32);
    let ver_ls = ((patch as u32) << 16) | (build as u32);
    push_u32(&mut root, 0xFEEF_04BD); // dwSignature
    push_u32(&mut root, 0x0001_0000); // dwStrucVersion
    push_u32(&mut root, ver_ms); // dwFileVersionMS
    push_u32(&mut root, ver_ls); // dwFileVersionLS
    push_u32(&mut root, ver_ms); // dwProductVersionMS
    push_u32(&mut root, ver_ls); // dwProductVersionLS
    push_u32(&mut root, 0x0000_003F); // dwFileFlagsMask
    push_u32(&mut root, 0); // dwFileFlags
    push_u32(&mut root, 0x0004_0004); // dwFileOS = VOS_NT_WINDOWS32
    push_u32(&mut root, 0x0000_0001); // dwFileType = VFT_APP
    push_u32(&mut root, 0); // dwFileSubtype
    push_u32(&mut root, 0); // dwFileDateMS
    push_u32(&mut root, 0); // dwFileDateLS

    pad4(&mut root);
    root.extend_from_slice(&sfi);
    pad4(&mut root);
    root.extend_from_slice(&vfi);
    let root_len = root.len() as u16;
    write_u16(&mut root, 0, root_len);
    root
}

/// Builds the complete COFF object: headers, `.rsrc` data, relocations, section symbol.
fn build_coff(
    images: &[IconImage],
    group_icon: &[u8],
    version_info: &[u8],
    manifest: &[u8],
) -> Result<Vec<u8>, String> {
    let resource_count = images.len() + 3; // icons + group icon + version + manifest
    let lang_dirs = resource_count; // one language directory per resource id

    // Directory offsets are section-relative; type ids must be ascending (3, 14, 16, 24).
    let root_offset = 0usize;
    let type_icon_offset = 16 + 4 * 8;
    let type_icon_size = 16 + images.len() * 8;
    let type_group_offset = type_icon_offset + type_icon_size;
    let type_group_size = 16 + 8;
    let type_version_offset = type_group_offset + type_group_size;
    let type_version_size = 16 + 8;
    let type_manifest_offset = type_version_offset + type_version_size;
    let type_manifest_size = 16 + 8;
    let id_dirs_offset = type_manifest_offset + type_manifest_size;

    let icon_dir_offset = |index: usize| id_dirs_offset + index * 24;
    let group_dir_offset = id_dirs_offset + images.len() * 24;
    let version_dir_offset = group_dir_offset + 24;
    let manifest_dir_offset = version_dir_offset + 24;
    let data_entries_offset = id_dirs_offset + lang_dirs * 24;
    let data_offset = data_entries_offset + resource_count * 16;

    // Lay out the blobs in leaf order: icons (ids 1..N), group icon (id 1), version (id 1), manifest (id 1).
    let mut blob_offsets = Vec::with_capacity(resource_count);
    let mut cursor = data_offset;
    for image in images {
        blob_offsets.push((cursor, image.data.len()));
        cursor += align8(image.data.len());
    }
    blob_offsets.push((cursor, group_icon.len()));
    cursor += align8(group_icon.len());
    blob_offsets.push((cursor, version_info.len()));
    cursor += align8(version_info.len());
    blob_offsets.push((cursor, manifest.len()));
    cursor += align8(manifest.len());
    let section_data_size = cursor;

    let data_entry_offset = |index: usize| data_entries_offset + index * 16;

    let mut section = vec![0u8; section_data_size];

    // Root directory: four type entries in ascending numeric order.
    write_dir(
        &mut section,
        root_offset,
        &[
            (RT_ICON, 0x8000_0000 | type_icon_offset as u32),
            (RT_GROUP_ICON, 0x8000_0000 | type_group_offset as u32),
            (RT_VERSION, 0x8000_0000 | type_version_offset as u32),
            (RT_MANIFEST, 0x8000_0000 | type_manifest_offset as u32),
        ],
    );

    // RT_ICON -> id 1..N.
    let icon_entries: Vec<(u32, u32)> = (0..images.len())
        .map(|index| {
            (
                (index + 1) as u32,
                0x8000_0000 | icon_dir_offset(index) as u32,
            )
        })
        .collect();
    write_dir(&mut section, type_icon_offset, &icon_entries);

    // RT_GROUP_ICON / RT_VERSION / RT_MANIFEST -> id 1.
    write_dir(
        &mut section,
        type_group_offset,
        &[(1, 0x8000_0000 | group_dir_offset as u32)],
    );
    write_dir(
        &mut section,
        type_version_offset,
        &[(1, 0x8000_0000 | version_dir_offset as u32)],
    );
    write_dir(
        &mut section,
        type_manifest_offset,
        &[(1, 0x8000_0000 | manifest_dir_offset as u32)],
    );

    // Id directories -> one language entry pointing at a data entry.
    for index in 0..resource_count {
        write_dir(
            &mut section,
            id_dirs_offset + index * 24,
            &[(LANG_EN_US, data_entry_offset(index) as u32)],
        );
    }

    // Data entries (section-relative data offset + size).
    for (index, &(offset, size)) in blob_offsets.iter().enumerate() {
        let entry = data_entry_offset(index);
        write_u32(&mut section, entry, offset as u32);
        write_u32(&mut section, entry + 4, size as u32);
        write_u32(&mut section, entry + 8, 0); // code page
        write_u32(&mut section, entry + 12, 0); // reserved
    }

    // Blob payloads.
    for (index, image) in images.iter().enumerate() {
        let (offset, _) = blob_offsets[index];
        section[offset..offset + image.data.len()].copy_from_slice(&image.data);
    }
    let (group_offset, group_size) = blob_offsets[images.len()];
    section[group_offset..group_offset + group_size].copy_from_slice(group_icon);
    let (ver_offset, ver_size) = blob_offsets[images.len() + 1];
    section[ver_offset..ver_offset + ver_size].copy_from_slice(version_info);
    let (manifest_offset, manifest_size) = blob_offsets[images.len() + 2];
    section[manifest_offset..manifest_offset + manifest_size].copy_from_slice(manifest);

    // The relocation table fixes each data entry's section-relative OffsetToData into an RVA.
    let relocation_count = resource_count;
    let pointer_to_raw_data = COFF_HEADER_SIZE + SECTION_HEADER_SIZE;
    let pointer_to_relocations = pointer_to_raw_data + section_data_size;
    let pointer_to_symbol_table = pointer_to_relocations + relocation_count * COFF_RELOCATION_SIZE;
    let symbol_count = 1usize;
    let string_table_length = 4u32; // empty string table still carries its length field

    let mut object = Vec::with_capacity(
        pointer_to_symbol_table + symbol_count * COFF_SYMBOL_SIZE + string_table_length as usize,
    );

    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let (coff_machine, coff_reloc_addr32nb) = match arch.as_str() {
        "x86" => (IMAGE_FILE_MACHINE_I386, IMAGE_REL_I386_DIR32NB),
        "aarch64" => (IMAGE_FILE_MACHINE_ARM64, IMAGE_REL_ARM64_ADDR32NB),
        _ => (IMAGE_FILE_MACHINE_AMD64, IMAGE_REL_AMD64_ADDR32NB),
    };

    // IMAGE_FILE_HEADER.
    push_u16(&mut object, coff_machine);
    push_u16(&mut object, 1); // NumberOfSections
    push_u32(&mut object, 0); // TimeDateStamp
    push_u32(&mut object, pointer_to_symbol_table as u32);
    push_u32(&mut object, symbol_count as u32);
    push_u16(&mut object, 0); // SizeOfOptionalHeader
    push_u16(&mut object, 0x0104); // windres-compatible characteristics

    // IMAGE_SECTION_HEADER for .rsrc.
    let mut name = [0u8; 8];
    name[..5].copy_from_slice(b".rsrc");
    object.extend_from_slice(&name);
    push_u32(&mut object, 0); // VirtualSize
    push_u32(&mut object, 0); // VirtualAddress
    push_u32(&mut object, section_data_size as u32); // SizeOfRawData
    push_u32(&mut object, pointer_to_raw_data as u32);
    push_u32(&mut object, pointer_to_relocations as u32);
    push_u32(&mut object, 0); // PointerToLinenumbers
    push_u16(&mut object, relocation_count as u16);
    push_u16(&mut object, 0); // NumberOfLinenumbers
    push_u32(
        &mut object,
        IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ,
    );
    debug_assert_eq!(object.len(), pointer_to_raw_data);

    // Section raw data.
    object.extend_from_slice(&section);
    debug_assert_eq!(object.len(), pointer_to_relocations);

    // Relocations: one ADDR32NB per data-entry OffsetToData field, resolved against symbol 0.
    for index in 0..resource_count {
        push_u32(&mut object, data_entry_offset(index) as u32);
        push_u32(&mut object, 0); // symbol index 0 = .rsrc section symbol
        push_u16(&mut object, coff_reloc_addr32nb);
    }
    debug_assert_eq!(object.len(), pointer_to_symbol_table);

    // Section symbol (name fits in the 8-byte inline field).
    object.extend_from_slice(&name);
    push_u32(&mut object, 0); // Value
    push_u16(&mut object, 1); // SectionNumber
    push_u16(&mut object, 0); // Type
    object.push(3); // StorageClass = C_STAT (section)
    object.push(0); // NumberOfAuxSymbols
    debug_assert_eq!(object.len(), pointer_to_symbol_table + COFF_SYMBOL_SIZE);

    // String table header (no long names).
    push_u32(&mut object, string_table_length);

    Ok(object)
}

/// Writes an `IMAGE_RESOURCE_DIRECTORY` header plus `entries` (`(name_or_id, offset_to_data)`).
fn write_dir(buffer: &mut [u8], offset: usize, entries: &[(u32, u32)]) {
    write_u32(buffer, offset, 0); // Characteristics
    write_u32(buffer, offset + 4, 0); // TimeDateStamp
    write_u16(buffer, offset + 8, 0); // MajorVersion
    write_u16(buffer, offset + 10, 0); // MinorVersion
    write_u16(buffer, offset + 12, 0); // NumberOfNamedEntries
    write_u16(buffer, offset + 14, entries.len() as u16); // NumberOfIdEntries
    for (index, &(name_or_id, offset_to_data)) in entries.iter().enumerate() {
        let entry = offset + 16 + index * 8;
        write_u32(buffer, entry, name_or_id);
        write_u32(buffer, entry + 4, offset_to_data);
    }
}

fn align8(value: usize) -> usize {
    (value + 7) & !7
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn push_u16(buffer: &mut Vec<u8>, value: u16) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(buffer: &mut Vec<u8>, value: u32) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn write_u16(buffer: &mut [u8], offset: usize, value: u16) {
    buffer[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(buffer: &mut [u8], offset: usize, value: u32) {
    buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
