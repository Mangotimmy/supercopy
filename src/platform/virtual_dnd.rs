//! Cross-Network Virtual File Drag-and-Drop (`src/platform/virtual_dnd.rs`) — Tier 3 Feature T3-1.
//!
//! Zero external crates, zero `Cargo.toml` changes, Windows 7 SP1+ compatible
//! (`IDataObject` + `IStream` + `IDropSource` + `DoDragDrop`).
//!
//! Enables dragging remote/un-downloaded P2P files out of SuperCopy directly onto Windows Explorer,
//! Desktop, Discord, or media editors with **0 bytes pre-downloaded**:
//! - Advertises `CFSTR_FILEDESCRIPTORW` (`FILEGROUPDESCRIPTORW`) describing each remote file name & size.
//! - Advertises `CFSTR_FILECONTENTS` (`TYMED_ISTREAM`) indexed by `FORMATETC.lindex`.
//! - When the user drops onto the target app, Windows queries `GetData(CFSTR_FILECONTENTS, lindex)`
//!   and receives a lazy [`LazyVirtualStream`] (`IStream`) that invokes the caller-supplied byte
//!   reader closure on demand (e.g. pulling P2P chunks over the active `v3` share-code channel).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use windows::core::{implement, Error, GUID, HRESULT, Interface, PCWSTR, PWSTR, Result};
use windows::Win32::Foundation::{
    BOOL, DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL,
    E_OUTOFMEMORY, E_POINTER, FILETIME, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, STG_E_ACCESSDENIED,
    S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    IDataObject, ISequentialStream_Impl, IStream, IStream_Impl, DVASPECT_CONTENT, FORMATETC,
    LOCKTYPE, STATFLAG, STATSTG, STGC, STGM_READ, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END,
    STREAM_SEEK_SET, STGTY_STREAM, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, DROPEFFECT, DROPEFFECT_COPY,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{FD_FILESIZE, FILEDESCRIPTORW, FILEGROUPDESCRIPTORW};

use crate::core::path_utils::to_wide;

/// Lazy range reader invoked when the drop target reads `(offset, max_len)` from a virtual file.
pub type VirtualRangeFetcher =
    Arc<dyn Fn(u64, usize) -> std::result::Result<Vec<u8>, String> + Send + Sync>;

/// Descriptor for one virtual remote file offered via `IDataObject`.
#[derive(Clone)]
pub struct VirtualFileDescriptor {
    /// Relative filename (e.g. `"report.pdf"` or `"folder\\video.mp4"`).
    pub name: String,
    pub size: u64,
    pub fetcher: VirtualRangeFetcher,
}

/// Registers (or retrieves) the Win32 clipboard format ID for `FileGroupDescriptorW`.
pub fn cf_file_group_descriptor_w() -> u16 {
    let w = to_wide("FileGroupDescriptorW");
    unsafe { RegisterClipboardFormatW(PCWSTR::from_raw(w.as_ptr())) as u16 }
}

/// Registers (or retrieves) the Win32 clipboard format ID for `FileContents`.
pub fn cf_file_contents() -> u16 {
    let w = to_wide("FileContents");
    unsafe { RegisterClipboardFormatW(PCWSTR::from_raw(w.as_ptr())) as u16 }
}

// ---------------------------------------------------------------------------
// Lazy COM IStream (`LazyVirtualStream`)
// ---------------------------------------------------------------------------

/// Lazy read-only COM [`IStream`] that fetches bytes on demand via [`VirtualRangeFetcher`].
#[implement(IStream)]
pub struct LazyVirtualStream {
    name: String,
    size: u64,
    pos: AtomicU64,
    fetcher: VirtualRangeFetcher,
}

impl LazyVirtualStream {
    pub fn new(name: String, size: u64, fetcher: VirtualRangeFetcher) -> IStream {
        Self {
            name,
            size,
            pos: AtomicU64::new(0),
            fetcher,
        }
        .into()
    }
}

impl ISequentialStream_Impl for LazyVirtualStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_INVALIDARG;
        }
        let cur = self.pos.load(Ordering::SeqCst);
        if cur >= self.size || cb == 0 {
            if !pcbread.is_null() {
                unsafe { *pcbread = 0 };
            }
            return S_FALSE;
        }
        let want = (cb as u64).min(self.size - cur) as usize;
        match (self.fetcher)(cur, want) {
            Ok(bytes) => {
                let n = bytes.len().min(want);
                unsafe {
                    if n > 0 {
                        core::ptr::copy_nonoverlapping(bytes.as_ptr(), pv as *mut u8, n);
                    }
                    if !pcbread.is_null() {
                        *pcbread = n as u32;
                    }
                }
                self.pos.fetch_add(n as u64, Ordering::SeqCst);
                if (n as u32) < cb {
                    S_FALSE
                } else {
                    S_OK
                }
            }
            Err(_) => E_FAIL,
        }
    }

    fn Write(&self, _pv: *const c_void, _cb: u32, _pcbwritten: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for LazyVirtualStream_Impl {
    fn Seek(&self, dlibmove: i64, dworigin: STREAM_SEEK, plibnewposition: *mut u64) -> Result<()> {
        let base: i128 = match dworigin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.pos.load(Ordering::SeqCst) as i128,
            STREAM_SEEK_END => self.size as i128,
            _ => return Err(Error::from(E_INVALIDARG)),
        };
        let next = base + dlibmove as i128;
        if next < 0 {
            return Err(Error::from(E_INVALIDARG));
        }
        let next_u64 = (next as u64).min(self.size);
        self.pos.store(next_u64, Ordering::SeqCst);
        if !plibnewposition.is_null() {
            unsafe { *plibnewposition = next_u64 };
        }
        Ok(())
    }

    fn SetSize(&self, _libnewsize: u64) -> Result<()> {
        Err(Error::from(STG_E_ACCESSDENIED))
    }

    fn CopyTo(
        &self,
        pstm: Option<&IStream>,
        cb: u64,
        pcbread: *mut u64,
        pcbwritten: *mut u64,
    ) -> Result<()> {
        let Some(dst) = pstm else {
            return Err(Error::from(E_INVALIDARG));
        };
        let mut remaining = cb;
        let mut total_read = 0u64;
        let mut total_written = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        while remaining > 0 {
            let cur = self.pos.load(Ordering::SeqCst);
            if cur >= self.size {
                break;
            }
            let want = remaining.min(buf.len() as u64).min(self.size - cur) as usize;
            let chunk = (self.fetcher)(cur, want).map_err(|_| Error::from(E_FAIL))?;
            if chunk.is_empty() {
                break;
            }
            let n = chunk.len().min(want);
            buf[..n].copy_from_slice(&chunk[..n]);
            self.pos.fetch_add(n as u64, Ordering::SeqCst);
            total_read += n as u64;
            let mut written = 0u32;
            let hr = unsafe { dst.Write(buf.as_ptr() as *const c_void, n as u32, Some(&mut written)) };
            if hr.is_err() {
                return Err(Error::from(hr));
            }
            total_written += written as u64;
            remaining = remaining.saturating_sub(n as u64);
        }
        unsafe {
            if !pcbread.is_null() {
                *pcbread = total_read;
            }
            if !pcbwritten.is_null() {
                *pcbwritten = total_written;
            }
        }
        Ok(())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: &LOCKTYPE) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn UnlockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: u32) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> Result<()> {
        if pstatstg.is_null() {
            return Err(Error::from(E_INVALIDARG));
        }
        unsafe {
            *pstatstg = STATSTG {
                pwcsName: PWSTR::null(),
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.size,
                mtime: FILETIME::default(),
                ctime: FILETIME::default(),
                atime: FILETIME::default(),
                grfMode: STGM_READ,
                grfLocksSupported: 0,
                clsid: Default::default(),
                grfStateBits: 0,
                reserved: 0,
            };
        }
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        let cloned = LazyVirtualStream {
            name: self.name.clone(),
            size: self.size,
            pos: AtomicU64::new(self.pos.load(Ordering::SeqCst)),
            fetcher: Arc::clone(&self.fetcher),
        };
        Ok(cloned.into())
    }
}

// ---------------------------------------------------------------------------
// ABI-Exact Win32 COM IDataObject (`VirtualFileDataObject`)
// ---------------------------------------------------------------------------

/// ABI-exact Win32 `STGMEDIUM` (`objidl.h`) so `Cargo.toml` requires zero extra features.
#[repr(C)]
pub struct RawStgMedium {
    pub tymed: u32,
    pub handle_or_ptr: *mut c_void,
    pub punk_for_release: *mut c_void,
}

#[link(name = "ole32")]
extern "system" {
    pub fn ReleaseStgMedium(pmedium: *mut RawStgMedium);
}

#[repr(C)]
struct RawIDataObjectVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut RawStgMedium) -> HRESULT,
    get_data_here: unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut RawStgMedium) -> HRESULT,
    query_get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC) -> HRESULT,
    get_canonical_format_etc: unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut FORMATETC) -> HRESULT,
    set_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC, *const RawStgMedium, BOOL) -> HRESULT,
    enum_format_etc: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    d_advise: unsafe extern "system" fn(*mut c_void, *const FORMATETC, u32, *mut c_void, *mut u32) -> HRESULT,
    d_unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    enum_d_advise: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct VirtualDataObjectCom {
    vtbl: *const RawIDataObjectVtbl,
    ref_count: AtomicU32,
    files: Vec<VirtualFileDescriptor>,
    cf_desc: u16,
    cf_contents: u16,
}

static VIRTUAL_DATA_OBJECT_VTBL: RawIDataObjectVtbl = RawIDataObjectVtbl {
    query_interface: vdo_query_interface,
    add_ref: vdo_add_ref,
    release: vdo_release,
    get_data: vdo_get_data,
    get_data_here: vdo_get_data_here,
    query_get_data: vdo_query_get_data,
    get_canonical_format_etc: vdo_get_canonical_format_etc,
    set_data: vdo_set_data,
    enum_format_etc: vdo_enum_format_etc,
    d_advise: vdo_d_advise,
    d_unadvise: vdo_d_unadvise,
    enum_d_advise: vdo_enum_d_advise,
};

unsafe extern "system" fn vdo_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = core::ptr::null_mut();
    if riid.is_null() {
        return E_INVALIDARG;
    }
    let iid = *riid;
    if iid == windows::core::IUnknown::IID || iid == IDataObject::IID {
        vdo_add_ref(this);
        *ppv = this;
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn vdo_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const VirtualDataObjectCom);
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn vdo_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const VirtualDataObjectCom);
    let prev = obj.ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this as *mut VirtualDataObjectCom));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn vdo_get_data(
    this: *mut c_void,
    pformatetc: *const FORMATETC,
    pmedium: *mut RawStgMedium,
) -> HRESULT {
    if pformatetc.is_null() || pmedium.is_null() {
        return E_INVALIDARG;
    }
    let obj = &*(this as *const VirtualDataObjectCom);
    let fmt = &*pformatetc;
    if fmt.dwAspect != DVASPECT_CONTENT.0 {
        return DV_E_FORMATETC;
    }

    if fmt.cfFormat == obj.cf_desc {
        if (fmt.tymed & TYMED_HGLOBAL.0 as u32) == 0 {
            return DV_E_TYMED;
        }
        return match build_file_group_descriptor_hglobal(&obj.files) {
            Ok(hglobal) => {
                *pmedium = RawStgMedium {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    handle_or_ptr: hglobal.0,
                    punk_for_release: core::ptr::null_mut(),
                };
                S_OK
            }
            Err(e) => e.code(),
        };
    }

    if fmt.cfFormat == obj.cf_contents {
        if (fmt.tymed & TYMED_ISTREAM.0 as u32) == 0 {
            return DV_E_TYMED;
        }
        let idx = if fmt.lindex < 0 { 0usize } else { fmt.lindex as usize };
        let Some(file) = obj.files.get(idx) else {
            return DV_E_LINDEX;
        };
        let stream = LazyVirtualStream::new(file.name.clone(), file.size, Arc::clone(&file.fetcher));
        // Transfer 1 COM reference into STGMEDIUM.pstm (caller releases via ReleaseStgMedium).
        let raw_stm = stream.into_raw();
        *pmedium = RawStgMedium {
            tymed: TYMED_ISTREAM.0 as u32,
            handle_or_ptr: raw_stm,
            punk_for_release: core::ptr::null_mut(),
        };
        return S_OK;
    }

    DV_E_FORMATETC
}

unsafe extern "system" fn vdo_get_data_here(
    _this: *mut c_void,
    _pformatetc: *const FORMATETC,
    _pmedium: *mut RawStgMedium,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn vdo_query_get_data(
    this: *mut c_void,
    pformatetc: *const FORMATETC,
) -> HRESULT {
    if pformatetc.is_null() {
        return E_INVALIDARG;
    }
    let obj = &*(this as *const VirtualDataObjectCom);
    let fmt = &*pformatetc;
    if fmt.dwAspect != DVASPECT_CONTENT.0 {
        return DV_E_FORMATETC;
    }
    if fmt.cfFormat == obj.cf_desc && (fmt.tymed & TYMED_HGLOBAL.0 as u32) != 0 {
        return S_OK;
    }
    if fmt.cfFormat == obj.cf_contents && (fmt.tymed & TYMED_ISTREAM.0 as u32) != 0 {
        let idx = if fmt.lindex < 0 { 0usize } else { fmt.lindex as usize };
        if idx < obj.files.len() {
            return S_OK;
        }
        return DV_E_LINDEX;
    }
    DV_E_FORMATETC
}

unsafe extern "system" fn vdo_get_canonical_format_etc(
    _this: *mut c_void,
    _in_fmt: *const FORMATETC,
    out_fmt: *mut FORMATETC,
) -> HRESULT {
    if !out_fmt.is_null() {
        (*out_fmt).ptd = core::ptr::null_mut();
    }
    DATA_S_SAMEFORMATETC
}

unsafe extern "system" fn vdo_set_data(
    _this: *mut c_void,
    _pformatetc: *const FORMATETC,
    _pmedium: *const RawStgMedium,
    _frelease: BOOL,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn vdo_enum_format_etc(
    _this: *mut c_void,
    _dwdirection: u32,
    ppenum: *mut *mut c_void,
) -> HRESULT {
    if !ppenum.is_null() {
        *ppenum = core::ptr::null_mut();
    }
    E_NOTIMPL
}

unsafe extern "system" fn vdo_d_advise(
    _this: *mut c_void,
    _pformatetc: *const FORMATETC,
    _advf: u32,
    _padvsink: *mut c_void,
    _pdwconnection: *mut u32,
) -> HRESULT {
    OLE_E_ADVISENOTSUPPORTED
}

unsafe extern "system" fn vdo_d_unadvise(_this: *mut c_void, _dwconnection: u32) -> HRESULT {
    OLE_E_ADVISENOTSUPPORTED
}

unsafe extern "system" fn vdo_enum_d_advise(
    _this: *mut c_void,
    ppenum: *mut *mut c_void,
) -> HRESULT {
    if !ppenum.is_null() {
        *ppenum = core::ptr::null_mut();
    }
    OLE_E_ADVISENOTSUPPORTED
}

/// Constructs an ABI-valid COM [`IDataObject`] offering virtual remote files (`CFSTR_FILEDESCRIPTORW`
/// + lazy `CFSTR_FILECONTENTS` `IStream`).
pub fn create_virtual_data_object(files: Vec<VirtualFileDescriptor>) -> IDataObject {
    let boxed = Box::new(VirtualDataObjectCom {
        vtbl: &VIRTUAL_DATA_OBJECT_VTBL,
        ref_count: AtomicU32::new(1),
        files,
        cf_desc: cf_file_group_descriptor_w(),
        cf_contents: cf_file_contents(),
    });
    let raw = Box::into_raw(boxed) as *mut c_void;
    unsafe { IDataObject::from_raw(raw) }
}

/// Standard COM [`IDropSource`] for OLE [`DoDragDrop`].
#[implement(IDropSource)]
pub struct VirtualDropSource;

impl VirtualDropSource {
    pub fn new() -> IDropSource {
        Self.into()
    }
}

impl IDropSource_Impl for VirtualDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Launches a synchronous OLE drag-and-drop session carrying virtual remote files (`DoDragDrop`).
pub fn start_virtual_drag_drop(files: Vec<VirtualFileDescriptor>) -> Result<DROPEFFECT> {
    if files.is_empty() {
        return Err(Error::from(E_INVALIDARG));
    }
    let data_obj = create_virtual_data_object(files);
    let drop_src = VirtualDropSource::new();
    let mut effect = DROPEFFECT(0);
    let hr = unsafe { DoDragDrop(&data_obj, &drop_src, DROPEFFECT_COPY, &mut effect) };
    if hr.is_ok() {
        Ok(effect)
    } else {
        Err(Error::from(hr))
    }
}

fn build_file_group_descriptor_hglobal(files: &[VirtualFileDescriptor]) -> Result<HGLOBAL> {
    let count = files.len();
    let total_bytes = std::mem::size_of::<u32>()
        + count.saturating_mul(std::mem::size_of::<FILEDESCRIPTORW>());
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, total_bytes)?;
        let ptr = GlobalLock(hglobal) as *mut u8;
        if ptr.is_null() {
            return Err(Error::from(E_OUTOFMEMORY));
        }
        core::ptr::write_bytes(ptr, 0, total_bytes);
        let group = &mut *(ptr as *mut FILEGROUPDESCRIPTORW);
        group.cItems = count as u32;

        let base_desc_ptr = core::ptr::addr_of_mut!(group.fgd) as *mut FILEDESCRIPTORW;
        for (i, file) in files.iter().enumerate() {
            let mut desc = FILEDESCRIPTORW::default();
            desc.dwFlags = FD_FILESIZE.0 as u32;
            desc.nFileSizeHigh = (file.size >> 32) as u32;
            desc.nFileSizeLow = (file.size & 0xFFFF_FFFF) as u32;
            let wide: Vec<u16> = file.name.replace('/', "\\").encode_utf16().collect();
            let mut name_buf = [0u16; 260];
            let n = wide.len().min(name_buf.len() - 1);
            name_buf[..n].copy_from_slice(&wide[..n]);
            desc.cFileName = name_buf;
            core::ptr::write_unaligned(base_desc_ptr.add(i), desc);
        }
        let _ = GlobalUnlock(hglobal);
        Ok(hglobal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn virtual_data_object_offers_descriptor_and_fetches_stream_lazily() {
        let fetch_calls = Arc::new(AtomicUsize::new(0));
        let fetch_calls_bg = Arc::clone(&fetch_calls);
        let payload = Arc::new(b"Lazy P2P virtual file dropped straight into Explorer!".to_vec());
        let payload_bg = Arc::clone(&payload);

        let data_obj = create_virtual_data_object(vec![VirtualFileDescriptor {
            name: "remote/demo.txt".to_string(),
            size: payload.len() as u64,
            fetcher: Arc::new(move |offset, len| {
                fetch_calls_bg.fetch_add(1, Ordering::SeqCst);
                let s = (offset as usize).min(payload_bg.len());
                let e = s.saturating_add(len).min(payload_bg.len());
                Ok(payload_bg[s..e].to_vec())
            }),
        }]);

        // Before Explorer drops, 0 bytes fetched!
        assert_eq!(fetch_calls.load(Ordering::SeqCst), 0);

        let raw_obj = data_obj.as_raw();
        let vtbl = unsafe { &*(*(raw_obj as *const *const RawIDataObjectVtbl)) };

        let fmt_desc = FORMATETC {
            cfFormat: cf_file_group_descriptor_w(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        unsafe {
            assert_eq!((vtbl.query_get_data)(raw_obj, &fmt_desc), S_OK);
            let mut med = RawStgMedium {
                tymed: 0,
                handle_or_ptr: core::ptr::null_mut(),
                punk_for_release: core::ptr::null_mut(),
            };
            assert_eq!((vtbl.get_data)(raw_obj, &fmt_desc, &mut med), S_OK);
            let hglobal = HGLOBAL(med.handle_or_ptr);
            let ptr = GlobalLock(hglobal) as *const FILEGROUPDESCRIPTORW;
            assert!(!ptr.is_null());
            let c_items = core::ptr::addr_of!((*ptr).cItems).read_unaligned();
            let first_desc = core::ptr::addr_of!((*ptr).fgd).cast::<FILEDESCRIPTORW>().read_unaligned();
            let fsize = first_desc.nFileSizeLow;
            assert_eq!(c_items, 1);
            assert_eq!(fsize as usize, payload.len());
            let _ = GlobalUnlock(hglobal);
            ReleaseStgMedium(&mut med);
        }
        // Still 0 bytes fetched after reading descriptor!
        assert_eq!(fetch_calls.load(Ordering::SeqCst), 0);

        // Simulate Explorer drop: request CFSTR_FILECONTENTS IStream for index 0.
        let fmt_contents = FORMATETC {
            cfFormat: cf_file_contents(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: 0,
            tymed: TYMED_ISTREAM.0 as u32,
        };
        unsafe {
            assert_eq!((vtbl.query_get_data)(raw_obj, &fmt_contents), S_OK);
            let mut med = RawStgMedium {
                tymed: 0,
                handle_or_ptr: core::ptr::null_mut(),
                punk_for_release: core::ptr::null_mut(),
            };
            assert_eq!((vtbl.get_data)(raw_obj, &fmt_contents, &mut med), S_OK);
            assert_eq!(med.tymed, TYMED_ISTREAM.0 as u32);
            let stream = IStream::from_raw(med.handle_or_ptr);
            let mut stat = STATSTG::default();
            stream
                .Stat(&mut stat, windows::Win32::System::Com::STATFLAG_NONAME)
                .expect("Stat");
            assert_eq!(stat.cbSize as usize, payload.len());

            let mut out = vec![0u8; payload.len()];
            let mut read_bytes = 0u32;
            let hr = stream.Read(
                out.as_mut_ptr() as *mut c_void,
                out.len() as u32,
                Some(&mut read_bytes),
            );
            assert!(hr.is_ok());
            assert_eq!(read_bytes as usize, payload.len());
            assert_eq!(out, *payload);
            assert_eq!(fetch_calls.load(Ordering::SeqCst), 1);

            let mut new_pos = 0u64;
            stream
                .Seek(5, STREAM_SEEK_SET, Some(&mut new_pos))
                .expect("Seek");
            assert_eq!(new_pos, 5);
            let mut sub = [0u8; 3];
            let mut n2 = 0u32;
            let _ = stream.Read(sub.as_mut_ptr() as *mut c_void, 3, Some(&mut n2));
            assert_eq!(&sub, b"P2P");
            drop(stream);
        }
    }
}
