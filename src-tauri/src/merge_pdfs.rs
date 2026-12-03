//! Multi-file PDF merge session management (B5-03, Issue #440, ADR 0032).
//!
//! Keeps one dedicated sandboxed `WorkerHost` alive while the merge dialog is open, stores source
//! paths only in the main process, enforces file-count and total-byte limits on opened handles,
//! orchestrates per-source text-box preparation and appending with cancellation between sources,
//! writes atomically via [`Temporary`], and verifies sensitive document identifiers after opening.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ipc_contract::limits::{
    MAX_MERGE_SOURCES, MAX_SOURCE_BYTES, MAX_SOURCES_BYTES, MAX_TEXT_BYTES,
};
use ipc_contract::text::clean_display_text;
use ipc_contract::types::{
    ErrorCode, IpcError, MergeAddOutcome, MergePasswordPrompt, MergeProgressEvent, MergeRemoveArgs,
    MergeRunArgs, MergeSkippedSource, MergeSourceId, MergeSourceItem, MergeUnlockArgs, Password,
};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{SourceTextBox, WorkerErrorCode, WorkerResponse};
use worker_host::{HostConfig, HostError, WorkerHost};

use crate::documents::{display_name, prepare_text_boxes_with_host, same_file};
use crate::export;
use crate::fonts::Fonts;
use crate::saving::{self, Temporary};
use crate::sensitive::SensitiveFiles;

/// Result of writing a merged PDF before opening it in a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrittenMerge {
    pub pages: u32,
    /// The fresh random document identifier written when the user checked "mark as sensitive".
    pub expected_identifier: Option<[u8; 16]>,
}

/// Information returned to the command layer before showing the Save dialog.
#[derive(Debug, Clone)]
pub struct SavePlan {
    pub first_stem: String,
    pub source_paths: Vec<PathBuf>,
}

struct KeptSource {
    path: PathBuf,
    file_bytes: u64,
    text_boxes: Vec<SourceTextBox>,
}

struct MergeSession {
    host: WorkerHost,
    next_id: u32,
    sources: HashMap<MergeSourceId, KeptSource>,
    total_file_bytes: u64,
    pending_files: VecDeque<PathBuf>,
}

impl MergeSession {
    fn new(worker: PathBuf) -> Self {
        Self {
            host: WorkerHost::new(worker, HostConfig::default()),
            next_id: 1,
            sources: HashMap::new(),
            total_file_bytes: 0,
            pending_files: VecDeque::new(),
        }
    }

    fn alloc_id(&mut self) -> MergeSourceId {
        let id = MergeSourceId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    /// Processes `pending_files` in FIFO order until empty or an encrypted file needs a password.
    fn process_pending(
        &mut self,
        first_password: Option<Password>,
        has_unsaved: &dyn Fn(&Path) -> bool,
        untitled: &str,
    ) -> Result<MergeAddOutcome, IpcError> {
        let mut added = Vec::new();
        let mut skipped = Vec::new();
        let mut password_for_first = first_password;

        while let Some(path) = self.pending_files.front().cloned() {
            let name = display_name(&path);
            let password = password_for_first.take();
            let tried_password = password.is_some();

            if self.sources.len() >= MAX_MERGE_SOURCES {
                self.pending_files.pop_front();
                skipped.push(MergeSkippedSource {
                    display_name: name,
                    code: ErrorCode::LimitExceeded,
                });
                continue;
            }

            let (file, file_bytes) = match open_merge_source(&path, self.total_file_bytes) {
                Ok(opened) => opened,
                Err(error) => {
                    self.pending_files.pop_front();
                    skipped.push(MergeSkippedSource {
                        display_name: name,
                        code: error.code,
                    });
                    continue;
                }
            };

            let id = self.alloc_id();
            match self.host.merge_add_source(id, &file, password) {
                Ok(WorkerResponse::MergeSourceAdded {
                    pages,
                    outline_items,
                    outline_max_depth,
                    outline_truncated,
                    encrypted,
                    signed,
                    has_identifier,
                    has_layers,
                    text_boxes,
                    ..
                }) => {
                    self.pending_files.pop_front();
                    self.total_file_bytes = self.total_file_bytes.saturating_add(file_bytes);
                    let default_title = default_bookmark_title(&name, untitled);
                    let has_unsaved_changes = has_unsaved(&path);
                    self.sources.insert(
                        id,
                        KeptSource {
                            path,
                            file_bytes,
                            text_boxes,
                        },
                    );
                    added.push(MergeSourceItem {
                        id,
                        display_name: name,
                        default_title,
                        pages,
                        outline_items,
                        outline_max_depth,
                        outline_truncated,
                        encrypted,
                        signed,
                        sensitive: has_identifier,
                        has_layers,
                        has_unsaved_changes,
                    });
                }
                Ok(_) => {
                    return Err(IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "unexpected worker response to MergeAddSource".to_owned(),
                    });
                }
                Err(HostError::Worker(error))
                    if matches!(
                        error.code,
                        WorkerErrorCode::Encrypted | WorkerErrorCode::WrongPassword
                    ) =>
                {
                    // Leave this file at the front of `pending_files` for `unlock`.
                    return Ok(MergeAddOutcome {
                        added,
                        skipped,
                        needs_password: Some(MergePasswordPrompt {
                            display_name: name,
                            wrong_password: tried_password
                                || error.code == WorkerErrorCode::WrongPassword,
                        }),
                    });
                }
                Err(error) if is_fatal_host_error(&error) => {
                    return Err(host_ipc_error(&error));
                }
                Err(error) => {
                    self.pending_files.pop_front();
                    skipped.push(MergeSkippedSource {
                        display_name: name,
                        code: error.code(),
                    });
                }
            }
        }

        Ok(MergeAddOutcome {
            added,
            skipped,
            needs_password: None,
        })
    }
}

/// Coordinates the single active multi-file merge session (ADR 0032).
#[derive(Default)]
pub struct MergeManager {
    session: Mutex<Option<MergeSession>>,
    running: AtomicBool,
    cancelled: Arc<AtomicBool>,
}

impl MergeManager {
    /// Starts a fresh merge session with a dedicated worker. Refused if a merge is currently
    /// writing; replaces any earlier idle session.
    pub fn start(&self, worker: PathBuf) -> Result<(), IpcError> {
        if self.running.load(Ordering::Acquire) {
            return Err(invalid_argument("a merge is already in progress"));
        }
        let mut guard = self.lock();
        if self.running.load(Ordering::Acquire) {
            return Err(invalid_argument("a merge is already in progress"));
        }
        *guard = Some(MergeSession::new(worker));
        Ok(())
    }

    /// Appends `paths` to the active merge session and prepares each file in the merge worker.
    pub fn add_paths(
        &self,
        paths: Vec<PathBuf>,
        has_unsaved: &dyn Fn(&Path) -> bool,
        untitled: &str,
    ) -> Result<MergeAddOutcome, IpcError> {
        if self.running.load(Ordering::Acquire) {
            return Err(invalid_argument("a merge is already in progress"));
        }
        let mut guard = self.lock();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active merge session"));
        };
        session.pending_files.extend(paths);
        let result = session.process_pending(None, has_unsaved, untitled);
        if is_fatal_ipc_error(&result) {
            *guard = None;
        }
        result
    }

    /// Submits a password for the pending encrypted file (`Some`), or skips it (`None`), and
    /// continues processing any remaining queued files.
    pub fn unlock(
        &self,
        args: MergeUnlockArgs,
        has_unsaved: &dyn Fn(&Path) -> bool,
        untitled: &str,
    ) -> Result<MergeAddOutcome, IpcError> {
        args.validate().map_err(validation_error)?;
        if self.running.load(Ordering::Acquire) {
            return Err(invalid_argument("a merge is already in progress"));
        }
        let mut guard = self.lock();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active merge session"));
        };
        if session.pending_files.is_empty() {
            return Err(invalid_argument("no file is waiting for a password"));
        }
        if args.password.is_none() {
            session.pending_files.pop_front();
        }
        let result = session.process_pending(args.password, has_unsaved, untitled);
        if is_fatal_ipc_error(&result) {
            *guard = None;
        }
        result
    }

    /// Removes one source from the active merge session and frees its copy in the worker.
    pub fn remove(&self, args: MergeRemoveArgs) -> Result<(), IpcError> {
        args.validate().map_err(validation_error)?;
        if self.running.load(Ordering::Acquire) {
            return Err(invalid_argument("a merge is already in progress"));
        }
        let mut guard = self.lock();
        let Some(session) = guard.as_mut() else {
            return Err(invalid_argument("no active merge session"));
        };
        let Some(removed) = session.sources.remove(&args.source) else {
            return Err(invalid_argument("unknown merge source"));
        };
        session.total_file_bytes = session.total_file_bytes.saturating_sub(removed.file_bytes);
        match session.host.merge_remove_source(args.source) {
            Ok(WorkerResponse::MergeSourceRemoved { .. }) => Ok(()),
            Ok(_) => {
                *guard = None;
                Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "unexpected worker response to MergeRemoveSource".to_owned(),
                })
            }
            Err(error) => {
                if is_fatal_host_error(&error) {
                    *guard = None;
                }
                Err(host_ipc_error(&error))
            }
        }
    }

    /// Validates `args` against the active session and returns the suggested first-source stem
    /// and all source paths so the caller can show the Save dialog without holding the lock.
    pub fn plan_save(&self, args: &MergeRunArgs) -> Result<SavePlan, IpcError> {
        args.validate().map_err(validation_error)?;
        if self.running.load(Ordering::Acquire) {
            return Err(invalid_argument("a merge is already in progress"));
        }
        let guard = self.lock();
        let Some(session) = guard.as_ref() else {
            return Err(invalid_argument("no active merge session"));
        };
        if !session.pending_files.is_empty() {
            return Err(invalid_argument("a file is still waiting for a password"));
        }
        let mut source_paths = Vec::with_capacity(args.sources.len());
        for item in &args.sources {
            let Some(kept) = session.sources.get(&item.source) else {
                return Err(invalid_argument("unknown merge source"));
            };
            source_paths.push(kept.path.clone());
        }
        let first_stem = export::stem(&display_name(&source_paths[0]));
        Ok(SavePlan {
            first_stem,
            source_paths,
        })
    }

    /// Appends every source in `args.sources` order, rebuilds the outline, and atomically writes
    /// the merged PDF to `destination`. Stops the dedicated worker when complete.
    ///
    /// On cancellation or failure, leaves `destination` untouched and removes any temporary file.
    pub fn run(
        &self,
        args: &MergeRunArgs,
        destination: &Path,
        fonts: &Fonts,
        untitled: &str,
        on_progress: &dyn Fn(MergeProgressEvent),
    ) -> Result<WrittenMerge, IpcError> {
        args.validate().map_err(validation_error)?;
        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(invalid_argument("a merge is already in progress"));
        }
        self.cancelled.store(false, Ordering::Release);
        let _run_guard = RunGuard(&self.running);

        let Some(mut session) = self.lock().take() else {
            return Err(invalid_argument("no active merge session"));
        };

        let result = self.run_with_session(
            &mut session,
            args,
            destination,
            fonts,
            untitled,
            on_progress,
        );

        match result {
            Ok(written) => {
                // Merge succeeded: drop `session` now so the dedicated worker terminates.
                drop(session);
                Ok(written)
            }
            Err((error, keep_session)) => {
                if keep_session {
                    *self.lock() = Some(session);
                } else {
                    drop(session);
                }
                Err(error)
            }
        }
    }

    fn run_with_session(
        &self,
        session: &mut MergeSession,
        args: &MergeRunArgs,
        destination: &Path,
        fonts: &Fonts,
        untitled: &str,
        on_progress: &dyn Fn(MergeProgressEvent),
    ) -> Result<WrittenMerge, (IpcError, bool)> {
        if !session.pending_files.is_empty() {
            return Err((
                invalid_argument("a file is still waiting for a password"),
                true,
            ));
        }
        for item in &args.sources {
            let Some(kept) = session.sources.get(&item.source) else {
                return Err((invalid_argument("unknown merge source"), true));
            };
            if same_file(&kept.path, destination) {
                return Err((
                    invalid_argument("the merged PDF never replaces one of its source files"),
                    true,
                ));
            }
        }
        if let Err(error) = saving::check_writable(destination) {
            return Err((error, true));
        }
        let mut temporary = Temporary::new(destination).map_err(|error| (error, true))?;

        let total = u32::try_from(args.sources.len()).unwrap_or(u32::MAX);
        for (index, item) in args.sources.iter().enumerate() {
            if self.cancelled.load(Ordering::Acquire) {
                return Err((cancelled_error(), true));
            }
            on_progress(MergeProgressEvent::Appending {
                current: u32::try_from(index + 1).unwrap_or(total),
                total,
            });
            let source_boxes = session
                .sources
                .get(&item.source)
                .map(|kept| kept.text_boxes.clone())
                .unwrap_or_default();
            let inserted_text_boxes = if source_boxes.is_empty() {
                Vec::new()
            } else {
                let (prepared, fatal) =
                    prepare_text_boxes_with_host(&mut session.host, fonts, &source_boxes);
                if let Some(error) = fatal {
                    return Err((host_ipc_error(&error), false));
                }
                prepared
            };

            if self.cancelled.load(Ordering::Acquire) {
                return Err((cancelled_error(), true));
            }
            match session
                .host
                .merge_append(item.source, index == 0, inserted_text_boxes)
            {
                Ok(WorkerResponse::MergeAppended { .. }) => {}
                Ok(_) => {
                    return Err((
                        IpcError {
                            code: ErrorCode::ProtocolViolation,
                            message: "unexpected worker response to MergeAppend".to_owned(),
                        },
                        false,
                    ));
                }
                Err(error) => {
                    let keep = !is_fatal_host_error(&error);
                    return Err((host_ipc_error(&error), keep));
                }
            }
        }

        if self.cancelled.load(Ordering::Acquire) {
            return Err((cancelled_error(), true));
        }
        on_progress(MergeProgressEvent::Writing);

        let expected_identifier = if args.mark_sensitive {
            let mut id = [0u8; 16];
            getrandom::fill(&mut id).map_err(|_| {
                (
                    IpcError {
                        code: ErrorCode::Internal,
                        message: "no random bytes for the document identifier".to_owned(),
                    },
                    true,
                )
            })?;
            Some(id)
        } else {
            None
        };

        let titles = args
            .include_source_bookmark
            .then(|| args.sources.iter().map(|s| s.title.clone()).collect());

        let response = session.host.merge_write(
            titles,
            untitled.to_owned(),
            expected_identifier,
            temporary.file(),
        );
        let (bytes, pages) = match response {
            Ok(WorkerResponse::MergeWritten { bytes, pages, .. }) => (bytes, pages),
            Ok(_) => {
                return Err((
                    IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "unexpected worker response to MergeWrite".to_owned(),
                    },
                    false,
                ));
            }
            Err(error) => {
                let keep = !is_fatal_host_error(&error);
                return Err((host_ipc_error(&error), keep));
            }
        };

        temporary.check(bytes).map_err(|error| (error, true))?;
        temporary
            .replace(destination)
            .map_err(|error| (error, true))?;

        Ok(WrittenMerge {
            pages,
            expected_identifier,
        })
    }

    /// Cancels an in-progress merge between sources, or closes an idle merge session and stops its
    /// dedicated worker.
    pub fn cancel(&self) {
        if self.running.load(Ordering::Acquire) {
            self.cancelled.store(true, Ordering::Release);
        } else {
            *self.lock() = None;
        }
    }

    #[cfg(test)]
    fn has_session(&self) -> bool {
        self.lock().is_some()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<MergeSession>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct RunGuard<'a>(&'a AtomicBool);

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Verifies that the document identifier read back by the opened file's worker equals `expected`.
/// Only when it matches is the file recorded in `sensitive.json` (ADR 0032).
pub fn verify_and_record_sensitive(
    actual: Option<[u8; 16]>,
    expected: [u8; 16],
    sensitive: &SensitiveFiles,
    name: &str,
) -> bool {
    if actual == Some(expected) {
        sensitive.add(expected, name);
        true
    } else {
        false
    }
}

/// Opens `path` read-only and checks regular file, single-file `MAX_SOURCE_BYTES`, and combined
/// `MAX_SOURCES_BYTES` on the **opened** file handle so nothing can swap between check and read.
fn open_merge_source(path: &Path, existing_bytes: u64) -> Result<(File, u64), IpcError> {
    let unreadable = |_| IpcError {
        code: ErrorCode::Unreadable,
        message: "the file does not exist or cannot be read".to_owned(),
    };
    let file = File::open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(IpcError {
            code: ErrorCode::NotPdf,
            message: "not a regular file".to_owned(),
        });
    }
    let len = metadata.len();
    if len > MAX_SOURCE_BYTES as u64 {
        return Err(IpcError {
            code: ErrorCode::TooLarge,
            message: format!("larger than {MAX_SOURCE_BYTES} bytes"),
        });
    }
    if existing_bytes
        .checked_add(len)
        .is_none_or(|total| total > MAX_SOURCES_BYTES as u64)
    {
        return Err(IpcError {
            code: ErrorCode::LimitExceeded,
            message: format!("total source size exceeds {MAX_SOURCES_BYTES} bytes"),
        });
    }
    Ok((file, len))
}

fn default_bookmark_title(display_name: &str, untitled: &str) -> String {
    let stem = export::stem(display_name);
    let cleaned = clean_display_text(&stem, MAX_TEXT_BYTES as usize);
    if cleaned.is_empty() {
        untitled.to_owned()
    } else {
        cleaned
    }
}

fn invalid_argument(message: &str) -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: message.to_owned(),
    }
}

fn cancelled_error() -> IpcError {
    IpcError {
        code: ErrorCode::Cancelled,
        message: "merge cancelled".to_owned(),
    }
}

fn validation_error(error: impl std::fmt::Display) -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    }
}

fn is_fatal_host_error(error: &HostError) -> bool {
    matches!(
        error,
        HostError::Spawn(_)
            | HostError::Crashed
            | HostError::Timeout
            | HostError::ProtocolViolation(_)
    )
}

fn is_fatal_ipc_error<T>(result: &Result<T, IpcError>) -> bool {
    matches!(
        result,
        Err(IpcError {
            code: ErrorCode::WorkerCrashed
                | ErrorCode::WorkerTimeout
                | ErrorCode::ProtocolViolation
                | ErrorCode::Internal,
            ..
        })
    )
}

fn host_ipc_error(error: &HostError) -> IpcError {
    IpcError {
        code: error.code(),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ipc_contract::types::MergeSourceOrder;

    use super::*;
    use crate::documents::Documents;

    fn worker() -> PathBuf {
        let exe = std::env::current_exe().expect("test binary path");
        let dir = exe
            .parent()
            .and_then(Path::parent)
            .expect("target debug dir");
        dir.join(worker_host::WORKER_FILE_NAME)
    }

    fn corpus(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus")
            .join(name)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pdf-reader-merge-host-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn order_of(items: &[MergeSourceItem]) -> Vec<MergeSourceOrder> {
        items
            .iter()
            .map(|item| MergeSourceOrder {
                source: item.id,
                title: item.default_title.clone(),
            })
            .collect()
    }

    #[test]
    fn title_and_run_args_validation_enforces_limits_and_clean_text() {
        let valid = MergeRunArgs {
            sources: vec![
                MergeSourceOrder {
                    source: MergeSourceId(1),
                    title: "First".to_owned(),
                },
                MergeSourceOrder {
                    source: MergeSourceId(2),
                    title: "Second".to_owned(),
                },
            ],
            include_source_bookmark: true,
            mark_sensitive: false,
        };
        assert!(valid.validate().is_ok());

        // Fewer than 2 sources rejected.
        let one = MergeRunArgs {
            sources: vec![valid.sources[0].clone()],
            include_source_bookmark: true,
            mark_sensitive: false,
        };
        assert!(one.validate().is_err());

        // More than MAX_MERGE_SOURCES rejected.
        let too_many = MergeRunArgs {
            sources: (1..=(MAX_MERGE_SOURCES as u32 + 1))
                .map(|n| MergeSourceOrder {
                    source: MergeSourceId(n),
                    title: format!("Doc {n}"),
                })
                .collect(),
            include_source_bookmark: true,
            mark_sensitive: false,
        };
        assert!(too_many.validate().is_err());

        // Duplicate source rejected.
        let dup = MergeRunArgs {
            sources: vec![valid.sources[0].clone(), valid.sources[0].clone()],
            include_source_bookmark: true,
            mark_sensitive: false,
        };
        assert!(dup.validate().is_err());

        // Blank, control char, invisible format char, and too-long titles rejected when bookmarks enabled.
        for bad_title in [
            "".to_owned(),
            "   ".to_owned(),
            "bad\ntitle".to_owned(),
            "bad\u{202E}title".to_owned(),
            "x".repeat(MAX_TEXT_BYTES as usize + 1),
        ] {
            let bad = MergeRunArgs {
                sources: vec![
                    MergeSourceOrder {
                        source: MergeSourceId(1),
                        title: bad_title.clone(),
                    },
                    MergeSourceOrder {
                        source: MergeSourceId(2),
                        title: "Second".to_owned(),
                    },
                ],
                include_source_bookmark: true,
                mark_sensitive: false,
            };
            assert!(bad.validate().is_err(), "should reject {bad_title:?}");
        }
    }

    #[test]
    fn open_merge_source_enforces_single_and_total_byte_limits_and_regular_files() {
        let dir = temp_dir("limits");
        // Directory cannot be opened as a regular PDF source (Windows fails File::open with AccessDenied).
        assert!(matches!(
            open_merge_source(&dir, 0).unwrap_err().code,
            ErrorCode::Unreadable | ErrorCode::NotPdf
        ));

        let small = dir.join("small.pdf");
        fs::write(&small, b"%PDF-1.7\n").unwrap();
        let (_, len) = open_merge_source(&small, 0).unwrap();
        assert_eq!(len, 9);
        // Combined exceeding MAX_SOURCES_BYTES rejected.
        assert_eq!(
            open_merge_source(&small, MAX_SOURCES_BYTES as u64 - 8)
                .unwrap_err()
                .code,
            ErrorCode::LimitExceeded
        );
        // Exactly at MAX_SOURCES_BYTES accepted.
        assert!(open_merge_source(&small, MAX_SOURCES_BYTES as u64 - 9).is_ok());

        // Single file exceeding MAX_SOURCE_BYTES rejected.
        let huge = dir.join("huge.pdf");
        {
            let f = File::create(&huge).unwrap();
            f.set_len(MAX_SOURCE_BYTES as u64 + 1).unwrap();
        }
        assert_eq!(
            open_merge_source(&huge, 0).unwrap_err().code,
            ErrorCode::TooLarge
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sensitive_verification_records_only_on_exact_identifier_match() {
        let dir = temp_dir("sensitive-verify");
        let list = SensitiveFiles::new(Some(dir.join(crate::sensitive::FILE_NAME)));
        let expected = [0x42u8; 16];
        let wrong = [0x99u8; 16];

        // Missing identifier -> false, not recorded.
        assert!(!verify_and_record_sensitive(
            None,
            expected,
            &list,
            "merged.pdf"
        ));
        assert!(list.list().is_empty());

        // Mismatched identifier -> false, not recorded.
        assert!(!verify_and_record_sensitive(
            Some(wrong),
            expected,
            &list,
            "merged.pdf"
        ));
        assert!(list.list().is_empty());

        // Exact match -> true, recorded in sensitive.json.
        assert!(verify_and_record_sensitive(
            Some(expected),
            expected,
            &list,
            "merged.pdf"
        ));
        let listed = list.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].identifier, expected);
        assert_eq!(listed[0].name, "merged.pdf");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn merge_session_password_flow_destination_guard_failure_cleanup_and_sensitive_open() {
        let worker_exe = worker();
        if !worker_exe.is_file() {
            // Skip only if pdf_worker.exe wasn't built in this test invocation.
            return;
        }
        let dir = temp_dir("e2e-host");
        let manager = MergeManager::default();
        manager.start(worker_exe.clone()).expect("start");
        assert!(manager.has_session());

        // Queue: plain + encrypted + restricted + second plain.
        let outcome = manager
            .add_paths(
                vec![
                    corpus("benign/single-page.pdf"),
                    corpus("benign/encrypted-aes256.pdf"),
                    corpus("benign/restricted-no-copy-no-print.pdf"),
                    corpus("benign/outline-3-levels.pdf"),
                ],
                &|_| false,
                "（沒有標題）",
            )
            .expect("add_paths");
        assert_eq!(outcome.added.len(), 1);
        assert!(outcome.skipped.is_empty());
        let prompt = outcome.needs_password.expect("needs password");
        assert_eq!(prompt.display_name, "encrypted-aes256.pdf");
        assert!(!prompt.wrong_password);

        // Wrong password keeps prompt open with wrong_password=true.
        let wrong = manager
            .unlock(
                MergeUnlockArgs {
                    password: Some(Password::new("wrong".to_owned())),
                },
                &|_| false,
                "（沒有標題）",
            )
            .expect("wrong unlock");
        assert!(wrong.added.is_empty());
        assert!(wrong.needs_password.as_ref().unwrap().wrong_password);

        // Right password adds encrypted file, skips restricted file (NotAllowed), and adds 3-levels.
        let unlocked = manager
            .unlock(
                MergeUnlockArgs {
                    password: Some(Password::new("user".to_owned())),
                },
                &|_| false,
                "（沒有標題）",
            )
            .expect("unlock");
        assert!(unlocked.needs_password.is_none());
        assert_eq!(unlocked.added.len(), 2);
        assert!(unlocked.added[0].encrypted);
        assert_eq!(unlocked.skipped.len(), 1);
        assert_eq!(unlocked.skipped[0].code, ErrorCode::NotAllowed);

        let mut all = outcome.added;
        all.extend(unlocked.added);
        assert_eq!(all.len(), 3);

        // Removing the encrypted source drops it cleanly.
        let removed_id = all[1].id;
        manager
            .remove(MergeRemoveArgs { source: removed_id })
            .expect("remove");
        all.remove(1);

        let args = MergeRunArgs {
            sources: order_of(&all),
            include_source_bookmark: true,
            mark_sensitive: true,
        };
        let fonts = Fonts::default();

        // Destination equal to a source file is refused without altering it.
        let src_ref = corpus("benign/single-page.pdf");
        let err_same = manager
            .run(&args, &src_ref, &fonts, "（沒有標題）", &|_| {})
            .unwrap_err();
        assert_eq!(err_same.code, ErrorCode::InvalidArgument);

        // Read-only destination fails without modifying it and leaves no temp file behind.
        let ro_dest = dir.join("readonly.pdf");
        fs::write(&ro_dest, b"untouched-content").unwrap();
        let mut perms = fs::metadata(&ro_dest).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro_dest, perms).unwrap();
        let err_ro = manager
            .run(&args, &ro_dest, &fonts, "（沒有標題）", &|_| {})
            .unwrap_err();
        assert_eq!(err_ro.code, ErrorCode::ReadOnly);
        assert_eq!(fs::read(&ro_dest).unwrap(), b"untouched-content");
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temporary files may remain on failure");
        let mut perms = fs::metadata(&ro_dest).unwrap().permissions();
        perms.set_readonly(false);
        fs::set_permissions(&ro_dest, perms).unwrap();

        // Successful merge with sensitive mark writes the file, closes session, and verifies via fresh open.
        let dest = dir.join("merged.pdf");
        let progress = std::sync::Mutex::new(Vec::new());
        let written = manager
            .run(&args, &dest, &fonts, "（沒有標題）", &|ev| {
                progress.lock().unwrap().push(ev);
            })
            .expect("run merge");
        assert_eq!(written.pages, 7);
        assert!(
            !manager.has_session(),
            "session must close after merge completes"
        );
        assert_eq!(
            *progress.lock().unwrap(),
            vec![
                MergeProgressEvent::Appending {
                    current: 1,
                    total: 2
                },
                MergeProgressEvent::Appending {
                    current: 2,
                    total: 2
                },
                MergeProgressEvent::Writing,
            ]
        );
        let expected_id = written.expected_identifier.expect("random id generated");

        // Open merged file via Documents (its own fresh worker) and verify sensitive mark.
        let docs = Documents::new(worker_exe);
        let tabs = docs.add(&[dest.clone()], &|_| {});
        assert_eq!(tabs.len(), 1);
        docs.load(tabs[0], &|_| {});
        let actual_id = docs.tab_identifier(tabs[0]);
        let sensitive = SensitiveFiles::new(Some(dir.join(crate::sensitive::FILE_NAME)));
        assert!(verify_and_record_sensitive(
            actual_id,
            expected_id,
            &sensitive,
            &display_name(&dest)
        ));
        assert_eq!(sensitive.list().len(), 1);

        // Cancel stops an idle session cleanly.
        let manager2 = MergeManager::default();
        manager2.start(worker()).expect("start 2");
        assert!(manager2.has_session());
        manager2.cancel();
        assert!(!manager2.has_session());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancelling_during_merge_leaves_destination_unchanged_and_no_temp_files() {
        let worker_exe = worker();
        if !worker_exe.is_file() {
            return;
        }
        let dir = temp_dir("cancel");
        let manager = MergeManager::default();
        manager.start(worker_exe).expect("start");
        let outcome = manager
            .add_paths(
                vec![
                    corpus("benign/single-page.pdf"),
                    corpus("benign/outline-3-levels.pdf"),
                ],
                &|_| false,
                "（沒有標題）",
            )
            .expect("add");
        let args = MergeRunArgs {
            sources: order_of(&outcome.added),
            include_source_bookmark: true,
            mark_sensitive: false,
        };
        let dest = dir.join("existing.pdf");
        fs::write(&dest, b"original-bytes").unwrap();
        let fonts = Fonts::default();

        // Trigger cancel as soon as first source starts appending.
        let err = manager
            .run(&args, &dest, &fonts, "（沒有標題）", &|ev| {
                if matches!(ev, MergeProgressEvent::Appending { current: 1, .. }) {
                    manager.cancel();
                }
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        assert_eq!(fs::read(&dest).unwrap(), b"original-bytes");
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temporary files may remain on cancel");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn count_limit_skips_files_beyond_max_merge_sources() {
        let worker_exe = worker();
        if !worker_exe.is_file() {
            return;
        }
        let manager = MergeManager::default();
        manager.start(worker_exe).expect("start");
        let paths = vec![corpus("benign/single-page.pdf"); MAX_MERGE_SOURCES + 2];
        let outcome = manager
            .add_paths(paths, &|_| false, "（沒有標題）")
            .expect("add 102");
        assert_eq!(outcome.added.len(), MAX_MERGE_SOURCES);
        assert_eq!(outcome.skipped.len(), 2);
        assert!(
            outcome
                .skipped
                .iter()
                .all(|s| s.code == ErrorCode::LimitExceeded)
        );
        manager.cancel();
    }
}
