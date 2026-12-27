//! Native WinHTTP Google Drive API v3 bidirectional transfer engine for SuperCopy's
//! Google Account Mode (resumable chunked upload, folder listing, and zero-overwrite download).

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::net_transfer::google_account::{
    percent_encode, winhttp_request, winhttp_request_stream,
};
use crate::net_transfer::localsend::protocol::{escape_json, parse_json, JsonVal};
use crate::net_transfer::quick_share::{guess_mime_type_compat, safe_unique_dest_path};

const RESUMABLE_CHUNK_BYTES: usize = 4 * 1024 * 1024; // 4 MiB (multiple of Google's 256 KiB rule)

#[derive(Debug, Clone)]
pub struct GoogleDriveEndpoints {
    pub api_base: String,
}

impl Default for GoogleDriveEndpoints {
    fn default() -> Self {
        Self {
            api_base: "https://www.googleapis.com".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveFileEntry {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub modified_time: String,
    pub web_view_link: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveUploadedFile {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub web_view_link: String,
}

/// Finds or creates the top-level `folder_name` (default `"SuperCopy"`) in Google Drive.
pub fn ensure_supercopy_folder(
    endpoints: &GoogleDriveEndpoints,
    access_token: &str,
    folder_name: &str,
) -> Result<String, String> {
    let clean_name = if folder_name.trim().is_empty() {
        "SuperCopy"
    } else {
        folder_name.trim()
    };
    let escaped_q = clean_name.replace('\\', "\\\\").replace('\'', "\\'");
    let q = format!(
        "name='{}' and mimeType='application/vnd.google-apps.folder' and trashed=false",
        escaped_q
    );
    let list_url = format!(
        "{}/drive/v3/files?q={}&fields=files(id,name)&pageSize=1&spaces=drive",
        endpoints.api_base.trim_end_matches('/'),
        percent_encode(&q),
    );
    let auth = format!("Bearer {access_token}");
    let resp = winhttp_request("GET", &list_url, &[("Authorization", &auth)], None, 20_000)?;
    if (200..=299).contains(&resp.status) {
        if let Ok(val) = parse_json(&String::from_utf8_lossy(&resp.body)) {
            if let Some(files) = val.get("files").and_then(JsonVal::as_arr) {
                if let Some(id) = files
                    .first()
                    .and_then(|f| f.get("id"))
                    .and_then(JsonVal::as_str)
                {
                    if !id.is_empty() {
                        return Ok(id.to_owned());
                    }
                }
            }
        }
    } else {
        return Err(format!(
            "Google Drive folder lookup failed (HTTP {}): {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        ));
    }

    let create_url = format!(
        "{}/drive/v3/files?fields=id,name",
        endpoints.api_base.trim_end_matches('/')
    );
    let meta_json = format!(
        "{{\"name\":\"{}\",\"mimeType\":\"application/vnd.google-apps.folder\"}}",
        escape_json(clean_name)
    );
    let create_resp = winhttp_request(
        "POST",
        &create_url,
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json; charset=UTF-8"),
        ],
        Some(meta_json.as_bytes()),
        20_000,
    )?;
    if !(200..=299).contains(&create_resp.status) {
        return Err(format!(
            "Google Drive create folder failed (HTTP {}): {}",
            create_resp.status,
            String::from_utf8_lossy(&create_resp.body)
        ));
    }
    let val = parse_json(&String::from_utf8_lossy(&create_resp.body))?;
    val.get("id")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "Google Drive create folder response missing id".to_owned())
}

/// Lists non-trashed files inside `folder_id` (most recently modified first).
pub fn list_supercopy_files(
    endpoints: &GoogleDriveEndpoints,
    access_token: &str,
    folder_id: &str,
    page_size: usize,
) -> Result<Vec<DriveFileEntry>, String> {
    let q = format!(
        "'{}' in parents and trashed=false and mimeType!='application/vnd.google-apps.folder'",
        folder_id.replace('\'', "\\'")
    );
    let url = format!(
        "{}/drive/v3/files?q={}&orderBy=modifiedTime%20desc&pageSize={}&fields=files(id,name,mimeType,size,modifiedTime,webViewLink)",
        endpoints.api_base.trim_end_matches('/'),
        percent_encode(&q),
        page_size.clamp(1, 100),
    );
    let auth = format!("Bearer {access_token}");
    let resp = winhttp_request("GET", &url, &[("Authorization", &auth)], None, 20_000)?;
    if !(200..=299).contains(&resp.status) {
        return Err(format!(
            "Google Drive list files failed (HTTP {}): {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        ));
    }
    let val = parse_json(&String::from_utf8_lossy(&resp.body))?;
    let mut out = Vec::new();
    if let Some(arr) = val.get("files").and_then(JsonVal::as_arr) {
        for item in arr {
            let id = item
                .get("id")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_owned();
            let name = item
                .get("name")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_owned();
            if id.is_empty() || name.is_empty() {
                continue;
            }
            let mime_type = item
                .get("mimeType")
                .and_then(JsonVal::as_str)
                .unwrap_or("application/octet-stream")
                .to_owned();
            let size = item
                .get("size")
                .and_then(|v| match v {
                    JsonVal::Num(n) => (*n >= 0).then_some(*n as u64),
                    JsonVal::Str(s) => s.parse::<u64>().ok(),
                    _ => None,
                })
                .unwrap_or(0);
            let modified_time = item
                .get("modifiedTime")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_owned();
            let web_view_link = item
                .get("webViewLink")
                .and_then(JsonVal::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("https://drive.google.com/file/d/{id}/view"));
            out.push(DriveFileEntry {
                id,
                name,
                mime_type,
                size,
                modified_time,
                web_view_link,
            });
        }
    }
    Ok(out)
}

/// Uploads one or more local files into `folder_id` using Google Drive v3 Resumable Upload.
pub fn upload_files_resumable(
    endpoints: &GoogleDriveEndpoints,
    access_token: &str,
    folder_id: &str,
    files: &[PathBuf],
    on_progress: impl Fn(&str, u64, u64),
    cancel: &AtomicBool,
) -> Result<Vec<DriveUploadedFile>, String> {
    if files.is_empty() {
        return Err("No files selected for Google Drive upload".to_owned());
    }
    let mut total_bytes: u64 = 0;
    let mut file_sizes = Vec::with_capacity(files.len());
    for p in files {
        let m = fs::metadata(p).map_err(|e| format!("Cannot stat '{}': {e}", p.display()))?;
        if !m.is_file() {
            return Err(format!("Expected regular file: '{}'", p.display()));
        }
        total_bytes = total_bytes.saturating_add(m.len());
        file_sizes.push(m.len());
    }

    let auth = format!("Bearer {access_token}");
    let init_url = format!(
        "{}/upload/drive/v3/files?uploadType=resumable&fields=id,name,size,webViewLink",
        endpoints.api_base.trim_end_matches('/')
    );
    let mut uploaded = Vec::with_capacity(files.len());
    let mut sent_total: u64 = 0;
    let mut chunk_buf = vec![0u8; RESUMABLE_CHUNK_BYTES];

    for (path, &size) in files.iter().zip(file_sizes.iter()) {
        if cancel.load(Ordering::Acquire) {
            return Err("Google Drive upload cancelled".to_owned());
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let mime = guess_mime_type_compat(&name);
        let meta = format!(
            "{{\"name\":\"{}\",\"parents\":[\"{}\"]}}",
            escape_json(&name),
            escape_json(folder_id),
        );
        let size_s = size.to_string();
        let init_resp = winhttp_request(
            "POST",
            &init_url,
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json; charset=UTF-8"),
                ("X-Upload-Content-Type", mime),
                ("X-Upload-Content-Length", &size_s),
            ],
            Some(meta.as_bytes()),
            30_000,
        )?;
        if !(200..=299).contains(&init_resp.status) {
            return Err(format!(
                "Google Drive upload init failed for '{name}' (HTTP {}): {}",
                init_resp.status,
                String::from_utf8_lossy(&init_resp.body)
            ));
        }
        let upload_uri = init_resp
            .location
            .ok_or_else(|| format!("Google Drive upload init missing Location URI for '{name}'"))?;

        let mut f = File::open(path).map_err(|e| format!("Open '{}' failed: {e}", path.display()))?;
        let mut final_body = Vec::new();
        if size == 0 {
            let put_resp = winhttp_request(
                "PUT",
                &upload_uri,
                &[("Content-Type", mime)],
                Some(&[]),
                30_000,
            )?;
            if !(200..=299).contains(&put_resp.status) {
                return Err(format!(
                    "Google Drive empty file upload failed (HTTP {})",
                    put_resp.status
                ));
            }
            final_body = put_resp.body;
        } else {
            let mut offset: u64 = 0;
            while offset < size {
                if cancel.load(Ordering::Acquire) {
                    return Err("Google Drive upload cancelled".to_owned());
                }
                let mut filled = 0usize;
                while filled < chunk_buf.len() && offset + filled as u64 <= size {
                    let n = f
                        .read(&mut chunk_buf[filled..])
                        .map_err(|e| format!("Read '{}' failed: {e}", path.display()))?;
                    if n == 0 {
                        break;
                    }
                    filled += n;
                }
                if filled == 0 {
                    break;
                }
                let end_byte = offset + filled as u64 - 1;
                let range_hdr = format!("bytes {offset}-{end_byte}/{size}");
                let put_resp = winhttp_request(
                    "PUT",
                    &upload_uri,
                    &[
                        ("Content-Type", mime),
                        ("Content-Range", &range_hdr),
                    ],
                    Some(&chunk_buf[..filled]),
                    120_000,
                )?;
                offset += filled as u64;
                sent_total += filled as u64;
                on_progress(&name, sent_total, total_bytes.max(1));

                if put_resp.status == 308 {
                    continue;
                }
                if (200..=299).contains(&put_resp.status) {
                    final_body = put_resp.body;
                    break;
                }
                return Err(format!(
                    "Google Drive chunk upload failed for '{name}' (HTTP {}): {}",
                    put_resp.status,
                    String::from_utf8_lossy(&put_resp.body)
                ));
            }
        }

        let val = parse_json(&String::from_utf8_lossy(&final_body)).unwrap_or(JsonVal::Null);
        let id = val
            .get("id")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let web_view_link = val
            .get("webViewLink")
            .and_then(JsonVal::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if id.is_empty() {
                    "https://drive.google.com".to_owned()
                } else {
                    format!("https://drive.google.com/file/d/{id}/view")
                }
            });
        uploaded.push(DriveUploadedFile {
            id,
            name,
            size,
            web_view_link,
        });
    }

    Ok(uploaded)
}

/// Streams a Google Drive file into an atomic `.sc_part` staging file and commits it to a unique
/// non-overwriting path in `dest_dir`.
pub fn download_file_safe(
    endpoints: &GoogleDriveEndpoints,
    access_token: &str,
    entry: &DriveFileEntry,
    dest_dir: &Path,
    on_progress: impl Fn(&str, u64, u64),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let url = format!(
        "{}/drive/v3/files/{}?alt=media",
        endpoints.api_base.trim_end_matches('/'),
        percent_encode(&entry.id),
    );
    let auth = format!("Bearer {access_token}");
    let preview_dest = safe_unique_dest_path(dest_dir, &entry.name)?;
    let part_name = format!(
        ".{}.gdrive.sc_part",
        preview_dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
    );
    let part_path = dest_dir.join(part_name);
    let mut file = File::create(&part_path)
        .map_err(|e| format!("Cannot create Google Drive staging file: {e}"))?;
    let mut received: u64 = 0;

    let res = winhttp_request_stream(
        "GET",
        &url,
        &[("Authorization", &auth)],
        None,
        120_000,
        |chunk| {
            if cancel.load(Ordering::Acquire) {
                return Err("Google Drive download cancelled".to_owned());
            }
            file.write_all(chunk)
                .map_err(|e| format!("Write Google Drive download failed: {e}"))?;
            received = received.saturating_add(chunk.len() as u64);
            on_progress(&entry.name, received, entry.size.max(received).max(1));
            Ok(())
        },
    );
    match res {
        Ok((status, _)) if (200..=299).contains(&status) => {
            let _ = file.flush();
            drop(file);
            let final_path = safe_unique_dest_path(dest_dir, &entry.name)?;
            fs::rename(&part_path, &final_path).map_err(|e| {
                let _ = fs::remove_file(&part_path);
                format!("Commit Google Drive file failed: {e}")
            })?;
            Ok(final_path)
        }
        Ok((status, _)) => {
            drop(file);
            let _ = fs::remove_file(&part_path);
            Err(format!("Google Drive download failed (HTTP {status})"))
        }
        Err(e) => {
            drop(file);
            let _ = fs::remove_file(&part_path);
            Err(e)
        }
    }
}
