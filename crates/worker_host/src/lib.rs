//! Main-process side of the `pdf_worker` protocol (ADR 0008, docs/architecture/worker-sandbox.md).
//!
//! [`WorkerHost`] starts the worker in the sandbox, checks its `Hello`, sends requests, validates
//! every response before returning it, enforces timeouts, and starts a fresh worker after a crash.
//! Everything the worker sends is untrusted: any malformed or invalid frame ends the worker.
//! This crate contains no unsafe code; process isolation lives in the `sandbox` crate.

#![cfg(windows)]

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use ipc_contract::frame::{self, FrameError};
use ipc_contract::types::{
    AttachmentId, BlankDocument, CreateKind, DocumentId, ErrorCode, ImageQuality, MergeSourceId,
    Password, RequestId, Restrictions, SanitizeOptions, Watermark,
};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{
    CreateFrom, CreateSource, FileHandle, InsertedTextBox, NewSignature, WorkerError,
    WorkerRequest, WorkerResponse,
};
use sandbox::{SandboxConfig, Sandboxed};
use thiserror::Error;

#[cfg(feature = "sweep")]
pub mod sweep;

/// Largest document the worker is asked to open, or writes when saving.
pub const MAX_DOCUMENT_BYTES: u64 = ipc_contract::limits::MAX_DOCUMENT_BYTES;

/// How long saving a document may take (ADR 0013): a large document is rewritten whole.
pub const SAVE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// File name of the worker executable. The installer puts it next to the app
/// (`bundle.externalBin`); in development cargo builds it into the same `target/<profile>/`.
pub const WORKER_FILE_NAME: &str = "pdf_worker.exe";

/// The worker executable next to the running program (see [`WORKER_FILE_NAME`]).
pub fn bundled_worker_path() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(WORKER_FILE_NAME))
}

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub sandbox: SandboxConfig,
    /// How long a freshly started worker may take to send `Hello`.
    pub handshake_timeout: Duration,
    /// How long a single request may take before the worker is killed.
    pub request_timeout: Duration,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            sandbox: SandboxConfig::default(),
            handshake_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Error)]
pub enum HostError {
    #[error("could not start the worker: {0}")]
    Spawn(io::Error),
    #[error("the worker stopped unexpectedly")]
    Crashed,
    #[error("the worker did not answer in time and was stopped")]
    Timeout,
    #[error("the worker sent an invalid message and was stopped: {0}")]
    ProtocolViolation(String),
    #[error("the file could not be read: {0}")]
    Unreadable(io::Error),
    #[error("the file is larger than {MAX_DOCUMENT_BYTES} bytes")]
    TooLarge,
    /// Nothing was sent, and the worker goes on.
    #[error("the request is too large for the worker")]
    RequestTooLarge,
    #[error("the worker reported an error: {0:?}")]
    Worker(WorkerError),
}

impl HostError {
    /// The code the frontend shows a localized message for.
    pub fn code(&self) -> ErrorCode {
        match self {
            HostError::Spawn(_) => ErrorCode::Internal,
            HostError::Crashed => ErrorCode::WorkerCrashed,
            HostError::Timeout => ErrorCode::WorkerTimeout,
            HostError::ProtocolViolation(_) => ErrorCode::ProtocolViolation,
            HostError::Unreadable(_) => ErrorCode::Unreadable,
            HostError::TooLarge => ErrorCode::TooLarge,
            HostError::RequestTooLarge => ErrorCode::LimitExceeded,
            HostError::Worker(error) => error.code.into(),
        }
    }
}

/// A running worker with its pipes and the thread reading its responses.
struct Connection {
    process: Sandboxed,
    stdin: File,
    responses: Receiver<Result<WorkerResponse, FrameError>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // Dropping `process` closes the job, which kills the worker; kill explicitly first so the
        // reader thread sees end-of-stream promptly.
        let _ = self.process.kill();
    }
}

/// Owns at most one worker process and restarts it on demand.
pub struct WorkerHost {
    program: PathBuf,
    config: HostConfig,
    connection: Option<Connection>,
    next_request: u32,
    next_document: u32,
}

impl WorkerHost {
    /// `program` is the `pdf_worker` executable. Nothing starts until the first request.
    pub fn new(program: impl Into<PathBuf>, config: HostConfig) -> Self {
        Self {
            program: program.into(),
            config,
            connection: None,
            next_request: 1,
            next_document: 1,
        }
    }

    /// Whether a worker process is currently running.
    pub fn is_running(&self) -> bool {
        self.connection.is_some()
    }

    /// Process id of the running worker, if any.
    pub fn worker_id(&self) -> Option<u32> {
        self.connection
            .as_ref()
            .map(|connection| connection.process.id())
    }

    /// Peak committed memory of the running worker, if any (for measurements).
    pub fn worker_peak_memory(&self) -> Option<usize> {
        self.connection
            .as_ref()
            .and_then(|connection| connection.process.peak_memory_bytes().ok())
    }

    /// Stops the worker. The next request starts a new one; open documents are lost.
    pub fn stop(&mut self) {
        self.connection = None;
    }

    /// Opens `path` read-only here, hands the worker a duplicated read-only handle (never the
    /// path) and returns the worker's `Opened` response.
    pub fn open(&mut self, path: &Path) -> Result<(DocumentId, WorkerResponse), HostError> {
        self.open_file(path, None)
    }

    /// Opens an encrypted document with the password the user gave (MVP-16). The password goes
    /// to the worker in the Open request only, and is wiped once the request has been sent.
    pub fn open_with_password(
        &mut self,
        path: &Path,
        password: Password,
    ) -> Result<(DocumentId, WorkerResponse), HostError> {
        self.open_file(path, Some(password))
    }

    fn open_file(
        &mut self,
        path: &Path,
        password: Option<Password>,
    ) -> Result<(DocumentId, WorkerResponse), HostError> {
        let file = File::open(path).map_err(HostError::Unreadable)?;
        let size = file.metadata().map_err(HostError::Unreadable)?.len();
        if size > MAX_DOCUMENT_BYTES {
            return Err(HostError::TooLarge);
        }
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_read_only(&file)
            .map_err(HostError::Spawn)?;
        let doc = DocumentId(self.next_document);
        self.next_document += 1;
        let response = self.request(|request| WorkerRequest::Open {
            request,
            doc,
            file: FileHandle(handle),
            password,
        })?;
        Ok((doc, response))
    }

    /// Writes the open document `doc` to `file` (ADR 0013): `file` is a new temporary file the
    /// caller created and still owns; the worker gets a duplicated write-only handle to it
    /// (never a path), which cannot read, delete or rename. Returns the worker's `Saved`
    /// response. Saving may take longer than other requests: up to [`SAVE_TIMEOUT`].
    pub fn save(&mut self, doc: DocumentId, file: &File) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::Save {
            request,
            doc,
            file: FileHandle(handle),
        })
    }

    /// Decodes attachment `attachment` of `doc` and writes it to `file` (a write-only handle,
    /// B3-20, ADR 0025). Returns `AttachmentWritten`.
    pub fn write_attachment(
        &mut self,
        doc: DocumentId,
        attachment: AttachmentId,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::WriteAttachment {
            request,
            doc,
            attachment,
            file: FileHandle(handle),
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, the file `doc` was opened from or last
    /// saved to, with the app's document identifier put into its metadata, or taken out (`None`),
    /// by an incremental update (B3-05, ADR 0010). `password` is the permissions password of an
    /// encrypted document; it is wiped once sent. Returns `Saved`. The document itself does not
    /// change.
    pub fn write_identifier(
        &mut self,
        doc: DocumentId,
        file: &File,
        identifier: Option<[u8; 16]>,
        password: Option<Password>,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::WriteIdentifier {
            request,
            doc,
            file: FileHandle(handle),
            identifier,
            password,
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, the file `doc` was opened from or last
    /// saved to, with a signature field that says `signature` and keeps room for the signature
    /// (B3-06, ADR 0020). Returns `SignaturePrepared`: where the room is. The document itself
    /// does not change.
    pub fn prepare_signature(
        &mut self,
        doc: DocumentId,
        file: &File,
        signature: NewSignature,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::PrepareSignature {
            request,
            doc,
            file: FileHandle(handle),
            signature,
        })
    }

    /// Writes the pages `pages` of the open document `doc` to `file` as a document of their own
    /// (B2-06), as [`save`](Self::save) writes `doc`: the worker gets a write-only handle, never a
    /// path. Returns `Saved`. The document itself does not change.
    pub fn save_pages(
        &mut self,
        doc: DocumentId,
        pages: &[u32],
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::SavePages {
            request,
            doc,
            pages: pages.to_vec(),
            file: FileHandle(handle),
        })
    }

    /// Writes the pages `pages` of the open document `doc` to `file` as a Word document (B3-02,
    /// ADR 0041, #877), as [`save_pages`](Self::save_pages) writes a PDF: the worker gets a
    /// write-only handle, never a path. Returns `Saved`. The document itself does not change.
    pub fn export_docx(
        &mut self,
        doc: DocumentId,
        pages: &[u32],
        keep_layout: bool,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::ExportDocx {
            request,
            doc,
            pages: pages.to_vec(),
            file: FileHandle(handle),
            keep_layout,
        })
    }

    /// Has the worker make a PDF of `sources` (files the main process opened, and what each is)
    /// and write it to `file` (B3-03). The worker gets a read-only handle to each source and a
    /// write-only handle to `file`, never a path; no document is open for it. Returns `Created`.
    pub fn create_pdf(
        &mut self,
        sources: &[(&File, CreateKind)],
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let process = &self.connection.as_ref().expect("running").process;
        let mut handed = Vec::with_capacity(sources.len());
        for (source, kind) in sources {
            handed.push(CreateSource {
                file: FileHandle(
                    process
                        .duplicate_read_only(source)
                        .map_err(HostError::Spawn)?,
                ),
                kind: *kind,
            });
        }
        let output = FileHandle(
            process
                .duplicate_write_only(file)
                .map_err(HostError::Spawn)?,
        );
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::CreatePdf {
            request,
            from: CreateFrom::Files(handed),
            file: output,
        })
    }

    /// Has the worker make a PDF of `bytes`, the picture or the text that was on the clipboard
    /// (B10-02, #932), and write it to `file`, as [`create_pdf`](Self::create_pdf) does. The bytes
    /// go in the request: they are in no file. Returns `Created`.
    pub fn create_pdf_of_bytes(
        &mut self,
        bytes: Vec<u8>,
        kind: CreateKind,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        if bytes.len() > ipc_contract::limits::MAX_SOURCE_BYTES {
            return Err(HostError::TooLarge);
        }
        self.create_pdf_from(CreateFrom::Bytes { bytes, kind }, file)
    }

    /// Has the worker make a PDF of blank pages (B10-02, #932) and write it to `file`, as
    /// [`create_pdf`](Self::create_pdf) does. Returns `Created`.
    pub fn create_blank_pdf(
        &mut self,
        blank: BlankDocument,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.create_pdf_from(CreateFrom::Blank(blank), file)
    }

    fn create_pdf_from(
        &mut self,
        from: CreateFrom,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let output = FileHandle(
            self.connection
                .as_ref()
                .expect("running")
                .process
                .duplicate_write_only(file)
                .map_err(HostError::Spawn)?,
        );
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::CreatePdf {
            request,
            from,
            file: output,
        })
    }

    /// Checks the bytes of a font file the user wants to import (B2-32, ADR 0018): TrueType
    /// outlines (`glyf`/`loca`), charmap, licence (OS/2 `fsType`) and names. Returns
    /// `FontInspected`.
    pub fn inspect_font(&mut self, bytes: &[u8]) -> Result<WorkerResponse, HostError> {
        self.request(|request| WorkerRequest::InspectFont {
            request,
            bytes: bytes.to_vec(),
        })
    }

    /// Has the worker make the plain copy of the PDF in `file` (a file the main process opened),
    /// whose pages are to go into a document (B2-06): the worker reads it through a read-only
    /// handle, as it reads a document, and never gets a path. `password` is for an encrypted
    /// file. Returns `Source`.
    pub fn prepare_source(
        &mut self,
        file: &File,
        password: Option<Password>,
    ) -> Result<WorkerResponse, HostError> {
        let size = file.metadata().map_err(HostError::Unreadable)?.len();
        if size > ipc_contract::limits::MAX_SOURCE_BYTES as u64 {
            return Err(HostError::TooLarge);
        }
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_read_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::PrepareSource {
            request,
            file: FileHandle(handle),
            password,
        })
    }

    /// Has the worker prepare `file` (a read-only handle) for a multi-file merge and keep its
    /// clean copy and outline in memory under `source` (B5-03, ADR 0032). Returns
    /// `MergeSourceAdded`.
    pub fn merge_add_source(
        &mut self,
        source: MergeSourceId,
        file: &File,
        password: Option<Password>,
    ) -> Result<WorkerResponse, HostError> {
        let size = file.metadata().map_err(HostError::Unreadable)?.len();
        if size > ipc_contract::limits::MAX_SOURCE_BYTES as u64 {
            return Err(HostError::TooLarge);
        }
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_read_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::MergeAddSource {
            request,
            source,
            file: FileHandle(handle),
            password,
        })
    }

    /// Drops `source` from the merge worker's memory (B5-03, ADR 0032). Returns
    /// `MergeSourceRemoved`.
    pub fn merge_remove_source(
        &mut self,
        source: MergeSourceId,
    ) -> Result<WorkerResponse, HostError> {
        self.request(|request| WorkerRequest::MergeRemoveSource { request, source })
    }

    /// Appends one prepared merge source's pages (and prepared text boxes) into the in-progress
    /// merged document (B5-03, ADR 0032). Returns `MergeAppended`.
    pub fn merge_append(
        &mut self,
        source: MergeSourceId,
        first: bool,
        text_boxes: Vec<InsertedTextBox>,
    ) -> Result<WorkerResponse, HostError> {
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::MergeAppend {
            request,
            source,
            first,
            text_boxes,
        })
    }

    /// Rebuilds the merged outline and writes the in-progress merged document to `file`
    /// (write-only handle) (B5-03, ADR 0032). Returns `MergeWritten`.
    pub fn merge_write(
        &mut self,
        titles: Option<Vec<String>>,
        untitled: String,
        identifier: Option<[u8; 16]>,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::MergeWrite {
            request,
            titles,
            untitled,
            identifier,
            file: FileHandle(handle),
        })
    }

    /// Has the worker keep the bytes of the file at `path`, read-only, as the ones undo opens
    /// `doc` again from (ADR 0013): the file `doc` was just saved to. Returns `Rebased`.
    pub fn rebase(&mut self, doc: DocumentId, path: &Path) -> Result<WorkerResponse, HostError> {
        let file = File::open(path).map_err(HostError::Unreadable)?;
        let size = file.metadata().map_err(HostError::Unreadable)?.len();
        if size > MAX_DOCUMENT_BYTES {
            return Err(HostError::TooLarge);
        }
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_read_only(&file)
            .map_err(HostError::Spawn)?;
        self.request(|request| WorkerRequest::Rebase {
            request,
            doc,
            file: FileHandle(handle),
        })
    }

    /// Has the worker make the picture in `file` (a PNG or JPEG the main process opened) into
    /// what a stamp is made of (B2-08): the worker reads it through a read-only handle, as it
    /// reads a document, and never gets a path. Returns `StampImage`.
    pub fn prepare_stamp_image(&mut self, file: &File) -> Result<WorkerResponse, HostError> {
        let size = file.metadata().map_err(HostError::Unreadable)?.len();
        if size > ipc_contract::limits::MAX_STAMP_SOURCE_BYTES as u64 {
            return Err(HostError::TooLarge);
        }
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_read_only(file)
            .map_err(HostError::Spawn)?;
        self.request(|request| WorkerRequest::PrepareStampImage {
            request,
            file: FileHandle(handle),
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a copy of `doc` without its metadata and
    /// with `id` as its identifier (B2-03); `doc` itself is not changed.
    pub fn privacy_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
        id: [u8; 16],
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::PrivacyCopy {
            request,
            doc,
            file: FileHandle(handle),
            id,
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a sanitized copy of `doc` according to
    /// `options` and with `id` as its identifier; `doc` itself is not changed. Returns `Sanitized`.
    pub fn sanitized_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
        id: [u8; 16],
        options: SanitizeOptions,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::SanitizedCopy {
            request,
            doc,
            file: FileHandle(handle),
            id,
            options,
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a copy of `doc` whose pictures are encoded
    /// again at `quality` and shrunk to `max_side` pixels on their longer side (B3-01); `doc`
    /// itself is not changed. Returns `Compressed`.
    pub fn compressed_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
        quality: ImageQuality,
        max_side: Option<u32>,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::CompressedCopy {
            request,
            doc,
            file: FileHandle(handle),
            quality,
            max_side,
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a copy of `doc` with an invisible OCR text
    /// layer on each recognised scanned page (B4-08, Issue #416, ADR 0028); `doc` itself is not
    /// changed. Returns `Searchable`.
    pub fn searchable_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::SearchableCopy {
            request,
            doc,
            file: FileHandle(handle),
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a copy of `doc` whose pictures carry nothing
    /// but themselves: what a camera or a program wrote into them is taken out (B3-04). `doc`
    /// itself is not changed. Returns `ExifCleaned`.
    pub fn exif_clean_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::ExifCleanCopy {
            request,
            doc,
            file: FileHandle(handle),
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a copy of `doc` encrypted with AES-256
    /// (B2-15): `open_password` opens it (none: anyone can), `owner_password` lifts
    /// `restrictions`. Both go to the worker in this request only and are wiped once it is sent.
    /// `doc` itself is not changed. Returns `Saved`.
    pub fn encrypted_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
        open_password: Option<Password>,
        owner_password: Password,
        restrictions: Restrictions,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::EncryptedCopy {
            request,
            doc,
            file: FileHandle(handle),
            open_password,
            owner_password,
            restrictions,
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a copy of `doc` without encryption or
    /// restrictions (B6-01); `password` authenticates against the open document. `doc` itself is
    /// not changed. Returns `Saved`.
    pub fn decrypted_copy(
        &mut self,
        doc: DocumentId,
        file: &std::fs::File,
        password: Password,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::DecryptedCopy {
            request,
            doc,
            file: FileHandle(handle),
            password,
        })
    }

    /// Writes to `file`, as [`save`](Self::save) does, a copy of `doc` with `watermark` on its
    /// pages (B3-04); `picture` is the stamp picture (a PNG) of a picture watermark. `doc` itself
    /// is not changed. Returns `Saved`.
    pub fn watermark_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
        watermark: Watermark,
        picture: Option<Vec<u8>>,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::WatermarkCopy {
            request,
            doc,
            file: FileHandle(handle),
            watermark: watermark.into(),
            picture,
        })
    }

    /// Writes a copy of `doc` with page marks (page numbers, Bates numbers, headers and footers)
    /// to `file` (B3-16). `doc` itself is not changed. Returns `Saved`.
    pub fn page_marks_copy(
        &mut self,
        doc: DocumentId,
        file: &File,
        marks: ipc_contract::worker::WorkerPageMarks,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::PageMarksCopy {
            request,
            doc,
            file: FileHandle(handle),
            marks,
        })
    }

    /// Decodes one scanned image in a dedicated scan worker into a clean single-page PDF and PNG
    /// thumbnail (B7-07, #689, ADR 0031). Returns `ScanPageAdded`.
    pub fn scan_add_page(
        &mut self,
        bytes: Vec<u8>,
        dpi: Option<(u32, u32)>,
    ) -> Result<WorkerResponse, HostError> {
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::ScanAddPage {
            request,
            bytes,
            dpi,
        })
    }

    /// Appends one clean single-page scanned PDF with `rotation` into the scan worker's output
    /// document (B7-07, #689, ADR 0031). Returns `ScanPageAppended`.
    pub fn scan_append_page(
        &mut self,
        first: bool,
        pdf_bytes: Vec<u8>,
        rotation: ipc_contract::types::Rotation,
    ) -> Result<WorkerResponse, HostError> {
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::ScanAppendPage {
            request,
            first,
            pdf_bytes,
            rotation,
        })
    }

    /// Writes the assembled scanned PDF to `file` (write-only handle) (B7-07, #689, ADR 0031).
    /// Returns `ScanPdfWritten`.
    pub fn scan_write_pdf(&mut self, file: &File) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let handle = self
            .connection
            .as_ref()
            .expect("running")
            .process
            .duplicate_write_only(file)
            .map_err(HostError::Spawn)?;
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::ScanWritePdf {
            request,
            file: FileHandle(handle),
        })
    }

    /// Assembles the scanned PDF into in-memory bytes (<= `MAX_SOURCE_BYTES`) ready for
    /// insertion into an open document (B7-07, #689, ADR 0031). Returns `ScanSourceBuilt`.
    pub fn scan_build_source(&mut self) -> Result<WorkerResponse, HostError> {
        self.request_within(SAVE_TIMEOUT, |request| WorkerRequest::ScanBuildSource {
            request,
        })
    }

    /// Sends a request built by `make` (which receives a fresh request id) and returns the
    /// validated response. Worker-reported errors come back as [`HostError::Worker`].
    pub fn request(
        &mut self,
        make: impl FnOnce(RequestId) -> WorkerRequest,
    ) -> Result<WorkerResponse, HostError> {
        let timeout = self.config.request_timeout;
        self.request_within(timeout, make)
    }

    /// As [`request`](Self::request), for what may take as long as saving does: the pages of a
    /// file of up to `MAX_SOURCE_BYTES` taken into a document (B2-06).
    pub fn request_long(
        &mut self,
        make: impl FnOnce(RequestId) -> WorkerRequest,
    ) -> Result<WorkerResponse, HostError> {
        self.request_within(SAVE_TIMEOUT, make)
    }

    /// How many requests have been sent to the worker so far.
    ///
    /// Used in tests to assert the exact number of IPC requests sent across batching operations.
    pub fn requests_sent(&self) -> u32 {
        self.next_request.saturating_sub(1)
    }

    fn request_within(
        &mut self,
        timeout: Duration,
        make: impl FnOnce(RequestId) -> WorkerRequest,
    ) -> Result<WorkerResponse, HostError> {
        self.ensure_running()?;
        let id = RequestId(self.next_request);
        self.next_request = self.next_request.wrapping_add(1).max(1);
        let request = make(id);

        let result = self.exchange(&request, id, timeout);
        if matches!(
            result,
            Err(HostError::Crashed | HostError::Timeout | HostError::ProtocolViolation(_))
        ) {
            // Any of these means the worker can no longer be trusted or used.
            self.connection = None;
        }
        result
    }

    /// Sends a request that has no response (Close, Cancel).
    pub fn notify(&mut self, request: &WorkerRequest) -> Result<(), HostError> {
        let Some(connection) = self.connection.as_mut() else {
            return Ok(());
        };
        if frame::send_wiped(&mut connection.stdin, request).is_err() {
            self.connection = None;
            return Err(HostError::Crashed);
        }
        Ok(())
    }

    fn exchange(
        &mut self,
        request: &WorkerRequest,
        id: RequestId,
        timeout: Duration,
    ) -> Result<WorkerResponse, HostError> {
        let deadline = Instant::now() + timeout;
        let connection = self.connection.as_mut().expect("running");
        // Wiped after writing: an Open request may carry a password (MVP-16).
        frame::send_wiped(&mut connection.stdin, request).map_err(|error| match error {
            FrameError::TooLarge { .. } => HostError::RequestTooLarge,
            _ => HostError::Crashed,
        })?;

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(HostError::Timeout);
        }
        let response = receive(&connection.responses, remaining)?;
        if matches!(response, WorkerResponse::Hello { .. }) {
            return Err(HostError::ProtocolViolation("unexpected Hello".into()));
        }
        match response_request(&response) {
            Some(req) if req == id => {}
            Some(req) => {
                return Err(HostError::ProtocolViolation(format!(
                    "response request id {req:?} does not match expected {id:?}"
                )));
            }
            None => {
                return Err(HostError::ProtocolViolation(
                    "unexpected response without matching request id".into(),
                ));
            }
        }
        if let WorkerResponse::Error { error, .. } = response {
            return Err(HostError::Worker(error));
        }
        if !is_expected_response(request, &response) {
            return Err(HostError::ProtocolViolation(format!(
                "unexpected response {response:?} to request {request:?}"
            )));
        }
        Ok(response)
    }

    fn ensure_running(&mut self) -> Result<(), HostError> {
        if self.connection.is_none() {
            self.connection = Some(self.start()?);
        }
        Ok(())
    }

    fn start(&self) -> Result<Connection, HostError> {
        let no_args: [&OsStr; 0] = [];
        let mut process = Sandboxed::spawn(&self.program, &no_args, &self.config.sandbox)
            .map_err(HostError::Spawn)?;
        let stdin = process.stdin.take().expect("stdin pipe");
        let mut stdout = process.stdout.take().expect("stdout pipe");
        let mut stderr = process.stderr.take().expect("stderr pipe");

        let (sender, responses) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let message = frame::receive::<_, WorkerResponse>(&mut stdout);
                let stop = !matches!(message, Ok(Some(_)));
                let forwarded = match message {
                    Ok(Some(response)) => Ok(response),
                    Ok(None) => break,
                    Err(error) => Err(error),
                };
                if sender.send(forwarded).is_err() || stop {
                    break;
                }
            }
        });
        // The worker's stderr is diagnostics only; keep draining it so it can never block.
        thread::spawn(move || {
            let mut sink = [0u8; 4096];
            while matches!(stderr.read(&mut sink), Ok(n) if n > 0) {}
        });

        let connection = Connection {
            process,
            stdin,
            responses,
        };
        let hello = receive(&connection.responses, self.config.handshake_timeout)?;
        frame::check_hello(&hello)
            .map_err(|error| HostError::ProtocolViolation(error.to_string()))?;
        Ok(connection)
    }
}

/// Waits for the next frame and validates it.
fn receive(
    responses: &Receiver<Result<WorkerResponse, FrameError>>,
    timeout: Duration,
) -> Result<WorkerResponse, HostError> {
    let response = match responses.recv_timeout(timeout) {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => return Err(HostError::ProtocolViolation(error.to_string())),
        Err(RecvTimeoutError::Timeout) => return Err(HostError::Timeout),
        Err(RecvTimeoutError::Disconnected) => return Err(HostError::Crashed),
    };
    response
        .validate()
        .map_err(|error| HostError::ProtocolViolation(error.to_string()))?;
    Ok(response)
}

fn response_request(response: &WorkerResponse) -> Option<RequestId> {
    match response {
        WorkerResponse::Hello { .. } => None,
        WorkerResponse::Opened { request, .. }
        | WorkerResponse::Rendered { request, .. }
        | WorkerResponse::Outline { request, .. }
        | WorkerResponse::PageLinks { request, .. }
        | WorkerResponse::PageAnnotations { request, .. }
        | WorkerResponse::AnnotationSummary { request, .. }
        | WorkerResponse::PageFields { request, .. }
        | WorkerResponse::PageFieldProperties { request, .. }
        | WorkerResponse::FieldDetection { request, .. }
        | WorkerResponse::Signatures { request, .. }
        | WorkerResponse::EmptySignatureFields { request, .. }
        | WorkerResponse::RedactionSummary { request, .. }
        | WorkerResponse::AccessibilityReport { request, .. }
        | WorkerResponse::PersonalDataMatches { request, .. }
        | WorkerResponse::PageText { request, .. }
        | WorkerResponse::Png { request, .. }
        | WorkerResponse::StampImage { request, .. }
        | WorkerResponse::TextBoxPrepared { request, .. }
        | WorkerResponse::TextBoxesPrepared { request, .. }
        | WorkerResponse::FontInspected { request, .. }
        | WorkerResponse::TextBox { request, .. }
        | WorkerResponse::Jpeg { request, .. }
        | WorkerResponse::PageSearched { request, .. }
        | WorkerResponse::Edited { request, .. }
        | WorkerResponse::Rebased { request }
        | WorkerResponse::OcrLoaded { request }
        | WorkerResponse::OcrChecked { request, .. }
        | WorkerResponse::OcrPolled { request, .. }
        | WorkerResponse::OcrStopped { request }
        | WorkerResponse::Source { request, .. }
        | WorkerResponse::Saved { request, .. }
        | WorkerResponse::Sanitized { request, .. }
        | WorkerResponse::Compressed { request, .. }
        | WorkerResponse::Searchable { request, .. }
        | WorkerResponse::SignaturePrepared { request, .. }
        | WorkerResponse::ExifCleaned { request, .. }
        | WorkerResponse::Created { request, .. }
        | WorkerResponse::Attachments { request, .. }
        | WorkerResponse::AttachmentWritten { request, .. }
        | WorkerResponse::DocumentProperties { request, .. }
        | WorkerResponse::DocumentFonts { request, .. }
        | WorkerResponse::RecognisedWords { request, .. }
        | WorkerResponse::EditableLines { request, .. }
        | WorkerResponse::EditableLineChecked { request, .. }
        | WorkerResponse::OcrPageText { request, .. }
        | WorkerResponse::AnnotationExport { request, .. }
        | WorkerResponse::FormDataExport { request, .. }
        | WorkerResponse::MergeSourceAdded { request, .. }
        | WorkerResponse::MergeSourceRemoved { request, .. }
        | WorkerResponse::MergeAppended { request, .. }
        | WorkerResponse::MergeWritten { request, .. }
        | WorkerResponse::Layers { request, .. }
        | WorkerResponse::ScanPageAdded { request, .. }
        | WorkerResponse::ScanPageAppended { request, .. }
        | WorkerResponse::ScanPdfWritten { request, .. }
        | WorkerResponse::ScanSourceBuilt { request, .. }
        | WorkerResponse::XfdfParsed { request, .. }
        | WorkerResponse::FormDataParsed { request, .. }
        | WorkerResponse::PageBlocks { request, .. } => Some(*request),
        WorkerResponse::Error { request, .. } => *request,
    }
}

/// Whether `response` is an expected response type for `request`.
///
/// Exhaustively matches [`WorkerRequest`] without wildcards so new requests require an explicit
/// mapping. Worker-reported [`WorkerResponse::Error`] is always permitted.
pub fn is_expected_response(request: &WorkerRequest, response: &WorkerResponse) -> bool {
    if matches!(response, WorkerResponse::Error { .. }) {
        return true;
    }
    match request {
        WorkerRequest::Open { .. } => matches!(response, WorkerResponse::Opened { .. }),
        WorkerRequest::Render { .. } | WorkerRequest::RenderRegion { .. } => {
            matches!(response, WorkerResponse::Rendered { .. })
        }
        WorkerRequest::GetOutline { .. } => matches!(response, WorkerResponse::Outline { .. }),
        WorkerRequest::GetPageLinks { .. } => {
            matches!(response, WorkerResponse::PageLinks { .. })
        }
        WorkerRequest::GetPageAnnotations { .. } => {
            matches!(response, WorkerResponse::PageAnnotations { .. })
        }
        WorkerRequest::GetPageFields { .. } => {
            matches!(response, WorkerResponse::PageFields { .. })
        }
        WorkerRequest::GetPageFieldProperties { .. } => {
            matches!(response, WorkerResponse::PageFieldProperties { .. })
        }
        WorkerRequest::DetectFormFields { .. } => {
            matches!(response, WorkerResponse::FieldDetection { .. })
        }
        WorkerRequest::VerifySignatures { .. } => {
            matches!(response, WorkerResponse::Signatures { .. })
        }
        WorkerRequest::ListEmptySignatureFields { .. } => {
            matches!(response, WorkerResponse::EmptySignatureFields { .. })
        }
        WorkerRequest::SummariseRedactions { .. } => {
            matches!(response, WorkerResponse::RedactionSummary { .. })
        }
        WorkerRequest::CheckAccessibility { .. } => {
            matches!(response, WorkerResponse::AccessibilityReport { .. })
        }
        WorkerRequest::FindPersonalData { .. } => {
            matches!(response, WorkerResponse::PersonalDataMatches { .. })
        }
        WorkerRequest::RenderPng { .. } => matches!(response, WorkerResponse::Png { .. }),
        WorkerRequest::RenderJpeg { .. } => matches!(response, WorkerResponse::Jpeg { .. }),
        WorkerRequest::GetPageText { .. } => matches!(response, WorkerResponse::PageText { .. }),
        WorkerRequest::SearchPage { .. } => {
            matches!(response, WorkerResponse::PageSearched { .. })
        }
        WorkerRequest::Edit { .. }
        | WorkerRequest::Revert { .. }
        | WorkerRequest::Reopen { .. } => {
            matches!(response, WorkerResponse::Edited { .. })
        }
        WorkerRequest::Save { .. }
        | WorkerRequest::PrivacyCopy { .. }
        | WorkerRequest::EncryptedCopy { .. }
        | WorkerRequest::DecryptedCopy { .. }
        | WorkerRequest::WatermarkCopy { .. }
        | WorkerRequest::PageMarksCopy { .. }
        | WorkerRequest::WriteIdentifier { .. }
        | WorkerRequest::SavePages { .. }
        | WorkerRequest::ExportDocx { .. } => matches!(response, WorkerResponse::Saved { .. }),
        WorkerRequest::CompressedCopy { .. } => {
            matches!(response, WorkerResponse::Compressed { .. })
        }
        WorkerRequest::SearchableCopy { .. } => {
            matches!(response, WorkerResponse::Searchable { .. })
        }
        WorkerRequest::ExifCleanCopy { .. } => {
            matches!(response, WorkerResponse::ExifCleaned { .. })
        }
        WorkerRequest::SanitizedCopy { .. } => {
            matches!(response, WorkerResponse::Sanitized { .. })
        }
        WorkerRequest::PrepareSignature { .. } => {
            matches!(response, WorkerResponse::SignaturePrepared { .. })
        }
        WorkerRequest::Rebase { .. } => matches!(response, WorkerResponse::Rebased { .. }),
        WorkerRequest::PrepareStampImage { .. } => {
            matches!(response, WorkerResponse::StampImage { .. })
        }
        WorkerRequest::PrepareTextBox { .. } => {
            matches!(response, WorkerResponse::TextBoxPrepared { .. })
        }
        WorkerRequest::PrepareTextBoxes { .. } => {
            matches!(response, WorkerResponse::TextBoxesPrepared { .. })
        }
        WorkerRequest::GetTextBox { .. } => matches!(response, WorkerResponse::TextBox { .. }),
        WorkerRequest::CreatePdf { .. } => matches!(response, WorkerResponse::Created { .. }),
        WorkerRequest::OcrLoad { .. } => matches!(response, WorkerResponse::OcrLoaded { .. }),
        WorkerRequest::OcrPage { .. } => matches!(response, WorkerResponse::OcrChecked { .. }),
        WorkerRequest::OcrPoll { .. } => matches!(response, WorkerResponse::OcrPolled { .. }),
        WorkerRequest::OcrStop { .. } => matches!(response, WorkerResponse::OcrStopped { .. }),
        WorkerRequest::PrepareSource { .. } => matches!(response, WorkerResponse::Source { .. }),
        WorkerRequest::InspectFont { .. } => {
            matches!(response, WorkerResponse::FontInspected { .. })
        }
        WorkerRequest::GetAttachments { .. } => {
            matches!(response, WorkerResponse::Attachments { .. })
        }
        WorkerRequest::WriteAttachment { .. } => {
            matches!(response, WorkerResponse::AttachmentWritten { .. })
        }
        WorkerRequest::AnnotationSummary { .. } => {
            matches!(response, WorkerResponse::AnnotationSummary { .. })
        }
        WorkerRequest::AnnotationExport { .. } => {
            matches!(response, WorkerResponse::AnnotationExport { .. })
        }
        WorkerRequest::FormDataExport { .. } => {
            matches!(response, WorkerResponse::FormDataExport { .. })
        }
        WorkerRequest::GetDocumentProperties { .. } => {
            matches!(response, WorkerResponse::DocumentProperties { .. })
        }
        WorkerRequest::GetDocumentFonts { .. } => {
            matches!(response, WorkerResponse::DocumentFonts { .. })
        }
        WorkerRequest::GetRecognisedWords { .. } => {
            matches!(response, WorkerResponse::RecognisedWords { .. })
        }
        WorkerRequest::GetEditableLines { .. } => {
            matches!(response, WorkerResponse::EditableLines { .. })
        }
        WorkerRequest::CheckEditableLine { .. } => {
            matches!(response, WorkerResponse::EditableLineChecked { .. })
        }
        WorkerRequest::GetOcrPageText { .. } => {
            matches!(response, WorkerResponse::OcrPageText { .. })
        }
        WorkerRequest::MergeAddSource { .. } => {
            matches!(response, WorkerResponse::MergeSourceAdded { .. })
        }
        WorkerRequest::MergeRemoveSource { .. } => {
            matches!(response, WorkerResponse::MergeSourceRemoved { .. })
        }
        WorkerRequest::MergeAppend { .. } => {
            matches!(response, WorkerResponse::MergeAppended { .. })
        }
        WorkerRequest::MergeWrite { .. } => {
            matches!(response, WorkerResponse::MergeWritten { .. })
        }
        WorkerRequest::GetLayers { .. } | WorkerRequest::ToggleLayer { .. } => {
            matches!(response, WorkerResponse::Layers { .. })
        }
        WorkerRequest::ScanAddPage { .. } => {
            matches!(response, WorkerResponse::ScanPageAdded { .. })
        }
        WorkerRequest::ScanAppendPage { .. } => {
            matches!(response, WorkerResponse::ScanPageAppended { .. })
        }
        WorkerRequest::ScanWritePdf { .. } => {
            matches!(response, WorkerResponse::ScanPdfWritten { .. })
        }
        WorkerRequest::ScanBuildSource { .. } => {
            matches!(response, WorkerResponse::ScanSourceBuilt { .. })
        }
        WorkerRequest::ParseXfdf { .. } => {
            matches!(response, WorkerResponse::XfdfParsed { .. })
        }
        WorkerRequest::ParseFormData { .. } => {
            matches!(response, WorkerResponse::FormDataParsed { .. })
        }
        WorkerRequest::GetPageBlocks { .. } => {
            matches!(response, WorkerResponse::PageBlocks { .. })
        }
        WorkerRequest::Cancel { .. } | WorkerRequest::Close { .. } | WorkerRequest::Shutdown => {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipc_contract::worker::WorkerErrorCode;

    #[test]
    fn response_type_validation_allows_expected_and_errors() {
        let req_id = RequestId(1);
        let error_resp = WorkerResponse::Error {
            request: Some(req_id),
            error: WorkerError {
                code: WorkerErrorCode::Internal,
                detail: "failed".into(),
                password_key: None,
            },
        };
        let inspect_req = WorkerRequest::InspectFont {
            request: req_id,
            bytes: vec![],
        };
        let font_resp = WorkerResponse::FontInspected {
            request: req_id,
            faces: vec![],
        };
        let saved_resp = WorkerResponse::Saved {
            request: req_id,
            bytes: 10,
            incremental: false,
            redaction: None,
        };

        // Matching response
        assert!(is_expected_response(&inspect_req, &font_resp));
        // Error response is always allowed
        assert!(is_expected_response(&inspect_req, &error_resp));
        // Wrong variant is rejected
        assert!(!is_expected_response(&inspect_req, &saved_resp));

        let write_att = WorkerRequest::WriteAttachment {
            request: req_id,
            doc: DocumentId(1),
            attachment: AttachmentId(1),
            file: FileHandle(0),
        };
        let att_written = WorkerResponse::AttachmentWritten {
            request: req_id,
            bytes: 100,
        };
        assert!(is_expected_response(&write_att, &att_written));
        assert!(is_expected_response(&write_att, &error_resp));
        assert!(!is_expected_response(&write_att, &saved_resp));
    }
}
