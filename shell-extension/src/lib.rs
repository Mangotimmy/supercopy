//! An optional Explorer right-drag Copy Here command. No transfer code runs inside Explorer.
#![cfg(windows)]

use std::{
    cell::RefCell,
    ffi::c_void,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows::{
    core::{implement, w, Error, Interface, Result, GUID, HRESULT, PCWSTR, PSTR},
    Win32::{
        Foundation::{
            BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, ERROR_FILE_NOT_FOUND,
            E_INVALIDARG, E_NOTIMPL, E_POINTER, HMODULE, S_FALSE, S_OK,
        },
        Globalization::GetUserDefaultUILanguage,
        System::{
            Com::{
                IClassFactory, IClassFactory_Impl, IDataObject, DVASPECT_CONTENT, FORMATETC,
                TYMED_HGLOBAL,
            },
            LibraryLoader::{
                GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            },
            Ole::{ReleaseStgMedium, CF_HDROP},
            Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, REG_SZ},
        },
        UI::{
            Shell::{
                Common::ITEMIDLIST, DragQueryFileW, IContextMenu, IContextMenu_Impl, IShellExtInit,
                IShellExtInit_Impl, SHChangeNotify, SHGetPathFromIDListW, CMF_DEFAULTONLY,
                CMINVOKECOMMANDINFO, HDROP, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
            },
            WindowsAndMessaging::{InsertMenuW, HMENU, MF_BYPOSITION, MF_STRING},
        },
    },
};

const CLSID: GUID = GUID::from_u128(0xa61e7318_4ea2_4fa2_8117_5cd9d4a934f8);
const CLSID_TEXT: PCWSTR = w!("{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}");
const CLASS_KEY: PCWSTR = w!("Software\\Classes\\CLSID\\{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}");
const SERVER_KEY: PCWSTR =
    w!("Software\\Classes\\CLSID\\{A61E7318-4EA2-4FA2-8117-5CD9D4A934F8}\\InprocServer32");
const HANDLER_KEY: PCWSTR =
    w!("Software\\Classes\\Directory\\shellex\\DragDropHandlers\\SuperCopy");

#[derive(Default)]
struct Selection {
    sources: Vec<PathBuf>,
    destination: PathBuf,
}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static LOCKED: AtomicUsize = AtomicUsize::new(0);

struct ServerLifetime;

impl Default for ServerLifetime {
    fn default() -> Self {
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for ServerLifetime {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

#[implement(IShellExtInit, IContextMenu)]
#[derive(Default)]
struct DragMenu {
    selection: RefCell<Selection>,
    _lifetime: ServerLifetime,
}

fn from_wide(buffer: &[u16]) -> PathBuf {
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    PathBuf::from(std::ffi::OsString::from_wide(&buffer[..end]))
}

impl IShellExtInit_Impl for DragMenu_Impl {
    fn Initialize(
        &self,
        folder: *const ITEMIDLIST,
        object: Option<&IDataObject>,
        _: HKEY,
    ) -> Result<()> {
        *self.selection.borrow_mut() = Selection::default();
        let object = object.ok_or(E_INVALIDARG)?;
        let mut buffer = [0u16; 260];
        if folder.is_null() || !unsafe { SHGetPathFromIDListW(folder, &mut buffer) }.as_bool() {
            return Err(E_INVALIDARG.into());
        }
        let destination = from_wide(&buffer);
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        };
        let mut medium = unsafe { object.GetData(&format)? };
        let result = (|| {
            if medium.tymed != TYMED_HGLOBAL.0 as u32 {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            let drop = unsafe { HDROP(medium.u.hGlobal.0) };
            let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
            let mut sources = Vec::new();
            let mut units = destination.as_os_str().len();
            for index in 0..count {
                let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
                units = units.saturating_add(length + 4);
                // Bound allocations and leave space for the executable and command switches.
                if length == 0 || units > 29_000 {
                    return Err(E_INVALIDARG.into());
                }
                let mut name = vec![0; length + 1];
                if unsafe { DragQueryFileW(drop, index, Some(&mut name)) } as usize != length {
                    return Err(E_INVALIDARG.into());
                }
                let source = from_wide(&name);
                if !source.is_absolute() {
                    return Err(E_INVALIDARG.into());
                }
                sources.push(source);
            }
            if sources.is_empty() || !destination.is_absolute() {
                return Err(E_INVALIDARG.into());
            }
            *self.selection.borrow_mut() = Selection {
                sources,
                destination,
            };
            Ok(())
        })();
        unsafe { ReleaseStgMedium(&mut medium) };
        result
    }
}

fn copy_here_label() -> PCWSTR {
    let language = unsafe { GetUserDefaultUILanguage() };
    match language {
        0x0404 | 0x0c04 | 0x1404 => w!("使用 SuperCopy 複製到這裡"),
        0x0804 | 0x1004 => w!("使用 SuperCopy 复制到这里"),
        value if value & 0x03ff == 0x11 => w!("SuperCopy でここにコピー"),
        value if value & 0x03ff == 0x07 => w!("Mit SuperCopy hierher kopieren"),
        _ => w!("Copy here with SuperCopy"),
    }
}

impl IContextMenu_Impl for DragMenu_Impl {
    fn QueryContextMenu(
        &self,
        menu: HMENU,
        index: u32,
        first: u32,
        last: u32,
        flags: u32,
    ) -> Result<()> {
        if flags & CMF_DEFAULTONLY != 0
            || first > last
            || self.selection.borrow().sources.is_empty()
        {
            return Ok(());
        }
        unsafe {
            InsertMenuW(
                menu,
                index,
                MF_BYPOSITION | MF_STRING,
                first as usize,
                copy_here_label(),
            )?
        };
        // The projection converts both variants to HRESULT. A successful value of 1
        // tells Explorer that the extension used one command ID.
        Err(Error::from_hresult(HRESULT(1)))
    }

    fn InvokeCommand(&self, info: *const CMINVOKECOMMANDINFO) -> Result<()> {
        let info = unsafe { info.as_ref() }.ok_or(E_POINTER)?;
        if info.lpVerb.0 as usize != 0 {
            return Err(E_INVALIDARG.into());
        }
        let selection = self.selection.borrow();
        if selection.sources.is_empty() {
            return Err(E_INVALIDARG.into());
        }
        let executable = module_path()?.with_file_name("SuperCopy.exe");
        Command::new(executable)
            .arg("--confirm")
            .arg("--dest")
            .arg(&selection.destination)
            .arg("--sources")
            .args(&selection.sources)
            .spawn()
            .map_err(|error| {
                Error::from_hresult(HRESULT::from_win32(error.raw_os_error().unwrap_or(1) as u32))
            })?;
        Ok(())
    }

    fn GetCommandString(&self, _: usize, _: u32, _: *const u32, _: PSTR, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
#[derive(Default)]
struct Factory {
    _lifetime: ServerLifetime,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Option<&windows_core::IUnknown>,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> Result<()> {
        if iid.is_null() || object.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            object.write(std::ptr::null_mut());
        }
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let instance: IShellExtInit = DragMenu::default().into();
        unsafe { instance.query(iid, object).ok() }
    }
    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            LOCKED.fetch_add(1, Ordering::AcqRel);
        } else {
            let _ = LOCKED.fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                count.checked_sub(1)
            });
        }
        Ok(())
    }
}

fn module_path() -> Result<PathBuf> {
    let mut module = HMODULE::default();
    let mut path = vec![0; 32_768];
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(DllGetClassObject as *const () as *const u16),
            &mut module,
        )?;
        let length = GetModuleFileNameW(module, &mut path) as usize;
        if length == 0 || length >= path.len() {
            return Err(Error::from_win32());
        }
        Ok(from_wide(&path[..length]))
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    iid: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    if class.is_null() || iid.is_null() || object.is_null() {
        return E_POINTER;
    }
    object.write(std::ptr::null_mut());
    if *class != CLSID {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = Factory::default().into();
    factory.query(iid, object)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if ACTIVE.load(Ordering::Acquire) == 0 && LOCKED.load(Ordering::Acquire) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

fn register_value(key: PCWSTR, name: PCWSTR, value: &[u16]) -> Result<()> {
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            std::mem::size_of_val(value) as u32,
        )
        .ok()
    }
}

#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    use std::os::windows::ffi::OsStrExt;
    let result = (|| -> Result<()> {
        let path = module_path()?;
        if !path.with_file_name("SuperCopy.exe").is_file() {
            return Err(E_INVALIDARG.into());
        }
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        register_value(SERVER_KEY, PCWSTR::null(), &wide)?;
        register_value(
            SERVER_KEY,
            w!("ThreadingModel"),
            &"Apartment\0".encode_utf16().collect::<Vec<_>>(),
        )?;
        let clsid: Vec<_> = unsafe { CLSID_TEXT.as_wide() }
            .iter()
            .copied()
            .chain([0])
            .collect();
        register_value(HANDLER_KEY, PCWSTR::null(), &clsid)?;
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        Ok(())
    })();
    result.into()
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    for key in [HANDLER_KEY, CLASS_KEY] {
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key) };
        if status != ERROR_FILE_NOT_FOUND {
            if let Err(error) = status.ok() {
                return error.code();
            }
        }
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    S_OK
}
