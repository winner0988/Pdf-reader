//! Batches (B3-04, ADR 0005, docs/architecture/batch.md): one operation done to many files, one
//! after the other. Each file is opened in a worker of its own (ADR 0012), which ends when its copy
//! is written; the copy goes to the folder the user chose, under a name no file has, so that no
//! file is ever changed or replaced. A file that fails does not stop the others, and the batch
//! can be stopped before its next file. Paths stay here: the page hears of the files by name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ipc_contract::types::{
    BatchEvent, BatchOperation, BatchOutcome, BatchReport, DocumentId, ErrorCode, IpcError,
    RequestId,
};
use ipc_contract::worker::{OcrFinished, OcrOutcome, OcrPageState};

use crate::documents::{self, Documents};
use crate::export;
use crate::ocr;
use crate::ocr_languages::{Languages, ReadError};
use crate::strings;

/// Maximum total time spent recognising scanned pages and writing a searchable copy for a single
/// file in a batch (B8-03, Issue #833, ADR 0024 rule 5): 60 minutes.
pub const OCR_FILE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Pause between `OcrPoll` requests while waiting for a single scanned page in a batch.
const OCR_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Language data and resolved language code for a batch searchable-copy run (B8-03, ADR 0024).
#[derive(Clone, Copy)]
pub struct BatchOcr<'a> {
    pub languages: &'a Languages,
    pub language: &'a str,
}

/// Extra main-process resources passed alongside a [`BatchOperation`] (watermark picture bytes
/// or OCR language context).
#[derive(Clone, Copy, Default)]
pub struct BatchExtras<'a> {
    pub picture: Option<&'a [u8]>,
    pub ocr: Option<BatchOcr<'a>>,
}

/// Time bounds and polling interval for one file's batch OCR pass; tests shrink `file_timeout` and
/// `poll_interval` so they do not wait 60 minutes.
#[derive(Clone, Copy)]
pub(crate) struct BatchOcrConfig {
    pub file_timeout: Duration,
    pub poll_interval: Duration,
}

impl Default for BatchOcrConfig {
    fn default() -> Self {
        Self {
            file_timeout: OCR_FILE_TIMEOUT,
            poll_interval: OCR_POLL_INTERVAL,
        }
    }
}

/// Validates and resolves the OCR language for a batch searchable-copy run before any file or
/// dialog is opened (B8-03, ADR 0024 rule 6). An explicit `Some(code)` must already be installed;
/// `None` resolves to the configured or automatic language.
pub fn resolve_ocr_language(
    languages: &Languages,
    requested: Option<&str>,
    configured: Option<&str>,
) -> Result<String, IpcError> {
    languages
        .resolve_batch(requested, configured)
        .ok_or_else(|| IpcError {
            code: ErrorCode::InvalidArgument,
            message: "the requested OCR language is not installed".to_owned(),
        })
}

/// What a batch searchable-copy pass needs from a single file's worker (B8-03, ADR 0024): the
/// exact same OCR and `SearchableCopy` requests as a single document. A trait so every admission
/// rule can be unit-tested with a fake worker.
pub(crate) trait BatchOcrSession {
    fn worker_doc(&self) -> DocumentId;
    fn page_count(&self) -> u32;
    fn is_encrypted(&self) -> bool;
    fn is_signed(&self) -> bool;
    fn load_language(&mut self, language: &str, data: Vec<u8>) -> Result<(), IpcError>;
    fn check_page(&mut self, page_index: u32) -> Result<OcrPageState, IpcError>;
    fn poll(&mut self) -> Result<(Vec<OcrFinished>, u32), IpcError>;
    fn stop_ocr(&mut self) -> Result<(), IpcError>;
    /// Sends `SearchableCopy` to write into a temporary file (not yet placed in the output folder).
    /// Returns `(bytes, added_pages)`.
    fn searchable_copy(&mut self) -> Result<(u64, u32), IpcError>;
    /// Validates the temporary file and moves it into the output folder without overwriting.
    fn place_copy(&mut self, bytes: u64) -> Result<String, IpcError>;
}

/// Recognises every scanned page of one file in turn, then writes and places its searchable copy
/// (B8-03, Issue #833, ADR 0024).
///
/// - Checks `stop` before every page and while polling: stops the worker (`OcrStop`), leaves no
///   temporary file, and returns `ErrorCode::Cancelled` (which [`run`] records as `Skipped`).
/// - Enforces `config.file_timeout` (default [`OCR_FILE_TIMEOUT`], 60 minutes) across recognition
///   and writing: stops the worker, leaves no temporary file, and returns `WorkerTimeout`.
/// - Produces no copy and returns `ErrorCode::NoRecognisedText` when no page received a text layer.
pub(crate) fn run_searchable_file(
    session: &mut dyn BatchOcrSession,
    ocr_ctx: BatchOcr<'_>,
    stop: &AtomicBool,
    config: BatchOcrConfig,
) -> Result<String, IpcError> {
    if session.is_encrypted() {
        return Err(IpcError {
            code: ErrorCode::Encrypted,
            message: "an encrypted file has no copy in a batch".to_owned(),
        });
    }
    if session.is_signed() {
        return Err(IpcError {
            code: ErrorCode::Signed,
            message:
                "a signed file has no searchable copy in a batch: its signatures would not hold"
                    .to_owned(),
        });
    }

    let file_started = Instant::now();
    let worker_doc = session.worker_doc();
    let page_count = session.page_count();
    let mut any_recognised = false;

    for page_index in 0..page_count {
        check_batch_ocr_bounds(session, stop, file_started, config.file_timeout)?;

        let mut state = session.check_page(page_index)?;
        if state == OcrPageState::NoLanguage {
            let data = ocr_ctx
                .languages
                .read(ocr_ctx.language)
                .map_err(|error| match error {
                    ReadError::Unreadable => IpcError {
                        code: ErrorCode::Unreadable,
                        message: "could not read OCR language data".to_owned(),
                    },
                    ReadError::Missing | ReadError::Refused(_) => IpcError {
                        code: ErrorCode::InvalidArgument,
                        message: "OCR language data is unavailable or invalid".to_owned(),
                    },
                })?;
            session.load_language(ocr_ctx.language, data)?;
            check_batch_ocr_bounds(session, stop, file_started, config.file_timeout)?;
            state = session.check_page(page_index)?;
        }

        let wait_started = Instant::now();
        while state == OcrPageState::Full {
            check_batch_ocr_bounds(session, stop, file_started, config.file_timeout)?;
            if wait_started.elapsed() > ocr::STALL {
                let _ = session.stop_ocr();
                return Err(IpcError {
                    code: ErrorCode::WorkerTimeout,
                    message: "OCR queue stayed full past the page limit".to_owned(),
                });
            }
            let _ = session.poll()?;
            if !config.poll_interval.is_zero() {
                std::thread::sleep(config.poll_interval);
            }
            state = session.check_page(page_index)?;
        }

        match state {
            OcrPageState::NotScan | OcrPageState::Failed => {}
            OcrPageState::Recognised => {
                any_recognised = true;
            }
            OcrPageState::NoLanguage => {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "worker reported NoLanguage immediately after OcrLoad".to_owned(),
                });
            }
            OcrPageState::Full => unreachable!("handled above"),
            OcrPageState::Queued => {
                let page_started = Instant::now();
                let mut quiet_polls = 0u32;
                loop {
                    check_batch_ocr_bounds(session, stop, file_started, config.file_timeout)?;
                    if page_started.elapsed() > ocr::STALL {
                        let _ = session.stop_ocr();
                        return Err(IpcError {
                            code: ErrorCode::WorkerTimeout,
                            message: "OCR page stalled past the page limit".to_owned(),
                        });
                    }
                    let (finished, waiting) = session.poll()?;
                    if let Some(done) = finished
                        .iter()
                        .find(|item| item.doc == worker_doc && item.page_index == page_index)
                    {
                        if let OcrOutcome::Recognised { chars } = done.outcome
                            && chars > 0
                        {
                            any_recognised = true;
                        }
                        break;
                    }
                    if finished.is_empty() {
                        quiet_polls += 1;
                    } else {
                        quiet_polls = 0;
                    }
                    if waiting == 0 && quiet_polls >= 3 {
                        break;
                    }
                    if !config.poll_interval.is_zero() {
                        std::thread::sleep(config.poll_interval);
                    }
                }
            }
        }
    }

    check_batch_ocr_bounds(session, stop, file_started, config.file_timeout)?;

    if !any_recognised {
        return Err(IpcError {
            code: ErrorCode::NoRecognisedText,
            message: "no scanned pages produced text to write".to_owned(),
        });
    }

    let (bytes, added_pages) = session.searchable_copy()?;
    check_batch_ocr_bounds(session, stop, file_started, config.file_timeout)?;

    if added_pages == 0 {
        return Err(IpcError {
            code: ErrorCode::NoRecognisedText,
            message: "no page received a searchable text layer".to_owned(),
        });
    }

    session.place_copy(bytes)
}

fn check_batch_ocr_bounds(
    session: &mut dyn BatchOcrSession,
    stop: &AtomicBool,
    file_started: Instant,
    file_timeout: Duration,
) -> Result<(), IpcError> {
    if stop.load(Ordering::SeqCst) {
        let _ = session.stop_ocr();
        return Err(IpcError {
            code: ErrorCode::Cancelled,
            message: "batch stopped".to_owned(),
        });
    }
    if file_started.elapsed() >= file_timeout {
        let _ = session.stop_ocr();
        return Err(IpcError {
            code: ErrorCode::WorkerTimeout,
            message: "batch OCR exceeded the per-file time limit".to_owned(),
        });
    }
    Ok(())
}

/// The batches that are running, each with what stops it.
#[derive(Default)]
pub struct Batches {
    running: Mutex<HashMap<RequestId, Arc<AtomicBool>>>,
}

impl Batches {
    /// Stops the batch `request` before its next file. Unknown requests are ignored.
    pub fn cancel(&self, request: RequestId) {
        if let Some(stop) = self.lock().get(&request) {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Stops every running batch before its next file (the notification area icon's menu, B3-04).
    pub fn cancel_all(&self) {
        for stop in self.lock().values() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Whether any batch is running.
    pub fn any_running(&self) -> bool {
        !self.lock().is_empty()
    }

    /// Marks `request` as running until the guard is dropped, and gives what stops it.
    pub fn start(&self, request: RequestId) -> Running<'_> {
        let stop = Arc::new(AtomicBool::new(false));
        self.lock().insert(request, stop.clone());
        Running {
            batches: self,
            request,
            stop,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RequestId, Arc<AtomicBool>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A batch that is running; it is not any more when this is dropped.
pub struct Running<'a> {
    batches: &'a Batches,
    request: RequestId,
    stop: Arc<AtomicBool>,
}

impl Running<'_> {
    pub fn stop(&self) -> &AtomicBool {
        &self.stop
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.batches.lock().remove(&self.request);
    }
}

/// What the copy of the file `display_name` is called (before a number makes it a name no file
/// has): what the privacy export or the encrypted copy of one document suggests, and for the
/// pictures' metadata a name of its own.
pub fn copy_name(
    display_name: &str,
    operation: &BatchOperation,
    strings: &strings::Strings,
) -> String {
    let stem = export::stem(display_name);
    match operation {
        BatchOperation::RemoveMetadata => strings.privacy_export_file_name(&stem),
        BatchOperation::Encrypt { .. } => strings.encrypted_copy_file_name(&stem),
        BatchOperation::RemoveExif => strings.exif_cleaned_file_name(&stem),
        BatchOperation::Watermark { .. } => strings.watermark_file_name(&stem),
        BatchOperation::CompressImages { .. } => strings.compressed_copy_file_name(&stem),
        BatchOperation::Sanitize { .. } => strings.sanitized_copy_file_name(&stem),
        BatchOperation::PageMarks { .. } => strings.page_marks_file_name(&stem),
        BatchOperation::SearchableCopy { .. } => strings.searchable_copy_file_name(&stem),
    }
}

/// `name` with `number` before its extension, from 2 on: `a.pdf`, `a (2).pdf`, `a (3).pdf`.
pub fn numbered(name: &str, number: u32) -> String {
    if number <= 1 {
        return name.to_owned();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({number}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({number})"),
    }
}

/// Does `operation` to each of `files` in turn and writes the copies to `folder`. `report` hears
/// of the files first, then of each as it is done; once `stop` is set, the files not yet begun
/// are skipped.
pub fn run(
    documents: &Documents,
    files: &[PathBuf],
    folder: &Path,
    operation: &BatchOperation,
    extras: BatchExtras<'_>,
    stop: &AtomicBool,
    report: &dyn Fn(BatchEvent),
) -> BatchReport {
    let names: Vec<String> = files
        .iter()
        .map(|path| documents::display_name(path))
        .collect();
    let ui_strings = documents.strings();
    report(BatchEvent::Started {
        files: names.clone(),
    });
    let mut summary = BatchReport::default();
    let mut current_bates_start = match operation {
        BatchOperation::PageMarks { marks } => marks.bates.as_ref().map(|b| b.start),
        _ => None,
    };
    for (index, (path, name)) in files.iter().zip(&names).enumerate() {
        let outcome = if stop.load(Ordering::SeqCst) {
            summary.skipped += 1;
            BatchOutcome::Skipped
        } else {
            let mut operation_for_file = operation.clone();
            if let (BatchOperation::PageMarks { marks }, Some(start)) =
                (&mut operation_for_file, current_bates_start)
                && let Some(bates) = &mut marks.bates
            {
                bates.start = start;
            }
            match documents.batch_copy(
                path,
                folder,
                &copy_name(name, operation, ui_strings),
                &operation_for_file,
                extras,
                stop,
            ) {
                Ok((output, count)) => {
                    summary.done += 1;
                    let bates = if let (BatchOperation::PageMarks { marks }, Some(start)) =
                        (&operation_for_file, current_bates_start)
                    {
                        if let Some(bates) = &marks.bates {
                            let first = start;
                            let last = start + count.saturating_sub(1);
                            let range = bates.range(first, last);
                            current_bates_start = Some(last + 1);
                            Some(range)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    BatchOutcome::Done { output, bates }
                }
                Err(error) if error.code == ErrorCode::Cancelled => {
                    summary.skipped += 1;
                    BatchOutcome::Skipped
                }
                Err(error) => {
                    summary.failed += 1;
                    BatchOutcome::Failed { error: error.code }
                }
            }
        };
        report(BatchEvent::File {
            index: u32::try_from(index).unwrap_or(u32::MAX),
            outcome,
        });
    }
    summary
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::{Password, Restrictions};

    use super::*;

    #[test]
    fn a_copy_is_named_as_the_one_of_a_single_document_is_and_numbered_when_taken() {
        let zh = &strings::ZH_TW;
        assert_eq!(
            copy_name("報告.pdf", &BatchOperation::RemoveMetadata, zh),
            "報告（隱私匯出）.pdf"
        );
        let encrypt = BatchOperation::Encrypt {
            open_password: Some(Password::new("pw".to_owned())),
            permissions_password: None,
            restrictions: Restrictions::default(),
        };
        assert_eq!(
            copy_name("Report.PDF", &encrypt, zh),
            "Report（已加密）.pdf"
        );
        assert_eq!(
            copy_name("相片.pdf", &BatchOperation::RemoveExif, zh),
            "相片（已清除 EXIF）.pdf"
        );
        let watermark = BatchOperation::Watermark {
            watermark: ipc_contract::types::Watermark {
                content: ipc_contract::types::WatermarkContent::Text {
                    text: "機密".to_owned(),
                    size: 40.0,
                    color: ipc_contract::types::Rgb { r: 200, g: 0, b: 0 },
                },
                opacity: 50,
                diagonal: true,
                place: ipc_contract::types::WatermarkPlace::Center,
                pages: ipc_contract::types::WatermarkPages::All,
            },
        };
        assert_eq!(
            copy_name("機密文件.pdf", &watermark, zh),
            "機密文件（浮水印）.pdf"
        );
        let compress = BatchOperation::CompressImages {
            quality: ipc_contract::types::ImageQuality::Medium,
            max_side: Some(2_000),
        };
        assert_eq!(copy_name("掃描.pdf", &compress, zh), "掃描（已壓縮）.pdf");
        let sanitize = BatchOperation::Sanitize {
            options: ipc_contract::types::SanitizeOptions::default(),
        };
        assert_eq!(copy_name("合約.pdf", &sanitize, zh), "合約（淨化副本）.pdf");
        let page_marks = BatchOperation::PageMarks {
            marks: Box::new(ipc_contract::types::PageMarks {
                page_number: None,
                bates: None,
                header_footer: None,
                font_size: 10.0,
                color: ipc_contract::types::Rgb { r: 0, g: 0, b: 0 },
                margin_pt: 36.0,
                pages: ipc_contract::types::PageMarkPages::All,
            }),
        };
        assert_eq!(
            copy_name("公文.pdf", &page_marks, zh),
            "公文（頁碼與 Bates）.pdf"
        );
        assert_eq!(
            copy_name("report.pdf", &page_marks, &strings::EN),
            "report (page marks and Bates).pdf"
        );
        let searchable = BatchOperation::SearchableCopy {
            language: Some("eng".to_owned()),
        };
        assert_eq!(copy_name("掃描.pdf", &searchable, zh), "掃描（可搜尋）.pdf");
        assert_eq!(
            copy_name("scan.pdf", &searchable, &strings::EN),
            "scan (searchable).pdf"
        );
        assert_eq!(numbered("a.pdf", 1), "a.pdf");
        assert_eq!(numbered("a.pdf", 2), "a (2).pdf");
        assert_eq!(
            numbered("報告（已加密）.pdf", 10),
            "報告（已加密） (10).pdf"
        );
        assert_eq!(numbered("noextension", 3), "noextension (3)");
        assert_eq!(numbered(".pdf", 2), ".pdf (2)");
    }

    #[test]
    fn a_batch_is_known_until_it_ends_and_can_be_stopped() {
        let batches = Batches::default();
        {
            let running = batches.start(RequestId(4));
            assert_eq!(batches.lock().len(), 1);
            assert!(!running.stop().load(Ordering::SeqCst));
            batches.cancel(RequestId(5));
            assert!(!running.stop().load(Ordering::SeqCst));
            batches.cancel(RequestId(4));
            assert!(running.stop().load(Ordering::SeqCst));
        }
        assert!(batches.lock().is_empty());
        // Stopping one that is not running does nothing.
        batches.cancel(RequestId(4));
        assert!(batches.lock().is_empty());
    }

    #[test]
    fn every_running_batch_can_be_stopped_at_once() {
        let batches = Batches::default();
        assert!(!batches.any_running());
        let (one, two) = (batches.start(RequestId(1)), batches.start(RequestId(2)));
        assert!(batches.any_running());
        batches.cancel_all();
        assert!(one.stop().load(Ordering::SeqCst) && two.stop().load(Ordering::SeqCst));
        drop((one, two));
        assert!(!batches.any_running());
    }

    struct FakeOcrSession {
        doc: DocumentId,
        pages: u32,
        encrypted: bool,
        signed: bool,
        has_language: bool,
        loaded: Vec<String>,
        asked: Vec<u32>,
        stopped: u32,
        searchable_called: u32,
        placed: Vec<u64>,
        page_states: HashMap<u32, OcrPageState>,
        page_outcomes: HashMap<u32, OcrOutcome>,
        finished: Vec<OcrFinished>,
        waiting: u32,
        searchable_result: Result<(u64, u32), IpcError>,
        page_delay: Duration,
        stop_after_poll_page: Option<(u32, Arc<AtomicBool>)>,
    }

    impl FakeOcrSession {
        fn new(pages: u32) -> Self {
            Self {
                doc: DocumentId(1),
                pages,
                encrypted: false,
                signed: false,
                has_language: false,
                loaded: Vec::new(),
                asked: Vec::new(),
                stopped: 0,
                searchable_called: 0,
                placed: Vec::new(),
                page_states: HashMap::new(),
                page_outcomes: HashMap::new(),
                finished: Vec::new(),
                waiting: 0,
                searchable_result: Ok((1024, 1)),
                page_delay: Duration::ZERO,
                stop_after_poll_page: None,
            }
        }

        fn scan(mut self, page: u32, outcome: OcrOutcome) -> Self {
            self.page_states.insert(page, OcrPageState::Queued);
            self.page_outcomes.insert(page, outcome);
            self
        }
    }

    impl BatchOcrSession for FakeOcrSession {
        fn worker_doc(&self) -> DocumentId {
            self.doc
        }

        fn page_count(&self) -> u32 {
            self.pages
        }

        fn is_encrypted(&self) -> bool {
            self.encrypted
        }

        fn is_signed(&self) -> bool {
            self.signed
        }

        fn load_language(&mut self, language: &str, _data: Vec<u8>) -> Result<(), IpcError> {
            self.loaded.push(language.to_owned());
            self.has_language = true;
            Ok(())
        }

        fn check_page(&mut self, page_index: u32) -> Result<OcrPageState, IpcError> {
            if !self.page_delay.is_zero() {
                std::thread::sleep(self.page_delay);
            }
            self.asked.push(page_index);
            let state = self
                .page_states
                .get(&page_index)
                .copied()
                .unwrap_or(OcrPageState::NotScan);
            if state == OcrPageState::Queued {
                if !self.has_language {
                    return Ok(OcrPageState::NoLanguage);
                }
                let outcome = self
                    .page_outcomes
                    .get(&page_index)
                    .copied()
                    .unwrap_or(OcrOutcome::Recognised { chars: 10 });
                self.finished.push(OcrFinished {
                    doc: self.doc,
                    page_index,
                    outcome,
                });
                self.waiting += 1;
            }
            Ok(state)
        }

        fn poll(&mut self) -> Result<(Vec<OcrFinished>, u32), IpcError> {
            let finished = std::mem::take(&mut self.finished);
            self.waiting = self.waiting.saturating_sub(finished.len() as u32);
            if let Some((trigger_page, ref flag)) = self.stop_after_poll_page
                && finished.iter().any(|item| item.page_index == trigger_page)
            {
                flag.store(true, Ordering::SeqCst);
            }
            Ok((finished, self.waiting))
        }

        fn stop_ocr(&mut self) -> Result<(), IpcError> {
            self.stopped += 1;
            self.finished.clear();
            self.waiting = 0;
            Ok(())
        }

        fn searchable_copy(&mut self) -> Result<(u64, u32), IpcError> {
            self.searchable_called += 1;
            self.searchable_result.clone()
        }

        fn place_copy(&mut self, bytes: u64) -> Result<String, IpcError> {
            self.placed.push(bytes);
            Ok("scan（可搜尋）.pdf".to_owned())
        }
    }

    fn test_languages(name: &str, codes: &[&str]) -> (Languages, PathBuf) {
        let dir = crate::ocr_languages::tests::folder(name);
        for code in codes {
            std::fs::write(
                dir.join(format!("{code}.traineddata")),
                crate::ocr_languages::tests::language_data(1),
            )
            .unwrap();
        }
        (Languages::new(Some(dir.clone()), None), dir)
    }

    fn fast_config() -> BatchOcrConfig {
        BatchOcrConfig {
            file_timeout: Duration::from_secs(30),
            poll_interval: Duration::ZERO,
        }
    }

    #[test]
    fn batch_ocr_rule1_and_rule2_uses_single_doc_requests_and_places_copy() {
        let (languages, dir) = test_languages("batch-ocr-r12", &["eng", "chi_tra"]);
        let stop = AtomicBool::new(false);
        let mut session = FakeOcrSession::new(3)
            .scan(1, OcrOutcome::Recognised { chars: 15 })
            .scan(2, OcrOutcome::TimedOut);

        let output = run_searchable_file(
            &mut session,
            BatchOcr {
                languages: &languages,
                language: "eng",
            },
            &stop,
            fast_config(),
        )
        .unwrap();

        assert_eq!(output, "scan（可搜尋）.pdf");
        // Page 0: NotScan (no language loaded yet); Page 1: NoLanguage -> OcrLoad -> Queued;
        // Page 2: Queued -> TimedOut (skipped, does not abort file).
        assert_eq!(session.asked, [0, 1, 1, 2]);
        assert_eq!(session.loaded, ["eng"]);
        assert_eq!(session.searchable_called, 1);
        assert_eq!(session.placed, [1024]);
        assert_eq!(session.stopped, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batch_ocr_rule3_and_rule6_validates_installed_language_and_rechecks_data() {
        let (languages, dir) = test_languages("batch-ocr-r36", &["eng"]);
        // Uninstalled explicit language fails before batch starts (no fallback).
        assert_eq!(
            resolve_ocr_language(&languages, Some("fra"), Some("eng"))
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        // None resolves to configured or automatic language.
        assert_eq!(resolve_ocr_language(&languages, None, None).unwrap(), "eng");
        // No languages installed at all fails before batch starts.
        let empty = Languages::new(None, None);
        assert_eq!(
            resolve_ocr_language(&empty, None, None).unwrap_err().code,
            ErrorCode::InvalidArgument
        );

        // Tampered language file on disk is caught on read right before OcrLoad.
        std::fs::write(dir.join("eng.traineddata"), b"corrupted").unwrap();
        let stop = AtomicBool::new(false);
        let mut session = FakeOcrSession::new(1).scan(0, OcrOutcome::Recognised { chars: 5 });
        let err = run_searchable_file(
            &mut session,
            BatchOcr {
                languages: &languages,
                language: "eng",
            },
            &stop,
            fast_config(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            session.loaded.is_empty(),
            "bad language data never reaches worker"
        );
        assert_eq!(session.searchable_called, 0);
        assert!(session.placed.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batch_ocr_rule4_refuses_signed_and_encrypted_files() {
        let (languages, dir) = test_languages("batch-ocr-r4", &["eng"]);
        let ocr_ctx = BatchOcr {
            languages: &languages,
            language: "eng",
        };
        let stop = AtomicBool::new(false);

        let mut encrypted = FakeOcrSession::new(2).scan(0, OcrOutcome::Recognised { chars: 8 });
        encrypted.encrypted = true;
        assert_eq!(
            run_searchable_file(&mut encrypted, ocr_ctx, &stop, fast_config())
                .unwrap_err()
                .code,
            ErrorCode::Encrypted
        );
        assert!(encrypted.asked.is_empty());
        assert!(encrypted.placed.is_empty());

        let mut signed = FakeOcrSession::new(2).scan(0, OcrOutcome::Recognised { chars: 8 });
        signed.signed = true;
        assert_eq!(
            run_searchable_file(&mut signed, ocr_ctx, &stop, fast_config())
                .unwrap_err()
                .code,
            ErrorCode::Signed
        );
        assert!(signed.asked.is_empty());
        assert!(signed.placed.is_empty());

        // Defense-in-depth: SearchableCopy refusing a signed document also fails with no copy placed.
        let mut signed_at_copy =
            FakeOcrSession::new(1).scan(0, OcrOutcome::Recognised { chars: 8 });
        signed_at_copy.searchable_result = Err(IpcError {
            code: ErrorCode::Signed,
            message: "signed".to_owned(),
        });
        assert_eq!(
            run_searchable_file(&mut signed_at_copy, ocr_ctx, &stop, fast_config())
                .unwrap_err()
                .code,
            ErrorCode::Signed
        );
        assert!(signed_at_copy.placed.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batch_ocr_rule5_stops_and_fails_when_file_timeout_exceeded() {
        assert_eq!(OCR_FILE_TIMEOUT, Duration::from_secs(60 * 60));
        let (languages, dir) = test_languages("batch-ocr-r5-timeout", &["eng"]);
        let stop = AtomicBool::new(false);
        let mut session = FakeOcrSession::new(4)
            .scan(0, OcrOutcome::Recognised { chars: 10 })
            .scan(1, OcrOutcome::Recognised { chars: 10 })
            .scan(2, OcrOutcome::Recognised { chars: 10 })
            .scan(3, OcrOutcome::Recognised { chars: 10 });
        session.page_delay = Duration::from_millis(20);

        let err = run_searchable_file(
            &mut session,
            BatchOcr {
                languages: &languages,
                language: "eng",
            },
            &stop,
            BatchOcrConfig {
                file_timeout: Duration::from_millis(30),
                poll_interval: Duration::ZERO,
            },
        )
        .unwrap_err();

        assert_eq!(err.code, ErrorCode::WorkerTimeout);
        assert!(session.stopped >= 1, "OcrStop must be sent on file timeout");
        assert_eq!(session.searchable_called, 0);
        assert!(session.placed.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batch_ocr_rule5_no_copy_when_no_page_receives_text() {
        let (languages, dir) = test_languages("batch-ocr-r5-notext", &["eng"]);
        let ocr_ctx = BatchOcr {
            languages: &languages,
            language: "eng",
        };
        let stop = AtomicBool::new(false);

        // (a) No scanned pages at all (text-only PDF).
        let mut no_scans = FakeOcrSession::new(2);
        assert_eq!(
            run_searchable_file(&mut no_scans, ocr_ctx, &stop, fast_config())
                .unwrap_err()
                .code,
            ErrorCode::NoRecognisedText
        );
        assert!(
            no_scans.loaded.is_empty(),
            "language never loaded without scans"
        );
        assert_eq!(no_scans.searchable_called, 0);
        assert!(no_scans.placed.is_empty());

        // (b) Every scanned page timed out, failed, or recognised 0 chars.
        let mut empty_scans = FakeOcrSession::new(3)
            .scan(0, OcrOutcome::TimedOut)
            .scan(1, OcrOutcome::Failed)
            .scan(2, OcrOutcome::Recognised { chars: 0 });
        assert_eq!(
            run_searchable_file(&mut empty_scans, ocr_ctx, &stop, fast_config())
                .unwrap_err()
                .code,
            ErrorCode::NoRecognisedText
        );
        assert_eq!(empty_scans.searchable_called, 0);
        assert!(empty_scans.placed.is_empty());

        // (c) Worker reported recognised chars (e.g. vertical text only), but SearchableCopy wrote 0 pages.
        let mut zero_added = FakeOcrSession::new(1).scan(0, OcrOutcome::Recognised { chars: 12 });
        zero_added.searchable_result = Ok((512, 0));
        assert_eq!(
            run_searchable_file(&mut zero_added, ocr_ctx, &stop, fast_config())
                .unwrap_err()
                .code,
            ErrorCode::NoRecognisedText
        );
        assert_eq!(zero_added.searchable_called, 1);
        assert!(
            zero_added.placed.is_empty(),
            "copy must not be placed when added_pages == 0"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batch_ocr_stops_before_next_page_and_sends_ocr_stop() {
        let (languages, dir) = test_languages("batch-ocr-stop", &["eng"]);
        let stop = Arc::new(AtomicBool::new(false));
        let mut session = FakeOcrSession::new(3)
            .scan(0, OcrOutcome::Recognised { chars: 10 })
            .scan(1, OcrOutcome::Recognised { chars: 10 })
            .scan(2, OcrOutcome::Recognised { chars: 10 });
        session.stop_after_poll_page = Some((0, Arc::clone(&stop)));

        let err = run_searchable_file(
            &mut session,
            BatchOcr {
                languages: &languages,
                language: "eng",
            },
            &stop,
            fast_config(),
        )
        .unwrap_err();

        assert_eq!(err.code, ErrorCode::Cancelled);
        assert_eq!(
            session.asked,
            [0, 0],
            "page 1 must not be checked once stop is set after page 0"
        );
        assert!(session.stopped >= 1, "OcrStop must be sent when stopped");
        assert_eq!(session.searchable_called, 0);
        assert!(session.placed.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
