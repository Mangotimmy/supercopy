//! Optional Windows File History request and independent pre-overwrite versions.
//! The OS API enqueues a *user-wide* backup, without a per-file completion receipt.
//! Never treat a successful request as evidence of a recoverable previous file.

use crate::core::path_utils::{is_remote_url, to_extended_path, to_wide, wide_ptr};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{s, w, BSTR, HRESULT};
use windows::Win32::Foundation::{FreeLibrary, BOOL, HANDLE, HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Storage::FileHistory::{
    FhConfigMgr, IFhConfigMgr, FH_STATE_NO_ERROR, FH_STATE_RUNNING, FH_STATUS_ENABLED,
};
use windows::Win32::Storage::FileSystem::{
    CopyFileExW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    LPPROGRESS_ROUTINE_CALLBACK_REASON,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

pub const VERSION_DIRECTORY: &str = ".supercopy_versions";

/// Read-only probe for the current account. Run on a worker, as the target may be offline.
pub fn windows_backup_available() -> bool {
    // SAFETY: balance both S_OK and S_FALSE, leave an existing STA alone, and
    // release all COM references before uninitializing our apartment.
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        if init.is_err() && init != RPC_E_CHANGED_MODE {
            return false;
        }
        let result = (|| -> windows::core::Result<bool> {
            let manager: IFhConfigMgr = CoCreateInstance(&FhConfigMgr, None, CLSCTX_INPROC_SERVER)?;
            manager.LoadConfiguration()?;
            if manager.GetBackupStatus()? != FH_STATUS_ENABLED {
                return Ok(false);
            }
            let mut state = 0;
            let mut protected_until = BSTR::new();
            manager.QueryProtectionStatus(&mut state, &mut protected_until)?;
            Ok(state & !FH_STATE_RUNNING == FH_STATE_NO_ERROR)
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        result.unwrap_or(false)
    }
}

/// Requests a low-priority cycle. Never provisions a drive or changes backup policy.
pub fn request_windows_backup() -> Result<(), String> {
    if !windows_backup_available() {
        return Err("Windows File History is unavailable or unhealthy".into());
    }
    struct Module(HMODULE);
    impl Drop for Module {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
    type Open = unsafe extern "system" fn(BOOL, *mut HANDLE) -> HRESULT;
    type Start = unsafe extern "system" fn(HANDLE, BOOL) -> HRESULT;
    type Close = unsafe extern "system" fn(HANDLE) -> HRESULT;
    // SAFETY: signatures from FhSvcCtl.h, load exclusively from System32 and
    // keep the module alive until the pipe has been closed. No Win8 static import.
    unsafe {
        let module = Module(
            LoadLibraryExW(w!("fhsvcctl.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|e| e.to_string())?,
        );
        let open: Open = std::mem::transmute(
            GetProcAddress(module.0, s!("FhServiceOpenPipe")).ok_or("FhServiceOpenPipe")?,
        );
        let start: Start = std::mem::transmute(
            GetProcAddress(module.0, s!("FhServiceStartBackup")).ok_or("FhServiceStartBackup")?,
        );
        let close: Close = std::mem::transmute(
            GetProcAddress(module.0, s!("FhServiceClosePipe")).ok_or("FhServiceClosePipe")?,
        );
        let mut pipe = HANDLE::default();
        open(BOOL(1), &mut pipe).ok().map_err(|e| e.to_string())?;
        let result = start(pipe, BOOL(1));
        let _ = close(pipe);
        result.ok().map_err(|e| e.to_string())
    }
}

unsafe extern "system" fn copy_progress(
    _: i64,
    _: i64,
    _: i64,
    _: i64,
    _: u32,
    _: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _: HANDLE,
    _: HANDLE,
    data: *const std::ffi::c_void,
) -> u32 {
    // CopyFileExW calls synchronously while the cancellation token remains borrowed.
    u32::from(unsafe { &*data.cast::<AtomicBool>() }.load(Ordering::Acquire))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Version preservation cancelled".into())
    } else {
        Ok(())
    }
}

fn verified_digest(file: &mut File, cancel: &AtomicBool) -> Result<blake3::Hash, String> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        check_cancel(cancel)?;
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(hasher.finalize());
        }
        hasher.update(&buf[..n]);
    }
}

// Open the directory itself, not a junction target, and deny delete sharing
// until the version is complete. Never follow an existing version-store link.
pub(crate) fn pin_directory(path: &Path) -> Result<File, String> {
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = handle.metadata().map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Unsafe destination directory".into());
    }
    Ok(handle)
}

/// Preserve a regular local file before replacing it. Refuse concurrent writers
/// and reparse points. A hardlink is unsuitable because later writes would alter it.
pub fn identical_data(
    source: &str,
    destination: &str,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let open = |path: &str| {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(to_extended_path(path))
            .map_err(|e| e.to_string())
    };
    let mut src = open(source)?;
    let mut dst = open(destination)?;
    let sm = src.metadata().map_err(|e| e.to_string())?;
    let dm = dst.metadata().map_err(|e| e.to_string())?;
    if !sm.is_file()
        || !dm.is_file()
        || (sm.file_attributes() | dm.file_attributes()) & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    {
        return Ok(false);
    }
    Ok(sm.len() == dm.len()
        && verified_digest(&mut src, cancel)? == verified_digest(&mut dst, cancel)?)
}

pub fn preserve_previous(destination: &str, cancel: &AtomicBool) -> Result<PathBuf, String> {
    check_cancel(cancel)?;
    if is_remote_url(destination)
        || !Path::new(destination).is_absolute()
        || destination.contains('\0')
    {
        return Err("Expected an absolute filesystem path".into());
    }
    let original = PathBuf::from(to_extended_path(destination));
    let name = original.file_name().ok_or("Missing version filename")?;
    if name.to_string_lossy().contains(':')
        || original
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(VERSION_DIRECTORY))
    {
        return Err("Invalid version source".into());
    }
    let mut source = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&original)
        .map_err(|e| e.to_string())?;
    let meta = source.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("Only regular files can be versioned".into());
    }
    let root = original
        .parent()
        .ok_or("Missing version parent")?
        .join(VERSION_DIRECTORY);
    match fs::create_dir(&root) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.to_string()),
        _ => {}
    }
    let _root_guard = pin_directory(&root)?;
    let mut nonce = [0u8; 8];
    crate::core::remote::ssh::cng::random_bytes(&mut nonce)?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis();
    let version = root.join(format!("{timestamp}-{:016x}", u64::from_ne_bytes(nonce)));
    fs::create_dir(&version).map_err(|e| e.to_string())?;
    let saved = version.join(name);
    let outcome = (|| {
        let _version_guard = pin_directory(&version)?;
        let src = to_wide(&original.to_string_lossy());
        let dst = to_wide(&saved.to_string_lossy());
        // SAFETY: buffers and callback token outlive the synchronous call.
        // COPY_FILE_FAIL_IF_EXISTS prevents overwriting any pre-existing object.
        unsafe {
            CopyFileExW(
                wide_ptr(&src),
                wide_ptr(&dst),
                Some(copy_progress),
                Some((cancel as *const AtomicBool).cast()),
                None,
                1,
            )
        }
        .map_err(|e| e.to_string())?;
        let verification = (|| {
            let mut backup = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&saved)
                .map_err(|e| e.to_string())?;
            if verified_digest(&mut source, cancel)? != verified_digest(&mut backup, cancel)? {
                return Err("Previous version verification failed".to_string());
            }
            Ok(())
        })();
        if verification.is_err() {
            let _ = fs::remove_file(&saved);
        }
        verification
    })();
    if outcome.is_err() {
        let _ = fs::remove_dir(&version);
    }
    outcome.map(|_| saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_is_independent_and_never_replaces_prior_backups() {
        let dir = std::env::temp_dir().join(format!(
            "sc-history-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let original = dir.join("same-name.txt");
        let name = original.to_str().unwrap();
        fs::write(&original, b"v1").unwrap();
        assert!(preserve_previous(name, &AtomicBool::new(true)).is_err());
        assert!(!dir.join(VERSION_DIRECTORY).exists());
        let cancel = AtomicBool::new(false);
        let one = preserve_previous(name, &cancel).unwrap();
        fs::write(&original, b"v2").unwrap();
        let two = preserve_previous(name, &cancel).unwrap();
        fs::write(&original, b"v3").unwrap();
        assert_eq!(fs::read(&one).unwrap(), b"v1");
        assert_eq!(fs::read(&two).unwrap(), b"v2");
        assert!(preserve_previous(one.to_str().unwrap(), &cancel).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
