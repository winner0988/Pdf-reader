//! Scanner session management and WIA 2.0 integration (B7-07, #689, ADR 0031).
//!
//! Architecture:
//! - Hardware access lives behind [`ScanBackend`] (production: [`wia::WiaBackend`], unit tests:
//!   fake backends under `#[cfg(test)]`).
//! - Raw scanned image bytes are bounded per page (`MAX_SCAN_PAGE_BYTES`, 64 MiB) and globally
//!   across all unreleased raw buffers (`MAX_SCAN_BUFFER_BYTES`, 256 MiB) via [`BufferBudget`].
//! - Each received page is sent immediately to a dedicated sandboxed `pdf_worker` (`ScanAddPage`)
//!   which decodes the untrusted image, strips metadata, builds a clean compressed single-page
//!   PDF, and renders a PNG thumbnail. The main process immediately drops the raw image bytes.
//! - If a single page fails to decode or crashes the worker, only that page fails; already-scanned
//!   pages remain intact and subsequent pages continue on a fresh worker.
//! - Cancellation and per-page timeout (300 s) immediately return control to the UI while the
//!   underlying hardware `Download()` drains in the background; late results are discarded and the
//!   same device cannot start another scan until its previous transfer finishes.

mod wia;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use ipc_contract::limits::{
    MAX_DOCUMENT_BYTES, MAX_SCAN_BUFFER_BYTES, MAX_SCAN_PAGE_BYTES, MAX_SCAN_PAGES,
    MAX_SOURCE_BYTES, SCAN_PAGE_TIMEOUT_SECS,
};
use ipc_contract::types::{
    DocumentId, ErrorCode, IpcError, PagesSource, Rotation, ScanCreateResult, ScanDevice,
    ScanErrorKind, ScanEvent, ScanListResult, ScanPageId, ScanPageInfo, ScanPageMoveArgs,
    ScanPageRemoveArgs, ScanPageRotateArgs, ScanSource, ScanStartArgs,
};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{WorkerErrorCode, WorkerResponse};
use worker_host::{HostConfig, HostError, WorkerHost};

use crate::documents::Documents;
use crate::saving::{self, Temporary};

/// Shared atomic byte budget tracking unreleased raw scanned image bytes in the main process
/// (default ceiling: `MAX_SCAN_BUFFER_BYTES`, 256 MiB).
pub struct BufferBudget {
    used: AtomicUsize,
    limit: usize,
}

impl BufferBudget {
    pub fn new(limit: usize) -> Self {
        Self {
            used: AtomicUsize::new(0),
            limit,
        }
    }

    #[cfg(test)]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    pub fn empty_reservation(self: &Arc<Self>) -> BufferReservation {
        BufferReservation {
            budget: Arc::clone(self),
            bytes: 0,
        }
    }

    #[cfg(test)]
    pub fn try_reserve(self: &Arc<Self>, bytes: usize) -> Option<BufferReservation> {
        let mut res = self.empty_reservation();
        if self.try_grow(&mut res, bytes) {
            Some(res)
        } else {
            None
        }
    }

    pub fn try_grow(&self, res: &mut BufferReservation, extra: usize) -> bool {
        if extra == 0 {
            return true;
        }
        let mut cur = self.used.load(Ordering::Acquire);
        loop {
            let Some(next) = cur.checked_add(extra) else {
                return false;
            };
            if next > self.limit {
                return false;
            }
            match self
                .used
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    res.bytes += extra;
                    return true;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn shrink(&self, res: &mut BufferReservation, release: usize) {
        let actual = release.min(res.bytes);
        if actual > 0 {
            res.bytes -= actual;
            self.used.fetch_sub(actual, Ordering::Release);
        }
    }
}

/// RAII token accounting for raw scanned bytes held in the main process. Dropping it immediately
/// releases its bytes back to [`BufferBudget`].
pub struct BufferReservation {
    budget: Arc<BufferBudget>,
    bytes: usize,
}

impl Drop for BufferReservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.budget.used.fetch_sub(self.bytes, Ordering::Release);
            self.bytes = 0;
        }
    }
}

/// One raw scanned page delivered by a [`ScanBackend`] before the sandboxed worker decodes it.
pub struct RawScannedPage {
    pub bytes: Vec<u8>,
    pub dpi: Option<(u32, u32)>,
    _reservation: BufferReservation,
}

impl RawScannedPage {
    pub fn new(bytes: Vec<u8>, dpi: Option<(u32, u32)>, reservation: BufferReservation) -> Self {
        Self {
            bytes,
            dpi,
            _reservation: reservation,
        }
    }
}

/// Messages produced by a [`ScanBackend`] while scanning.
pub enum BackendScanMessage {
    Progress { page_number: u32, percent: u8 },
    Page(RawScannedPage),
    Finished,
    Failed(ScanErrorKind),
}

/// Cross-thread cancellation hook returned by [`ScanBackend::start_scan`].
pub trait CancelHandle: Send + Sync {
    fn cancel(&self);
}

/// Hardware scanner abstraction. Production uses [`wia::WiaBackend`]; unit tests inject fake
/// backends under `#[cfg(test)]`.
pub trait ScanBackend: Send + Sync + 'static {
    fn list_devices(&self) -> Result<Vec<ScanDevice>, ScanErrorKind>;
    fn start_scan(
        &self,
        args: ScanStartArgs,
        max_page_bytes: usize,
        budget: Arc<BufferBudget>,
        sink: mpsc::Sender<BackendScanMessage>,
        on_hardware_done: Box<dyn FnOnce() + Send>,
    ) -> Result<Arc<dyn CancelHandle>, ScanErrorKind>;
}

struct KeptScanPage {
    id: ScanPageId,
    pdf_bytes: Vec<u8>,
    rotation: Rotation,
}

struct ScanSession {
    host: WorkerHost,
    next_id: u32,
    pages: Vec<KeptScanPage>,
    total_pdf_bytes: u64,
}

impl ScanSession {
    fn new(worker: PathBuf) -> Self {
        Self {
            host: WorkerHost::new(worker, HostConfig::default()),
            next_id: 1,
            pages: Vec::new(),
            total_pdf_bytes: 0,
        }
    }

    fn alloc_id(&mut self) -> ScanPageId {
        let id = ScanPageId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }
}

struct ActiveScan {
    cancelled: Arc<AtomicBool>,
    cancel_handle: Arc<dyn CancelHandle>,
    wake_cancel: mpsc::Sender<LoopSignal>,
}

enum LoopSignal {
    Backend(BackendScanMessage),
    Cancel,
}

/// Coordinates WIA device listing, active scan transfers, and the dedicated scan worker session.
pub struct ScanManager {
    backend: Arc<dyn ScanBackend>,
    worker_path: PathBuf,
    max_page_bytes: usize,
    max_source_bytes: usize,
    page_timeout: Duration,
    budget: Arc<BufferBudget>,
    session: Mutex<Option<ScanSession>>,
    active_scan: Mutex<Option<ActiveScan>>,
    busy_devices: Arc<Mutex<HashSet<String>>>,
}

impl ScanManager {
    /// Creates the production scanner manager backed by WIA 2.0.
    pub fn new_wia(worker_path: PathBuf) -> Self {
        Self::with_backend(
            Arc::new(wia::WiaBackend),
            worker_path,
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(SCAN_PAGE_TIMEOUT_SECS),
        )
    }

    pub fn with_backend(
        backend: Arc<dyn ScanBackend>,
        worker_path: PathBuf,
        max_page_bytes: usize,
        max_buffer_bytes: usize,
        page_timeout: Duration,
    ) -> Self {
        Self {
            backend,
            worker_path,
            max_page_bytes,
            max_source_bytes: MAX_SOURCE_BYTES,
            page_timeout,
            budget: Arc::new(BufferBudget::new(max_buffer_bytes)),
            session: Mutex::new(None),
            active_scan: Mutex::new(None),
            busy_devices: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    #[cfg(test)]
    pub fn with_max_source_bytes(mut self, max_source_bytes: usize) -> Self {
        self.max_source_bytes = max_source_bytes;
        self
    }

    /// Lists available WIA scanners, marking any device whose previous transfer is still draining.
    pub fn list_devices(&self) -> ScanListResult {
        match self.backend.list_devices() {
            Ok(mut devices) => {
                let busy = self.lock_busy();
                for dev in &mut devices {
                    dev.busy = busy.contains(&dev.id);
                }
                ScanListResult {
                    devices,
                    error: None,
                }
            }
            Err(kind) => ScanListResult {
                devices: Vec::new(),
                error: Some(kind),
            },
        }
    }

    /// Starts scanning from `args.device_id` and streams progress/pages/errors to `on_event`.
    /// Returns as soon as scanning finishes, fails, times out, or is cancelled (without waiting
    /// for cancelled hardware `Download()` to finish).
    pub fn start_scan(
        &self,
        args: ScanStartArgs,
        on_event: &dyn Fn(ScanEvent),
    ) -> Result<(), IpcError> {
        args.validate().map_err(|e| IpcError {
            code: ErrorCode::InvalidArgument,
            message: e.to_string(),
        })?;

        // Ensure a session exists and check page limit before talking to the scanner.
        {
            let mut guard = self.lock_session();
            let session = guard.get_or_insert_with(|| ScanSession::new(self.worker_path.clone()));
            if session.pages.len() >= MAX_SCAN_PAGES {
                on_event(ScanEvent::Failed {
                    reason: ScanErrorKind::TooManyPages,
                });
                return Ok(());
            }
        }

        // Reject if another scan is active in the UI or if this specific device is still draining.
        {
            let active = self.lock_active();
            if active.is_some() {
                on_event(ScanEvent::Failed {
                    reason: ScanErrorKind::DeviceBusy,
                });
                return Ok(());
            }
        }
        {
            let mut busy = self.lock_busy();
            if busy.contains(&args.device_id) {
                on_event(ScanEvent::Failed {
                    reason: ScanErrorKind::DeviceBusy,
                });
                return Ok(());
            }
            busy.insert(args.device_id.clone());
        }

        let (backend_tx, backend_rx) = mpsc::channel::<BackendScanMessage>();
        let (loop_tx, loop_rx) = mpsc::channel::<LoopSignal>();
        let forward_tx = loop_tx.clone();
        std::thread::Builder::new()
            .name("pdf-reader-scan-fwd".to_owned())
            .spawn(move || {
                while let Ok(msg) = backend_rx.recv() {
                    if forward_tx.send(LoopSignal::Backend(msg)).is_err() {
                        // Coordinator already exited (e.g. cancelled/timed out): drop late raw
                        // pages immediately so their BufferReservation frees right away.
                        break;
                    }
                }
            })
            .map_err(|e| IpcError {
                code: ErrorCode::Internal,
                message: format!("failed to spawn scan forwarder: {e}"),
            })?;

        let busy_devices = Arc::clone(&self.busy_devices);
        let dev_id_done = args.device_id.clone();
        let on_hardware_done: Box<dyn FnOnce() + Send> = Box::new(move || {
            busy_devices
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&dev_id_done);
        });

        let cancel_handle = match self.backend.start_scan(
            args.clone(),
            self.max_page_bytes,
            Arc::clone(&self.budget),
            backend_tx,
            on_hardware_done,
        ) {
            Ok(h) => h,
            Err(kind) => {
                self.lock_busy().remove(&args.device_id);
                on_event(ScanEvent::Failed { reason: kind });
                return Ok(());
            }
        };

        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut active = self.lock_active();
            *active = Some(ActiveScan {
                cancelled: Arc::clone(&cancelled),
                cancel_handle: Arc::clone(&cancel_handle),
                wake_cancel: loop_tx,
            });
        }
        struct ActiveGuard<'a>(&'a Mutex<Option<ActiveScan>>);
        impl Drop for ActiveGuard<'_> {
            fn drop(&mut self) {
                *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
        }
        let _active_guard = ActiveGuard(&self.active_scan);

        let mut added_count = 0u32;
        let mut received_count = 0u32;
        let mut page_deadline = Instant::now() + self.page_timeout;

        loop {
            if cancelled.load(Ordering::Acquire) {
                on_event(ScanEvent::Cancelled);
                break;
            }
            let now = Instant::now();
            let remaining = page_deadline.saturating_duration_since(now);
            if remaining.is_zero() {
                cancelled.store(true, Ordering::Release);
                cancel_handle.cancel();
                on_event(ScanEvent::Failed {
                    reason: ScanErrorKind::Timeout,
                });
                break;
            }

            match loop_rx.recv_timeout(remaining) {
                Ok(LoopSignal::Cancel) => {
                    on_event(ScanEvent::Cancelled);
                    break;
                }
                Ok(LoopSignal::Backend(BackendScanMessage::Progress {
                    page_number,
                    percent,
                })) => {
                    if !cancelled.load(Ordering::Acquire) {
                        on_event(ScanEvent::Progress {
                            page_number,
                            percent,
                        });
                    }
                }
                Ok(LoopSignal::Backend(BackendScanMessage::Page(raw))) => {
                    // Reset per-page timeout for the next page.
                    page_deadline = Instant::now() + self.page_timeout;
                    if cancelled.load(Ordering::Acquire) {
                        drop(raw);
                        on_event(ScanEvent::Cancelled);
                        break;
                    }
                    received_count = received_count.saturating_add(1);
                    match self.ingest_raw_page(raw) {
                        Ok(info) => {
                            added_count = added_count.saturating_add(1);
                            on_event(ScanEvent::PageAdded { page: info });
                        }
                        Err(ScanErrorKind::TooManyPages) => {
                            cancelled.store(true, Ordering::Release);
                            cancel_handle.cancel();
                            on_event(ScanEvent::Failed {
                                reason: ScanErrorKind::TooManyPages,
                            });
                            break;
                        }
                        Err(reason) => {
                            // One bad page or worker crash never loses earlier pages.
                            on_event(ScanEvent::PageFailed {
                                page_number: received_count,
                                reason,
                            });
                        }
                    }
                }
                Ok(LoopSignal::Backend(BackendScanMessage::Finished)) => {
                    if cancelled.load(Ordering::Acquire) {
                        on_event(ScanEvent::Cancelled);
                    } else if matches!(args.source, ScanSource::Feeder | ScanSource::Duplex)
                        && received_count == 0
                    {
                        // eSCL feeder returns S_OK with 0 pages when the tray is empty (POC #758).
                        on_event(ScanEvent::Failed {
                            reason: ScanErrorKind::PaperEmpty,
                        });
                    } else {
                        on_event(ScanEvent::Finished { added: added_count });
                    }
                    break;
                }
                Ok(LoopSignal::Backend(BackendScanMessage::Failed(reason))) => {
                    if cancelled.load(Ordering::Acquire) {
                        on_event(ScanEvent::Cancelled);
                    } else {
                        on_event(ScanEvent::Failed { reason });
                    }
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    cancelled.store(true, Ordering::Release);
                    cancel_handle.cancel();
                    on_event(ScanEvent::Failed {
                        reason: ScanErrorKind::Timeout,
                    });
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if cancelled.load(Ordering::Acquire) {
                        on_event(ScanEvent::Cancelled);
                    } else {
                        on_event(ScanEvent::Failed {
                            reason: ScanErrorKind::DeviceError,
                        });
                    }
                    break;
                }
            }
        }

        Ok(())
    }

    /// Sends one raw scanned page to the dedicated sandboxed worker, immediately dropping the raw
    /// bytes (and freeing its [`BufferReservation`]) before returning.
    fn ingest_raw_page(&self, raw: RawScannedPage) -> Result<ScanPageInfo, ScanErrorKind> {
        let RawScannedPage {
            bytes,
            dpi,
            _reservation,
        } = raw;

        if bytes.is_empty() {
            drop(_reservation);
            return Err(ScanErrorKind::DecodeFailed);
        }
        if bytes.len() > self.max_page_bytes {
            drop(_reservation);
            return Err(ScanErrorKind::PageTooLarge);
        }

        let mut guard = self.lock_session();
        let Some(session) = guard.as_mut() else {
            drop(_reservation);
            return Err(ScanErrorKind::Cancelled);
        };
        if session.pages.len() >= MAX_SCAN_PAGES {
            drop(_reservation);
            return Err(ScanErrorKind::TooManyPages);
        }

        let response = session.host.scan_add_page(bytes, dpi);
        // Immediately release raw image memory reservation now that bytes have been handed off.
        drop(_reservation);

        match response {
            Ok(WorkerResponse::ScanPageAdded {
                pdf_bytes,
                width_pt,
                height_pt,
                thumbnail_png,
                thumbnail_width,
                thumbnail_height,
                ..
            }) => {
                let page_len = pdf_bytes.len() as u64;
                if session
                    .total_pdf_bytes
                    .checked_add(page_len)
                    .is_none_or(|total| total > MAX_DOCUMENT_BYTES)
                {
                    return Err(ScanErrorKind::PageTooLarge);
                }
                let id = session.alloc_id();
                session.total_pdf_bytes += page_len;
                session.pages.push(KeptScanPage {
                    id,
                    pdf_bytes,
                    rotation: Rotation::None,
                });
                Ok(ScanPageInfo {
                    id,
                    width_pt,
                    height_pt,
                    rotation: Rotation::None,
                    thumbnail_width,
                    thumbnail_height,
                    thumbnail_png,
                })
            }
            Ok(_) => Err(ScanErrorKind::DecodeFailed),
            Err(HostError::Worker(err)) => match err.code {
                ipc_contract::worker::WorkerErrorCode::LimitExceeded => {
                    Err(ScanErrorKind::PageTooLarge)
                }
                _ => Err(ScanErrorKind::DecodeFailed),
            },
            Err(HostError::Crashed | HostError::Timeout | HostError::ProtocolViolation(_)) => {
                // WorkerHost already dropped the dead process; next page spawns a fresh worker.
                Err(ScanErrorKind::DecodeFailed)
            }
            Err(_) => Err(ScanErrorKind::DeviceError),
        }
    }

    /// Cancels an active scan immediately without waiting for hardware `Download()` to drain.
    /// Already-scanned pages remain in the session.
    pub fn cancel_scan(&self) {
        let guard = self.lock_active();
        if let Some(active) = guard.as_ref() {
            active.cancelled.store(true, Ordering::Release);
            active.cancel_handle.cancel();
            let _ = active.wake_cancel.send(LoopSignal::Cancel);
        }
    }

    /// Removes one scanned page from the active session and immediately frees its PDF bytes.
    pub fn remove_page(&self, args: ScanPageRemoveArgs) -> Result<(), IpcError> {
        args.validate().map_err(validation_error)?;
        self.ensure_not_scanning()?;
        let mut guard = self.lock_session();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active scan session"));
        };
        let Some(pos) = session.pages.iter().position(|p| p.id == args.page) else {
            return Err(invalid_argument("unknown scanned page"));
        };
        let removed = session.pages.remove(pos);
        session.total_pdf_bytes = session
            .total_pdf_bytes
            .saturating_sub(removed.pdf_bytes.len() as u64);
        Ok(())
    }

    /// Adds clockwise rotation `args.by` to one scanned page and returns its new rotation.
    pub fn rotate_page(&self, args: ScanPageRotateArgs) -> Result<Rotation, IpcError> {
        args.validate().map_err(validation_error)?;
        self.ensure_not_scanning()?;
        let mut guard = self.lock_session();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active scan session"));
        };
        let Some(page) = session.pages.iter_mut().find(|p| p.id == args.page) else {
            return Err(invalid_argument("unknown scanned page"));
        };
        let next = match (page.rotation.degrees() + args.by.degrees()) % 360 {
            90 => Rotation::Cw90,
            180 => Rotation::Cw180,
            270 => Rotation::Cw270,
            _ => Rotation::None,
        };
        page.rotation = next;
        Ok(next)
    }

    /// Moves one scanned page to 0-based index `args.to_index`.
    pub fn move_page(&self, args: ScanPageMoveArgs) -> Result<(), IpcError> {
        args.validate().map_err(validation_error)?;
        self.ensure_not_scanning()?;
        let mut guard = self.lock_session();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active scan session"));
        };
        let dest = args.to_index as usize;
        if dest >= session.pages.len() {
            return Err(invalid_argument("destination index out of range"));
        }
        let Some(from) = session.pages.iter().position(|p| p.id == args.page) else {
            return Err(invalid_argument("unknown scanned page"));
        };
        if from != dest {
            let page = session.pages.remove(from);
            session.pages.insert(dest, page);
        }
        Ok(())
    }

    /// Checks whether the active session has at least one page ready to save.
    pub fn has_pages(&self) -> Result<bool, IpcError> {
        self.ensure_not_scanning()?;
        let guard = self.lock_session();
        Ok(guard.as_ref().is_some_and(|s| !s.pages.is_empty()))
    }

    /// Assembles all kept scanned pages in their current order and rotations using the dedicated
    /// scan worker, atomically writes the PDF to `destination`, and closes the session on success.
    pub fn create_pdf(&self, destination: &Path) -> Result<ScanCreateResult, IpcError> {
        self.ensure_not_scanning()?;
        saving::check_writable(destination)?;

        let mut guard = self.lock_session();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active scan session"));
        };
        if session.pages.is_empty() {
            return Err(invalid_argument("no scanned pages"));
        }

        let mut temporary = Temporary::new(destination)?;
        append_all_pages(session)?;

        let (bytes, pages) = match session.host.scan_write_pdf(temporary.file()) {
            Ok(WorkerResponse::ScanPdfWritten { bytes, pages, .. }) => (bytes, pages),
            Ok(_) => {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "unexpected worker response to ScanWritePdf".to_owned(),
                });
            }
            Err(error) => {
                return Err(IpcError {
                    code: error.code(),
                    message: error.to_string(),
                });
            }
        };

        temporary.check(bytes)?;
        temporary.replace(destination)?;
        // Success: drop the session, freeing all kept page bytes and terminating the scan worker.
        *guard = None;
        Ok(ScanCreateResult { pages })
    }

    /// Assembles all kept scanned pages in their current order and rotations using the dedicated
    /// scan worker (sharing the same page-assembly path as [`Self::create_pdf`]) and registers the
    /// resulting clean PDF as a pages source of `doc` for `Edit::InsertPages` (B7-07, #689,
    /// ADR 0031).
    ///
    /// If the assembled PDF exceeds `MAX_SOURCE_BYTES` (64 MiB) or `doc`'s kept sources would
    /// exceed `MAX_SOURCES_BYTES` (128 MiB) / `MAX_SOURCES`, the error is returned and all scanned
    /// pages remain in the session so the user can remove some and try again. On success, the scan
    /// session and its dedicated worker are released immediately.
    pub fn prepare_insert_into(
        &self,
        documents: &Documents,
        doc: DocumentId,
    ) -> Result<PagesSource, IpcError> {
        documents.check_can_insert_pages(doc)?;
        self.ensure_not_scanning()?;

        let mut guard = self.lock_session();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active scan session"));
        };
        if session.pages.is_empty() {
            return Err(invalid_argument("no scanned pages"));
        }
        let expected_pages = session.pages.len();

        append_all_pages(session)?;

        let (bytes, pages) = match session.host.scan_build_source() {
            Ok(WorkerResponse::ScanSourceBuilt { bytes, pages, .. }) => (bytes, pages),
            Ok(_) => {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "unexpected worker response to ScanBuildSource".to_owned(),
                });
            }
            Err(HostError::Worker(err)) if err.code == WorkerErrorCode::LimitExceeded => {
                return Err(IpcError {
                    code: ErrorCode::TooLarge,
                    message: format!("larger than {} bytes", self.max_source_bytes),
                });
            }
            Err(error) => {
                return Err(IpcError {
                    code: error.code(),
                    message: error.to_string(),
                });
            }
        };

        if pages as usize != expected_pages {
            return Err(IpcError {
                code: ErrorCode::ProtocolViolation,
                message: "scanned page count mismatch".to_owned(),
            });
        }
        if bytes.len() > self.max_source_bytes {
            return Err(IpcError {
                code: ErrorCode::TooLarge,
                message: format!("larger than {} bytes", self.max_source_bytes),
            });
        }

        let source = documents.add_scanned_pages_source(doc, bytes, pages)?;
        // Success: drop the session, freeing all kept page bytes and terminating the scan worker.
        *guard = None;
        Ok(source)
    }

    /// Cancels any active scan, discards every scanned page, and terminates the dedicated worker.
    pub fn close_session(&self) {
        self.cancel_scan();
        *self.lock_session() = None;
    }

    fn ensure_not_scanning(&self) -> Result<(), IpcError> {
        if self.lock_active().is_some() {
            return Err(invalid_argument("a scan is currently in progress"));
        }
        Ok(())
    }

    fn lock_session(&self) -> std::sync::MutexGuard<'_, Option<ScanSession>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_active(&self) -> std::sync::MutexGuard<'_, Option<ActiveScan>> {
        self.active_scan
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_busy(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.busy_devices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    fn kept_page_count(&self) -> usize {
        self.lock_session().as_ref().map_or(0, |s| s.pages.len())
    }

    #[cfg(test)]
    fn has_session(&self) -> bool {
        self.lock_session().is_some()
    }

    #[cfg(test)]
    fn raw_buffer_used(&self) -> usize {
        self.budget.used()
    }
}

fn append_all_pages(session: &mut ScanSession) -> Result<(), IpcError> {
    for (idx, page) in session.pages.iter().enumerate() {
        match session
            .host
            .scan_append_page(idx == 0, page.pdf_bytes.clone(), page.rotation)
        {
            Ok(WorkerResponse::ScanPageAppended { .. }) => {}
            Ok(_) => {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "unexpected worker response to ScanAppendPage".to_owned(),
                });
            }
            Err(error) => {
                return Err(IpcError {
                    code: error.code(),
                    message: error.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn invalid_argument(message: &str) -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: message.to_owned(),
    }
}

fn validation_error(error: impl std::fmt::Display) -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Barrier;

    use ipc_contract::types::{ScanColorMode, ScanPaperSize, ScanSourceCaps, ScanTransport};

    use super::*;

    fn worker() -> PathBuf {
        let exe = std::env::current_exe().expect("test binary path");
        let dir = exe
            .parent()
            .and_then(Path::parent)
            .expect("target debug dir");
        dir.join(worker_host::WORKER_FILE_NAME)
    }

    fn corpus(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus")
            .join(name);
        fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pdf-reader-scan-test-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn sample_device(id: &str) -> ScanDevice {
        ScanDevice {
            id: id.to_owned(),
            name: "Fake Scanner".to_owned(),
            manufacturer: "Test".to_owned(),
            transport: ScanTransport::Local,
            sources: vec![
                ScanSourceCaps {
                    source: ScanSource::Flatbed,
                    resolutions: vec![150, 300, 600],
                    color_modes: vec![
                        ScanColorMode::Color,
                        ScanColorMode::Grayscale,
                        ScanColorMode::Bw,
                    ],
                    supports_compressed: true,
                    max_width_milli_in: Some(8500),
                    max_height_milli_in: Some(11700),
                },
                ScanSourceCaps {
                    source: ScanSource::Feeder,
                    resolutions: vec![150, 300],
                    color_modes: vec![ScanColorMode::Color, ScanColorMode::Grayscale],
                    supports_compressed: false,
                    max_width_milli_in: Some(8500),
                    max_height_milli_in: Some(14000),
                },
            ],
            busy: false,
        }
    }

    fn start_args(device_id: &str, source: ScanSource) -> ScanStartArgs {
        ScanStartArgs {
            device_id: device_id.to_owned(),
            source,
            color_mode: ScanColorMode::Color,
            dpi: 300,
            paper_size: ScanPaperSize::A4,
        }
    }

    struct NoopCancel(Arc<AtomicBool>);
    impl CancelHandle for NoopCancel {
        fn cancel(&self) {
            self.0.store(true, Ordering::Release);
        }
    }

    type ScanBehavior = Box<
        dyn Fn(
                ScanStartArgs,
                usize,
                Arc<BufferBudget>,
                mpsc::Sender<BackendScanMessage>,
                Arc<AtomicBool>,
                Box<dyn FnOnce() + Send>,
            ) -> Result<(), ScanErrorKind>
            + Send
            + Sync,
    >;

    struct FakeBackend {
        devices: Result<Vec<ScanDevice>, ScanErrorKind>,
        on_scan: ScanBehavior,
    }

    impl ScanBackend for FakeBackend {
        fn list_devices(&self) -> Result<Vec<ScanDevice>, ScanErrorKind> {
            self.devices.clone()
        }

        fn start_scan(
            &self,
            args: ScanStartArgs,
            max_page_bytes: usize,
            budget: Arc<BufferBudget>,
            sink: mpsc::Sender<BackendScanMessage>,
            on_hardware_done: Box<dyn FnOnce() + Send>,
        ) -> Result<Arc<dyn CancelHandle>, ScanErrorKind> {
            let cancelled = Arc::new(AtomicBool::new(false));
            (self.on_scan)(
                args,
                max_page_bytes,
                budget,
                sink,
                Arc::clone(&cancelled),
                on_hardware_done,
            )?;
            Ok(Arc::new(NoopCancel(cancelled)))
        }
    }

    #[test]
    fn scans_pages_rotates_moves_removes_writes_pdf_and_releases_all_memory() {
        let jpeg = corpus("images/stamp-exif.jpg");
        let jpeg_clone = jpeg.clone();
        let backend = Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(move |_args, _max, budget, sink, _cancel, done| {
                let bytes = jpeg_clone.clone();
                std::thread::spawn(move || {
                    for p in 1..=3u32 {
                        let _ = sink.send(BackendScanMessage::Progress {
                            page_number: p,
                            percent: 50,
                        });
                        let res = budget.try_reserve(bytes.len()).expect("budget");
                        let _ = sink.send(BackendScanMessage::Page(RawScannedPage::new(
                            bytes.clone(),
                            Some((300, 300)),
                            res,
                        )));
                    }
                    let _ = sink.send(BackendScanMessage::Finished);
                    done();
                });
                Ok(())
            }),
        });

        let mgr = ScanManager::with_backend(
            backend,
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(30),
        );
        let listed = mgr.list_devices();
        assert_eq!(listed.error, None);
        assert_eq!(listed.devices.len(), 1);

        let events = Mutex::new(Vec::new());
        mgr.start_scan(start_args("dev-1", ScanSource::Feeder), &|e| {
            events.lock().unwrap().push(e);
        })
        .expect("scan");

        assert_eq!(mgr.kept_page_count(), 3);
        assert_eq!(mgr.raw_buffer_used(), 0, "raw bytes freed immediately");

        let added_ids: Vec<ScanPageId> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                ScanEvent::PageAdded { page } => Some(page.id),
                _ => None,
            })
            .collect();
        assert_eq!(added_ids.len(), 3);

        // Rotate page 1, move page 2 to index 0, remove page 0.
        assert_eq!(
            mgr.rotate_page(ScanPageRotateArgs {
                page: added_ids[1],
                by: Rotation::Cw90,
            })
            .unwrap(),
            Rotation::Cw90
        );
        mgr.move_page(ScanPageMoveArgs {
            page: added_ids[2],
            to_index: 0,
        })
        .unwrap();
        mgr.remove_page(ScanPageRemoveArgs { page: added_ids[0] })
            .unwrap();
        assert_eq!(mgr.kept_page_count(), 2);

        let dir = temp_dir("create");
        let dest = dir.join("scanned.pdf");
        let created = mgr.create_pdf(&dest).expect("create pdf");
        assert_eq!(created.pages, 2);
        assert!(!mgr.has_session(), "session dropped after writing PDF");

        let pdf = fs::read(&dest).expect("read output pdf");
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(!pdf.windows(5).any(|w| w == b"/Info"));
        assert!(!pdf.windows(5).any(|w| w == b"Canon"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn feeder_zero_pages_reports_paper_empty() {
        let backend = Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(|_args, _max, _budget, sink, _cancel, done| {
                std::thread::spawn(move || {
                    let _ = sink.send(BackendScanMessage::Finished);
                    done();
                });
                Ok(())
            }),
        });
        let mgr = ScanManager::with_backend(
            backend,
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(10),
        );
        let events = Mutex::new(Vec::new());
        mgr.start_scan(start_args("dev-1", ScanSource::Feeder), &|e| {
            events.lock().unwrap().push(e);
        })
        .unwrap();
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            ScanEvent::Failed {
                reason: ScanErrorKind::PaperEmpty
            }
        )));
    }

    #[test]
    fn cancel_returns_immediately_discards_late_pages_and_blocks_reentry_until_hardware_finishes() {
        let jpeg = corpus("images/stamp-exif.jpg");
        let started_barrier = Arc::new(Barrier::new(2));
        let release_hw = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&started_barrier);
        let b2 = Arc::clone(&release_hw);
        let jpeg_clone = jpeg.clone();

        let backend = Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(move |_args, _max, budget, sink, cancel, done| {
                let b1 = Arc::clone(&b1);
                let b2 = Arc::clone(&b2);
                let bytes = jpeg_clone.clone();
                std::thread::spawn(move || {
                    b1.wait();
                    // Wait until test allows "hardware Download()" to finish after cancel.
                    b2.wait();
                    assert!(cancel.load(Ordering::Acquire), "cancel must reach backend");
                    // Late page emitted after coordinator already returned must be discarded and freed.
                    if let Some(res) = budget.try_reserve(bytes.len()) {
                        let _ = sink.send(BackendScanMessage::Page(RawScannedPage::new(
                            bytes,
                            Some((300, 300)),
                            res,
                        )));
                    }
                    let _ = sink.send(BackendScanMessage::Finished);
                    done();
                });
                Ok(())
            }),
        });

        let mgr = Arc::new(ScanManager::with_backend(
            backend,
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(30),
        ));
        let mgr_scan = Arc::clone(&mgr);
        let scan_events = Arc::new(Mutex::new(Vec::new()));
        let ev_clone = Arc::clone(&scan_events);
        let scan_thread = std::thread::spawn(move || {
            mgr_scan
                .start_scan(start_args("dev-1", ScanSource::Flatbed), &|e| {
                    ev_clone.lock().unwrap().push(e);
                })
                .unwrap();
        });

        started_barrier.wait();
        mgr.cancel_scan();
        // Coordinator must finish immediately WITHOUT waiting for `release_hw`.
        scan_thread.join().expect("scan returns immediately");
        assert!(
            scan_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, ScanEvent::Cancelled))
        );

        // Same device is still busy until hardware finishes.
        assert!(mgr.list_devices().devices[0].busy);
        let retry_events = Mutex::new(Vec::new());
        mgr.start_scan(start_args("dev-1", ScanSource::Flatbed), &|e| {
            retry_events.lock().unwrap().push(e);
        })
        .unwrap();
        assert!(retry_events.lock().unwrap().iter().any(|e| matches!(
            e,
            ScanEvent::Failed {
                reason: ScanErrorKind::DeviceBusy
            }
        )));

        // Release hardware transfer; late page is discarded and device becomes idle again.
        release_hw.wait();
        for _ in 0..100 {
            if !mgr.list_devices().devices[0].busy {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!mgr.list_devices().devices[0].busy);
        assert_eq!(mgr.kept_page_count(), 0, "late page discarded");
        // The forwarder thread drops the late page, which may be a little after the hardware
        // thread has marked the device as idle.
        for _ in 0..100 {
            if mgr.raw_buffer_used() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(mgr.raw_buffer_used(), 0, "late page buffer freed");
    }

    #[test]
    fn per_page_timeout_cancels_backend_and_keeps_already_scanned_pages() {
        let jpeg = corpus("images/stamp-exif.jpg");
        let release_hw = Arc::new(Barrier::new(2));
        let b = Arc::clone(&release_hw);
        let jpeg_clone = jpeg.clone();

        let backend = Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(move |_args, _max, budget, sink, _cancel, done| {
                let b = Arc::clone(&b);
                let bytes = jpeg_clone.clone();
                std::thread::spawn(move || {
                    let res = budget.try_reserve(bytes.len()).expect("budget");
                    let _ = sink.send(BackendScanMessage::Page(RawScannedPage::new(
                        bytes,
                        Some((300, 300)),
                        res,
                    )));
                    // Stall on page 2 until test releases barrier after timeout fires.
                    b.wait();
                    done();
                });
                Ok(())
            }),
        });

        let mgr = ScanManager::with_backend(
            backend,
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_millis(150),
        );
        let events = Mutex::new(Vec::new());
        mgr.start_scan(start_args("dev-1", ScanSource::Feeder), &|e| {
            events.lock().unwrap().push(e);
        })
        .unwrap();

        assert_eq!(mgr.kept_page_count(), 1, "first page kept after timeout");
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            ScanEvent::Failed {
                reason: ScanErrorKind::Timeout
            }
        )));
        release_hw.wait();
    }

    #[test]
    fn enforces_64_mib_page_limit_256_mib_buffer_limit_200_page_cap_and_close_cleanup() {
        // 1. Page size > max_page_bytes rejected without losing session.
        let small_limit = 64usize;
        let backend_oversize = Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(|_args, _max, budget, sink, _cancel, done| {
                std::thread::spawn(move || {
                    let data = vec![0xFFu8; 100];
                    let res = budget.try_reserve(data.len()).expect("budget");
                    let _ = sink.send(BackendScanMessage::Page(RawScannedPage::new(
                        data,
                        Some((300, 300)),
                        res,
                    )));
                    let _ = sink.send(BackendScanMessage::Finished);
                    done();
                });
                Ok(())
            }),
        });
        let mgr = ScanManager::with_backend(
            backend_oversize,
            worker(),
            small_limit,
            1024,
            Duration::from_secs(10),
        );
        let events = Mutex::new(Vec::new());
        mgr.start_scan(start_args("dev-1", ScanSource::Flatbed), &|e| {
            events.lock().unwrap().push(e);
        })
        .unwrap();
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            ScanEvent::PageFailed {
                reason: ScanErrorKind::PageTooLarge,
                ..
            }
        )));
        assert_eq!(mgr.raw_buffer_used(), 0);

        // 2. BufferBudget enforces 256 MiB ceiling (tested at smaller scale to keep test fast).
        let budget = Arc::new(BufferBudget::new(256));
        let r1 = budget.try_reserve(200).expect("200 fits");
        assert!(budget.try_reserve(100).is_none(), "300 exceeds 256");
        drop(r1);
        assert_eq!(budget.used(), 0);

        // 3. 200-page cap (MAX_SCAN_PAGES) stops further scans cleanly and close_session releases all.
        let jpeg = corpus("images/stamp-exif.jpg");
        let backend_ok = Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(move |_args, _max, _budget, sink, _cancel, done| {
                let _ = sink.send(BackendScanMessage::Finished);
                done();
                Ok(())
            }),
        });
        let mgr2 = ScanManager::with_backend(
            backend_ok,
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(10),
        );
        {
            let mut guard = mgr2.lock_session();
            let session = guard.get_or_insert_with(|| ScanSession::new(worker()));
            for i in 1..=(MAX_SCAN_PAGES as u32) {
                session.pages.push(KeptScanPage {
                    id: ScanPageId(i),
                    pdf_bytes: jpeg.clone(),
                    rotation: Rotation::None,
                });
            }
        }
        let cap_events = Mutex::new(Vec::new());
        mgr2.start_scan(start_args("dev-1", ScanSource::Flatbed), &|e| {
            cap_events.lock().unwrap().push(e);
        })
        .unwrap();
        assert!(cap_events.lock().unwrap().iter().any(|e| matches!(
            e,
            ScanEvent::Failed {
                reason: ScanErrorKind::TooManyPages
            }
        )));
        mgr2.close_session();
        assert!(!mgr2.has_session());
        assert_eq!(mgr2.kept_page_count(), 0);
    }

    #[test]
    fn reports_service_unavailable_and_device_errors_while_keeping_prior_pages() {
        let backend_down = Arc::new(FakeBackend {
            devices: Err(ScanErrorKind::ServiceUnavailable),
            on_scan: Box::new(|_, _, _, _, _, done| {
                done();
                Err(ScanErrorKind::ServiceUnavailable)
            }),
        });
        let mgr = ScanManager::with_backend(
            backend_down,
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(10),
        );
        assert_eq!(
            mgr.list_devices().error,
            Some(ScanErrorKind::ServiceUnavailable)
        );

        let jpeg = corpus("images/stamp-exif.jpg");
        let jpeg_clone = jpeg.clone();
        let backend_err = Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(move |_args, _max, budget, sink, _cancel, done| {
                let bytes = jpeg_clone.clone();
                std::thread::spawn(move || {
                    let res = budget.try_reserve(bytes.len()).expect("budget");
                    let _ = sink.send(BackendScanMessage::Page(RawScannedPage::new(
                        bytes,
                        Some((300, 300)),
                        res,
                    )));
                    let _ = sink.send(BackendScanMessage::Failed(
                        ScanErrorKind::CommunicationError,
                    ));
                    done();
                });
                Ok(())
            }),
        });
        let mgr2 = ScanManager::with_backend(
            backend_err,
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(10),
        );
        let events = Mutex::new(Vec::new());
        mgr2.start_scan(start_args("dev-1", ScanSource::Feeder), &|e| {
            events.lock().unwrap().push(e);
        })
        .unwrap();
        assert_eq!(mgr2.kept_page_count(), 1, "already scanned page kept");
        assert!(events.lock().unwrap().iter().any(|e| matches!(
            e,
            ScanEvent::Failed {
                reason: ScanErrorKind::CommunicationError
            }
        )));
    }

    fn open_corpus_doc(
        documents: &Documents,
        name: &str,
    ) -> (
        ipc_contract::types::TabId,
        ipc_contract::types::DocumentInfo,
    ) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus")
            .join(name);
        let events = Mutex::new(Vec::new());
        let tabs = documents.add(&[path], &|ev| events.lock().unwrap().push(ev));
        assert_eq!(tabs.len(), 1);
        let tab = tabs[0];
        documents.load(tab, &|ev| events.lock().unwrap().push(ev));
        let info = events
            .lock()
            .unwrap()
            .iter()
            .find_map(|ev| match ev {
                ipc_contract::types::OpenEvent::Opened { info, .. } => Some(info.clone()),
                _ => None,
            })
            .expect("document opened");
        (tab, info)
    }

    fn opened_info_from(
        event: ipc_contract::types::OpenEvent,
    ) -> ipc_contract::types::DocumentInfo {
        match event {
            ipc_contract::types::OpenEvent::Opened { info, .. } => info,
            other => panic!("expected Opened event, got {other:?}"),
        }
    }

    fn fake_pages_backend(pages: Vec<Vec<u8>>) -> Arc<FakeBackend> {
        Arc::new(FakeBackend {
            devices: Ok(vec![sample_device("dev-1")]),
            on_scan: Box::new(move |_args, _max, budget, sink, _cancel, done| {
                let pages = pages.clone();
                std::thread::spawn(move || {
                    for (idx, bytes) in pages.into_iter().enumerate() {
                        let _ = sink.send(BackendScanMessage::Progress {
                            page_number: (idx + 1) as u32,
                            percent: 50,
                        });
                        let res = budget.try_reserve(bytes.len()).expect("budget");
                        let _ = sink.send(BackendScanMessage::Page(RawScannedPage::new(
                            bytes,
                            Some((300, 300)),
                            res,
                        )));
                    }
                    let _ = sink.send(BackendScanMessage::Finished);
                    done();
                });
                Ok(())
            }),
        })
    }

    #[test]
    fn prepare_insert_inserts_at_position_supports_undo_redo_and_releases_on_close() {
        let documents = Documents::new(worker());
        let (tab, opened) = open_corpus_doc(&documents, "benign/mixed-page-sizes.pdf");
        let original_pages = opened.pages.clone();
        assert_eq!(original_pages.len(), 4);

        let jpeg = corpus("images/scan-a4-300dpi-exif.jpg");
        let bmp = corpus("images/scan-1bpp-300dpi.bmp");
        let mgr = ScanManager::with_backend(
            fake_pages_backend(vec![jpeg, bmp]),
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(30),
        );

        let events = Mutex::new(Vec::new());
        mgr.start_scan(start_args("dev-1", ScanSource::Feeder), &|e| {
            events.lock().unwrap().push(e);
        })
        .expect("scan");
        assert_eq!(mgr.kept_page_count(), 2);
        assert_eq!(mgr.raw_buffer_used(), 0);

        let added_ids: Vec<ScanPageId> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                ScanEvent::PageAdded { page } => Some(page.id),
                _ => None,
            })
            .collect();
        assert_eq!(added_ids.len(), 2);

        // Rotate the 2nd scanned page clockwise so we can verify orientation after insertion.
        mgr.rotate_page(ScanPageRotateArgs {
            page: added_ids[1],
            by: Rotation::Cw90,
        })
        .expect("rotate 2nd scanned page");

        let taken = mgr
            .prepare_insert_into(&documents, opened.doc)
            .expect("prepare_insert_into");
        assert_eq!(taken.pages, 2);
        assert!(!taken.has_layers);
        assert!(
            !mgr.has_session(),
            "scan session freed immediately on success"
        );
        assert_eq!(mgr.kept_page_count(), 0);
        assert_eq!(mgr.raw_buffer_used(), 0);
        assert!(
            documents.kept_source_bytes(opened.doc).unwrap_or(0) > 0,
            "source bytes kept by open document"
        );

        // Insert after page 1 (0-based index 1).
        let after_insert = opened_info_from(
            documents
                .apply_edit(&ipc_contract::types::EditArgs {
                    doc: opened.doc,
                    edit: ipc_contract::types::Edit::InsertPages {
                        at: 1,
                        source: taken.source,
                    },
                })
                .expect("apply InsertPages"),
        );
        assert_eq!(after_insert.pages.len(), original_pages.len() + 2);
        assert_eq!(after_insert.pages[0], original_pages[0]);
        assert_eq!(after_insert.pages[3], original_pages[1]);
        assert_eq!(after_insert.pages[4], original_pages[2]);
        assert_eq!(after_insert.pages[5], original_pages[3]);
        // Inserted page 1 is A4 portrait (~595 x 841 pt); page 2 is 144x204 rotated 90 deg -> ~204 x 144 pt.
        assert!((after_insert.pages[1].width_pt - 595.2).abs() < 2.0);
        assert!((after_insert.pages[1].height_pt - 841.0).abs() < 2.0);
        assert!((after_insert.pages[2].width_pt - 204.0).abs() < 2.0);
        assert!((after_insert.pages[2].height_pt - 144.0).abs() < 2.0);

        // Undo reverts back to the original 4 pages.
        let undone = opened_info_from(documents.undo(after_insert.doc, None).expect("undo"));
        assert_eq!(undone.pages, original_pages);
        assert!(!undone.unsaved);

        // Redo restores the 2 inserted scanned pages at index 1.
        let redone = opened_info_from(documents.redo(undone.doc).expect("redo"));
        assert_eq!(redone.pages, after_insert.pages);
        assert!(redone.unsaved);

        // Closing the document releases the kept scanned source bytes.
        assert!(documents.kept_source_bytes(redone.doc).unwrap_or(0) > 0);
        documents.close(tab).expect("close tab");
        assert_eq!(documents.kept_source_bytes(redone.doc), None);
        assert_eq!(
            documents
                .check_can_insert_pages(redone.doc)
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
    }

    #[test]
    fn prepare_insert_enforces_source_limits_keeps_pages_on_refusal_and_discards_on_cancel() {
        let documents = Documents::new(worker());
        let (tab, opened) = open_corpus_doc(&documents, "benign/single-page.pdf");
        let jpeg = corpus("images/stamp-exif.jpg");

        // 1. Source exceeds MAX_SOURCE_BYTES (simulated via with_max_source_bytes): refused with
        //    TooLarge while keeping all scanned pages in the session so the user can trim and retry.
        let mut mgr = ScanManager::with_backend(
            fake_pages_backend(vec![jpeg.clone(), jpeg.clone()]),
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(30),
        )
        .with_max_source_bytes(64);

        let events = Mutex::new(Vec::new());
        mgr.start_scan(start_args("dev-1", ScanSource::Feeder), &|e| {
            events.lock().unwrap().push(e);
        })
        .expect("scan");
        let ids: Vec<ScanPageId> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                ScanEvent::PageAdded { page } => Some(page.id),
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 2);

        let err = mgr
            .prepare_insert_into(&documents, opened.doc)
            .expect_err("oversized scan source must fail");
        assert_eq!(err.code, ErrorCode::TooLarge);
        assert!(mgr.has_session(), "session must remain after TooLarge");
        assert_eq!(
            mgr.kept_page_count(),
            2,
            "scanned pages preserved on refusal"
        );

        // User removes one page and retries within limit -> succeeds and frees session.
        mgr.remove_page(ScanPageRemoveArgs { page: ids[1] })
            .expect("remove page");
        assert_eq!(mgr.kept_page_count(), 1);
        mgr.max_source_bytes = MAX_SOURCE_BYTES;
        let taken = mgr
            .prepare_insert_into(&documents, opened.doc)
            .expect("retry succeeds within limit");
        assert_eq!(taken.pages, 1);
        assert!(!mgr.has_session());

        // 2. Document sources full (MAX_SOURCES reached): refused with LimitExceeded while keeping
        //    the scanned page intact in the session.
        let mut current_doc = opened.doc;
        let first_edit = opened_info_from(
            documents
                .apply_edit(&ipc_contract::types::EditArgs {
                    doc: current_doc,
                    edit: ipc_contract::types::Edit::InsertPages {
                        at: 1,
                        source: taken.source,
                    },
                })
                .expect("apply 1st insert"),
        );
        current_doc = first_edit.doc;

        for _ in 1..crate::sources::MAX_SOURCES {
            let single = ScanManager::with_backend(
                fake_pages_backend(vec![jpeg.clone()]),
                worker(),
                MAX_SCAN_PAGE_BYTES,
                MAX_SCAN_BUFFER_BYTES,
                Duration::from_secs(30),
            );
            single
                .start_scan(start_args("dev-1", ScanSource::Flatbed), &|_| {})
                .expect("scan");
            let src = single
                .prepare_insert_into(&documents, current_doc)
                .expect("source within cap");
            let next = opened_info_from(
                documents
                    .apply_edit(&ipc_contract::types::EditArgs {
                        doc: current_doc,
                        edit: ipc_contract::types::Edit::InsertPages {
                            at: 1,
                            source: src.source,
                        },
                    })
                    .expect("apply insert"),
            );
            current_doc = next.doc;
        }

        let mgr_full = ScanManager::with_backend(
            fake_pages_backend(vec![jpeg.clone()]),
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(30),
        );
        mgr_full
            .start_scan(start_args("dev-1", ScanSource::Flatbed), &|_| {})
            .expect("scan");
        assert_eq!(mgr_full.kept_page_count(), 1);
        let full_err = mgr_full
            .prepare_insert_into(&documents, current_doc)
            .expect_err("17th source must fail with LimitExceeded");
        assert_eq!(full_err.code, ErrorCode::LimitExceeded);
        assert!(mgr_full.has_session());
        assert_eq!(mgr_full.kept_page_count(), 1, "scanned page still kept");

        // 3. Cancel discards all scanned pages and terminates session.
        mgr_full.close_session();
        assert!(!mgr_full.has_session());
        assert_eq!(mgr_full.kept_page_count(), 0);
        assert_eq!(mgr_full.raw_buffer_used(), 0);
        assert_eq!(
            mgr_full
                .prepare_insert_into(&documents, current_doc)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // 4. Author forbids assembling/modifying pages -> refused while keeping scanned pages.
        let rc4_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        let rc4_tabs = documents.add(&[rc4_path], &|_| {});
        let restricted_tab = rc4_tabs[0];
        documents.load(restricted_tab, &|_| {});
        let rc4_events = Mutex::new(Vec::new());
        documents
            .unlock(
                restricted_tab,
                ipc_contract::types::Password::new("user".to_owned()),
                false,
                &|ev| rc4_events.lock().unwrap().push(ev),
            )
            .expect("unlock rc4");
        let restricted = rc4_events
            .lock()
            .unwrap()
            .iter()
            .find_map(|ev| match ev {
                ipc_contract::types::OpenEvent::Opened { info, .. } => Some(info.clone()),
                _ => None,
            })
            .expect("restricted opened");
        assert!(!restricted.permissions.modify && !restricted.permissions.assemble);
        let mgr_restricted = ScanManager::with_backend(
            fake_pages_backend(vec![jpeg]),
            worker(),
            MAX_SCAN_PAGE_BYTES,
            MAX_SCAN_BUFFER_BYTES,
            Duration::from_secs(30),
        );
        mgr_restricted
            .start_scan(start_args("dev-1", ScanSource::Flatbed), &|_| {})
            .expect("scan");
        let perm_err = mgr_restricted
            .prepare_insert_into(&documents, restricted.doc)
            .expect_err("restricted doc must refuse insert");
        assert_eq!(perm_err.code, ErrorCode::InvalidArgument);
        assert_eq!(mgr_restricted.kept_page_count(), 1);
        mgr_restricted.close_session();

        documents.close(restricted_tab).expect("close restricted");
        documents.close(tab).expect("close tab");
    }
}
