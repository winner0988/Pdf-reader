//! Windows Image Acquisition (WIA 2.0) COM backend (B7-07, #689, ADR 0031).
//!
//! All COM `unsafe` calls for scanning are concentrated in this single file. Every `unsafe` block
//! documents why it is sound.
//! - Runs on dedicated MTA (`COINIT_MULTITHREADED`) threads; never uses WIA's system UI dialogs
//!   (`GetImageDlg`) so vendor UI extensions never load into this process.
//! - Uses `IWiaTransfer::Download` with `TYMED_FILE` + `IWiaTransferCallback::GetNextStream`
//!   backed by an in-memory bounded `IStream` (64 MiB per page, 256 MiB total unreleased buffer)
//!   returning `STG_E_MEDIUMFULL` when exceeded; never writes temporary image files.
//! - Explicitly selects raster formats in order JPEG -> TIFF -> BMP (never eSCL's default `PDFA`).
//! - Allocates `VT_CLSID` `PROPVARIANT` GUID payloads with `CoTaskMemAlloc` (POC #758 item 7).
//! - Cancels via `IGlobalInterfaceTable` + `IWiaTransfer::Cancel`.

// WIA 2.0 COM calls, PROPVARIANT access, and manual `#[repr(C)]` IStream / IWiaTransferCallback
// vtables; each unsafe block documents why it is sound.
#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::mem::{ManuallyDrop, size_of};
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering, fence};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use ipc_contract::limits::{
    MAX_SCAN_DEVICE_ID_BYTES, MAX_SCAN_DEVICE_NAME_BYTES, MAX_SCAN_DEVICES, MAX_SCAN_DPI,
    MAX_SCAN_RESOLUTIONS, MIN_SCAN_DPI,
};
use ipc_contract::text::clean_display_text;
use ipc_contract::types::{
    ScanColorMode, ScanDevice, ScanErrorKind, ScanPaperSize, ScanSource, ScanSourceCaps,
    ScanStartArgs, ScanTransport,
};
use windows::Win32::Devices::ImageAcquisition::{
    ALL_PAGES, DUPLEX, FEEDER, FLATBED, IWiaDevMgr2, IWiaItem2, IWiaPropertyStorage, IWiaTransfer,
    IWiaTransferCallback, IWiaTransferCallback_Vtbl, WIA_CATEGORY_FEEDER, WIA_CATEGORY_FLATBED,
    WIA_DATA_COLOR, WIA_DATA_GRAYSCALE, WIA_DATA_THRESHOLD, WIA_DEVINFO_ENUM_ALL, WIA_DIP_DEV_ID,
    WIA_DIP_DEV_NAME, WIA_DIP_DEV_TYPE, WIA_DIP_PNP_ID, WIA_DIP_PORT_NAME, WIA_DIP_SERVER_NAME,
    WIA_DIP_VEND_DESC, WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES, WIA_DPS_DOCUMENT_HANDLING_SELECT,
    WIA_DPS_HORIZONTAL_BED_SIZE, WIA_DPS_HORIZONTAL_SHEET_FEED_SIZE, WIA_DPS_PAGES,
    WIA_DPS_VERTICAL_BED_SIZE, WIA_DPS_VERTICAL_SHEET_FEED_SIZE, WIA_ERROR_BUSY,
    WIA_ERROR_COVER_OPEN, WIA_ERROR_DEVICE_COMMUNICATION, WIA_ERROR_DEVICE_LOCKED,
    WIA_ERROR_INCORRECT_HARDWARE_SETTING, WIA_ERROR_ITEM_DELETED, WIA_ERROR_MULTI_FEED,
    WIA_ERROR_NETWORK_RESERVATION_FAILED, WIA_ERROR_OFFLINE, WIA_ERROR_PAPER_EMPTY,
    WIA_ERROR_PAPER_JAM, WIA_ERROR_PAPER_PROBLEM, WIA_ERROR_WARMING_UP,
    WIA_INTENT_IMAGE_TYPE_COLOR, WIA_INTENT_IMAGE_TYPE_GRAYSCALE, WIA_INTENT_IMAGE_TYPE_TEXT,
    WIA_IPA_DATATYPE, WIA_IPA_DEPTH, WIA_IPA_FORMAT, WIA_IPA_TYMED, WIA_IPS_CUR_INTENT,
    WIA_IPS_MAX_HORIZONTAL_SIZE, WIA_IPS_MAX_VERTICAL_SIZE, WIA_IPS_PAGE_SIZE, WIA_IPS_XEXTENT,
    WIA_IPS_XPOS, WIA_IPS_XRES, WIA_IPS_YEXTENT, WIA_IPS_YPOS, WIA_IPS_YRES, WIA_PAGE_A4,
    WIA_PAGE_LETTER, WIA_PAGE_USLEGAL, WIA_PROP_LIST, WIA_PROP_RANGE, WIA_S_NO_DEVICE_AVAILABLE,
    WIA_TRANSFER_MSG_END_OF_STREAM, WIA_TRANSFER_MSG_STATUS, WiaDevMgr2, WiaImgFmt_BMP,
    WiaImgFmt_JPEG, WiaImgFmt_PNG, WiaImgFmt_TIFF, WiaItemTypeDevice, WiaItemTypeFolder,
    WiaItemTypeImage, WiaItemTypeProgrammableDataSource, WiaItemTypeRoot, WiaItemTypeTransfer,
    WiaTransferParams,
};
use windows::Win32::Foundation::{
    CO_E_SERVER_EXEC_FAILURE, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER,
    ERROR_SERVICE_NOT_ACTIVE, REGDB_E_CLASSNOTREG, S_FALSE, S_OK, STG_E_INVALIDFUNCTION,
    STG_E_MEDIUMFULL,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPSPEC, PROPSPEC_0, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    PRSPEC_PROPID, PropVariantClear,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, CoTaskMemAlloc, CoUninitialize, IGlobalInterfaceTable, ISequentialStream,
    ISequentialStream_Vtbl, IStream, IStream_Vtbl, STATSTG, STGTY_STREAM, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET, TYMED_FILE,
};
use windows::Win32::System::Variant::{VT_BSTR, VT_I4, VT_LPWSTR, VT_UI4, VT_VECTOR};
use windows::core::{BSTR, Error as WinError, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

use super::{
    BackendScanMessage, BufferBudget, BufferReservation, CancelHandle, RawScannedPage, ScanBackend,
};

const CLSID_STD_GLOBAL_INTERFACE_TABLE: GUID =
    GUID::from_u128(0x00000323_0000_0000_c000_000000000046);
const STG_E_INVALIDPARAMETER: HRESULT = HRESULT(0x8003_0057_u32 as i32);
const WIA_DIP_SCANNER: u32 = 1;

/// Standard resolution choices presented when a driver reports a continuous DPI range.
const STANDARD_DPIS: [u32; 8] = [75, 100, 150, 200, 300, 400, 600, 1200];

/// Production WIA 2.0 backend.
#[derive(Default)]
pub struct WiaBackend;

impl ScanBackend for WiaBackend {
    fn list_devices(&self) -> Result<Vec<ScanDevice>, ScanErrorKind> {
        // Run COM enumeration on a dedicated MTA thread so callers on STA/Tokio threads stay clean.
        let handle = thread::Builder::new()
            .name("pdf-reader-wia-list".to_owned())
            .spawn(|| {
                let _com = ComGuard::init_mta().map_err(|_| ScanErrorKind::ServiceUnavailable)?;
                list_wia_devices()
            })
            .map_err(|_| ScanErrorKind::DeviceError)?;
        handle.join().unwrap_or(Err(ScanErrorKind::DeviceError))
    }

    fn start_scan(
        &self,
        args: ScanStartArgs,
        max_page_bytes: usize,
        budget: Arc<BufferBudget>,
        sink: mpsc::Sender<BackendScanMessage>,
        on_hardware_done: Box<dyn FnOnce() + Send>,
    ) -> Result<Arc<dyn CancelHandle>, ScanErrorKind> {
        let cancel = Arc::new(WiaCancelHandle::default());
        let cancel_clone = Arc::clone(&cancel);

        thread::Builder::new()
            .name("pdf-reader-wia-scan".to_owned())
            .spawn(move || {
                struct DoneGuard(Option<Box<dyn FnOnce() + Send>>);
                impl Drop for DoneGuard {
                    fn drop(&mut self) {
                        if let Some(cb) = self.0.take() {
                            cb();
                        }
                    }
                }
                let _done = DoneGuard(Some(on_hardware_done));
                let _com = match ComGuard::init_mta() {
                    Ok(c) => c,
                    Err(_) => {
                        let _ = sink.send(BackendScanMessage::Failed(
                            ScanErrorKind::ServiceUnavailable,
                        ));
                        return;
                    }
                };
                match run_wia_scan(&args, max_page_bytes, budget, &sink, &cancel_clone) {
                    Ok(()) => {
                        let _ = sink.send(BackendScanMessage::Finished);
                    }
                    Err(kind) => {
                        let _ = sink.send(BackendScanMessage::Failed(kind));
                    }
                }
            })
            .map_err(|_| ScanErrorKind::DeviceError)?;

        Ok(cancel)
    }
}

/// Cross-thread cancellation handle that invokes `IWiaTransfer::Cancel` via the COM Global
/// Interface Table (GIT).
#[derive(Default)]
struct WiaCancelHandle {
    requested: AtomicBool,
    git_cookie: AtomicU32,
}

impl WiaCancelHandle {
    fn set_cookie(&self, cookie: u32) {
        self.git_cookie.store(cookie, Ordering::Release);
        if self.requested.load(Ordering::Acquire) {
            let _ = cancel_via_git(cookie);
        }
    }

    fn clear_cookie(&self) -> u32 {
        self.git_cookie.swap(0, Ordering::AcqRel)
    }

    fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
}

impl CancelHandle for WiaCancelHandle {
    fn cancel(&self) {
        self.requested.store(true, Ordering::Release);
        let cookie = self.git_cookie.load(Ordering::Acquire);
        if cookie != 0 {
            // Run `Cancel()` on a short-lived MTA thread so the caller thread does not need COM.
            let _ = thread::Builder::new()
                .name("pdf-reader-wia-cancel".to_owned())
                .spawn(move || {
                    if let Ok(_com) = ComGuard::init_mta() {
                        let _ = cancel_via_git(cookie);
                    }
                });
        }
    }
}

/// COM apartment guard (`COINIT_MULTITHREADED`) for one thread.
struct ComGuard(std::marker::PhantomData<*const ()>);

impl ComGuard {
    fn init_mta() -> windows::core::Result<Self> {
        // SAFETY: `pvReserved` is `None`; balanced by `CoUninitialize` in `Drop` on the same thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: `init_mta` succeeded on this thread.
        unsafe { CoUninitialize() };
    }
}

/// Owns a `PROPVARIANT` read from WIA and releases its COM allocations on drop.
struct PropVarGuard(PROPVARIANT);

impl PropVarGuard {
    fn new() -> Self {
        Self(PROPVARIANT::default())
    }

    fn as_mut_ptr(&mut self) -> *mut PROPVARIANT {
        &mut self.0
    }

    fn vt(&self) -> u16 {
        // SAFETY: Reading the discriminant field `vt` of an initialized `PROPVARIANT` is valid.
        unsafe { self.0.Anonymous.Anonymous.vt.0 }
    }

    fn as_i32(&self) -> Option<i32> {
        let vt = self.vt();
        // SAFETY: `vt` selects the active union field in `PROPVARIANT`.
        unsafe {
            if vt == VT_I4.0 {
                Some(self.0.Anonymous.Anonymous.Anonymous.lVal)
            } else if vt == VT_UI4.0 {
                i32::try_from(self.0.Anonymous.Anonymous.Anonymous.ulVal).ok()
            } else {
                None
            }
        }
    }

    fn as_u32(&self) -> Option<u32> {
        let vt = self.vt();
        // SAFETY: `vt` selects the active union field in `PROPVARIANT`.
        unsafe {
            if vt == VT_UI4.0 {
                Some(self.0.Anonymous.Anonymous.Anonymous.ulVal)
            } else if vt == VT_I4.0 {
                u32::try_from(self.0.Anonymous.Anonymous.Anonymous.lVal).ok()
            } else {
                None
            }
        }
    }

    fn as_string(&self) -> Option<String> {
        let vt = self.vt();
        // SAFETY: `vt` guarantees the union holds a valid `BSTR` or `PWSTR` until drop.
        unsafe {
            if vt == VT_BSTR.0 {
                Some(self.0.Anonymous.Anonymous.Anonymous.bstrVal.to_string())
            } else if vt == VT_LPWSTR.0 {
                let ptr = self.0.Anonymous.Anonymous.Anonymous.pwszVal;
                if ptr.is_null() {
                    None
                } else {
                    Some(ptr.to_string().unwrap_or_default())
                }
            } else {
                None
            }
        }
    }

    fn as_i32_vec(&self) -> Option<Vec<i32>> {
        let vt = self.vt();
        if vt == (VT_VECTOR.0 | VT_I4.0) {
            // SAFETY: `vt == VT_VECTOR | VT_I4` guarantees `cal` holds `cElems` valid `i32` items.
            unsafe {
                let cal = self.0.Anonymous.Anonymous.Anonymous.cal;
                if cal.cElems == 0 || cal.pElems.is_null() {
                    return Some(Vec::new());
                }
                let slice = std::slice::from_raw_parts(cal.pElems, cal.cElems as usize);
                Some(slice.to_vec())
            }
        } else if vt == (VT_VECTOR.0 | VT_UI4.0) {
            // SAFETY: `vt == VT_VECTOR | VT_UI4` guarantees `caul` holds `cElems` valid `u32` items.
            unsafe {
                let caul = self.0.Anonymous.Anonymous.Anonymous.caul;
                if caul.cElems == 0 || caul.pElems.is_null() {
                    return Some(Vec::new());
                }
                let slice = std::slice::from_raw_parts(caul.pElems, caul.cElems as usize);
                Some(slice.iter().map(|&v| v as i32).collect())
            }
        } else {
            None
        }
    }
}

impl Drop for PropVarGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an initialized `PROPVARIANT`; `PropVariantClear` releases COM memory.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

fn propspec_id(propid: u32) -> PROPSPEC {
    PROPSPEC {
        ulKind: PRSPEC_PROPID,
        Anonymous: PROPSPEC_0 { propid },
    }
}

fn read_prop(props: &IWiaPropertyStorage, propid: u32) -> windows::core::Result<PropVarGuard> {
    let spec = propspec_id(propid);
    let mut guard = PropVarGuard::new();
    // SAFETY: `spec` is a valid `PROPSPEC` for 1 property and `guard` owns the output `PROPVARIANT`.
    unsafe { props.ReadMultiple(1, &spec, guard.as_mut_ptr()) }?;
    Ok(guard)
}

fn read_prop_str(props: &IWiaPropertyStorage, propid: u32) -> Option<String> {
    read_prop(props, propid).ok().and_then(|g| g.as_string())
}

fn read_prop_i32(props: &IWiaPropertyStorage, propid: u32) -> Option<i32> {
    read_prop(props, propid).ok().and_then(|g| g.as_i32())
}

fn read_prop_u32(props: &IWiaPropertyStorage, propid: u32) -> Option<u32> {
    read_prop(props, propid).ok().and_then(|g| g.as_u32())
}

fn read_prop_attrs(props: &IWiaPropertyStorage, propid: u32) -> Option<(u32, PropVarGuard)> {
    let spec = propspec_id(propid);
    let mut flags = 0u32;
    let mut guard = PropVarGuard::new();
    // SAFETY: Valid COM call with 1 `PROPSPEC`, output `flags`, and output `PROPVARIANT`.
    unsafe { props.GetPropertyAttributes(1, &spec, &mut flags, guard.as_mut_ptr()) }.ok()?;
    Some((flags, guard))
}

fn write_prop_i32(
    props: &IWiaPropertyStorage,
    propid: u32,
    value: i32,
) -> windows::core::Result<()> {
    let spec = propspec_id(propid);
    let pv = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { lVal: value },
            }),
        },
    };
    // SAFETY: `pv` is a valid `VT_I4` `PROPVARIANT` and `spec` is a valid `PROPSPEC`.
    unsafe { props.WriteMultiple(1, &spec, &pv, 2) }
}

fn write_prop_guid(
    props: &IWiaPropertyStorage,
    propid: u32,
    guid: GUID,
) -> windows::core::Result<()> {
    let spec = propspec_id(propid);
    // SAFETY: Allocate `GUID` on the COM heap (`CoTaskMemAlloc`) rather than the stack:
    // POC #758 item 7 confirmed that `sti.dll` triggers `STATUS_HEAP_CORRUPTION` (0xC0000374)
    // when `VT_CLSID::puuid` points to stack memory because `sti.dll` frees it internally.
    let puuid = unsafe { CoTaskMemAlloc(size_of::<GUID>()) }.cast::<GUID>();
    if puuid.is_null() {
        return Err(WinError::from_hresult(E_FAIL));
    }
    // SAFETY: `puuid` is non-null and holds space for one `GUID`.
    unsafe { puuid.write(guid) };
    let pv = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: windows::Win32::System::Variant::VT_CLSID,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { puuid },
            }),
        },
    };
    // SAFETY: `pv` is a valid `VT_CLSID` `PROPVARIANT` with COM-allocated `puuid` owned by COM /
    // `sti.dll`'s `WriteMultiple`; do not double-free `puuid` here.
    unsafe { props.WriteMultiple(1, &spec, &pv, 2) }
}

pub(crate) fn classify_transport(server: &str, pnp_id: &str, port: &str) -> ScanTransport {
    let server_lower = server.to_ascii_lowercase();
    let pnp_lower = pnp_id.to_ascii_lowercase();
    let port_lower = port.to_ascii_lowercase();
    if server_lower == "network"
        || pnp_lower.contains("dafwsdprovider")
        || port_lower.starts_with("urn:")
        || port_lower.starts_with("http://")
        || port_lower.starts_with("https://")
    {
        ScanTransport::Network
    } else if pnp_lower.contains("\\escl#") || port_lower.starts_with("swd\\escl\\") {
        ScanTransport::MayBeNetwork
    } else {
        ScanTransport::Local
    }
}

pub(crate) fn map_hresult(hr: HRESULT) -> ScanErrorKind {
    if hr == WIA_ERROR_PAPER_EMPTY {
        ScanErrorKind::PaperEmpty
    } else if hr == WIA_ERROR_PAPER_JAM
        || hr == WIA_ERROR_PAPER_PROBLEM
        || hr == WIA_ERROR_MULTI_FEED
    {
        ScanErrorKind::PaperJam
    } else if hr == WIA_ERROR_COVER_OPEN {
        ScanErrorKind::CoverOpen
    } else if hr == WIA_ERROR_OFFLINE
        || hr == WIA_S_NO_DEVICE_AVAILABLE
        || hr == WIA_ERROR_ITEM_DELETED
    {
        ScanErrorKind::DeviceOffline
    } else if hr == WIA_ERROR_BUSY || hr == WIA_ERROR_WARMING_UP || hr == WIA_ERROR_DEVICE_LOCKED {
        ScanErrorKind::DeviceBusy
    } else if hr == WIA_ERROR_DEVICE_COMMUNICATION || hr == WIA_ERROR_NETWORK_RESERVATION_FAILED {
        ScanErrorKind::CommunicationError
    } else if hr == HRESULT::from_win32(ERROR_SERVICE_NOT_ACTIVE.0)
        || hr == CO_E_SERVER_EXEC_FAILURE
        || hr == REGDB_E_CLASSNOTREG
    {
        ScanErrorKind::ServiceUnavailable
    } else if hr == STG_E_MEDIUMFULL {
        ScanErrorKind::PageTooLarge
    } else if hr == E_INVALIDARG || hr == WIA_ERROR_INCORRECT_HARDWARE_SETTING {
        ScanErrorKind::UnsupportedSettings
    } else {
        ScanErrorKind::DeviceError
    }
}

fn create_dev_mgr() -> Result<IWiaDevMgr2, ScanErrorKind> {
    // SAFETY: COM is initialized (`ComGuard`); `WiaDevMgr2` is the system WIA 2.0 COM server.
    unsafe { CoCreateInstance(&WiaDevMgr2, None, CLSCTX_LOCAL_SERVER) }
        .map_err(|e| map_hresult(e.code()))
}

fn collect_items(root: &IWiaItem2) -> windows::core::Result<Vec<IWiaItem2>> {
    let mut out = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(item) = stack.pop() {
        out.push(item.clone());
        // SAFETY: `item` is a live `IWiaItem2`.
        let flags = unsafe { item.GetItemType() }.unwrap_or(0);
        if (flags & (WiaItemTypeFolder | WiaItemTypeRoot | WiaItemTypeDevice) as i32) == 0 {
            continue;
        }
        // SAFETY: `EnumChildItems(None)` enumerates direct child items.
        if let Ok(children) = unsafe { item.EnumChildItems(None) } {
            let mut batch = Vec::new();
            loop {
                let mut child = None;
                let mut fetched = 0u32;
                // SAFETY: `children` is a live `IEnumWiaItem2`.
                unsafe { children.Next(1, &mut child, &mut fetched) }?;
                if fetched == 0 {
                    break;
                }
                if let Some(c) = child {
                    batch.push(c);
                }
            }
            for c in batch.into_iter().rev() {
                stack.push(c);
            }
        }
    }
    Ok(out)
}

fn enumerate_transfer_formats(item: &IWiaItem2) -> Vec<(GUID, i32)> {
    let mut formats = Vec::new();
    if let Ok(transfer) = item.cast::<IWiaTransfer>() {
        // SAFETY: `transfer` is a live `IWiaTransfer`.
        if let Ok(fmt_enum) = unsafe { transfer.EnumWIA_FORMAT_INFO() } {
            loop {
                let mut info = Default::default();
                let mut fetched = 0u32;
                // SAFETY: `fmt_enum` is a live `IEnumWIA_FORMAT_INFO`.
                if unsafe { fmt_enum.Next(1, &mut info, &mut fetched) }.is_err() || fetched == 0 {
                    break;
                }
                formats.push((info.guidFormatID, info.lTymed));
            }
        }
    }
    formats
}

fn supported_resolutions(props: &IWiaPropertyStorage) -> Vec<u32> {
    let mut set = BTreeSet::new();
    if let Some((flags, guard)) = read_prop_attrs(props, WIA_IPS_XRES)
        && let Some(vec) = guard.as_i32_vec()
    {
        if (flags & WIA_PROP_LIST) != 0 && vec.len() >= 2 {
            let count = vec[0].max(0) as usize;
            let end = (2 + count).min(vec.len());
            for &val in &vec[2..end] {
                if let Ok(dpi) = u32::try_from(val)
                    && (MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&dpi)
                {
                    set.insert(dpi);
                }
            }
        } else if (flags & WIA_PROP_RANGE) != 0 && vec.len() >= 4 {
            let min = u32::try_from(vec[0]).unwrap_or(MIN_SCAN_DPI);
            let max = u32::try_from(vec[2]).unwrap_or(600);
            for dpi in STANDARD_DPIS {
                if dpi >= min && dpi <= max && (MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&dpi) {
                    set.insert(dpi);
                }
            }
            if set.is_empty()
                && let Ok(nom) = u32::try_from(vec[1])
                && (MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&nom)
            {
                set.insert(nom);
            }
        }
    }
    if set.is_empty() {
        for dpi in [150u32, 200, 300] {
            set.insert(dpi);
        }
    }
    set.into_iter().take(MAX_SCAN_RESOLUTIONS).collect()
}

fn supported_color_modes(props: &IWiaPropertyStorage) -> Vec<ScanColorMode> {
    let mut modes = Vec::new();
    if let Some((flags, guard)) = read_prop_attrs(props, WIA_IPA_DATATYPE)
        && (flags & WIA_PROP_LIST) != 0
        && let Some(vec) = guard.as_i32_vec()
        && vec.len() >= 2
    {
        let count = vec[0].max(0) as usize;
        let end = (2 + count).min(vec.len());
        let list = &vec[2..end];
        if list.contains(&(WIA_DATA_COLOR as i32)) {
            modes.push(ScanColorMode::Color);
        }
        if list.contains(&(WIA_DATA_GRAYSCALE as i32)) {
            modes.push(ScanColorMode::Grayscale);
        }
        if list.contains(&(WIA_DATA_THRESHOLD as i32)) {
            modes.push(ScanColorMode::Bw);
        }
    }
    if modes.is_empty() {
        modes.extend([
            ScanColorMode::Color,
            ScanColorMode::Grayscale,
            ScanColorMode::Bw,
        ]);
    }
    modes
}

fn inspect_device_sources(mgr: &IWiaDevMgr2, device_id: &str) -> Vec<ScanSourceCaps> {
    let id_bstr = BSTR::from(device_id);
    // SAFETY: `mgr` is live and `id_bstr` is a valid `BSTR`.
    let Ok(root) = (unsafe { mgr.CreateDevice(0, &id_bstr) }) else {
        return default_source_caps();
    };
    let Ok(root_props) = root.cast::<IWiaPropertyStorage>() else {
        return default_source_caps();
    };
    let caps_flags =
        read_prop_i32(&root_props, WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES).unwrap_or(0) as u32;
    let bed_w = read_prop_u32(&root_props, WIA_DPS_HORIZONTAL_BED_SIZE);
    let bed_h = read_prop_u32(&root_props, WIA_DPS_VERTICAL_BED_SIZE);
    let adf_w = read_prop_u32(&root_props, WIA_DPS_HORIZONTAL_SHEET_FEED_SIZE);
    let adf_h = read_prop_u32(&root_props, WIA_DPS_VERTICAL_SHEET_FEED_SIZE);

    let items = collect_items(&root).unwrap_or_default();
    let transfer_items: Vec<IWiaItem2> = items
        .into_iter()
        .filter(|item| {
            // SAFETY: `item` is a live `IWiaItem2`.
            let flags = unsafe { item.GetItemType() }.unwrap_or(0);
            (flags & WiaItemTypeRoot as i32) == 0
                && (flags
                    & (WiaItemTypeTransfer | WiaItemTypeImage | WiaItemTypeProgrammableDataSource)
                        as i32)
                    != 0
        })
        .collect();

    let find_item = |cat: GUID| -> Option<&IWiaItem2> {
        transfer_items
            .iter()
            .find(|item| {
                // SAFETY: `item` is a live `IWiaItem2`.
                unsafe { item.GetItemCategory() }.ok() == Some(cat)
            })
            .or_else(|| transfer_items.first())
    };

    let build_caps =
        |source: ScanSource, item: Option<&IWiaItem2>, mw: Option<u32>, mh: Option<u32>| {
            let Some(item) = item else {
                return ScanSourceCaps {
                    source,
                    resolutions: vec![150, 200, 300],
                    color_modes: vec![
                        ScanColorMode::Color,
                        ScanColorMode::Grayscale,
                        ScanColorMode::Bw,
                    ],
                    supports_compressed: false,
                    max_width_milli_in: mw,
                    max_height_milli_in: mh,
                };
            };
            let formats = enumerate_transfer_formats(item);
            let supports_compressed = formats.iter().any(|(g, _)| *g == WiaImgFmt_JPEG);
            let (resolutions, color_modes, item_mw, item_mh) =
                if let Ok(props) = item.cast::<IWiaPropertyStorage>() {
                    (
                        supported_resolutions(&props),
                        supported_color_modes(&props),
                        read_prop_u32(&props, WIA_IPS_MAX_HORIZONTAL_SIZE),
                        read_prop_u32(&props, WIA_IPS_MAX_VERTICAL_SIZE),
                    )
                } else {
                    (
                        vec![150, 200, 300],
                        vec![
                            ScanColorMode::Color,
                            ScanColorMode::Grayscale,
                            ScanColorMode::Bw,
                        ],
                        None,
                        None,
                    )
                };
            ScanSourceCaps {
                source,
                resolutions,
                color_modes,
                supports_compressed,
                max_width_milli_in: item_mw.or(mw),
                max_height_milli_in: item_mh.or(mh),
            }
        };

    let mut sources = Vec::new();
    let has_flatbed = (caps_flags & FLATBED) != 0
        || transfer_items.iter().any(|item| {
            // SAFETY: `item` is a live `IWiaItem2`.
            unsafe { item.GetItemCategory() }.ok() == Some(WIA_CATEGORY_FLATBED)
        });
    let has_feeder = (caps_flags & FEEDER) != 0
        || transfer_items.iter().any(|item| {
            // SAFETY: `item` is a live `IWiaItem2`.
            unsafe { item.GetItemCategory() }.ok() == Some(WIA_CATEGORY_FEEDER)
        });
    let has_duplex = (caps_flags & (FEEDER | DUPLEX)) == (FEEDER | DUPLEX);

    if has_flatbed {
        sources.push(build_caps(
            ScanSource::Flatbed,
            find_item(WIA_CATEGORY_FLATBED),
            bed_w,
            bed_h,
        ));
    }
    if has_feeder {
        sources.push(build_caps(
            ScanSource::Feeder,
            find_item(WIA_CATEGORY_FEEDER),
            adf_w,
            adf_h,
        ));
    }
    if has_duplex {
        sources.push(build_caps(
            ScanSource::Duplex,
            find_item(WIA_CATEGORY_FEEDER),
            adf_w,
            adf_h,
        ));
    }
    if sources.is_empty() {
        sources.push(build_caps(
            ScanSource::Flatbed,
            transfer_items.first(),
            bed_w,
            bed_h,
        ));
    }
    sources
}

fn default_source_caps() -> Vec<ScanSourceCaps> {
    vec![ScanSourceCaps {
        source: ScanSource::Flatbed,
        resolutions: vec![150, 200, 300],
        color_modes: vec![
            ScanColorMode::Color,
            ScanColorMode::Grayscale,
            ScanColorMode::Bw,
        ],
        supports_compressed: false,
        max_width_milli_in: None,
        max_height_milli_in: None,
    }]
}

fn list_wia_devices() -> Result<Vec<ScanDevice>, ScanErrorKind> {
    let mgr = create_dev_mgr()?;
    // SAFETY: `mgr` is a live `IWiaDevMgr2`.
    let enum_info = unsafe { mgr.EnumDeviceInfo(WIA_DEVINFO_ENUM_ALL as i32) }
        .map_err(|e| map_hresult(e.code()))?;
    let mut devices = Vec::new();
    while devices.len() < MAX_SCAN_DEVICES {
        let mut props = None;
        let mut fetched = 0u32;
        // SAFETY: `enum_info` is a live `IEnumWIA_DEV_INFO`; output slots are valid.
        unsafe { enum_info.Next(1, &mut props, &mut fetched) }
            .map_err(|e| map_hresult(e.code()))?;
        if fetched == 0 {
            break;
        }
        let Some(prop_storage) = props else {
            continue;
        };
        let dev_type = read_prop_u32(&prop_storage, WIA_DIP_DEV_TYPE).unwrap_or(0);
        if (dev_type & 0xFFFF) != WIA_DIP_SCANNER {
            continue;
        }
        let id = read_prop_str(&prop_storage, WIA_DIP_DEV_ID).unwrap_or_default();
        if id.is_empty() || id.len() > MAX_SCAN_DEVICE_ID_BYTES {
            continue;
        }
        let raw_name = read_prop_str(&prop_storage, WIA_DIP_DEV_NAME).unwrap_or_default();
        let name = clean_display_text(&raw_name, MAX_SCAN_DEVICE_NAME_BYTES);
        let name = if name.is_empty() {
            clean_display_text(&id, MAX_SCAN_DEVICE_NAME_BYTES)
        } else {
            name
        };
        let raw_vendor = read_prop_str(&prop_storage, WIA_DIP_VEND_DESC).unwrap_or_default();
        let manufacturer = clean_display_text(&raw_vendor, MAX_SCAN_DEVICE_NAME_BYTES);
        let server = read_prop_str(&prop_storage, WIA_DIP_SERVER_NAME).unwrap_or_default();
        let pnp_id = read_prop_str(&prop_storage, WIA_DIP_PNP_ID).unwrap_or_default();
        let port = read_prop_str(&prop_storage, WIA_DIP_PORT_NAME).unwrap_or_default();
        let transport = classify_transport(&server, &pnp_id, &port);
        let sources = inspect_device_sources(&mgr, &id);
        devices.push(ScanDevice {
            id,
            name,
            manufacturer,
            transport,
            sources,
            busy: false,
        });
    }
    Ok(devices)
}

fn select_scan_item(root: &IWiaItem2, source: ScanSource) -> Result<IWiaItem2, ScanErrorKind> {
    let items = collect_items(root).map_err(|e| map_hresult(e.code()))?;
    let wanted_cat = match source {
        ScanSource::Flatbed => WIA_CATEGORY_FLATBED,
        ScanSource::Feeder | ScanSource::Duplex => WIA_CATEGORY_FEEDER,
    };
    let transfer_items: Vec<IWiaItem2> = items
        .into_iter()
        .filter(|item| {
            // SAFETY: `item` is a live `IWiaItem2`.
            let flags = unsafe { item.GetItemType() }.unwrap_or(0);
            (flags & WiaItemTypeRoot as i32) == 0
                && (flags
                    & (WiaItemTypeTransfer | WiaItemTypeImage | WiaItemTypeProgrammableDataSource)
                        as i32)
                    != 0
        })
        .collect();
    for item in &transfer_items {
        // SAFETY: `item` is a live `IWiaItem2`.
        if unsafe { item.GetItemCategory() }.ok() == Some(wanted_cat) {
            return Ok(item.clone());
        }
    }
    transfer_items
        .into_iter()
        .next()
        .ok_or(ScanErrorKind::UnsupportedSettings)
}

fn configure_source(
    root: &IWiaItem2,
    item: &IWiaItem2,
    source: ScanSource,
) -> Result<(), ScanErrorKind> {
    let root_props: IWiaPropertyStorage = root.cast().map_err(|_| ScanErrorKind::DeviceError)?;
    let item_props: IWiaPropertyStorage = item.cast().map_err(|_| ScanErrorKind::DeviceError)?;
    let caps = read_prop_i32(&root_props, WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES).unwrap_or(0);
    let select_val = match source {
        ScanSource::Flatbed => FLATBED as i32,
        ScanSource::Feeder => FEEDER as i32,
        ScanSource::Duplex => (FEEDER | DUPLEX) as i32,
    };
    let supported = match source {
        ScanSource::Flatbed => (caps as u32 & FLATBED) != 0,
        ScanSource::Feeder => (caps as u32 & FEEDER) != 0,
        ScanSource::Duplex => (caps as u32 & (FEEDER | DUPLEX)) == (FEEDER | DUPLEX),
    };
    if caps != 0 && !supported {
        return Err(ScanErrorKind::UnsupportedSettings);
    }
    if write_prop_i32(&root_props, WIA_DPS_DOCUMENT_HANDLING_SELECT, select_val).is_err() {
        write_prop_i32(&item_props, WIA_DPS_DOCUMENT_HANDLING_SELECT, select_val)
            .map_err(|e| map_hresult(e.code()))?;
    }
    if matches!(source, ScanSource::Feeder | ScanSource::Duplex) {
        let _ = write_prop_i32(&root_props, WIA_DPS_PAGES, ALL_PAGES as i32)
            .or_else(|_| write_prop_i32(&item_props, WIA_DPS_PAGES, ALL_PAGES as i32));
    }
    Ok(())
}

fn configure_scan_item(
    root: &IWiaItem2,
    item: &IWiaItem2,
    args: &ScanStartArgs,
) -> Result<(u32, u32), ScanErrorKind> {
    let root_props: IWiaPropertyStorage = root.cast().map_err(|_| ScanErrorKind::DeviceError)?;
    let props: IWiaPropertyStorage = item.cast().map_err(|_| ScanErrorKind::DeviceError)?;

    // Explicitly choose raster formats in order JPEG -> TIFF -> BMP (never eSCL's default PDFA).
    // Include PNG only as a last-resort fallback if a driver exposes no JPEG/TIFF/BMP.
    let supported = enumerate_transfer_formats(item);
    let preferred_order = [WiaImgFmt_JPEG, WiaImgFmt_TIFF, WiaImgFmt_BMP, WiaImgFmt_PNG];
    let mut candidates: Vec<(GUID, i32)> = preferred_order
        .iter()
        .filter_map(|wanted| supported.iter().find(|(g, _)| g == wanted).copied())
        .collect();
    if candidates.is_empty() {
        candidates.push((WiaImgFmt_BMP, TYMED_FILE.0));
    }

    let (data_type, depth, intent) = match args.color_mode {
        ScanColorMode::Color => (
            WIA_DATA_COLOR as i32,
            24,
            WIA_INTENT_IMAGE_TYPE_COLOR as i32,
        ),
        ScanColorMode::Grayscale => (
            WIA_DATA_GRAYSCALE as i32,
            8,
            WIA_INTENT_IMAGE_TYPE_GRAYSCALE as i32,
        ),
        ScanColorMode::Bw => (
            WIA_DATA_THRESHOLD as i32,
            1,
            WIA_INTENT_IMAGE_TYPE_TEXT as i32,
        ),
    };

    // Try candidate formats in order; if a driver rejects B&W threshold with JPEG, fall through to
    // TIFF/BMP cleanly.
    let mut configured_format = false;
    let mut last_err = ScanErrorKind::UnsupportedSettings;
    for &(fmt_guid, tymed) in &candidates {
        let effective_tymed = if tymed != 0 { tymed } else { TYMED_FILE.0 };
        if let Err(e) = write_prop_i32(&props, WIA_IPA_TYMED, effective_tymed) {
            last_err = map_hresult(e.code());
            continue;
        }
        if let Err(e) = write_prop_guid(&props, WIA_IPA_FORMAT, fmt_guid) {
            last_err = map_hresult(e.code());
            continue;
        }
        let _ = write_prop_i32(&props, WIA_IPS_CUR_INTENT, intent);
        if let Err(e) = write_prop_i32(&props, WIA_IPA_DATATYPE, data_type) {
            last_err = map_hresult(e.code());
            continue;
        }
        let current_depth = read_prop_i32(&props, WIA_IPA_DEPTH).unwrap_or(-1);
        if current_depth != depth
            && let Err(e) = write_prop_i32(&props, WIA_IPA_DEPTH, depth)
        {
            last_err = map_hresult(e.code());
            continue;
        }
        configured_format = true;
        break;
    }
    if !configured_format {
        return Err(last_err);
    }

    // Set resolution before extents (extents are in pixels at current DPI).
    let dpi = i32::try_from(args.dpi).map_err(|_| ScanErrorKind::UnsupportedSettings)?;
    write_prop_i32(&props, WIA_IPS_XRES, dpi).map_err(|e| map_hresult(e.code()))?;
    write_prop_i32(&props, WIA_IPS_YRES, dpi).map_err(|e| map_hresult(e.code()))?;

    let actual_xres = read_prop_i32(&props, WIA_IPS_XRES).unwrap_or(dpi);
    let actual_yres = read_prop_i32(&props, WIA_IPS_YRES).unwrap_or(dpi);
    let actual_x = u32::try_from(actual_xres).unwrap_or(args.dpi);
    let actual_y = u32::try_from(actual_yres).unwrap_or(args.dpi);

    // Configure paper bounds.
    if let Some(wia_page) = match args.paper_size {
        ScanPaperSize::A4 => Some(WIA_PAGE_A4 as i32),
        ScanPaperSize::Letter => Some(WIA_PAGE_LETTER as i32),
        ScanPaperSize::Legal => Some(WIA_PAGE_USLEGAL as i32),
        ScanPaperSize::Max => None,
    } {
        let _ = write_prop_i32(&root_props, WIA_IPS_PAGE_SIZE, wia_page);
        let _ = write_prop_i32(&props, WIA_IPS_PAGE_SIZE, wia_page);
    }

    let max_x = match read_prop_attrs(&props, WIA_IPS_XEXTENT).and_then(|(_, g)| g.as_i32_vec()) {
        Some(v) if v.len() >= 3 && v[2] > 0 => Some(v[2]),
        _ => read_prop_i32(&props, WIA_IPS_MAX_HORIZONTAL_SIZE)
            .filter(|&m| m > 0)
            .map(|m| ((f64::from(m) / 1000.0) * f64::from(actual_x)).round() as i32),
    };
    let max_y = match read_prop_attrs(&props, WIA_IPS_YEXTENT).and_then(|(_, g)| g.as_i32_vec()) {
        Some(v) if v.len() >= 3 && v[2] > 0 => Some(v[2]),
        _ => read_prop_i32(&props, WIA_IPS_MAX_VERTICAL_SIZE)
            .filter(|&m| m > 0)
            .map(|m| ((f64::from(m) / 1000.0) * f64::from(actual_y)).round() as i32),
    };

    let (target_x, target_y) = if args.paper_size == ScanPaperSize::Max {
        (max_x, max_y)
    } else {
        let (w_in, h_in) = args.paper_size.inches(None);
        let want_x = (w_in * f64::from(actual_x)).round() as i32;
        let want_y = (h_in * f64::from(actual_y)).round() as i32;
        (
            Some(max_x.map_or(want_x, |mx| want_x.min(mx))),
            Some(max_y.map_or(want_y, |my| want_y.min(my))),
        )
    };
    let _ = write_prop_i32(&props, WIA_IPS_XPOS, 0);
    let _ = write_prop_i32(&props, WIA_IPS_YPOS, 0);
    if let Some(tx) = target_x {
        let _ = write_prop_i32(&props, WIA_IPS_XEXTENT, tx);
    }
    if let Some(ty) = target_y {
        let _ = write_prop_i32(&props, WIA_IPS_YEXTENT, ty);
    }

    Ok((actual_x, actual_y))
}

fn cancel_via_git(cookie: u32) -> windows::core::Result<()> {
    // SAFETY: COM is initialized on the calling thread; `StdGlobalInterfaceTable` is a system class.
    let git: IGlobalInterfaceTable = unsafe {
        CoCreateInstance(
            &CLSID_STD_GLOBAL_INTERFACE_TABLE,
            None,
            CLSCTX_INPROC_SERVER,
        )
    }?;
    let mut raw_ptr: *mut c_void = null_mut();
    // SAFETY: `cookie` was registered in GIT for `IWiaTransfer`.
    unsafe { git.GetInterfaceFromGlobal(cookie, &IWiaTransfer::IID, &mut raw_ptr) }?;
    if raw_ptr.is_null() {
        return Err(WinError::from_hresult(E_FAIL));
    }
    // SAFETY: `GetInterfaceFromGlobal` returned an owned ref-counted `IWiaTransfer`.
    let transfer = unsafe { IWiaTransfer::from_raw(raw_ptr) };
    // SAFETY: `transfer` is a valid COM proxy on this thread.
    unsafe { transfer.Cancel() }
}

fn register_in_git(transfer: &IWiaTransfer) -> Result<u32, ScanErrorKind> {
    // SAFETY: COM is initialized on this thread; `StdGlobalInterfaceTable` is a system class.
    let git: IGlobalInterfaceTable = unsafe {
        CoCreateInstance(
            &CLSID_STD_GLOBAL_INTERFACE_TABLE,
            None,
            CLSCTX_INPROC_SERVER,
        )
    }
    .map_err(|_| ScanErrorKind::DeviceError)?;
    // SAFETY: `transfer` is a live `IWiaTransfer`.
    unsafe { git.RegisterInterfaceInGlobal(transfer, &IWiaTransfer::IID) }
        .map_err(|_| ScanErrorKind::DeviceError)
}

fn revoke_from_git(cookie: u32) {
    if cookie == 0 {
        return;
    }
    // SAFETY: COM is initialized on this thread; `cookie` was registered in GIT.
    if let Ok(git) = unsafe {
        CoCreateInstance::<_, IGlobalInterfaceTable>(
            &CLSID_STD_GLOBAL_INTERFACE_TABLE,
            None,
            CLSCTX_INPROC_SERVER,
        )
    } {
        // SAFETY: Revoke the GIT cookie once `Download()` has finished.
        let _ = unsafe { git.RevokeInterfaceFromGlobal(cookie) };
    }
}

/// In-memory `IStream` bounded by both `max_page_bytes` (64 MiB) and the shared `BufferBudget`
/// (256 MiB total unreleased raw scan bytes).
struct BoundedStreamInner {
    state: Mutex<StreamState>,
    max_page_bytes: usize,
    budget: Arc<BufferBudget>,
    hit_page_limit: AtomicBool,
    hit_buffer_limit: AtomicBool,
}

struct StreamState {
    buf: Vec<u8>,
    pos: usize,
    reservation: BufferReservation,
}

impl BoundedStreamInner {
    fn new(max_page_bytes: usize, budget: Arc<BufferBudget>) -> Arc<Self> {
        let reservation = budget.empty_reservation();
        Arc::new(Self {
            state: Mutex::new(StreamState {
                buf: Vec::new(),
                pos: 0,
                reservation,
            }),
            max_page_bytes,
            budget,
            hit_page_limit: AtomicBool::new(false),
            hit_buffer_limit: AtomicBool::new(false),
        })
    }

    fn into_com_stream(self: &Arc<Self>) -> IStream {
        let boxed = Box::new(RawBoundedStream {
            vtable: &RAW_BOUNDED_STREAM_VTBL,
            ref_count: AtomicU32::new(1),
            inner: Arc::clone(self),
        });
        let raw = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: `RawBoundedStream` starts with `*const IStream_Vtbl` and has `ref_count == 1`;
        // `IStream::from_raw` takes ownership of that reference.
        unsafe { IStream::from_raw(raw) }
    }

    fn take_page(&self, dpi: (u32, u32)) -> Option<RawScannedPage> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.buf.is_empty() {
            return None;
        }
        guard.pos = 0;
        let bytes = std::mem::take(&mut guard.buf);
        let reservation =
            std::mem::replace(&mut guard.reservation, self.budget.empty_reservation());
        Some(RawScannedPage::new(bytes, Some(dpi), reservation))
    }
}

#[repr(C)]
struct RawBoundedStream {
    vtable: *const IStream_Vtbl,
    ref_count: AtomicU32,
    inner: Arc<BoundedStreamInner>,
}

const RAW_BOUNDED_STREAM_VTBL: IStream_Vtbl = IStream_Vtbl {
    base__: ISequentialStream_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: raw_stream_qi,
            AddRef: raw_stream_add_ref,
            Release: raw_stream_release,
        },
        Read: raw_stream_read,
        Write: raw_stream_write,
    },
    Seek: raw_stream_seek,
    SetSize: raw_stream_set_size,
    CopyTo: raw_stream_copy_to,
    Commit: raw_stream_commit,
    Revert: raw_stream_revert,
    LockRegion: raw_stream_lock_region,
    UnlockRegion: raw_stream_unlock_region,
    Stat: raw_stream_stat,
    Clone: raw_stream_clone,
};

unsafe extern "system" fn raw_stream_qi(
    this: *mut c_void,
    iid: *const GUID,
    interface: *mut *mut c_void,
) -> HRESULT {
    if interface.is_null() {
        return E_POINTER;
    }
    // SAFETY: `interface` was checked non-null.
    unsafe { *interface = null_mut() };
    if iid.is_null() {
        return E_POINTER;
    }
    // SAFETY: `iid` was checked non-null.
    let requested = unsafe { *iid };
    if requested == IUnknown::IID
        || requested == ISequentialStream::IID
        || requested == IStream::IID
    {
        // SAFETY: `this` points to a live `RawBoundedStream`.
        unsafe {
            raw_stream_add_ref(this);
            *interface = this;
        }
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn raw_stream_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a live `RawBoundedStream`.
    let obj = unsafe { &*this.cast::<RawBoundedStream>() };
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn raw_stream_release(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a heap-allocated `RawBoundedStream` with valid refcount.
    let obj = unsafe { &*this.cast::<RawBoundedStream>() };
    let prev = obj.ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        fence(Ordering::Acquire);
        // SAFETY: Last COM reference released; reconstruct `Box` once and drop it.
        unsafe { drop(Box::from_raw(this.cast::<RawBoundedStream>())) };
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn raw_stream_read(
    this: *mut c_void,
    pv: *mut c_void,
    cb: u32,
    pcbread: *mut u32,
) -> HRESULT {
    if pv.is_null() && cb > 0 {
        return E_POINTER;
    }
    // SAFETY: `this` points to a live `RawBoundedStream`.
    let inner = unsafe { &(*this.cast::<RawBoundedStream>()).inner };
    let mut guard = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let avail = guard.buf.len().saturating_sub(guard.pos);
    let to_read = (cb as usize).min(avail);
    if to_read > 0 {
        // SAFETY: Caller supplied writable `pv` for at least `cb >= to_read` bytes.
        unsafe {
            copy_nonoverlapping(guard.buf.as_ptr().add(guard.pos), pv.cast::<u8>(), to_read);
        }
    }
    guard.pos += to_read;
    if !pcbread.is_null() {
        // SAFETY: Caller provided valid `pcbread` pointer when non-null.
        unsafe { *pcbread = to_read as u32 };
    }
    if to_read < cb as usize { S_FALSE } else { S_OK }
}

unsafe extern "system" fn raw_stream_write(
    this: *mut c_void,
    pv: *const c_void,
    cb: u32,
    pcbwritten: *mut u32,
) -> HRESULT {
    if pv.is_null() && cb > 0 {
        return E_POINTER;
    }
    // SAFETY: `this` points to a live `RawBoundedStream`.
    let inner = unsafe { &(*this.cast::<RawBoundedStream>()).inner };
    let mut guard = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(end) = guard.pos.checked_add(cb as usize) else {
        inner.hit_page_limit.store(true, Ordering::Release);
        return STG_E_MEDIUMFULL;
    };
    if end > inner.max_page_bytes {
        inner.hit_page_limit.store(true, Ordering::Release);
        if !pcbwritten.is_null() {
            // SAFETY: Caller provided valid `pcbwritten` pointer when non-null.
            unsafe { *pcbwritten = 0 };
        }
        return STG_E_MEDIUMFULL;
    }
    if end > guard.buf.len() {
        let extra = end - guard.buf.len();
        if !inner.budget.try_grow(&mut guard.reservation, extra) {
            inner.hit_buffer_limit.store(true, Ordering::Release);
            if !pcbwritten.is_null() {
                // SAFETY: Caller provided valid `pcbwritten` pointer when non-null.
                unsafe { *pcbwritten = 0 };
            }
            return STG_E_MEDIUMFULL;
        }
        guard.buf.resize(end, 0);
    }
    if cb > 0 {
        // SAFETY: Caller supplied readable `pv` of `cb` bytes; target slice has length `cb`.
        unsafe {
            copy_nonoverlapping(
                pv.cast::<u8>(),
                guard.buf.as_mut_ptr().add(guard.pos),
                cb as usize,
            );
        }
    }
    guard.pos = end;
    if !pcbwritten.is_null() {
        // SAFETY: Caller provided valid `pcbwritten` pointer when non-null.
        unsafe { *pcbwritten = cb };
    }
    S_OK
}

unsafe extern "system" fn raw_stream_seek(
    this: *mut c_void,
    dlibmove: i64,
    dworigin: STREAM_SEEK,
    plibnewposition: *mut u64,
) -> HRESULT {
    // SAFETY: `this` points to a live `RawBoundedStream`.
    let inner = unsafe { &(*this.cast::<RawBoundedStream>()).inner };
    let mut guard = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let base: i128 = if dworigin == STREAM_SEEK_SET {
        0
    } else if dworigin == STREAM_SEEK_CUR {
        guard.pos as i128
    } else if dworigin == STREAM_SEEK_END {
        guard.buf.len() as i128
    } else {
        return STG_E_INVALIDFUNCTION;
    };
    let target = base + i128::from(dlibmove);
    if target < 0 || target > inner.max_page_bytes as i128 {
        return STG_E_INVALIDPARAMETER;
    }
    guard.pos = target as usize;
    if !plibnewposition.is_null() {
        // SAFETY: Caller provided valid `plibnewposition` when non-null.
        unsafe { *plibnewposition = guard.pos as u64 };
    }
    S_OK
}

unsafe extern "system" fn raw_stream_set_size(this: *mut c_void, libnewsize: u64) -> HRESULT {
    // SAFETY: `this` points to a live `RawBoundedStream`.
    let inner = unsafe { &(*this.cast::<RawBoundedStream>()).inner };
    if libnewsize > inner.max_page_bytes as u64 {
        inner.hit_page_limit.store(true, Ordering::Release);
        return STG_E_MEDIUMFULL;
    }
    let new_len = libnewsize as usize;
    let mut guard = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if new_len > guard.buf.len() {
        let extra = new_len - guard.buf.len();
        if !inner.budget.try_grow(&mut guard.reservation, extra) {
            inner.hit_buffer_limit.store(true, Ordering::Release);
            return STG_E_MEDIUMFULL;
        }
    } else if new_len < guard.buf.len() {
        let release = guard.buf.len() - new_len;
        inner.budget.shrink(&mut guard.reservation, release);
    }
    guard.buf.resize(new_len, 0);
    if guard.pos > guard.buf.len() {
        guard.pos = guard.buf.len();
    }
    S_OK
}

unsafe extern "system" fn raw_stream_copy_to(
    _this: *mut c_void,
    _pstm: *mut c_void,
    _cb: u64,
    _pcbread: *mut u64,
    _pcbwritten: *mut u64,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn raw_stream_commit(_this: *mut c_void, _grfcommitflags: u32) -> HRESULT {
    S_OK
}

unsafe extern "system" fn raw_stream_revert(_this: *mut c_void) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn raw_stream_lock_region(
    _this: *mut c_void,
    _liboffset: u64,
    _cb: u64,
    _dwlocktype: u32,
) -> HRESULT {
    STG_E_INVALIDFUNCTION
}

unsafe extern "system" fn raw_stream_unlock_region(
    _this: *mut c_void,
    _liboffset: u64,
    _cb: u64,
    _dwlocktype: u32,
) -> HRESULT {
    STG_E_INVALIDFUNCTION
}

unsafe extern "system" fn raw_stream_stat(
    this: *mut c_void,
    pstatstg: *mut STATSTG,
    _grfstatflag: u32,
) -> HRESULT {
    if pstatstg.is_null() {
        return E_POINTER;
    }
    // SAFETY: `this` points to a live `RawBoundedStream`.
    let inner = unsafe { &(*this.cast::<RawBoundedStream>()).inner };
    let guard = inner
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: Caller provided valid writable `STATSTG`.
    unsafe {
        *pstatstg = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: guard.buf.len() as u64,
            ..Default::default()
        };
    }
    S_OK
}

unsafe extern "system" fn raw_stream_clone(_this: *mut c_void, ppstm: *mut *mut c_void) -> HRESULT {
    if !ppstm.is_null() {
        // SAFETY: Initialize out-param to null.
        unsafe { *ppstm = null_mut() };
    }
    E_NOTIMPL
}

struct TransferCallbackState {
    max_page_bytes: usize,
    budget: Arc<BufferBudget>,
    dpi: (u32, u32),
    sink: mpsc::Sender<BackendScanMessage>,
    cancel: Arc<WiaCancelHandle>,
    current_stream: Mutex<Option<Arc<BoundedStreamInner>>>,
    page_counter: AtomicU32,
    hit_page_limit: AtomicBool,
    hit_buffer_limit: AtomicBool,
}

impl TransferCallbackState {
    fn into_com_callback(self: &Arc<Self>) -> IWiaTransferCallback {
        let boxed = Box::new(RawTransferCallback {
            vtable: &RAW_TRANSFER_CALLBACK_VTBL,
            ref_count: AtomicU32::new(1),
            state: Arc::clone(self),
        });
        let raw = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: `RawTransferCallback` starts with `*const IWiaTransferCallback_Vtbl` and has
        // `ref_count == 1`; `IWiaTransferCallback::from_raw` owns that reference.
        unsafe { IWiaTransferCallback::from_raw(raw) }
    }

    fn flush_current_stream(&self) {
        let stream = self
            .current_stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(stream) = stream {
            if stream.hit_page_limit.load(Ordering::Acquire) {
                self.hit_page_limit.store(true, Ordering::Release);
            }
            if stream.hit_buffer_limit.load(Ordering::Acquire) {
                self.hit_buffer_limit.store(true, Ordering::Release);
            }
            if !self.cancel.is_requested()
                && !stream.hit_page_limit.load(Ordering::Acquire)
                && !stream.hit_buffer_limit.load(Ordering::Acquire)
                && let Some(page) = stream.take_page(self.dpi)
            {
                let _ = self.sink.send(BackendScanMessage::Page(page));
            }
        }
    }
}

#[repr(C)]
struct RawTransferCallback {
    vtable: *const IWiaTransferCallback_Vtbl,
    ref_count: AtomicU32,
    state: Arc<TransferCallbackState>,
}

const RAW_TRANSFER_CALLBACK_VTBL: IWiaTransferCallback_Vtbl = IWiaTransferCallback_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: raw_cb_qi,
        AddRef: raw_cb_add_ref,
        Release: raw_cb_release,
    },
    TransferCallback: raw_cb_transfer,
    GetNextStream: raw_cb_get_next_stream,
};

unsafe extern "system" fn raw_cb_qi(
    this: *mut c_void,
    iid: *const GUID,
    interface: *mut *mut c_void,
) -> HRESULT {
    if interface.is_null() {
        return E_POINTER;
    }
    // SAFETY: `interface` was checked non-null.
    unsafe { *interface = null_mut() };
    if iid.is_null() {
        return E_POINTER;
    }
    // SAFETY: `iid` was checked non-null.
    let requested = unsafe { *iid };
    if requested == IUnknown::IID || requested == IWiaTransferCallback::IID {
        // SAFETY: `this` points to a live `RawTransferCallback`.
        unsafe {
            raw_cb_add_ref(this);
            *interface = this;
        }
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn raw_cb_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a live `RawTransferCallback`.
    let obj = unsafe { &*this.cast::<RawTransferCallback>() };
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn raw_cb_release(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a heap-allocated `RawTransferCallback`.
    let obj = unsafe { &*this.cast::<RawTransferCallback>() };
    let prev = obj.ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        fence(Ordering::Acquire);
        // SAFETY: Last COM reference released; reconstruct `Box` once and drop it.
        unsafe { drop(Box::from_raw(this.cast::<RawTransferCallback>())) };
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn raw_cb_transfer(
    this: *mut c_void,
    _lflags: i32,
    pwiatransferparams: *const WiaTransferParams,
) -> HRESULT {
    // SAFETY: `this` points to a live `RawTransferCallback`.
    let state = unsafe { &(*this.cast::<RawTransferCallback>()).state };
    if pwiatransferparams.is_null() {
        return S_OK;
    }
    // SAFETY: WIA provides a valid `WiaTransferParams` pointer for the callback duration.
    let params = unsafe { *pwiatransferparams };
    if params.ulTransferredBytes > state.max_page_bytes as u64 {
        state.hit_page_limit.store(true, Ordering::Release);
        state.cancel.cancel();
        return STG_E_MEDIUMFULL;
    }
    match params.lMessage as u32 {
        WIA_TRANSFER_MSG_STATUS => {
            if !state.cancel.is_requested() {
                let page_number = state.page_counter.load(Ordering::Relaxed).max(1);
                let percent = params.lPercentComplete.clamp(0, 100) as u8;
                let _ = state.sink.send(BackendScanMessage::Progress {
                    page_number,
                    percent,
                });
            }
        }
        WIA_TRANSFER_MSG_END_OF_STREAM => {
            state.flush_current_stream();
        }
        _ => {}
    }
    S_OK
}

unsafe extern "system" fn raw_cb_get_next_stream(
    this: *mut c_void,
    _lflags: i32,
    _bstritemname: *mut c_void,
    _bstrfullitemname: *mut c_void,
    ppdestination: *mut *mut c_void,
) -> HRESULT {
    if ppdestination.is_null() {
        return E_POINTER;
    }
    // SAFETY: `ppdestination` was checked non-null.
    unsafe { *ppdestination = null_mut() };
    // SAFETY: `this` points to a live `RawTransferCallback`.
    let state = unsafe { &(*this.cast::<RawTransferCallback>()).state };

    // Flush any previous stream that did not emit END_OF_STREAM before starting the next page.
    state.flush_current_stream();
    if state.cancel.is_requested() {
        return S_FALSE;
    }

    state.page_counter.fetch_add(1, Ordering::Relaxed);
    let inner = BoundedStreamInner::new(state.max_page_bytes, Arc::clone(&state.budget));
    let com_stream = inner.into_com_stream();
    *state
        .current_stream
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(inner);

    // SAFETY: `ppdestination` was checked non-null; `into_raw` transfers one COM refcount.
    unsafe { *ppdestination = com_stream.into_raw() };
    S_OK
}

fn run_wia_scan(
    args: &ScanStartArgs,
    max_page_bytes: usize,
    budget: Arc<BufferBudget>,
    sink: &mpsc::Sender<BackendScanMessage>,
    cancel: &Arc<WiaCancelHandle>,
) -> Result<(), ScanErrorKind> {
    if cancel.is_requested() {
        return Ok(());
    }
    let mgr = create_dev_mgr()?;
    let id_bstr = BSTR::from(args.device_id.as_str());
    // SAFETY: `mgr` is live and `id_bstr` is a valid `BSTR`.
    let root = unsafe { mgr.CreateDevice(0, &id_bstr) }.map_err(|e| map_hresult(e.code()))?;
    let item = select_scan_item(&root, args.source)?;
    configure_source(&root, &item, args.source)?;
    let dpi = configure_scan_item(&root, &item, args)?;
    let transfer: IWiaTransfer = item.cast().map_err(|_| ScanErrorKind::DeviceError)?;

    let cookie = register_in_git(&transfer)?;
    cancel.set_cookie(cookie);

    let cb_state = Arc::new(TransferCallbackState {
        max_page_bytes,
        budget,
        dpi,
        sink: sink.clone(),
        cancel: Arc::clone(cancel),
        current_stream: Mutex::new(None),
        page_counter: AtomicU32::new(0),
        hit_page_limit: AtomicBool::new(false),
        hit_buffer_limit: AtomicBool::new(false),
    });
    let callback_com = cb_state.into_com_callback();

    // SAFETY: `transfer` and `callback_com` are live COM objects on this MTA thread.
    let download_res = unsafe { transfer.Download(0, &callback_com) };
    drop(callback_com);
    let revoked = cancel.clear_cookie();
    revoke_from_git(revoked);

    // Flush any remaining page stream after Download() returns.
    cb_state.flush_current_stream();

    if cb_state.hit_buffer_limit.load(Ordering::Acquire) {
        return Err(ScanErrorKind::BufferFull);
    }
    if cb_state.hit_page_limit.load(Ordering::Acquire) {
        return Err(ScanErrorKind::PageTooLarge);
    }
    if cancel.is_requested() {
        return Ok(());
    }
    download_res.map_err(|e| map_hresult(e.code()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_classification_identifies_wsd_escl_and_local() {
        assert_eq!(
            classify_transport(
                "local",
                "SWD\\DAFUPnPProvider\\uuid:123",
                "urn:uuid:1234-5678"
            ),
            ScanTransport::Network
        );
        assert_eq!(
            classify_transport("local", "SWD\\DAFWSDProvider\\urn:uuid:abc", "WSD-port"),
            ScanTransport::Network
        );
        assert_eq!(
            classify_transport("network", "USB\\VID_04B8", "USB001"),
            ScanTransport::Network
        );
        assert_eq!(
            classify_transport("local", "SWD\\Escl\\{1111-2222}", "SWD\\Escl\\{1111-2222}"),
            ScanTransport::MayBeNetwork
        );
        assert_eq!(
            classify_transport("local", "USB\\VID_04B8&PID_1122", "USB001"),
            ScanTransport::Local
        );
    }

    #[test]
    fn hresult_mapping_covers_wia_and_service_errors() {
        assert_eq!(
            map_hresult(WIA_ERROR_PAPER_EMPTY),
            ScanErrorKind::PaperEmpty
        );
        assert_eq!(map_hresult(WIA_ERROR_PAPER_JAM), ScanErrorKind::PaperJam);
        assert_eq!(map_hresult(WIA_ERROR_COVER_OPEN), ScanErrorKind::CoverOpen);
        assert_eq!(map_hresult(WIA_ERROR_OFFLINE), ScanErrorKind::DeviceOffline);
        assert_eq!(
            map_hresult(WIA_S_NO_DEVICE_AVAILABLE),
            ScanErrorKind::DeviceOffline
        );
        assert_eq!(map_hresult(WIA_ERROR_BUSY), ScanErrorKind::DeviceBusy);
        assert_eq!(
            map_hresult(WIA_ERROR_DEVICE_COMMUNICATION),
            ScanErrorKind::CommunicationError
        );
        assert_eq!(
            map_hresult(HRESULT::from_win32(ERROR_SERVICE_NOT_ACTIVE.0)),
            ScanErrorKind::ServiceUnavailable
        );
        assert_eq!(
            map_hresult(CO_E_SERVER_EXEC_FAILURE),
            ScanErrorKind::ServiceUnavailable
        );
        assert_eq!(map_hresult(STG_E_MEDIUMFULL), ScanErrorKind::PageTooLarge);
    }

    #[test]
    fn bounded_stream_enforces_page_limit_and_buffer_budget() {
        let budget = Arc::new(BufferBudget::new(100));
        let stream = BoundedStreamInner::new(64, Arc::clone(&budget));
        let com = stream.into_com_stream();

        let chunk = [0xABu8; 40];
        let mut written = 0u32;
        // SAFETY: `com` is our own valid in-memory `IStream`; `chunk` is readable for 40 bytes.
        let hr1 = unsafe { com.Write(chunk.as_ptr().cast(), 40, Some(&mut written)) };
        assert_eq!(hr1, S_OK);
        assert_eq!(written, 40);
        assert_eq!(budget.used(), 40);

        // Exceeds per-page 64-byte limit -> STG_E_MEDIUMFULL.
        let mut written2 = 99u32;
        // SAFETY: `com` is valid; `chunk` is readable for 40 bytes.
        let hr2 = unsafe { com.Write(chunk.as_ptr().cast(), 40, Some(&mut written2)) };
        assert_eq!(hr2, STG_E_MEDIUMFULL);
        assert_eq!(written2, 0);
        assert!(stream.hit_page_limit.load(Ordering::Acquire));
        assert_eq!(budget.used(), 40);

        // Taking the page keeps the reservation alive until the page is dropped.
        let page = stream.take_page((300, 300)).expect("page");
        assert_eq!(page.bytes.len(), 40);
        assert_eq!(budget.used(), 40);
        drop(page);
        assert_eq!(budget.used(), 0);

        // Global buffer budget (100 bytes) stops a second stream when full.
        let s1 = BoundedStreamInner::new(200, Arc::clone(&budget));
        let c1 = s1.into_com_stream();
        let data80 = [1u8; 80];
        // SAFETY: `c1` is valid; `data80` is readable for 80 bytes.
        assert_eq!(unsafe { c1.Write(data80.as_ptr().cast(), 80, None) }, S_OK);
        assert_eq!(budget.used(), 80);

        let s2 = BoundedStreamInner::new(200, Arc::clone(&budget));
        let c2 = s2.into_com_stream();
        // SAFETY: `c2` is valid; `data80` is readable for 40 bytes.
        assert_eq!(
            unsafe { c2.Write(data80.as_ptr().cast(), 40, None) },
            STG_E_MEDIUMFULL
        );
        assert!(s2.hit_buffer_limit.load(Ordering::Acquire));

        drop(c1);
        drop(s1);
        drop(c2);
        drop(s2);
        assert_eq!(budget.used(), 0);
    }
}
