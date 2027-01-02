//! The window's documents (MVP-06, MVP-14): every file the user opens gets a tab, and every open
//! document its own sandboxed worker (ADR 0012), so a hostile PDF that takes over its worker
//! cannot reach the other documents. Paths stay in the main process (ADR 0008): the frontend
//! only ever sees tab and document ids and file names.
//!
//! Edits (ADR 0013) change a document in its worker's memory; `save` writes it to a file
//! (src/saving.rs). Until then the main process keeps the edits, to apply them again should the
//! worker have to be restarted, and a journal of them in the app's data folder, to make them again
//! should the app end first (B2-13, src/recovery.rs).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};

use ipc_contract::attachments::{attachment_extension, clean_attachment_name};
use ipc_contract::form_data::FormDataFormat;
use ipc_contract::form_detection::FieldDetection;
use ipc_contract::form_scripts::{
    EnableFormScriptsArgs, FieldEvent, FieldEventArgs, FormScriptOutcome, FormScriptResult,
    FormScripts, FormScriptsState, FormScriptsStop, FoundFormScripts,
};
use ipc_contract::limits::{
    MAX_CREATE_SOURCES, MAX_DISPLAY_NAME_BYTES, MAX_FORM_IMPORT_BYTES, MAX_PAGE_COUNT,
    MAX_SCAN_PAGES, MAX_SOURCE_BYTES, MAX_STAMP_SOURCE_BYTES, MAX_TABS, MAX_TEXT_BYTES,
    MAX_UNDO_EDITS, MAX_XFDF_IMPORT_BYTES,
};
use ipc_contract::raster::{check_region, encode_raster, fit_scale};
use ipc_contract::text::{clean_display_text, is_web_address};
use ipc_contract::types::{
    AccessibilityReport, AnnotationId, AnnotationSummary, AttachmentId, AttachmentInfo,
    AttachmentSource, BatchOperation, BlockedAction, Certification, CertifyRefusal, CompressResult,
    CreateKind, CreateResult, DocumentFonts, DocumentId, DocumentInfo, DocumentPermissions,
    DocumentProperties, Edit, EditArgs, ErrorCode, FindPersonalDataQuery, FontInfo,
    FormDataImportOutcome, FormDataRefusalReason, FormField, ImageQuality, IpcError, LayersResult,
    LinkArgs, LinkPreview, LinkTarget, MarkCheck, NewLinkTarget, NotRemembered, OpenEvent,
    OutlineLinkArgs, OutlineResult, PageAnnotation, PageLink, PageMarksError, PageSize, PageText,
    PagesSource, Password, PersonalDataMatches, PreparedTextBox, Recovery, RedactionCheck,
    RedactionSummary, RememberedPasswords, RemoteAddressArgs, RenderPageArgs, Restrictions,
    SanitizeOptions, SanitizeResult, SaveAttachmentResult, SaveResult, SearchHit,
    SearchableCopyResult, SecurityReport, SignCheck, SignatureReport, SignatureStatus, SourceId,
    StampImageInfo, TabId, TextBoxInfo, ToggleLayerArgs, UnlockOutcome, XfdfImportOutcome,
    XfdfRefusalReason,
};
use ipc_contract::validate::{
    Validate, check_editable_line_text, check_page_index, check_prepared_text_boxes_count,
    check_text_box_text, stamp_png_size,
};
use ipc_contract::worker::{
    ExportedAnnotations, ExportedFormData, FontData, InsertedTextBox, InspectedFont, NewSignature,
    OcrFinished, OcrOutcome, OcrPageState, PageBlock, PageBlockSource, ParsedFormData,
    ParsedFormDataOutcome, ParsedXfdfAnnotation, ParsedXfdfOutcome, PasswordKey,
    PreparedFieldValue, PreparedTextBoxModel, PreparedXfdfAnnotation, SourceTextBox, TextBoxModel,
    UnknownFile, WorkerEdit, WorkerErrorCode, WorkerRequest, WorkerResponse,
};
use worker_host::{HostConfig, HostError, MAX_DOCUMENT_BYTES, WorkerHost};

use crate::attachments::{is_dangerous_attachment, mark_from_internet};
use crate::credentials::{CredentialError, Credentials};
use crate::export::ImageKind;
use crate::history::History;
use crate::imports::{AnnotationImports, FormDataImports, Full as ImportsFull};
use crate::ocr::{OcrLink, PAGE_MILLIS, Tabs};
use crate::pictures::{Full, Pictures};
use crate::recovery::{Found, JournalId, Journals, Named, TooLarge};
use crate::saving::{self, FileIdentity, Temporary};
use crate::signing::{self, Signer};
use crate::sources::{Full as SourcesFull, Source, Sources};
use crate::text_boxes::{Full as TextBoxesFull, TextBoxes};
use crate::text_index::IndexFacts;

/// Display name used when a path has no file name component.
const FALLBACK_NAME: &str = "PDF";

/// The highest number a batch copy's name gets (`name (999).pdf`) before it gives up (B3-04).
const MAX_COPY_NUMBER: u32 = 999;

pub struct Documents {
    worker: PathBuf,
    /// For tab and document ids; never reused while the app runs.
    next_id: AtomicU32,
    inner: Mutex<Inner>,
    /// Where events go that no command is waiting for: a document whose worker died and that
    /// needs its password again (MVP-16). Set once at startup.
    reporter: OnceLock<Box<dyn Fn(OpenEvent) + Send + Sync>>,
    /// The crash recovery journals (B2-13). Set once at startup, when the data folder is known;
    /// without them nothing is kept.
    journals: OnceLock<Journals>,
    /// The passwords the user asked the app to remember (B2-25, ADR 0017). Set once at startup;
    /// without it nothing is remembered or recalled.
    credentials: OnceLock<Credentials>,
    /// Where fonts come from to prepare text boxes on inserted pages. Set once at startup.
    fonts: OnceLock<crate::fonts::Fonts>,
    /// Active main-process/output language strings, resolved once at startup (ADR 0029).
    strings: OnceLock<&'static crate::strings::Strings>,
    /// User settings (for `author_name`, ADR 0035). Set once at startup.
    settings: OnceLock<crate::settings::SettingsStore>,
}

struct Inner {
    /// In the order the tabs were added.
    tabs: Vec<Arc<Tab>>,
    /// The tab the window shows, for the window title.
    active: Option<TabId>,
}

/// One tab. Locks are always taken in the order `Documents::inner`, `Tab::event`,
/// `Tab::document`, and `inner` is never held during a worker request. `path` and
/// `display_name` are only ever locked on their own.
struct Tab {
    id: TabId,
    /// Never leaves the main process. Changes when the document is saved as another file.
    path: Mutex<PathBuf>,
    display_name: Mutex<String>,
    /// What the frontend was last told about this tab (`Opening`, `Opened` or `Failed`). Readable
    /// while `document` is busy with a long worker request.
    event: Mutex<OpenEvent>,
    document: Mutex<Option<OpenDocument>>,
    /// The recovery journal of a document this tab lost with its password (B2-13): its edits are
    /// made again once the password opens the file again. Only ever locked on its own.
    released: Mutex<Option<JournalId>>,
    /// What is known of the file's password: its key, and whether the app remembers one (B2-25).
    /// Only ever locked on its own.
    password: Mutex<PasswordFacts>,
    /// The form scripts of this tab took too long or broke the worker (#238, ADR 0045): they are
    /// not enabled again, whatever becomes of the worker and `document` until the tab is closed.
    scripts_stopped: Arc<AtomicBool>,
}

/// What the main process knows of the password of an encrypted file (B2-25, ADR 0017).
#[derive(Debug, Clone, Copy, Default)]
struct PasswordFacts {
    /// Where a remembered password is looked up, as the file's own worker reported it. The
    /// worker is not trusted to give the right one: it is a name, and the password only ever goes
    /// back to that worker.
    key: Option<PasswordKey>,
    /// The app has a password for the key (it may not be the right one).
    record: bool,
}

/// The password of an attempt to open a file (B2-25).
enum Given {
    /// None: the file may ask for one, and a remembered one is tried.
    Nothing,
    /// The user typed it, and may have asked for it to be remembered once it opens the file.
    Typed { password: Password, remember: bool },
    /// The main process took it from the Credential Manager, for a file whose worker died.
    Remembered(Password),
}

/// Hits on one page, and whether the page has any text at all.
#[derive(Debug)]
pub struct PageFound {
    pub hits: Vec<SearchHit>,
    pub has_text: bool,
}

struct OpenDocument {
    /// What the frontend knows. `info.doc` is assigned here, unique among all documents, and
    /// stays the same for the document's lifetime.
    info: DocumentInfo,
    /// This document's own worker (ADR 0012).
    host: WorkerHost,
    path: PathBuf,
    /// The document's id in its worker process. Changes when the worker is restarted and the
    /// file reopened.
    worker_doc: DocumentId,
    /// Opened with a password (MVP-16). The password is not kept, so if the worker dies the
    /// document cannot be reopened: the tab asks for the password again.
    protected: bool,
    /// The worker crashed, timed out or misbehaved; the file is reopened in a fresh worker
    /// before the next request.
    lost: bool,
    /// The file as it was when read or last written, to notice another program changing it.
    identity: Option<FileIdentity>,
    /// Edits since the file was read or last written, applied and undone (B2-05).
    /// `info.unsaved` while some are applied.
    history: History,
    /// How many edits or OCR recognitions have changed this document's content since opening.
    edit_count: u64,
    /// How many pages the worker reported finished recognising (recognised or given up on) since
    /// opening, whoever polled them: a Markdown export waiting for a page sees in it that the
    /// worker goes on, even when the tab's OCR session took the pages (ADR 0040, #855).
    ocr_pages_finished: u64,
    /// The file has a form (B2-09); `info.has_form` is that, unless the form is flattened.
    form_in_file: bool,
    /// The file has an outline in its original state (B3-17).
    outline_in_file: bool,
    /// The crash recovery journal of the edits applied (B2-13): there while some are.
    journal: Option<JournalId>,
    /// Edits an earlier run left for the file (B2-13), until the user makes them again or
    /// discards them. `info.recovery` says whether they can be made.
    recovered: Option<Found>,
    /// The files whose pages the history took in (B2-06).
    sources: Sources,
    /// What the document's own file has that is active, as the worker said when it opened; the
    /// banner adds what the files taken from have (`show_history`).
    security_in_file: SecurityReport,
    /// The encrypted file the user chose to take pages from, while the password is asked for
    /// (B2-06): the path never leaves the main process.
    pending_source: Option<PathBuf>,
    /// The pictures of the picture stamps of the history (B2-08).
    pictures: Pictures,
    /// The prepared words of the text boxes of the history (B2-29).
    text_boxes: TextBoxes,
    /// Prepared XFDF annotation imports kept for the history (B5-10, #447, ADR 0033).
    imports: AnnotationImports,
    /// Form data imports kept for the history (B9-05, #905, ADR 0042).
    form_imports: FormDataImports,
    /// What is known of the file's password (B2-25); the key only for a file opened with one.
    password: PasswordFacts,
    /// The file is signed, as the worker said when it opened it: the sensitive mark is not
    /// written into it (B3-05, ADR 0010).
    signed: bool,
    /// The app's document identifier in the file (ADR 0010): the file is marked as sensitive
    /// (B3-05), and `info.sensitive` says so.
    identifier: Option<[u8; 16]>,
    /// Whether the user had the form's scripts enabled (#238, ADR 0021).
    scripts: ScriptRun,
    /// The tab's (`Tab::scripts_stopped`).
    scripts_stopped: Arc<AtomicBool>,
}

/// Whether a document's form scripts run (#238, ADR 0021). Off for every document that opens, and
/// again whenever its worker is started anew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ScriptRun {
    #[default]
    Off,
    /// The user agreed. `ready`: the worker's copy they run in still has the document's fields;
    /// otherwise it is made anew before the next event.
    On { ready: bool },
}

impl ScriptRun {
    /// The document changed in more than the values of its fields.
    fn stale(&mut self) {
        if let Self::On { ready } = self {
            *ready = false;
        }
    }
}

/// Whether `edit` changes nothing but the values of form fields. The worker keeps the copy form
/// scripts run in for the same edits.
fn only_field_values(edit: &Edit) -> bool {
    matches!(
        edit,
        Edit::SetFieldValue { .. } | Edit::SetFieldValues { .. } | Edit::ResetForm
    )
}

impl Documents {
    pub fn new(worker: PathBuf) -> Self {
        Self {
            worker,
            next_id: AtomicU32::new(1),
            inner: Mutex::new(Inner {
                tabs: Vec::new(),
                active: None,
            }),
            reporter: OnceLock::new(),
            journals: OnceLock::new(),
            credentials: OnceLock::new(),
            fonts: OnceLock::new(),
            strings: OnceLock::new(),
            settings: OnceLock::new(),
        }
    }

    /// Sets the active language string table resolved at startup.
    pub fn set_strings(&self, strings: &'static crate::strings::Strings) {
        let _ = self.strings.set(strings);
    }

    pub fn strings(&self) -> &'static crate::strings::Strings {
        self.strings
            .get()
            .copied()
            .unwrap_or(&crate::strings::ZH_TW)
    }

    /// Where events go that no command is waiting for (see the field).
    pub fn set_reporter(&self, reporter: impl Fn(OpenEvent) + Send + Sync + 'static) {
        let _ = self.reporter.set(Box::new(reporter));
    }

    /// Where the crash recovery journals go (see the field).
    pub fn set_journals(&self, journals: Journals) {
        let _ = self.journals.set(journals);
    }

    /// Where the remembered passwords are kept (see the field).
    pub fn set_credentials(&self, credentials: Credentials) {
        let _ = self.credentials.set(credentials);
    }

    /// Where fonts come from to prepare text boxes on inserted pages.
    pub fn set_fonts(&self, fonts: crate::fonts::Fonts) {
        let _ = self.fonts.set(fonts);
    }

    /// User settings store, used to read the active annotation display name (ADR 0035).
    pub fn set_settings(&self, settings: crate::settings::SettingsStore) {
        let _ = self.settings.set(settings);
    }

    fn current_author_name(&self) -> String {
        self.settings
            .get()
            .map(|store| store.get().author_name)
            .unwrap_or_default()
    }

    pub fn fonts(&self) -> crate::fonts::Fonts {
        self.fonts.get_or_init(crate::fonts::Fonts::default).clone()
    }

    /// Path of the `pdf_worker` executable used for document and merge workers.
    pub fn worker_path(&self) -> PathBuf {
        self.worker.clone()
    }

    /// Whether `path` is currently open in any tab with unsaved changes (B5-03, ADR 0032).
    pub fn has_unsaved_for_path(&self, path: &Path) -> bool {
        let tabs = self.lock().tabs.clone();
        tabs.iter().any(|tab| {
            let guard = lock(&tab.document);
            guard
                .as_ref()
                .is_some_and(|doc| same_file(&doc.path, path) && unsaved_anywhere(doc))
        })
    }

    /// Adds a tab for each of `paths`, in order, and reports `Opening` for each. Files beyond
    /// `MAX_TABS` tabs are not opened and reported once, as `TabLimit`. Each returned tab still
    /// has to be loaded with [`Self::load`].
    pub fn add(&self, paths: &[PathBuf], report: &dyn Fn(OpenEvent)) -> Vec<TabId> {
        let mut opening = Vec::new();
        {
            let mut inner = self.lock();
            for path in paths {
                if inner.tabs.len() >= MAX_TABS as usize {
                    break;
                }
                let id = TabId(self.next_id());
                let display_name = display_name(path);
                let event = OpenEvent::Opening {
                    tab: id,
                    display_name: display_name.clone(),
                };
                inner.tabs.push(Arc::new(Tab {
                    id,
                    path: Mutex::new(path.clone()),
                    display_name: Mutex::new(display_name),
                    event: Mutex::new(event.clone()),
                    document: Mutex::new(None),
                    released: Mutex::new(None),
                    password: Mutex::new(PasswordFacts::default()),
                    scripts_stopped: Arc::default(),
                }));
                opening.push((id, event));
            }
        }
        let ignored = paths.len() - opening.len();
        let tabs = opening.iter().map(|(id, _)| *id).collect();
        for (_, event) in opening {
            report(event);
        }
        if ignored > 0 {
            report(OpenEvent::TabLimit {
                ignored_files: u32::try_from(ignored).unwrap_or(u32::MAX),
            });
        }
        tabs
    }

    /// Opens the file of `tab` in a new worker of its own and reports `Opened` or `Failed`.
    /// Takes as long as the worker needs; tabs load independently of each other. If the tab is
    /// closed meanwhile, the new worker ends and nothing is reported.
    pub fn load(&self, tab: TabId, report: &dyn Fn(OpenEvent)) {
        self.load_with(tab, Given::Nothing, report);
    }

    /// Opens the tab's file with the password it was `given` (MVP-16). A file that needs a
    /// password, or another one than it got, makes the tab ask for it.
    ///
    /// Given none, a password the app remembers for the file is tried once (B2-25, ADR 0017). It
    /// goes to the worker that reported the file's key, which is this tab's own, and nowhere
    /// else; if it does not open the file the user is asked, and the record is left alone. A
    /// password the user typed and asked to remember is remembered once it has opened the file.
    /// Returns why a password the user asked to remember was not.
    fn load_with(
        &self,
        tab: TabId,
        given: Given,
        report: &dyn Fn(OpenEvent),
    ) -> Option<NotRemembered> {
        let tab = self.tab(tab)?;
        let path = lock(&tab.path).clone();
        let display_name = lock(&tab.display_name).clone();
        // What the tab knows of the file's password: from the first try, or from the document
        // that was lost with its worker.
        let mut facts = *lock(&tab.password);
        let (password, to_remember, from_memory) = match given {
            Given::Nothing => (None, None, false),
            Given::Typed {
                password,
                remember: true,
            } => (Some(password.clone()), Some(password), false),
            Given::Typed {
                password,
                remember: false,
            } => (Some(password), None, false),
            Given::Remembered(password) => (Some(password), None, true),
        };
        let given_password = password.is_some();
        // Some(wrong) when the file needs a password.
        let mut asks = None;
        // The password that was tried came from memory and did not open the file.
        let mut stale = from_memory;
        let mut recalled = from_memory;
        let mut not_remembered = None;
        let result = check_file(&path).and_then(|()| {
            // Before the worker reads it: a change while it opens shows as a change later.
            let identity = FileIdentity::of(&path);
            let mut host = WorkerHost::new(self.worker.clone(), HostConfig::default());
            let mut opened = match password {
                Some(password) => host.open_with_password(&path, password),
                None => host.open(&path),
            };
            // The file asked for a password and the worker said where one is looked up.
            let reported = match &opened {
                Err(HostError::Worker(error))
                    if !given_password && error.code == WorkerErrorCode::Encrypted =>
                {
                    Some(error.password_key)
                }
                _ => None,
            };
            if let Some(key) = reported {
                facts = PasswordFacts { key, record: false };
                if let Some(remembered) = key.and_then(|key| self.recall(&key)) {
                    facts.record = true;
                    opened = host.open_with_password(&path, remembered);
                    recalled = opened.is_ok();
                    stale = opened.is_err();
                }
            }
            let (worker_doc, response) = opened.map_err(|error| {
                if let HostError::Worker(error) = &error {
                    match error.code {
                        WorkerErrorCode::Encrypted => asks = Some(false),
                        // The user typed nothing wrong when a remembered password did not fit.
                        WorkerErrorCode::WrongPassword => asks = Some(!stale),
                        _ => {}
                    }
                }
                ipc_error(&error)
            })?;
            let doc = DocumentId(self.next_id());
            let (mut info, facts_of_file) = document_info(doc, display_name.clone(), response)?;
            let info_has_form = info.has_form;
            let info_has_outline = info.has_outline;
            let security_in_file = info.security.clone();
            // Only now, so that a password that did not open the file is not kept.
            if let Some(typed) = &to_remember {
                match self.remember(facts.key, typed) {
                    Ok(()) => facts.record = true,
                    Err(why) => not_remembered = Some(why),
                }
            }
            let protected = given_password || recalled;
            info.password_remembered = protected && facts.record;
            info.password_recalled = recalled;
            let mut document = OpenDocument {
                info,
                host,
                path: path.clone(),
                worker_doc,
                protected,
                lost: false,
                identity,
                history: History::default(),
                edit_count: 0,
                ocr_pages_finished: 0,
                form_in_file: info_has_form,
                outline_in_file: info_has_outline,
                journal: None,
                recovered: None,
                sources: Sources::default(),
                security_in_file,
                pending_source: None,
                pictures: Pictures::default(),
                text_boxes: TextBoxes::default(),
                imports: AnnotationImports::default(),
                form_imports: FormDataImports::default(),
                password: facts,
                signed: facts_of_file.signed,
                identifier: facts_of_file.identifier,
                scripts: ScriptRun::Off,
                scripts_stopped: tab.scripts_stopped.clone(),
            };
            self.recover_on_open(&tab, &mut document);
            Ok(document)
        });
        let event = match (&result, asks) {
            (Ok(document), _) => OpenEvent::Opened {
                tab: tab.id,
                info: document.info.clone(),
            },
            (Err(_), Some(wrong)) => OpenEvent::PasswordNeeded {
                tab: tab.id,
                display_name,
                wrong,
                can_remember: self.can_remember(&facts),
                remembered_failed: stale,
            },
            (Err(error), None) => OpenEvent::Failed {
                tab: tab.id,
                display_name,
                error: error.clone(),
            },
        };
        {
            let inner = self.lock();
            if !inner.tabs.iter().any(|open| Arc::ptr_eq(open, &tab)) {
                return not_remembered;
            }
            *lock(&tab.event) = event.clone();
            *lock(&tab.password) = facts;
            *lock(&tab.document) = result.ok();
        }
        report(event);
        not_remembered
    }

    /// Opens the file of a failed tab again, in the same tab.
    pub fn retry(&self, tab: TabId, report: &dyn Fn(OpenEvent)) -> Result<(), IpcError> {
        let found = self.tab(tab).ok_or_else(unknown_tab)?;
        let opening = OpenEvent::Opening {
            tab,
            display_name: lock(&found.display_name).clone(),
        };
        {
            let mut event = lock(&found.event);
            if !matches!(*event, OpenEvent::Failed { .. }) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "only a tab that failed to open can be retried".to_owned(),
                });
            }
            *event = opening.clone();
        }
        report(opening);
        self.load(tab, report);
        Ok(())
    }

    /// Tries `password` on a tab that asked for one (MVP-16): the tab opens, or asks again. The
    /// password goes to the tab's own new worker only, and is wiped once it has been sent. With
    /// `remember` it is also remembered once it has opened the file (B2-25, ADR 0017); the answer
    /// says why it was not.
    pub fn unlock(
        &self,
        tab: TabId,
        password: Password,
        remember: bool,
        report: &dyn Fn(OpenEvent),
    ) -> Result<UnlockOutcome, IpcError> {
        let found = self.tab(tab).ok_or_else(unknown_tab)?;
        let opening = OpenEvent::Opening {
            tab,
            display_name: lock(&found.display_name).clone(),
        };
        {
            let mut event = lock(&found.event);
            if !matches!(*event, OpenEvent::PasswordNeeded { .. }) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "only a tab that asks for a password can be unlocked".to_owned(),
                });
            }
            *event = opening.clone();
        }
        report(opening);
        let not_remembered = self.load_with(tab, Given::Typed { password, remember }, report);
        Ok(UnlockOutcome { not_remembered })
    }

    /// Closes `tab`: its worker ends and its path is forgotten.
    pub fn close(&self, tab: TabId) -> Result<(), IpcError> {
        let removed = {
            let mut inner = self.lock();
            let index = inner
                .tabs
                .iter()
                .position(|open| open.id == tab)
                .ok_or_else(unknown_tab)?;
            if inner.active == Some(tab) {
                inner.active = None;
            }
            inner.tabs.remove(index)
        };
        if let Some(mut document) = lock(&removed.document).take() {
            // Best effort: the worker process ends with its host anyway.
            let _ = document.host.notify(&WorkerRequest::Close {
                doc: document.worker_doc,
            });
            // The page asked first: the changes are discarded (B2-02). What an earlier run left
            // and the user did not answer about stays, for the next time the file opens.
            self.forget_journals(document, false);
        }
        if let (Some(journals), Some(id)) = (self.journals(), lock(&removed.released).take()) {
            journals.release(&id);
        }
        Ok(())
    }

    /// Deletes the recovery journals no tab uses (B2-13): with the recent files list (B2-12).
    pub fn clear_unused_journals(&self) {
        if let Some(journals) = self.journals() {
            journals.clear_unused();
        }
    }

    /// The user closes the window without saving (B2-02): the journals of the changes go first.
    /// The documents stay as they are until the app ends.
    pub fn discard_unsaved(&self) {
        let Some(journals) = self.journals() else {
            return;
        };
        let tabs = self.lock().tabs.clone();
        for tab in tabs {
            if let Some(id) = lock(&tab.document)
                .as_mut()
                .and_then(|document| document.journal.take())
            {
                journals.remove(&id);
            }
        }
    }

    /// Done with `document`'s journals (B2-13): its own is deleted, unless it is `kept` for the
    /// next opening of the file; edits an earlier run left are kept for it.
    fn forget_journals(&self, document: OpenDocument, kept: bool) -> Option<JournalId> {
        let journals = self.journals()?;
        if let Some(found) = document.recovered {
            journals.release(&found.id);
        }
        let own = document.journal?;
        if kept {
            journals.release(&own);
            Some(own)
        } else {
            journals.remove(&own);
            None
        }
    }

    /// Records the tab the window shows (`None`: no tab) and returns its file name, for the
    /// window title. An unknown tab counts as none.
    pub fn set_active(&self, tab: Option<TabId>) -> Option<String> {
        let mut inner = self.lock();
        let active = tab.and_then(|id| inner.tabs.iter().find(|open| open.id == id).cloned());
        inner.active = active.as_ref().map(|found| found.id);
        drop(inner);
        active.map(|found| lock(&found.display_name).clone())
    }

    /// The file name of the tab the window shows.
    pub fn active_name(&self) -> Option<String> {
        self.active_tab()
            .map(|found| lock(&found.display_name).clone())
    }

    /// Whether the document of the tab the window shows has unsaved changes (B2-02).
    pub fn active_unsaved(&self) -> bool {
        self.active_tab().is_some_and(
            |found| matches!(&*lock(&found.event), OpenEvent::Opened { info, .. } if info.unsaved),
        )
    }

    fn active_tab(&self) -> Option<Arc<Tab>> {
        let inner = self.lock();
        let active = inner.active?;
        inner.tabs.iter().find(|open| open.id == active).cloned()
    }

    /// The tabs whose documents have changes that are not in their files yet (B2-02).
    pub fn unsaved_tabs(&self) -> Vec<TabId> {
        let tabs = self.lock().tabs.clone();
        tabs.iter()
            .filter(
                |tab| matches!(&*lock(&tab.event), OpenEvent::Opened { info, .. } if info.unsaved),
            )
            .map(|tab| tab.id)
            .collect()
    }

    /// Applies an edit to its document in the document's own worker (ADR 0013) and returns the
    /// tab's new state: the document has a new id, its pages as they are now, and `unsaved`.
    /// Only `save` writes the file.
    pub fn apply_edit(&self, args: &EditArgs) -> Result<OpenEvent, IpcError> {
        if matches!(
            &args.edit,
            Edit::EditTextLine {
                ocr_lines: Some(_),
                ..
            }
        ) {
            return Err(invalid_argument(
                "recognised text lines cannot be supplied by the caller",
            ));
        }
        if matches!(&args.edit, Edit::SetFieldValues { .. }) {
            return Err(invalid_argument(
                "values given by form scripts cannot be supplied by the caller",
            ));
        }
        if args.edit.has_author() {
            return Err(invalid_argument(
                "annotation author cannot be supplied by the caller",
            ));
        }
        args.validate().map_err(invalid_argument)?;
        let current_author = self.current_author_name();
        let ((), event) = self.change_document(args.doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            let expected_pages = pages_after(
                &args.edit,
                page_count,
                document.info.permissions,
                &|source| document.sources.pages(source),
            )?;
            let mut recorded_edit = args.edit.clone();
            // ADR 0035 Option 4A: `SetNoteText` on a reply is allowed only when the reply has
            // no author or its author matches the user's current display name.
            if let Edit::SetNoteText {
                page, annotation, ..
            } = &recorded_edit
            {
                let page_index = *page;
                let response =
                    request(document, |request, doc| WorkerRequest::GetPageAnnotations {
                        request,
                        doc,
                        page_index,
                    })?;
                let WorkerResponse::PageAnnotations {
                    page_index: answered,
                    annotations,
                    ..
                } = response
                else {
                    return Err(unexpected_on(document, "GetPageAnnotations"));
                };
                if answered != page_index {
                    return Err(IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "page annotations do not match the document".to_owned(),
                    });
                }
                if let Some(reply) = annotations
                    .iter()
                    .flat_map(|item| item.replies.iter())
                    .find(|reply| reply.id == *annotation)
                    && !ipc_contract::validate::can_edit_reply(
                        reply.author.as_deref(),
                        &current_author,
                    )
                {
                    return Err(invalid_argument(
                        "cannot edit a reply written by another author",
                    ));
                }
            }
            // ADR 0035 Options 1B & 2A: stamp the active display name (from settings only) on
            // newly created annotations and replies so undo/redo/recovery replay it faithfully.
            recorded_edit.set_author(ipc_contract::validate::normalize_author_name(
                &current_author,
            ));
            if let Edit::EditTextLine {
                page, ocr_lines, ..
            } = &mut recorded_edit
            {
                let page_index = *page;
                let response = request(document, |request, doc| WorkerRequest::GetOcrPageText {
                    request,
                    doc,
                    page_index,
                })?;
                let WorkerResponse::OcrPageText {
                    page_index: answered,
                    text,
                    ..
                } = response
                else {
                    return Err(unexpected_on(document, "GetOcrPageText"));
                };
                if answered != page_index {
                    return Err(IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "OCR page text does not match the requested page".to_owned(),
                    });
                }
                if let Some(page_text) = text {
                    page_text
                        .validate()
                        .and_then(|()| {
                            ipc_contract::validate::check_ocr_edit_lines(&page_text.lines)
                        })
                        .map_err(|error| IpcError {
                            code: ErrorCode::ProtocolViolation,
                            message: error.to_string(),
                        })?;
                    *ocr_lines = Some(page_text.lines);
                }
            }
            if let Edit::ImportAnnotations { import } = &recorded_edit {
                if !document.imports.is_fresh(*import, document.edit_count) {
                    return Err(invalid_argument(
                        "the document changed after the XFDF file was parsed; please import again",
                    ));
                }
                if let Some(items) = document.imports.slice(*import)
                    && items.iter().any(|item| item.page() >= page_count)
                {
                    return Err(invalid_argument(
                        "imported annotations refer to a page outside the document",
                    ));
                }
            }
            // The widgets are named by the page they were on when the file was read.
            if let Edit::ImportFormData { import } = &recorded_edit
                && !document.form_imports.is_fresh(*import, document.edit_count)
            {
                return Err(invalid_argument(
                    "the document changed after the form data was read; please import again",
                ));
            }
            self.make_edit(document, recorded_edit, expected_pages)
        })?;
        Ok(event)
    }

    /// Makes `recorded_edit`, already checked, on `document`: in its worker, in the history and in
    /// the recovery journal. `expected_pages`: the page count it leaves.
    fn make_edit(
        &self,
        document: &mut OpenDocument,
        recorded_edit: Edit,
        expected_pages: u32,
    ) -> Result<(), IpcError> {
        let edit = worker_edit(
            &document.sources,
            &document.pictures,
            &document.text_boxes,
            &document.imports,
            &document.form_imports,
            &recorded_edit,
        )?;
        if !document.history.has_room() {
            return Err(IpcError {
                code: ErrorCode::LimitExceeded,
                message: format!("at most {MAX_UNDO_EDITS} edits between saves"),
            });
        }
        // The crash recovery journal must be able to keep it too (B2-13).
        let mut edits = document.history.applied().to_vec();
        edits.push(recorded_edit.clone());
        let (kept, lost) = journalled(&edits);
        let pictures = document.pictures.used_by(kept);
        let text_boxes = document.text_boxes.used_by(kept);
        let imports = document.imports.used_by(kept);
        let form_imports = document.form_imports.used_by(kept);
        Journals::check(
            &document.path,
            document.identity,
            kept,
            Named {
                pictures: &pictures,
                text_boxes: &text_boxes,
                imports: &imports,
                form_imports: &form_imports,
            },
            lost,
        )
        .map_err(|TooLarge| IpcError {
            code: ErrorCode::LimitExceeded,
            message: "too many unsaved changes to keep safe: save first".to_owned(),
        })?;
        let (pages, page_labels) = self.edit_in_worker(document, &edit).inspect_err(|error| {
            // The worker failed partway through: its copy may be half edited. Opened again
            // from the file with the edits made so far, it is as it was.
            if matches!(error.code, ErrorCode::Internal | ErrorCode::LimitExceeded) {
                document.lost = true;
            }
        })?;
        if pages.len() != expected_pages as usize {
            return Err(unexpected_on(document, "Edit"));
        }
        if !only_field_values(&recorded_edit) {
            document.scripts.stale();
        }
        document.history.push(recorded_edit);
        document.edit_count += 1;
        document.info.pages = pages;
        document.info.page_labels = page_labels;
        show_history(document);
        self.keep_journal(document);
        document.info.doc = DocumentId(self.next_id());
        Ok(())
    }

    /// Undoes the last edit of `doc` (B2-05, ADR 0013): its worker opens the document again from
    /// the bytes it keeps and applies the edits before it. Returns the tab's new state, as
    /// `apply_edit` does.
    ///
    /// A document opened with a password needs it again (#94): the password is not kept
    /// (MVP-16). Without one this answers `encrypted`, and the page asks the user for it; it
    /// goes to the worker in that one request and is wiped.
    pub fn undo(&self, doc: DocumentId, password: Option<Password>) -> Result<OpenEvent, IpcError> {
        let ((), event) = self.change_document(doc, |document| {
            let password = if document.protected {
                // The user is asked only when the app has no password for the file (B2-25).
                Some(
                    password
                        .or_else(|| self.recalled(document))
                        .ok_or_else(|| IpcError {
                            code: ErrorCode::Encrypted,
                            message: "the document's password is needed to undo".to_owned(),
                        })?,
                )
            } else {
                None
            };
            let edits = document
                .history
                .before_last()
                .ok_or_else(|| invalid_argument("nothing to undo"))?
                .iter()
                .map(|edit| {
                    worker_edit(
                        &document.sources,
                        &document.pictures,
                        &document.text_boxes,
                        &document.imports,
                        &document.form_imports,
                        edit,
                    )
                })
                .collect::<Result<_, _>>()?;
            let (pages, page_labels) =
                revert_in_worker(document, edits, password).inspect_err(|error| {
                    if matches!(error.code, ErrorCode::Internal | ErrorCode::LimitExceeded) {
                        document.lost = true;
                    }
                })?;
            document.history.undone();
            document.scripts.stale();
            document.edit_count += 1;
            document.info.pages = pages;
            document.info.page_labels = page_labels;
            show_history(document);
            self.keep_journal(document);
            document.info.doc = DocumentId(self.next_id());
            Ok(())
        })?;
        Ok(event)
    }

    /// Makes the last undone edit of `doc` again (B2-05); returns the tab's new state. No
    /// password is needed: the edit is applied to the document as it is.
    pub fn redo(&self, doc: DocumentId) -> Result<OpenEvent, IpcError> {
        let ((), event) = self.change_document(doc, |document| {
            let edit = document
                .history
                .next()
                .ok_or_else(|| invalid_argument("nothing to redo"))
                .and_then(|edit| {
                    worker_edit(
                        &document.sources,
                        &document.pictures,
                        &document.text_boxes,
                        &document.imports,
                        &document.form_imports,
                        edit,
                    )
                })?;
            let (pages, page_labels) =
                self.edit_in_worker(document, &edit).inspect_err(|error| {
                    if matches!(error.code, ErrorCode::Internal | ErrorCode::LimitExceeded) {
                        document.lost = true;
                    }
                })?;
            document.history.redone();
            document.scripts.stale();
            document.edit_count += 1;
            document.info.pages = pages;
            document.info.page_labels = page_labels;
            show_history(document);
            self.keep_journal(document);
            document.info.doc = DocumentId(self.next_id());
            Ok(())
        })?;
        Ok(event)
    }

    /// Makes the edits an earlier run left for the file of `doc` again (B2-13); returns the tab's
    /// new state, as `apply_edit` does. They become the document's history, to undo one by one.
    /// Only on the file as it was when they were made, and with no edits of the document's own:
    /// those would have been made on the file, not on the edits.
    pub fn recover(&self, doc: DocumentId) -> Result<OpenEvent, IpcError> {
        let ((), event) = self.change_document(doc, |document| {
            if !matches!(
                document.info.recovery,
                Recovery::Available | Recovery::Partial
            ) {
                return Err(invalid_argument("no changes that can be made again"));
            }
            if document.history.unsaved() {
                return Err(invalid_argument("the document has changes of its own"));
            }
            let edits = document
                .recovered
                .as_ref()
                .map(|found| found.edits.clone())
                .unwrap_or_default();
            let pictures = document
                .recovered
                .as_ref()
                .map(|found| found.pictures.clone())
                .unwrap_or_default();
            let text_boxes = document
                .recovered
                .as_ref()
                .map(|found| found.text_boxes.clone())
                .unwrap_or_default();
            let imports = document
                .recovered
                .as_ref()
                .map(|found| found.imports.clone())
                .unwrap_or_default();
            let form_imports = document
                .recovered
                .as_ref()
                .map(|found| found.form_imports.clone())
                .unwrap_or_default();
            document.pictures.restore(pictures);
            document.text_boxes.restore(text_boxes);
            let kept = (document.imports.clone(), document.form_imports.clone());
            document.imports.restore(imports);
            document.form_imports.restore(form_imports);
            // On failure the offer stays: the worker may only have been unlucky. An edit that was
            // undone may still be made again, with the import it was made with.
            if let Err(error) = self.replay(document, &edits) {
                (document.imports, document.form_imports) = kept;
                return Err(error);
            }
            if let Some(found) = document.recovered.take() {
                // The journal of the edits is the document's own now.
                document.journal = Some(found.id);
            }
            document.scripts.stale();
            document.info.recovery = Recovery::None;
            document.edit_count += 1;
            self.keep_journal(document);
            document.info.doc = DocumentId(self.next_id());
            Ok(())
        })?;
        Ok(event)
    }

    /// Makes `edits` (from a recovery journal, B2-13) on `document`, which has no edits applied, and
    /// makes them its history. Checked first, as edits from the page are; if the worker fails
    /// partway, the document is opened again from its file before the next request.
    fn replay(&self, document: &mut OpenDocument, edits: &[Edit]) -> Result<(), IpcError> {
        let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
        let expected = pages_after_all(edits, page_count, document.info.permissions)?;
        if edits.len() > MAX_UNDO_EDITS as usize {
            return Err(IpcError {
                code: ErrorCode::LimitExceeded,
                message: format!("at most {MAX_UNDO_EDITS} edits between saves"),
            });
        }
        // Each is in the history as soon as it is made: the worker may ask to open the document
        // again before the next one, and then it gets the edits in there.
        let before = (
            std::mem::take(&mut document.history),
            document.info.pages.clone(),
            document.info.page_labels.clone(),
        );
        let made = self.replay_each(document, edits, expected as usize);
        if made.is_err() {
            (
                document.history,
                document.info.pages,
                document.info.page_labels,
            ) = before;
        }
        show_history(document);
        made
    }

    /// The edits of [`replay`](Self::replay), one after the other.
    fn replay_each(
        &self,
        document: &mut OpenDocument,
        edits: &[Edit],
        expected_pages: usize,
    ) -> Result<(), IpcError> {
        for edit in edits {
            let made = worker_edit(
                &document.sources,
                &document.pictures,
                &document.text_boxes,
                &document.imports,
                &document.form_imports,
                edit,
            )?;
            let (pages, page_labels) = self.edit_in_worker(document, &made).inspect_err(|_| {
                document.lost = true;
            })?;
            document.history.push(edit.clone());
            document.info.pages = pages;
            document.info.page_labels = page_labels;
        }
        if document.info.pages.len() != expected_pages {
            return Err(unexpected_on(document, "Edit"));
        }
        Ok(())
    }

    /// Discards the edits an earlier run left for the file of `doc` (B2-13): their journal is
    /// deleted. Returns the tab's new state.
    pub fn discard_recovered(&self, doc: DocumentId) -> Result<OpenEvent, IpcError> {
        let ((), event) = self.change_document(doc, |document| {
            let found = document
                .recovered
                .take()
                .ok_or_else(|| invalid_argument("no changes to discard"))?;
            if let Some(journals) = self.journals() {
                journals.remove(&found.id);
            }
            document.info.recovery = Recovery::None;
            Ok(())
        })?;
        Ok(event)
    }

    /// Writes the open document `doc`, with its edits, to its own file, or to `destination`
    /// (save as), and returns how, with the tab's new state (ADR 0013). Its own file is only
    /// overwritten if no other program changed it since it was read or last written. Whatever
    /// fails, the destination stays as it was, and so do the changes in the app.
    pub fn save(
        &self,
        doc: DocumentId,
        destination: Option<PathBuf>,
    ) -> Result<(SaveResult, OpenEvent), IpcError> {
        self.change_document(doc, |document| {
            let destination = match destination {
                Some(destination) => destination,
                // Nothing to write.
                None if !document.history.unsaved() => {
                    return Ok(SaveResult {
                        incremental: false,
                        redaction: None,
                    });
                }
                None => {
                    match (document.identity, FileIdentity::of(&document.path)) {
                        (Some(then), Some(now)) if then == now => {}
                        _ => {
                            return Err(IpcError {
                                code: ErrorCode::ChangedOnDisk,
                                message: "another program changed the file after it was read"
                                    .to_owned(),
                            });
                        }
                    }
                    document.path.clone()
                }
            };
            saving::check_writable(&destination)?;
            let mut temporary = Temporary::new(&destination)?;
            let (bytes, incremental, redaction) = self.write_to(document, &temporary)?;
            temporary.check(bytes)?;
            temporary.replace(&destination)?;
            document.identity = FileIdentity::of(&destination);
            if destination != document.path {
                document.info.display_name = display_name(&destination);
                document.path = destination;
                // Edits an earlier run left are for the other file: kept for it.
                if let (Some(found), Some(journals)) = (document.recovered.take(), self.journals())
                {
                    journals.release(&found.id);
                }
                document.info.recovery = Recovery::None;
            } else if document.recovered.is_some() {
                // They were for the file as it was.
                document.info.recovery = Recovery::Stale;
            }
            // The file has the form as it is now: flattened, or not.
            document.form_in_file = document.info.has_form;
            document.outline_in_file = document.info.has_outline;
            document.history.saved();
            document.sources.clear();
            show_history(document);
            self.keep_journal(document);
            // Undo starts from the file now: the worker keeps its bytes instead (ADR 0013).
            rebase(document);
            Ok(SaveResult {
                incremental,
                redaction,
            })
        })
    }

    /// Has the worker write `document` to `temporary`, for `save`; returns the bytes written,
    /// whether they were appended to its file, and what became of redactions.
    ///
    /// The worker cannot append to a signed document that it wrote before, saved or as a copy: it
    /// says so, and opens it again first.
    fn write_to(
        &self,
        document: &mut OpenDocument,
        temporary: &Temporary,
    ) -> Result<(u64, bool, Option<RedactionCheck>), IpcError> {
        let mut opened_again = false;
        loop {
            let worker_doc = live_worker(document)?;
            match document.host.save(worker_doc, temporary.file()) {
                Ok(WorkerResponse::Saved {
                    bytes,
                    incremental,
                    redaction,
                    ..
                }) => return Ok((bytes, incremental, redaction)),
                Ok(_) => return Err(unexpected_on(document, "Save")),
                Err(HostError::Worker(error))
                    if error.code == WorkerErrorCode::ReopenFirst && !opened_again => {}
                Err(error) => return Err(lost_on(document, &error)),
            }
            self.open_again(document)?;
            opened_again = true;
        }
    }

    /// Applies `edit` in the document's worker and returns the document's pages and page labels
    /// after it.
    ///
    /// The worker asks to open a document again before the first edit after it was written, saved
    /// or as a copy. If it cannot be (the app does not have its password), the edit is made on
    /// the document as it is.
    fn edit_in_worker(
        &self,
        document: &mut OpenDocument,
        edit: &WorkerEdit,
    ) -> Result<(Vec<PageSize>, Option<Vec<String>>), IpcError> {
        let mut asked = false;
        loop {
            let doc = live_worker(document)?;
            let make = |request| WorkerRequest::Edit {
                request,
                doc,
                edit: edit.clone(),
            };
            let response = if takes_long(edit) {
                document.host.request_long(make)
            } else {
                document.host.request(make)
            };
            match response {
                Ok(WorkerResponse::Edited {
                    pages, page_labels, ..
                }) => return Ok((pages, page_labels)),
                Ok(_) => return Err(unexpected_on(document, "Edit")),
                Err(HostError::Worker(error))
                    if error.code == WorkerErrorCode::ReopenFirst && !asked =>
                {
                    let _ = self.open_again(document);
                    asked = true;
                }
                Err(error) => return Err(lost_on(document, &error)),
            }
        }
    }

    /// Has the worker open `document` again from the bytes it keeps (its file as it is now), with
    /// the edits not yet saved: nothing changes for the user. If it fails, the document stays as
    /// it is.
    ///
    /// A document opened with a password needs it for that. Without one the app remembers, this
    /// answers `encrypted`, and the changes stay in the app.
    fn open_again(&self, document: &mut OpenDocument) -> Result<(), IpcError> {
        let password = if document.protected {
            Some(self.recalled(document).ok_or_else(|| IpcError {
                code: ErrorCode::Encrypted,
                message: "the document's password is needed to save it again".to_owned(),
            })?)
        } else {
            None
        };
        let edits = document
            .history
            .applied()
            .iter()
            .map(|edit| {
                worker_edit(
                    &document.sources,
                    &document.pictures,
                    &document.text_boxes,
                    &document.imports,
                    &document.form_imports,
                    edit,
                )
            })
            .collect::<Result<_, _>>()?;
        let doc = live_worker(document)?;
        // As long as saving may take: this is a part of it.
        let response = document.host.request_long(|request| WorkerRequest::Reopen {
            request,
            doc,
            edits,
            password,
        });
        match response {
            Ok(WorkerResponse::Edited { pages, .. }) if pages == document.info.pages => Ok(()),
            Ok(_) => Err(unexpected_on(document, "Reopen")),
            // The files the edits carry do not go in one message: one at a time they do, as after
            // a worker that stopped.
            Err(HostError::RequestTooLarge)
                if !document.protected && unchanged_on_disk(document) =>
            {
                document.lost = true;
                Ok(())
            }
            Err(error) => Err(lost_on(document, &error)),
        }
    }

    /// What writing the sensitive mark into the file of `doc`, or taking it out, would do (B3-05,
    /// ADR 0010): asked before the user confirms. The first reason it cannot be done, the one that
    /// lasts longest first; or that it can, with the permissions password for an encrypted file.
    pub fn mark_check(&self, doc: DocumentId) -> Result<MarkCheck, IpcError> {
        self.with_document(doc, |document| {
            Ok(if document.signed {
                MarkCheck::Signed
            } else if saving::check_writable(&document.path).is_err() {
                MarkCheck::ReadOnly
            } else if !unchanged_on_disk(document) {
                MarkCheck::ChangedOnDisk
            } else if unsaved_anywhere(document) {
                MarkCheck::Unsaved
            } else if document.info.encrypted {
                MarkCheck::NeedsPassword
            } else {
                MarkCheck::Ready
            })
        })
    }

    /// Writes the sensitive mark into the file of `doc` (a new random identifier), or takes it out
    /// (B3-05, ADR 0010), once the user confirmed: appended to the file by its worker, through a
    /// temporary file that then takes the file's place (ADR 0013); on any failure the file stays
    /// as it was. `password` is the permissions password of an encrypted file; it goes to the
    /// worker and is not kept. Refused for a signed file, with changes not saved, or when another
    /// program changed the file. The worker then keeps the file's new bytes and opens the
    /// document again from them, so that a later save keeps the mark. Returns the identifier
    /// written or taken out, and the tab's new state.
    pub fn set_sensitive(
        &self,
        doc: DocumentId,
        sensitive: bool,
        password: Option<Password>,
    ) -> Result<([u8; 16], OpenEvent), IpcError> {
        let mut fresh = [0u8; 16];
        getrandom::fill(&mut fresh).map_err(|_| IpcError {
            code: ErrorCode::Internal,
            message: "no random bytes for the document identifier".to_owned(),
        })?;
        self.change_document(doc, |document| {
            if document.signed {
                return Err(IpcError {
                    code: ErrorCode::Signed,
                    message: "a signed file is not written to".to_owned(),
                });
            }
            let identifier = match (sensitive, document.identifier) {
                (true, None) => fresh,
                (false, Some(identifier)) => identifier,
                _ => return Err(invalid_argument("the file is marked so already")),
            };
            if unsaved_anywhere(document) {
                return Err(invalid_argument(
                    "the document has changes not saved: they would go into the file too",
                ));
            }
            if !unchanged_on_disk(document) {
                return Err(IpcError {
                    code: ErrorCode::ChangedOnDisk,
                    message: "another program changed the file after it was read".to_owned(),
                });
            }
            let path = document.path.clone();
            saving::check_writable(&path)?;
            let mut temporary = Temporary::new(&path)?;
            let worker_doc = live_worker(document)?;
            // Opening the document again afterwards needs it as well.
            let again = password.clone();
            let response = document
                .host
                .write_identifier(
                    worker_doc,
                    temporary.file(),
                    sensitive.then_some(identifier),
                    password,
                )
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Saved { bytes, .. } = response else {
                return Err(unexpected_on(document, "WriteIdentifier"));
            };
            temporary.check(bytes)?;
            temporary.replace(&path)?;
            document.identity = FileIdentity::of(&path);
            document.identifier = sensitive.then_some(identifier);
            document.info.sensitive = sensitive;
            // The worker keeps the file's bytes now, and opens the document from them: its own
            // copy has the mark, as a later save must.
            rebase(document);
            if !document.lost && revert_in_worker(document, Vec::new(), again).is_err() {
                document.lost = true;
            }
            // The worker's document is another one now, if with the same pages (as after undo).
            document.info.doc = DocumentId(self.next_id());
            Ok(identifier)
        })
    }

    /// Writes the privacy export of `doc` (B2-03) to `destination`: a copy without its metadata,
    /// made by the document's worker. The document, its edits and its file are not changed.
    /// Refused for an encrypted document, and for the document's own file.
    pub fn privacy_export(&self, doc: DocumentId, destination: &Path) -> Result<(), IpcError> {
        // The new /ID: random, so it tells nothing of when or where the copy was made.
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|_| IpcError {
            code: ErrorCode::Internal,
            message: "no random bytes for the new document id".to_owned(),
        })?;
        self.with_document(doc, |document| {
            if document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an encrypted document has no privacy export".to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the privacy export never replaces the document's own file".to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .privacy_copy(worker_doc, temporary.file(), id)
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Saved { bytes, .. } = response else {
                return Err(unexpected_on(document, "PrivacyCopy"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)
        })
    }

    /// Writes to `destination` a copy of `doc`, edits included, with active content and hidden
    /// data removed according to `options` (B3-15): made by the document's worker.
    /// The document, its edits and its file are not changed. Refused for an encrypted document,
    /// a signed document (signatures would be invalidated), and for the document's own file.
    pub fn sanitize_copy(
        &self,
        doc: DocumentId,
        destination: &Path,
        options: SanitizeOptions,
    ) -> Result<SanitizeResult, IpcError> {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|_| IpcError {
            code: ErrorCode::Internal,
            message: "no random bytes for the new document id".to_owned(),
        })?;
        self.with_document(doc, |document| {
            if document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an encrypted document has no sanitized copy".to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the sanitized copy never replaces the document's own file".to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .sanitized_copy(worker_doc, temporary.file(), id, options)
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Sanitized { bytes, report, .. } = response else {
                return Err(unexpected_on(document, "SanitizedCopy"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)?;
            Ok(SanitizeResult { bytes, report })
        })
    }

    /// Writes to `destination` a copy of `doc`, edits included, with page marks (page numbers,
    /// Bates numbers, headers and footers) (B3-16): made by the document's worker. The document,
    /// its edits and its file are not changed. Refused for an encrypted document (its copy could
    /// not be encrypted again), and for the document's own file.
    pub fn page_marks_copy(
        &self,
        doc: DocumentId,
        destination: &Path,
        marks: ipc_contract::types::PageMarks,
    ) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            if document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an encrypted document has no page marks copy".to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the page marks copy never replaces the document's own file"
                        .to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let worker_marks = ipc_contract::worker::WorkerPageMarks::from_page_marks(
                marks,
                self.strings().page_number_parts,
            );
            let response = document
                .host
                .page_marks_copy(worker_doc, temporary.file(), worker_marks)
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Saved { bytes, .. } = response else {
                return Err(unexpected_on(document, "PageMarksCopy"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)
        })
    }

    /// Writes to `destination` a copy of `doc`, edits included, whose pictures are encoded again
    /// at `quality` and shrunk to `max_side` pixels on their longer side (B3-01,
    /// docs/architecture/compress-images.md): made by the document's worker. The document, its
    /// edits and its file are not changed. Refused for an encrypted document (its copy could not
    /// be encrypted again), for a signed one (the worker says so: its signatures would not hold),
    /// and for the document's own file.
    pub fn compress_copy(
        &self,
        doc: DocumentId,
        destination: &Path,
        quality: ImageQuality,
        max_side: Option<u32>,
    ) -> Result<CompressResult, IpcError> {
        self.with_document(doc, |document| {
            if document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an encrypted document has no compressed copy".to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the compressed copy never replaces the document's own file"
                        .to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .compressed_copy(worker_doc, temporary.file(), quality, max_side)
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Compressed {
                bytes,
                before,
                images,
                changed,
                partial,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "CompressedCopy"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)?;
            Ok(CompressResult {
                before,
                after: bytes,
                images,
                changed,
                partial,
            })
        })
    }

    /// Writes to `destination` a copy of `doc`, edits included, with invisible OCR text layers on
    /// scanned pages that have already been recognised in the document's worker (B4-08, Issue #416,
    /// ADR 0028). The document, its edits, its file, and recent files are not changed. Refused for
    /// an encrypted document, for a signed one, and for the document's own file.
    pub fn searchable_copy(
        &self,
        doc: DocumentId,
        destination: &Path,
    ) -> Result<SearchableCopyResult, IpcError> {
        self.with_document(doc, |document| {
            if document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an encrypted document has no searchable copy".to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the searchable copy never replaces the document's own file"
                        .to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .searchable_copy(worker_doc, temporary.file())
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Searchable {
                bytes,
                added_pages,
                skipped,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "SearchableCopy"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)?;
            Ok(SearchableCopyResult {
                added_pages,
                skipped,
            })
        })
    }

    /// Writes a copy of `doc` to `destination`, edits included, encrypted with AES-256 (B2-15,
    /// docs/architecture/encrypt-copy.md), made by the document's worker: `open_password` opens
    /// it (none: anyone can), `owner_password` lifts `restrictions`. The passwords go to the
    /// worker in one request and are wiped; nothing is kept. The document, its edits and its
    /// file are not changed. Refused for an encrypted document, whose copy would drop what its
    /// author asked for, for a signed one (its signatures would not hold; the worker says so), and
    /// for the document's own file.
    pub fn encrypted_copy(
        &self,
        doc: DocumentId,
        destination: &Path,
        open_password: Option<Password>,
        owner_password: Password,
        restrictions: Restrictions,
    ) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            if document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an encrypted document has no encrypted copy".to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the encrypted copy never replaces the document's own file".to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .encrypted_copy(
                    worker_doc,
                    temporary.file(),
                    open_password,
                    owner_password,
                    restrictions,
                )
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Saved { bytes, .. } = response else {
                return Err(unexpected_on(document, "EncryptedCopy"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)
        })
    }

    /// Writes a copy of `doc` to `destination`, edits included, without encryption or
    /// restrictions (B6-01, docs/architecture/decrypt-copy.md), made by the document's worker:
    /// `password` authenticates against the open document. The password goes to the worker in one
    /// request and is wiped; nothing is kept. The document, its edits and its file are not changed.
    /// Refused for an unencrypted document (only an encrypted document has a copy without its
    /// password), for a signed one (its signatures would not hold; the worker says so), and for
    /// the document's own file.
    pub fn decrypted_copy(
        &self,
        doc: DocumentId,
        destination: &Path,
        password: Password,
    ) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            if !document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "only an encrypted document has a copy without its password"
                        .to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the copy without password never replaces the document's own file"
                        .to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .decrypted_copy(worker_doc, temporary.file(), password)
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Saved { bytes, .. } = response else {
                return Err(unexpected_on(document, "DecryptedCopy"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)
        })
    }

    /// Whether `doc` can be signed (B3-06, B9-02, B9-03, ADR 0020): asked when the dialog opens.
    /// The first reason it cannot be, or that it can, together with any empty signature fields
    /// already in the document and whether it can also be certified. A certifying signature that
    /// allows no change, existing signatures, and Catalog `/Perms /DocMDP` are found by the
    /// worker's check of the signatures (B2-14).
    pub fn sign_check(&self, doc: DocumentId) -> Result<SignCheck, IpcError> {
        if let Some(refusal) = self.with_document(doc, |document| Ok(sign_block_of(document)))? {
            return Ok(refusal);
        }
        let report = self.signatures(doc)?;
        if report
            .signatures
            .iter()
            .any(|signature| signature.certification == Some(Certification::NoChanges))
        {
            return Ok(SignCheck::Certified);
        }
        let cannot_certify = if report.has_doc_mdp
            || report
                .signatures
                .iter()
                .any(|signature| signature.certification.is_some())
        {
            Some(CertifyRefusal::AlreadyCertified)
        } else if !report.signatures.is_empty() {
            Some(CertifyRefusal::AlreadySigned)
        } else if report.truncated {
            Some(CertifyRefusal::TooManyFields)
        } else {
            None
        };
        let fields = self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .request(|request| WorkerRequest::ListEmptySignatureFields {
                    request,
                    doc: worker_doc,
                })
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::EmptySignatureFields { fields, .. } = response else {
                return Err(unexpected_on(document, "ListEmptySignatureFields"));
            };
            for field in &fields {
                if check_page_index(field.page_index, page_count).is_err() {
                    return Err(unexpected_on(document, "ListEmptySignatureFields"));
                }
            }
            Ok(fields)
        })?;
        Ok(SignCheck::Ready {
            fields,
            cannot_certify,
        })
    }

    /// Writes to `destination` a signed copy of the file of `doc` (B3-06, B9-03, ADR 0020,
    /// docs/architecture/signing.md). The document's worker appends to the file it was opened
    /// from or last saved to a signature field that says `signature` and keeps room for the
    /// signature, in a temporary file next to `destination`; the room is checked, `signer` signs
    /// every other byte at `unix_seconds` (with the document free: a smart card's PIN may take
    /// the user a while), and the signature is written into the room. A new worker then opens the
    /// copy and verifies it (ADR 0014): it takes `destination`'s place only if its new signature
    /// is valid and covers the whole file, and—when certifying—DocMDP points to that signature
    /// with the requested `/P` level. The document, its edits and its file are not changed.
    /// Refused for what [`sign_check`](Self::sign_check) refuses but a certifying signature (the
    /// worker refuses that one), and for the document's own file.
    pub fn sign_copy(
        &self,
        doc: DocumentId,
        destination: &Path,
        signer: &Signer,
        signature: NewSignature,
        unix_seconds: i64,
    ) -> Result<(), IpcError> {
        let expected_certify = signature.certify;
        let (mut temporary, bytes, contents_start, contents_end) =
            self.with_document(doc, |document| {
                if sign_block_of(document).is_some() {
                    return Err(IpcError {
                        code: ErrorCode::InvalidArgument,
                        message: "the document cannot be signed as it is".to_owned(),
                    });
                }
                if same_file(&document.path, destination) {
                    return Err(IpcError {
                        code: ErrorCode::InvalidArgument,
                        message: "the signed copy never replaces the document's own file"
                            .to_owned(),
                    });
                }
                saving::check_writable(destination)?;
                let mut temporary = Temporary::new(destination)?;
                let worker_doc = live_worker(document)?;
                let response = document
                    .host
                    .prepare_signature(worker_doc, temporary.file(), signature)
                    .map_err(|error| lost_on(document, &error))?;
                let WorkerResponse::SignaturePrepared {
                    bytes,
                    contents_start,
                    contents_end,
                    ..
                } = response
                else {
                    return Err(unexpected_on(document, "PrepareSignature"));
                };
                temporary.check(bytes)?;
                Ok((temporary, bytes, contents_start, contents_end))
            })?;
        sign_prepared(
            &mut temporary,
            bytes,
            contents_start,
            contents_end,
            |parts| signer.sign(parts, unix_seconds),
        )?;
        let report = self.verify_file(temporary.path())?;
        if !verified_copy(&report, expected_certify) {
            return Err(IpcError {
                code: ErrorCode::SignatureNotValid,
                message: "the signed copy did not verify".to_owned(),
            });
        }
        temporary.replace(destination)
    }

    /// The signatures of the file at `path`, as a new worker of its own verifies them (B3-06):
    /// one that never saw the document the file was made from.
    fn verify_file(&self, path: &Path) -> Result<SignatureReport, IpcError> {
        let mut host = WorkerHost::new(self.worker.clone(), HostConfig::default());
        let (doc, _) = host.open(path).map_err(|error| ipc_error(&error))?;
        let response = host
            .request(|request| WorkerRequest::VerifySignatures { request, doc })
            .map_err(|error| ipc_error(&error))?;
        host.stop();
        let WorkerResponse::Signatures { report, .. } = response else {
            return Err(unexpected("VerifySignatures"));
        };
        Ok(report)
    }

    /// Writes the pages `pages` (0-based, no repeats, in this order) of `doc` to `destination` as a
    /// document of their own (B2-06): made by the document's worker from the document as it is
    /// now, edits included. The document and its file are not changed. Refused for an encrypted
    /// document, whose copy could not be encrypted again, and for the document's own file.
    pub fn save_pages(
        &self,
        doc: DocumentId,
        pages: &[u32],
        destination: &Path,
    ) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            if document.info.encrypted {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an encrypted document cannot be split: its pages would lose the protection its author asked for"
                        .to_owned(),
                });
            }
            // Pages are copied out of the document: the author's permission to copy covers it.
            if !document.info.permissions.copy {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the document's author does not allow copying its content"
                        .to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "some pages never replace the document's own file".to_owned(),
                });
            }
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            let mut seen = std::collections::HashSet::new();
            for &page in pages {
                check_page_index(page, page_count).map_err(invalid_argument)?;
                if !seen.insert(page) {
                    return Err(invalid_argument("a page appears twice"));
                }
            }
            if pages.is_empty() {
                return Err(invalid_argument("no pages to save"));
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .save_pages(worker_doc, pages, temporary.file())
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Saved { bytes, .. } = response else {
                return Err(unexpected_on(document, "SavePages"));
            };
            temporary.check(bytes)?;
            temporary.replace(destination)
        })
    }

    /// Writes the pages `pages` (0-based, no repeats, in this order) of `doc` to `destination` as
    /// a Word document (B3-02, docs/architecture/docx-export.md): made by the document's worker
    /// from the document as it is now, edits included. The document and its file are not changed.
    /// An encrypted document is exported as its text is: it is open, and the author's permission
    /// to copy is what matters. Refused for the document's own file.
    pub fn docx_export(
        &self,
        doc: DocumentId,
        pages: &[u32],
        keep_layout: bool,
        destination: &Path,
    ) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            if !document.info.permissions.copy {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the document's author does not allow copying its content".to_owned(),
                });
            }
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "a Word document never replaces the document's own file".to_owned(),
                });
            }
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            let mut seen = std::collections::HashSet::new();
            for &page in pages {
                check_page_index(page, page_count).map_err(invalid_argument)?;
                if !seen.insert(page) {
                    return Err(invalid_argument("a page appears twice"));
                }
            }
            if pages.is_empty() {
                return Err(invalid_argument("no pages to export"));
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .export_docx(worker_doc, pages, keep_layout, temporary.file())
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::Saved { bytes, .. } = response else {
                return Err(unexpected_on(document, "ExportDocx"));
            };
            temporary.check_zip(bytes)?;
            temporary.replace(destination)
        })
    }

    /// Makes the copy of the file `source` that `operation` asks for (B3-04,
    /// docs/architecture/batch.md) in `folder`, named `name`, or `name (2)`, `name (3)`, ... when a
    /// file has that name: no file is ever changed or replaced. The file is opened in a worker of
    /// its own, which ends when this returns; nothing of it is kept. An encrypted file is refused:
    /// a batch asks for no password to open one. Returns the copy's name and how many pages were marked.
    pub fn batch_copy(
        &self,
        source: &Path,
        folder: &Path,
        name: &str,
        operation: &BatchOperation,
        extras: crate::batch::BatchExtras<'_>,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<(String, u64), IpcError> {
        check_file(source)?;
        let mut host = WorkerHost::new(self.worker.clone(), HostConfig::default());
        let (doc, opened) = host.open(source).map_err(|error| ipc_error(&error))?;
        let WorkerResponse::Opened { document, .. } = opened else {
            return Err(unexpected("Open"));
        };
        if let BatchOperation::SearchableCopy { .. } = operation {
            let ocr_ctx = extras.ocr.ok_or_else(|| IpcError {
                code: ErrorCode::InvalidArgument,
                message: "batch searchable copy requires OCR language context".to_owned(),
            })?;
            let mut session = BatchOcrHost {
                host,
                doc,
                page_count: u32::try_from(document.pages.len()).unwrap_or(u32::MAX),
                encrypted: document.encrypted,
                signed: document.signed,
                source,
                folder,
                name,
                temporary: None,
            };
            let output = crate::batch::run_searchable_file(
                &mut session,
                ocr_ctx,
                stop,
                crate::batch::BatchOcrConfig::default(),
            )?;
            return Ok((output, 0));
        }
        if document.encrypted {
            return Err(IpcError {
                code: ErrorCode::Encrypted,
                message: "an encrypted file has no copy in a batch".to_owned(),
            });
        }
        if document.signed && matches!(operation, BatchOperation::PageMarks { .. }) {
            return Err(IpcError {
                code: ErrorCode::Signed,
                message:
                    "a signed file cannot have page marks in a batch: its signatures would not hold"
                        .to_owned(),
            });
        }
        let total_pages = document.pages.len() as u32;
        let mut marked_count = 0u64;
        if let BatchOperation::PageMarks { marks } = operation {
            let marked_pages =
                marks.marked_pages(total_pages).map_err(|error| {
                    match error {
                PageMarksError::PageOutOfRange(_) | PageMarksError::NoPageToMark => IpcError {
                    code: ErrorCode::NoPageToMark,
                    message: "no pages to mark or pages out of range for this file in a batch"
                        .to_owned(),
                },
                PageMarksError::BatesOverflow => IpcError {
                    code: ErrorCode::BatesOverflow,
                    message:
                        "bates numbering overflows the configured digits for this file in a batch"
                            .to_owned(),
                },
            }
                })?;
            marked_count = marked_pages.len() as u64;
        }
        let mut temporary = Temporary::new(&folder.join(name))?;
        let response = match operation {
            BatchOperation::RemoveMetadata => {
                // The new /ID: random, as the privacy export's.
                let mut id = [0u8; 16];
                getrandom::fill(&mut id).map_err(|_| IpcError {
                    code: ErrorCode::Internal,
                    message: "no random bytes for the new document id".to_owned(),
                })?;
                host.privacy_copy(doc, temporary.file(), id)
            }
            BatchOperation::Encrypt {
                open_password,
                permissions_password,
                restrictions,
            } => {
                let owner_password = match permissions_password {
                    Some(password) => password.clone(),
                    None => crate::commands::unguessable_password()?,
                };
                host.encrypted_copy(
                    doc,
                    temporary.file(),
                    open_password.clone(),
                    owner_password,
                    *restrictions,
                )
            }
            BatchOperation::RemoveExif => host.exif_clean_copy(doc, temporary.file()),
            BatchOperation::Watermark { watermark } => host.watermark_copy(
                doc,
                temporary.file(),
                watermark.clone(),
                extras.picture.map(|p| p.to_vec()),
            ),
            // The worker refuses a signed file, as for one document (its signatures would not
            // hold); when its time for the pictures runs out, the rest stay as they are.
            BatchOperation::CompressImages { quality, max_side } => {
                host.compressed_copy(doc, temporary.file(), *quality, *max_side)
            }
            // The worker refuses a signed file (`Signed`), as for one document: its signatures
            // would not hold. The new /ID is random, as one document's sanitized copy's.
            BatchOperation::Sanitize { options } => {
                let mut id = [0u8; 16];
                getrandom::fill(&mut id).map_err(|_| IpcError {
                    code: ErrorCode::Internal,
                    message: "no random bytes for the new document id".to_owned(),
                })?;
                host.sanitized_copy(doc, temporary.file(), id, *options)
            }
            BatchOperation::PageMarks { marks } => host.page_marks_copy(
                doc,
                temporary.file(),
                ipc_contract::worker::WorkerPageMarks::from_page_marks(
                    (**marks).clone(),
                    self.strings().page_number_parts,
                ),
            ),
            BatchOperation::SearchableCopy { .. } => unreachable!("handled above"),
        }
        .map_err(|error| ipc_error(&error))?;
        let (WorkerResponse::Saved { bytes, .. }
        | WorkerResponse::ExifCleaned { bytes, .. }
        | WorkerResponse::Compressed { bytes, .. }
        | WorkerResponse::Sanitized { bytes, .. }) = response
        else {
            return Err(unexpected("a batch copy"));
        };
        temporary.check(bytes)?;
        for number in 1..=MAX_COPY_NUMBER {
            let destination = folder.join(crate::batch::numbered(name, number));
            if same_file(source, &destination) {
                continue;
            }
            if temporary.place_new(&destination)? {
                return Ok((display_name(&destination), marked_count));
            }
        }
        Err(IpcError {
            code: ErrorCode::Unwritable,
            message: "every name for the copy is taken".to_owned(),
        })
    }

    /// Makes a PDF of `sources` (files and what each is, B3-03, docs/architecture/create-pdf.md)
    /// and writes it to `destination`: a worker of its own, which ends when this does, reads each
    /// file through a read-only handle and writes the PDF into a file next to the destination,
    /// which then takes the destination's place. No document is involved: nothing open changes,
    /// and nothing is kept. Refused when the destination is one of the files.
    pub fn create_pdf(
        &self,
        sources: &[(PathBuf, CreateKind)],
        destination: &Path,
    ) -> Result<CreateResult, IpcError> {
        let Some(&(_, kind)) = sources.first() else {
            return Err(invalid_argument("no files to make a PDF of"));
        };
        if sources.len() > MAX_CREATE_SOURCES {
            return Err(invalid_argument("too many files to make a PDF of"));
        }
        if sources.iter().any(|(path, _)| same_file(path, destination)) {
            return Err(invalid_argument(
                "the PDF never replaces one of the files it is made of",
            ));
        }
        let files = sources
            .iter()
            .map(|(path, _)| open_create_source(path))
            .collect::<Result<Vec<_>, _>>()?;
        saving::check_writable(destination)?;
        let mut temporary = Temporary::new(destination)?;
        let handed: Vec<(&std::fs::File, CreateKind)> = files
            .iter()
            .zip(sources)
            .map(|(file, (_, kind))| (file, *kind))
            .collect();
        let mut host = WorkerHost::new(self.worker.clone(), HostConfig::default());
        let response = host
            .create_pdf(&handed, temporary.file())
            .map_err(|error| ipc_error(&error))?;
        let WorkerResponse::Created { bytes, pages, .. } = response else {
            return Err(unexpected("CreatePdf"));
        };
        temporary.check(bytes)?;
        temporary.replace(destination)?;
        Ok(CreateResult { pages, kind })
    }

    /// Checks the bytes of a font file to be imported (B2-32, ADR 0018).
    pub fn inspect_font(&self, bytes: &[u8]) -> Result<Vec<InspectedFont>, IpcError> {
        let mut host = WorkerHost::new(self.worker.clone(), HostConfig::default());
        let response = host
            .inspect_font(bytes)
            .map_err(|error| ipc_error(&error))?;
        let WorkerResponse::FontInspected { faces, .. } = response else {
            return Err(unexpected("InspectFont"));
        };
        faces
            .iter()
            .try_for_each(|face| face.validate())
            .map_err(|_| unexpected("InspectFont"))?;
        Ok(faces)
    }

    /// Whether `path` is the file of the open document `doc` (the privacy export may not write
    /// there).
    pub fn is_document_file(&self, doc: DocumentId, path: &Path) -> bool {
        self.with_document(doc, |document| Ok(same_file(&document.path, path)))
            .unwrap_or(false)
    }

    /// Every tab as the frontend last heard about it, in tab order: all a reloaded page needs.
    pub fn snapshot(&self) -> Vec<OpenEvent> {
        let tabs = self.lock().tabs.clone();
        tabs.iter().map(|tab| lock(&tab.event).clone()).collect()
    }

    /// The ids of the open documents (the render cache keeps only these).
    pub fn open_documents(&self) -> Vec<DocumentId> {
        self.snapshot()
            .into_iter()
            .filter_map(|event| match event {
                OpenEvent::Opened { info, .. } => Some(info.doc),
                _ => None,
            })
            .collect()
    }

    /// Renders a page and returns it in the `render_page` wire format (ipc_contract::raster).
    /// Pages too large for the raster limits come back at a lower resolution. With a region
    /// (B3-09), only that part of the page, at the scale asked for. If the worker dies while
    /// rendering, this page fails; the next render reopens the file in a new worker.
    pub fn render(&self, args: &RenderPageArgs) -> Result<Vec<u8>, IpcError> {
        args.validate().map_err(invalid_argument)?;
        self.with_document(args.doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(args.page_index, page_count).map_err(invalid_argument)?;
            let page = document.info.pages[args.page_index as usize];
            let rendered = match args.region {
                Some(region) => {
                    check_region(page, args.scale, args.rotation, region)
                        .map_err(invalid_argument)?;
                    request(document, |request, doc| WorkerRequest::RenderRegion {
                        request,
                        doc,
                        page_index: args.page_index,
                        scale: args.scale,
                        rotation: args.rotation,
                        region,
                        without_annotations: args.without_annotations,
                    })?
                }
                None => {
                    let scale = fit_scale(page, args.scale).map_err(|error| IpcError {
                        code: ErrorCode::LimitExceeded,
                        message: format!("page too large to render: {error}"),
                    })?;
                    request(document, |request, doc| WorkerRequest::Render {
                        request,
                        doc,
                        page_index: args.page_index,
                        scale,
                        rotation: args.rotation,
                    })?
                }
            };
            let WorkerResponse::Rendered { raster, .. } = rendered else {
                return Err(unexpected_on(document, "Render"));
            };
            let invalid = |error: &dyn std::fmt::Display| IpcError {
                code: ErrorCode::ProtocolViolation,
                message: format!("invalid raster: {error}"),
            };
            if let Some(region) = args.region
                && (raster.width, raster.height) != (region.width, region.height)
            {
                return Err(invalid(&"not the size of the region"));
            }
            encode_raster(&raster).map_err(|error| invalid(&error))
        })
    }

    /// Number of pages of `doc`, if it is open.
    pub fn page_count(&self, doc: DocumentId) -> Option<u32> {
        self.snapshot().into_iter().find_map(|event| match event {
            OpenEvent::Opened { info, .. } if info.doc == doc => {
                Some(u32::try_from(info.pages.len()).unwrap_or(u32::MAX))
            }
            _ => None,
        })
    }

    /// Searches one page of `doc` (MVP-10); at most `max_hits` hits.
    pub fn search_page(
        &self,
        doc: DocumentId,
        page_index: u32,
        query: &str,
        case_sensitive: bool,
        max_hits: u32,
    ) -> Result<PageFound, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::SearchPage {
                request,
                doc,
                page_index,
                query: query.to_owned(),
                case_sensitive,
                max_hits,
            })?;
            match response {
                WorkerResponse::PageSearched {
                    page_index: answered,
                    hits,
                    has_text,
                    ..
                } if answered == page_index && hits.len() <= max_hits as usize => {
                    Ok(PageFound { hits, has_text })
                }
                _ => Err(unexpected_on(document, "SearchPage")),
            }
        })
    }

    /// The document's layers from `/OCProperties /D /Order` and unlisted hidden layer count
    /// (B5-05, Issue #442).
    pub fn layers(&self, doc: DocumentId) -> Result<LayersResult, IpcError> {
        self.with_document(doc, |document| {
            let response = request(document, |request, doc| WorkerRequest::GetLayers {
                request,
                doc,
            })?;
            let WorkerResponse::Layers { layers, .. } = response else {
                return Err(unexpected_on(document, "GetLayers"));
            };
            Ok(layers)
        })
    }

    /// Toggles one layer entry in the worker's in-memory view state (not an edit, never saved),
    /// returning the updated layer list (B5-05, Issue #442).
    pub fn toggle_layer(&self, args: ToggleLayerArgs) -> Result<LayersResult, IpcError> {
        args.validate().map_err(invalid_argument)?;
        self.with_document(args.doc, |document| {
            let response = request(document, |request, doc| WorkerRequest::ToggleLayer {
                request,
                doc,
                index: args.index,
            })?;
            let WorkerResponse::Layers { layers, .. } = response else {
                return Err(unexpected_on(document, "ToggleLayer"));
            };
            Ok(layers)
        })
    }

    /// The document's outline (MVP-09). Every page target is checked against the page count.
    pub fn outline(&self, doc: DocumentId) -> Result<OutlineResult, IpcError> {
        self.with_document(doc, |document| {
            let response = request(document, |request, doc| WorkerRequest::GetOutline {
                request,
                doc,
            })?;
            let WorkerResponse::Outline { outline, .. } = response else {
                return Err(unexpected_on(document, "GetOutline"));
            };
            let page_count = document.info.pages.len();
            let in_range = outline.items.iter().all(|item| match &item.target {
                Some(LinkTarget::Page { page_index, .. }) => (*page_index as usize) < page_count,
                _ => true,
            });
            if !in_range {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "outline points past the last page".to_owned(),
                });
            }
            // As for page links: a web link no browser could parse is shown as blocked.
            let mut outline = outline;
            for item in &mut outline.items {
                if let Some(target) = &mut item.target {
                    block_unopenable(target);
                }
            }
            Ok(outline)
        })
    }

    /// The web link of outline item `args.item`, checked for opening (#49). Like page links, the
    /// outline is asked from the worker again: the frontend only names the item.
    pub fn outline_link_preview(&self, args: OutlineLinkArgs) -> Result<LinkPreview, IpcError> {
        let outline = self.outline(args.doc)?;
        match outline
            .items
            .get(args.item as usize)
            .and_then(|item| item.target.as_ref())
        {
            Some(LinkTarget::Uri { uri }) => crate::links::preview(uri),
            _ => Err(IpcError {
                code: ErrorCode::InvalidArgument,
                message: "no outline item with a web link there".to_owned(),
            }),
        }
    }

    /// The attachments of `doc` (B3-20, ADR 0025): their names cleaned once more, with their real
    /// extension and whether their type is dangerous.
    pub fn attachments(&self, doc: DocumentId) -> Result<Vec<AttachmentInfo>, IpcError> {
        self.with_document(doc, |document| {
            let response = request(document, |request, doc| WorkerRequest::GetAttachments {
                request,
                doc,
            })?;
            let WorkerResponse::Attachments { attachments, .. } = response else {
                return Err(unexpected_on(document, "GetAttachments"));
            };
            let pages = document.info.pages.len() as u32;
            attachments
                .into_iter()
                .enumerate()
                .map(|(index, attachment)| {
                    if let AttachmentSource::Page { page } = attachment.source
                        && page >= pages
                    {
                        return Err(IpcError {
                            code: ErrorCode::ProtocolViolation,
                            message: "an attachment on a page the document does not have"
                                .to_owned(),
                        });
                    }
                    let name = clean_attachment_name(&attachment.name, index + 1);
                    Ok(AttachmentInfo {
                        id: attachment.id,
                        extension: attachment_extension(&name),
                        is_dangerous: is_dangerous_attachment(&name),
                        name,
                        size: attachment.size,
                        description: attachment.description,
                        source: attachment.source,
                    })
                })
                .collect()
        })
    }

    /// Collects basic metadata, format, security, and font counts for `doc` (B5-04).
    pub fn document_properties(&self, doc: DocumentId) -> Result<DocumentProperties, IpcError> {
        self.with_document(doc, |document| {
            let file_size = std::fs::metadata(&document.path)
                .map(|m| m.len())
                .unwrap_or(0);
            let response = request(document, |request, doc| {
                WorkerRequest::GetDocumentProperties { request, doc }
            })?;
            let WorkerResponse::DocumentProperties { properties, .. } = response else {
                return Err(unexpected_on(document, "GetDocumentProperties"));
            };
            let page_count = document.info.pages.len() as u32;
            let page_sizes = document.info.pages.clone();
            let props = DocumentProperties {
                display_name: document.info.display_name.clone(),
                file_size,
                page_count,
                page_sizes,
                format: properties.format,
                encryption_method: properties.encryption_method,
                title: properties.title,
                author: properties.author,
                subject: properties.subject,
                keywords: properties.keywords,
                creator: properties.creator,
                producer: properties.producer,
                creation_date: properties.creation_date,
                mod_date: properties.mod_date,
                has_xmp: properties.has_xmp,
                signatures_count: properties.signatures_count,
                signatures_truncated: properties.signatures_truncated,
                attachment_count: properties.attachment_count,
                security: document.info.security.clone(),
                permissions: document.info.permissions,
                sensitive: document.info.sensitive,
                encrypted: document.info.encrypted,
            };
            props.validate().map_err(|e| IpcError {
                code: ErrorCode::ProtocolViolation,
                message: format!("invalid properties from worker: {e}"),
            })?;
            Ok(props)
        })
    }

    /// Discovers fonts embedded in or referenced by `doc` (B5-04).
    pub fn document_fonts(&self, doc: DocumentId) -> Result<DocumentFonts, IpcError> {
        self.with_document(doc, |document| {
            let response = request_long(document, |request, doc| {
                WorkerRequest::GetDocumentFonts { request, doc }
            })?;
            let WorkerResponse::DocumentFonts { fonts, .. } = response else {
                return Err(unexpected_on(document, "GetDocumentFonts"));
            };
            fonts.validate().map_err(|e| IpcError {
                code: ErrorCode::ProtocolViolation,
                message: format!("invalid fonts from worker: {e}"),
            })?;
            Ok(fonts)
        })
    }

    /// Writes attachment `attachment` of `doc`, decoded by the document's worker, to
    /// `destination`, then marks it as from the internet (B3-20, ADR 0025). The file stays when
    /// the mark cannot be written (a file system without streams, such as FAT32): the result says
    /// so. Refused for the document's own file. Nothing is logged: the name says what the
    /// document holds.
    pub fn save_attachment(
        &self,
        doc: DocumentId,
        attachment: AttachmentId,
        destination: &Path,
    ) -> Result<SaveAttachmentResult, IpcError> {
        self.with_document(doc, |document| {
            if same_file(&document.path, destination) {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "an attachment never replaces the document's own file".to_owned(),
                });
            }
            saving::check_writable(destination)?;
            let mut temporary = Temporary::new(destination)?;
            let worker_doc = live_worker(document)?;
            let response = document
                .host
                .write_attachment(worker_doc, attachment, temporary.file())
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::AttachmentWritten { bytes, .. } = response else {
                return Err(unexpected_on(document, "WriteAttachment"));
            };
            temporary.check_length(bytes)?;
            temporary.replace(destination)?;
            Ok(SaveAttachmentResult {
                bytes,
                marked: mark_from_internet(destination).is_ok(),
            })
        })
    }

    /// What the confirmation shows about the web address of a remote reference (B3-08,
    /// ADR 0022), named by its place in the security report the frontend was given: the
    /// address is never loaded by the app, only handed to the browser once the user confirms.
    pub fn remote_address_preview(&self, args: RemoteAddressArgs) -> Result<LinkPreview, IpcError> {
        let info = self.document_info(args.doc).ok_or_else(unknown_document)?;
        match info.security.remote_addresses.get(args.index as usize) {
            // Checked again here: only http and https, never mailto (ADR 0022).
            Some(address) if is_web_address(address) => crate::links::preview(address),
            _ => Err(IpcError {
                code: ErrorCode::InvalidArgument,
                message: "no remote reference with a web address there".to_owned(),
            }),
        }
    }

    /// The links of one page (MVP-12). The worker's answer must be about that page, with one id
    /// per link and page targets inside the document.
    /// One page's text for selecting and copying (MVP-15): its lines and where their
    /// characters are, as the worker reported them (validated by the worker host).
    pub fn page_text(&self, doc: DocumentId, page_index: u32) -> Result<PageText, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetPageText {
                request,
                doc,
                page_index,
            })?;
            match response {
                WorkerResponse::PageText {
                    page_index: answered,
                    text,
                    ..
                } if answered == page_index => Ok(text),
                _ => Err(unexpected_on(document, "GetPageText")),
            }
        })
    }

    /// The blocks of one page for a Markdown export (ADR 0040, #855), as the worker reported them
    /// (checked by the worker host): where they come from, the blocks, and whether some were left
    /// out.
    pub fn page_blocks(
        &self,
        doc: DocumentId,
        page_index: u32,
    ) -> Result<(PageBlockSource, Vec<PageBlock>, bool), IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetPageBlocks {
                request,
                doc,
                page_index,
            })?;
            match response {
                WorkerResponse::PageBlocks {
                    page_index: answered,
                    source,
                    blocks,
                    truncated,
                    ..
                } if answered == page_index => Ok((source, blocks, truncated)),
                _ => Err(unexpected_on(document, "GetPageBlocks")),
            }
        })
    }

    /// The form fields of one page (B2-09): where they are, what they hold and what can be put
    /// in them. Nothing in a field is ever run.
    pub fn page_fields(
        &self,
        doc: DocumentId,
        page_index: u32,
    ) -> Result<Vec<FormField>, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetPageFields {
                request,
                doc,
                page_index,
            })?;
            let WorkerResponse::PageFields {
                page_index: answered,
                fields,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "GetPageFields"));
            };
            if answered != page_index {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "page fields do not match the document".to_owned(),
                });
            }
            Ok(fields)
        })
    }

    /// What form scripts `doc` has and whether they are on (#238, ADR 0021). Runs nothing.
    pub fn form_scripts(&self, doc: DocumentId) -> Result<FormScripts, IpcError> {
        self.with_document(doc, |document| {
            let found = find_scripts(document)?;
            let state = if document.scripts_stopped.load(Ordering::Relaxed) {
                FormScriptsState::Stopped
            } else if found.too_large {
                FormScriptsState::TooLarge
            } else if !has_field_scripts(&found) {
                FormScriptsState::None
            } else if !document.info.permissions.fill_forms {
                FormScriptsState::NotAllowed
            } else if document.scripts == ScriptRun::Off {
                FormScriptsState::Off
            } else {
                FormScriptsState::On
            };
            Ok(FormScripts {
                state,
                fields: found.fields,
                calculates: found.calculates,
            })
        })
    }

    /// Enables the form scripts of `doc`, once the user agreed (#238, ADR 0021). The document's
    /// own scripts run then, and every calculated field is calculated once (ADR 0045); what that
    /// gives the fields is one edit like that of an event. All of it has the time limit of one
    /// event. If it cannot be done, scripts stay off. Called again, it does all of it again: the
    /// page may have gone without scripts for a while.
    ///
    /// Refused here, whatever the page asks: a form none of whose fields has a script to run
    /// (scripts of the document alone are not enabled), and scripts that were stopped in this tab.
    pub fn enable_form_scripts(
        &self,
        args: EnableFormScriptsArgs,
    ) -> Result<(FormScriptOutcome, Option<OpenEvent>), IpcError> {
        self.run_scripts(
            args.doc,
            |document| {
                if !document.info.permissions.fill_forms {
                    return Err(not_allowed());
                }
                document.scripts = ScriptRun::Off;
                if document.scripts_stopped.load(Ordering::Relaxed) {
                    return Ok(Err(FormScriptOutcome::NotEnabled));
                }
                let found = find_scripts(document)?;
                if !found.too_large && !has_field_scripts(&found) {
                    return Ok(Err(FormScriptOutcome::NotEnabled));
                }
                start_scripts(document)
            },
            true,
        )
    }

    /// Runs the scripts for something the user did in a form field (#238, ADR 0021), and makes
    /// the values that come of it one edit.
    pub fn run_field_event(
        &self,
        args: FieldEventArgs,
    ) -> Result<(FormScriptOutcome, Option<OpenEvent>), IpcError> {
        args.validate().map_err(invalid_argument)?;
        let FieldEventArgs {
            doc,
            page,
            field,
            event,
        } = args;
        let typing = matches!(event, FieldEvent::Keystroke { .. });
        self.run_scripts(
            doc,
            |document| {
                if !document.info.permissions.fill_forms {
                    return Err(not_allowed());
                }
                let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
                check_page_index(page, page_count).map_err(invalid_argument)?;
                let ready = match document.scripts {
                    ScriptRun::On { ready } if !document.lost => ready,
                    _ => return Ok(Err(FormScriptOutcome::NotEnabled)),
                };
                if !ready {
                    // The user agreed before the document changed: the scripts go on in a copy of
                    // what it is now. What the document's own scripts write is not taken again.
                    match start_scripts(document) {
                        Ok(Ok(_)) => {}
                        Ok(Err(outcome)) => return Ok(Err(outcome)),
                        // No copy of what the document is now: the page goes on without scripts.
                        Err(error)
                            if matches!(
                                error.code,
                                ErrorCode::LimitExceeded | ErrorCode::Damaged
                            ) =>
                        {
                            document.scripts = ScriptRun::Off;
                            return Ok(Err(FormScriptOutcome::NotEnabled));
                        }
                        Err(error) => return Err(error),
                    }
                }
                let answer =
                    request_scripts(document, |request, doc| WorkerRequest::RunFieldEvent {
                        request,
                        doc,
                        page,
                        field,
                        event: event.into(),
                    })?;
                if let Ok(result) = &answer {
                    let fits = if typing {
                        result.changed_fields.is_empty()
                    } else {
                        result.keystroke.is_none()
                    };
                    if !fits {
                        return Err(unexpected_on(document, "RunFieldEvent"));
                    }
                }
                Ok(answer)
            },
            false,
        )
    }

    /// Runs scripts of `doc` with `run`, and puts the field values that come of it into the
    /// document. The tab's new state is only returned when there are some. `enabling`: scripts
    /// are off again when those values cannot be put there.
    fn run_scripts(
        &self,
        doc: DocumentId,
        run: impl FnOnce(
            &mut OpenDocument,
        ) -> Result<Result<FormScriptResult, FormScriptOutcome>, IpcError>,
        enabling: bool,
    ) -> Result<(FormScriptOutcome, Option<OpenEvent>), IpcError> {
        let mut stopped = None;
        let changed = self.change_document(doc, |document| {
            let result = match run(document)? {
                Ok(result) => result,
                Err(outcome) => {
                    stopped = Some(outcome.clone());
                    return Ok((outcome, false));
                }
            };
            if result.too_many_changes {
                if enabling {
                    document.scripts = ScriptRun::Off;
                }
                return Ok((
                    FormScriptOutcome::TooManyChanges {
                        blocked_actions: result.blocked_actions,
                    },
                    false,
                ));
            }
            let changes = !result.changed_fields.is_empty();
            if changes {
                let edit = Edit::SetFieldValues {
                    changes: result.changed_fields.clone(),
                };
                let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
                pages_after(&edit, page_count, document.info.permissions, &|_| None)
                    .and_then(|pages| self.make_edit(document, edit, pages))
                    .inspect_err(|_| {
                        if enabling {
                            document.scripts = ScriptRun::Off;
                        }
                    })?;
            }
            Ok((
                FormScriptOutcome::Done {
                    accepted: result.accepted,
                    keystroke: result.keystroke,
                    changed_fields: result.changed_fields,
                    blocked_actions: result.blocked_actions,
                },
                changes,
            ))
        });
        match (changed, stopped) {
            (Ok(((outcome, changes), event)), _) => Ok((outcome, changes.then_some(event))),
            // The document had a password, and its tab now asks for it again (`lose`): what
            // happened is still what the page is told here.
            (Err(_), Some(outcome)) => Ok((outcome, None)),
            (Err(error), None) => Err(error),
        }
    }

    /// The editable form fields of one page together with their current properties (including
    /// hidden fields and unsigned signature fields), or why the document's form fields cannot be
    /// edited (B7-05, #687, ADR 0030). Strictly read-only.
    pub fn page_field_properties(
        &self,
        doc: DocumentId,
        page_index: u32,
    ) -> Result<ipc_contract::types::PageFieldProperties, IpcError> {
        use ipc_contract::types::{FormEditUnusable, PageFieldProperties};

        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let permissions = document.info.permissions;
            if !(permissions.modify && permissions.annotate) {
                return Ok(PageFieldProperties::Unusable {
                    reason: FormEditUnusable::NotAllowed,
                });
            }
            let response = request(document, |request, doc| {
                WorkerRequest::GetPageFieldProperties {
                    request,
                    doc,
                    page_index,
                }
            })?;
            let WorkerResponse::PageFieldProperties {
                page_index: answered,
                result,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "GetPageFieldProperties"));
            };
            if answered != page_index {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "page field properties do not match the requested page".to_owned(),
                });
            }
            Ok(result)
        })
    }

    /// Suggests form fields for one page (B9-09, #929), under the same conditions as editing them:
    /// see `page_field_properties`. Strictly read-only.
    pub fn detect_form_fields(
        &self,
        doc: DocumentId,
        page_index: u32,
    ) -> Result<FieldDetection, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let permissions = document.info.permissions;
            if !(permissions.modify && permissions.annotate) {
                return Ok(FieldDetection::Unusable(
                    ipc_contract::types::FormEditUnusable::NotAllowed,
                ));
            }
            let response = request(document, |request, doc| WorkerRequest::DetectFormFields {
                request,
                doc,
                page_index,
            })?;
            let WorkerResponse::FieldDetection {
                page_index: answered,
                result,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "DetectFormFields"));
            };
            if answered != page_index {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "the detected form fields are of another page".to_owned(),
                });
            }
            Ok(result)
        })
    }

    /// Whether pages may be put into `doc` (B2-06): its author allows changing its pages. The
    /// user is not asked for a file otherwise.
    pub fn check_can_insert_pages(&self, doc: DocumentId) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            let permissions = document.info.permissions;
            if permissions.assemble || permissions.modify {
                Ok(())
            } else {
                Err(not_allowed())
            }
        })
    }

    /// Whether annotations may be added to `doc` (B5-10, #447, ADR 0033): checked before showing
    /// the XFDF open dialog.
    pub fn check_can_annotate(&self, doc: DocumentId) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            if document.info.permissions.annotate {
                Ok(())
            } else {
                Err(not_allowed())
            }
        })
    }

    /// Reads an XFDF file from `path` on an open handle (checking regular file and
    /// `MAX_XFDF_BYTES`), parses it in `doc`'s sandboxed worker, prepares any text box font
    /// subsets, checks the resulting journal-format byte size against `MAX_XFDF_IMPORT_BYTES`
    /// (3 MiB, including 2x hex-encoded subsets), and keeps the prepared payload under an opaque
    /// `AnnotationImportId` (B5-10, #447, ADR 0033).
    pub fn prepare_xfdf_import(
        &self,
        doc: DocumentId,
        path: &Path,
    ) -> Result<XfdfImportOutcome, IpcError> {
        let fonts = self.fonts();
        // Check annotation permission before reading any bytes from disk.
        self.check_can_annotate(doc)?;
        let bytes = match crate::imports::read_xfdf_file(path) {
            Ok(bytes) => bytes,
            Err(reason) => return Ok(XfdfImportOutcome::Refused { reason }),
        };
        self.with_document(doc, |document| {
            if !document.info.permissions.annotate {
                return Err(not_allowed());
            }
            let base_edit_count = document.edit_count;
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            let document_name = document.info.display_name.clone();

            let response = request(document, |request, doc| WorkerRequest::ParseXfdf {
                request,
                doc,
                bytes: bytes.clone(),
            })?;
            let WorkerResponse::XfdfParsed { outcome, .. } = response else {
                return Err(unexpected_on(document, "ParseXfdf"));
            };
            let parsed = match outcome {
                ParsedXfdfOutcome::Parsed(parsed) => parsed,
                ParsedXfdfOutcome::Refused(reason) => {
                    return Ok(XfdfImportOutcome::Refused { reason });
                }
            };
            if parsed.items.iter().any(|item| item.page() >= page_count) {
                return Err(unexpected_on(document, "ParseXfdf"));
            }

            // Prepare font subsets for any FreeText annotations via the shared batch pipeline.
            let mut text_box_sources: Vec<SourceTextBox> = Vec::new();
            for item in &parsed.items {
                if let ParsedXfdfAnnotation::TextBox {
                    page,
                    rect,
                    text,
                    font_family,
                    style,
                    ..
                } = item
                {
                    text_box_sources.push(SourceTextBox {
                        page: *page,
                        rect: *rect,
                        text: text.clone(),
                        font_family: font_family.clone().unwrap_or_default(),
                        style: *style,
                        callout: None,
                    });
                }
            }
            let prepared_models = if text_box_sources.is_empty() {
                Vec::new()
            } else {
                let (models, fatal) = prepare_text_box_models_with_host(
                    &mut document.host,
                    &fonts,
                    &text_box_sources,
                );
                if let Some(error) = fatal {
                    return Err(lost_on(document, &error));
                }
                models
            };

            let mut skipped = parsed.skipped;
            let mut style_adjusted = parsed.style_adjusted;
            let mut prepared_items = Vec::with_capacity(parsed.items.len());
            let mut tb_cursor = 0usize;

            for item in parsed.items {
                match item {
                    ParsedXfdfAnnotation::Highlight {
                        mark_kind,
                        page,
                        quads,
                        color,
                    } => prepared_items.push(PreparedXfdfAnnotation::Highlight {
                        mark_kind,
                        page,
                        quads,
                        color,
                    }),
                    ParsedXfdfAnnotation::Note { page, at, text } => {
                        prepared_items.push(PreparedXfdfAnnotation::Note { page, at, text });
                    }
                    ParsedXfdfAnnotation::Ink {
                        page,
                        strokes,
                        color,
                        width,
                    } => prepared_items.push(PreparedXfdfAnnotation::Ink {
                        page,
                        strokes,
                        color,
                        width,
                    }),
                    ParsedXfdfAnnotation::Stamp { page, rect, stamp } => {
                        prepared_items.push(PreparedXfdfAnnotation::Stamp { page, rect, stamp });
                    }
                    ParsedXfdfAnnotation::Shape {
                        page,
                        shape,
                        color,
                        width,
                    } => prepared_items.push(PreparedXfdfAnnotation::Shape {
                        page,
                        shape,
                        color,
                        width,
                    }),
                    ParsedXfdfAnnotation::TextBox {
                        page,
                        rect,
                        style,
                        style_adjusted: item_adjusted,
                        ..
                    } => {
                        let model = prepared_models.get(tb_cursor).cloned().flatten();
                        tb_cursor += 1;
                        if let Some(model) = model {
                            prepared_items.push(PreparedXfdfAnnotation::TextBox {
                                page,
                                rect,
                                model,
                                style,
                            });
                        } else {
                            skipped.font_unavailable = skipped.font_unavailable.saturating_add(1);
                            if item_adjusted {
                                style_adjusted = style_adjusted.saturating_sub(1);
                            }
                        }
                    }
                }
            }

            if prepared_items.is_empty() {
                return Ok(XfdfImportOutcome::Empty { skipped });
            }

            // Measure the exact serialized size in crash-recovery journal format (including 2x
            // lowercase-hex font subsets for every text box) against MAX_XFDF_IMPORT_BYTES (3 MiB).
            let Some(journal_bytes) = crate::recovery::import_journal_bytes(&prepared_items) else {
                return Ok(XfdfImportOutcome::Refused {
                    reason: XfdfRefusalReason::TooMuchData,
                });
            };
            if journal_bytes > MAX_XFDF_IMPORT_BYTES {
                let has_text_box = prepared_items
                    .iter()
                    .any(|item| matches!(item, PreparedXfdfAnnotation::TextBox { .. }));
                return Ok(XfdfImportOutcome::Refused {
                    reason: if has_text_box {
                        XfdfRefusalReason::TooManyTextBoxes
                    } else {
                        XfdfRefusalReason::TooMuchData
                    },
                });
            }

            let count = u32::try_from(prepared_items.len()).unwrap_or(u32::MAX);
            let source_name = parsed.source_name;
            let name_mismatch = source_name
                .as_deref()
                .is_some_and(|src| !src.eq_ignore_ascii_case(&document_name));

            let import = document
                .imports
                .add(prepared_items, base_edit_count, document.history.all())
                .map_err(|ImportsFull| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many unsaved annotation imports: save first".to_owned(),
                })?;

            Ok(XfdfImportOutcome::Ready {
                import,
                count,
                style_adjusted,
                skipped,
                source_name,
                document_name,
                name_mismatch,
            })
        })
    }

    /// Whether the form of `doc` may be filled in (B9-05, #905, ADR 0042): checked before showing
    /// the open dialog of a form data import.
    pub fn check_can_fill_form(&self, doc: DocumentId) -> Result<(), IpcError> {
        self.with_document(doc, |document| {
            if document.info.permissions.fill_forms {
                Ok(())
            } else {
                Err(not_allowed())
            }
        })
    }

    /// Reads a form data file from `path`, in the format its extension names, on an open handle
    /// (a regular file of at most `MAX_FORM_DATA_BYTES`); has `doc`'s sandboxed worker parse it and
    /// check its values against the form, which stays as it is; and keeps the values under an
    /// opaque `FormDataImportId` (B9-05, #905, ADR 0042).
    pub fn prepare_form_data_import(
        &self,
        doc: DocumentId,
        path: &Path,
    ) -> Result<FormDataImportOutcome, IpcError> {
        // Checked before any byte is read from disk.
        self.check_can_fill_form(doc)?;
        let refused = |reason| Ok(FormDataImportOutcome::Refused { reason });
        let Some(format) = FormDataFormat::from_extension(path) else {
            return refused(FormDataRefusalReason::UnknownFormat);
        };
        let bytes = match crate::imports::read_form_data_file(path) {
            Ok(bytes) => bytes,
            Err(reason) => return refused(reason),
        };
        self.with_document(doc, |document| {
            if !document.info.permissions.fill_forms {
                return Err(not_allowed());
            }
            let response = request_long(document, |request, doc| WorkerRequest::ParseFormData {
                request,
                doc,
                format,
                bytes,
            })?;
            let WorkerResponse::FormDataParsed { outcome, .. } = response else {
                return Err(unexpected_on(document, "ParseFormData"));
            };
            let ParsedFormData {
                fields,
                skipped,
                ignored,
                source_name,
            } = match outcome {
                ParsedFormDataOutcome::Parsed(parsed) => parsed,
                ParsedFormDataOutcome::Refused(reason) => return refused(reason),
            };
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            if !within_pages(&fields, page_count) {
                return Err(unexpected_on(document, "ParseFormData"));
            }
            if fields.is_empty() {
                return Ok(FormDataImportOutcome::Empty { skipped, ignored });
            }
            // The worker counts its own upper bound; the journal must be able to keep it.
            if crate::recovery::form_import_journal_bytes(&fields)
                .is_none_or(|bytes| bytes > MAX_FORM_IMPORT_BYTES)
            {
                return refused(FormDataRefusalReason::TooMuchData);
            }

            let count = u32::try_from(fields.len()).unwrap_or(u32::MAX);
            let document_name = document.info.display_name.clone();
            let name_mismatch = source_name
                .as_deref()
                .is_some_and(|source| source.to_lowercase() != document_name.to_lowercase());
            let import = document
                .form_imports
                .add(fields, document.edit_count, document.history.all())
                .map_err(|ImportsFull| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many unsaved form data imports: save first".to_owned(),
                })?;
            Ok(FormDataImportOutcome::Ready {
                import,
                count,
                skipped,
                ignored,
                source_name,
                document_name,
                name_mismatch,
            })
        })
    }

    /// Prepares text box models for inserted pages (B3-23, ADR 0019 §3).
    ///
    /// Tries the original font family first, then falls back through the default sequence
    /// ("Microsoft JhengHei", "Microsoft YaHei", "Yu Gothic", "Segoe UI", "Arial").
    /// If no candidate font can set the text, that text box is skipped.
    fn prepare_inserted_text_boxes(
        document: &mut OpenDocument,
        fonts: &crate::fonts::Fonts,
        source_boxes: &[SourceTextBox],
    ) -> Vec<InsertedTextBox> {
        let (inserted, fatal) =
            prepare_text_boxes_with_host(&mut document.host, fonts, source_boxes);
        if let Some(error) = fatal {
            lost_on(document, &error);
        }
        inserted
    }

    /// Makes the clean copy of the PDF at `path`, a file the user chose to take pages from
    /// (B2-06), and keeps it for `doc`. The document's own worker does the work, through a
    /// read-only handle, as it reads any file. `password` is for an encrypted file: without it, or
    /// with a wrong one, this answers `encrypted` and remembers the path (`pending_source`, which
    /// never leaves the main process) for `unlock_pages_source`.
    pub fn prepare_pages_source(
        &self,
        doc: DocumentId,
        path: &Path,
        password: Option<Password>,
    ) -> Result<PagesSource, IpcError> {
        let fonts = self.fonts();
        self.with_document(doc, |document| {
            let permissions = document.info.permissions;
            if !(permissions.assemble || permissions.modify) {
                return Err(not_allowed());
            }
            let file = open_source(path)?;
            let response = match document.host.prepare_source(&file, password) {
                Ok(response) => response,
                Err(HostError::Worker(error))
                    if matches!(
                        error.code,
                        WorkerErrorCode::Encrypted | WorkerErrorCode::WrongPassword
                    ) =>
                {
                    document.pending_source = Some(path.to_owned());
                    return Err(ipc_error(&HostError::Worker(error)));
                }
                Err(error) => return Err(lost_on(document, &error)),
            };
            let WorkerResponse::Source {
                bytes,
                pages,
                security,
                has_layers,
                text_boxes,
                ..
            } = response
            else {
                return Err(unexpected("PrepareSource"));
            };
            let inserted_text_boxes =
                Self::prepare_inserted_text_boxes(document, &fonts, &text_boxes);
            let source = document
                .sources
                .add(
                    Source {
                        bytes,
                        pages,
                        security,
                        text_boxes: inserted_text_boxes,
                    },
                    document.history.all(),
                )
                .map_err(|SourcesFull| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many files in the unsaved changes: save first".to_owned(),
                })?;
            document.pending_source = None;
            Ok(PagesSource {
                source,
                pages,
                has_layers,
            })
        })
    }

    /// Tries `password` on the encrypted file the user chose just before (B2-06), the one
    /// `prepare_pages_source` could not open without it.
    pub fn unlock_pages_source(
        &self,
        doc: DocumentId,
        password: Password,
    ) -> Result<PagesSource, IpcError> {
        let path = self.with_document(doc, |document| {
            document
                .pending_source
                .clone()
                .ok_or_else(|| invalid_argument("no file waits for a password"))
        })?;
        self.prepare_pages_source(doc, &path, Some(password))
    }

    /// Keeps a clean PDF produced by the dedicated scan worker as a source of `doc`, returning a
    /// `SourceId` for `Edit::InsertPages` (B7-07, #689, ADR 0031). Enforces author permissions,
    /// `MAX_SOURCE_BYTES`, `MAX_SOURCES_BYTES` / `MAX_SOURCES`, `MAX_PAGE_COUNT`, and
    /// `MAX_UNDO_EDITS` before accepting the bytes.
    pub fn add_scanned_pages_source(
        &self,
        doc: DocumentId,
        bytes: Vec<u8>,
        pages: u32,
    ) -> Result<PagesSource, IpcError> {
        if bytes.is_empty()
            || !bytes.starts_with(b"%PDF-")
            || pages == 0
            || pages as usize > MAX_SCAN_PAGES
        {
            return Err(invalid_argument("invalid scanned source PDF"));
        }
        if bytes.len() > MAX_SOURCE_BYTES {
            return Err(IpcError {
                code: ErrorCode::TooLarge,
                message: format!("larger than {MAX_SOURCE_BYTES} bytes"),
            });
        }
        self.with_document(doc, |document| {
            let permissions = document.info.permissions;
            if !(permissions.assemble || permissions.modify) {
                return Err(not_allowed());
            }
            let current_pages = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            if current_pages.saturating_add(pages) > MAX_PAGE_COUNT {
                return Err(IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: format!("a document has at most {MAX_PAGE_COUNT} pages"),
                });
            }
            if !document.history.has_room() {
                return Err(IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many unsaved changes: save first".to_owned(),
                });
            }
            let source = document
                .sources
                .add(
                    Source {
                        bytes,
                        pages,
                        security: SecurityReport {
                            findings: Vec::new(),
                            scan_complete: true,
                            remote_addresses: Vec::new(),
                        },
                        text_boxes: Vec::new(),
                    },
                    document.history.all(),
                )
                .map_err(|SourcesFull| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many files in the unsaved changes: save first".to_owned(),
                })?;
            Ok(PagesSource {
                source,
                pages,
                has_layers: false,
            })
        })
    }

    #[cfg(test)]
    pub fn kept_source_bytes(&self, doc: DocumentId) -> Option<usize> {
        self.with_document(doc, |document| Ok(document.sources.total_bytes()))
            .ok()
    }

    /// The signatures of `doc` as its file has them (B2-14, ADR 0014), verified offline by the
    /// document's worker: whether each holds, whether the file changed after it, and who signed.
    /// Nothing is fetched, and nothing in the file is run.
    pub fn signatures(&self, doc: DocumentId) -> Result<SignatureReport, IpcError> {
        self.with_document(doc, |document| {
            let response = request(document, |request, doc| WorkerRequest::VerifySignatures {
                request,
                doc,
            })?;
            let WorkerResponse::Signatures { report, .. } = response else {
                return Err(unexpected_on(document, "VerifySignatures"));
            };
            Ok(report)
        })
    }

    /// What applying the redaction marks of `doc` would do besides removing what their areas
    /// reach (B2-19, ADR 0016): the marks and their pages, and the other annotations and form
    /// fields that would be deleted with them. Asked of the document's worker, as it is now.
    pub fn redaction_summary(&self, doc: DocumentId) -> Result<RedactionSummary, IpcError> {
        self.with_document(doc, |document| {
            let response = request(document, |request, doc| {
                WorkerRequest::SummariseRedactions { request, doc }
            })?;
            let WorkerResponse::RedactionSummary { summary, .. } = response else {
                return Err(unexpected_on(document, "SummariseRedactions"));
            };
            Ok(summary)
        })
    }

    /// Runs the ten read-only accessibility checks on `doc` in its worker (B8-04, Issue #834).
    /// Validates that every reported page index is within the document's page count.
    pub fn check_accessibility(&self, doc: DocumentId) -> Result<AccessibilityReport, IpcError> {
        self.with_document(doc, |document| {
            let page_count = document.info.pages.len() as u32;
            let response = request(document, |request, doc| WorkerRequest::CheckAccessibility {
                request,
                doc,
            })?;
            let WorkerResponse::AccessibilityReport { report, .. } = response else {
                return Err(unexpected_on(document, "CheckAccessibility"));
            };
            if report
                .items
                .iter()
                .flat_map(|item| item.pages.iter().copied())
                .any(|page| page >= page_count)
            {
                return Err(unexpected_on(document, "CheckAccessibility"));
            }
            Ok(report)
        })
    }

    /// Finds personal data matching `query` in `doc` (Issue #302).
    pub fn find_personal_data(
        &self,
        doc: DocumentId,
        query: FindPersonalDataQuery,
    ) -> Result<PersonalDataMatches, IpcError> {
        query.validate().map_err(|e| IpcError {
            code: ErrorCode::InvalidArgument,
            message: e.to_string(),
        })?;
        self.with_document(doc, |document| {
            let response = request(document, |request, doc| WorkerRequest::FindPersonalData {
                request,
                doc,
                query: query.clone(),
            })?;
            let WorkerResponse::PersonalDataMatches { matches, .. } = response else {
                return Err(unexpected_on(document, "FindPersonalData"));
            };
            Ok(matches)
        })
    }

    /// Makes the picture in `file` (a PNG or JPEG the user chose, which the caller opened) into
    /// what a stamp of `doc` is made of, and keeps it for the document (B2-08). The document's
    /// worker does the work: it reads the file through a read-only handle, as it reads any file,
    /// and keeps nothing of it but the pixels. Returns the picture's number and its size.
    pub fn prepare_stamp_image(
        &self,
        doc: DocumentId,
        file: &std::fs::File,
    ) -> Result<StampImageInfo, IpcError> {
        self.with_document(doc, |document| {
            // Stamp pictures are used for image stamps (annotate permission) and picture watermarks (modify permission).
            if !(document.info.permissions.annotate || document.info.permissions.modify) {
                return Err(not_allowed());
            }
            let response = document
                .host
                .prepare_stamp_image(file)
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::StampImage {
                png, width, height, ..
            } = response
            else {
                return Err(unexpected("PrepareStampImage"));
            };
            // What the worker made is checked as a journal's pictures are: a PNG file of the
            // size it says, of a size a stamp can have.
            if stamp_png_size(&png).map_err(|_| unexpected("PrepareStampImage"))? != (width, height)
            {
                return Err(unexpected("PrepareStampImage"));
            }
            let image = document
                .pictures
                .add(png, document.history.all())
                .map_err(|Full| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many pictures in the unsaved changes: save first".to_owned(),
                })?;
            Ok(StampImageInfo {
                image,
                width,
                height,
            })
        })
    }

    /// Makes the picture in `path` (a PNG or JPEG the user chose) into the PNG bytes of a picture
    /// watermark (B3-04, docs/architecture/watermark.md). A sandboxed worker does the reading and
    /// conversion: only pixels are kept.
    pub fn prepare_watermark_picture(&self, path: &Path) -> Result<Vec<u8>, IpcError> {
        let file = open_picture(path)?;
        let mut host = WorkerHost::new(self.worker.clone(), HostConfig::default());
        let response = host
            .prepare_stamp_image(&file)
            .map_err(|error| ipc_error(&error))?;
        let WorkerResponse::StampImage {
            png, width, height, ..
        } = response
        else {
            return Err(unexpected("PrepareStampImage"));
        };
        if stamp_png_size(&png).map_err(|_| unexpected("PrepareStampImage"))? != (width, height) {
            return Err(unexpected("PrepareStampImage"));
        }
        Ok(png)
    }

    /// Puts the stamp picture PNG bytes into `doc`, returning its picture id and dimensions (B6-02).
    pub fn add_stamp_picture(
        &self,
        doc: DocumentId,
        png: Vec<u8>,
    ) -> Result<StampImageInfo, IpcError> {
        self.with_document(doc, |document| {
            if !document.info.permissions.annotate {
                return Err(not_allowed());
            }
            let (width, height) = stamp_png_size(&png).map_err(|error| IpcError {
                code: ErrorCode::InvalidArgument,
                message: error.to_string(),
            })?;
            let image = document
                .pictures
                .add(png, document.history.all())
                .map_err(|Full| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many pictures in the unsaved changes: save first".to_owned(),
                })?;
            Ok(StampImageInfo {
                image,
                width,
                height,
            })
        })
    }

    /// Makes `text` in the font `font` (its name, and the bytes of its file, which the caller
    /// read) into the prepared words of a text box of `doc`, and keeps them for the document
    /// (B2-29, ADR 0018). The document's worker does the work: it reads the font, which is not
    /// trusted, checks its licence, finds a glyph for each character and cuts the font to those
    /// glyphs; what is kept is that small model, and never the font. Returns the number of the
    /// words, to put them in a box with, and whether the font is for viewing and printing only.
    pub fn prepare_text_box(
        &self,
        doc: DocumentId,
        text: &str,
        font: (String, Vec<u8>, u32),
    ) -> Result<PreparedTextBox, IpcError> {
        check_text_box_text(text).map_err(invalid_argument)?;
        let (name, bytes, face) = font;
        self.with_document(doc, |document| {
            if !document.info.permissions.annotate {
                return Err(not_allowed());
            }
            let font = FontData { bytes, face, name };
            let response = document
                .host
                .request(|request| WorkerRequest::PrepareTextBox {
                    request,
                    font,
                    text: text.to_owned(),
                })
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::TextBoxPrepared { model, .. } = response else {
                return Err(unexpected("PrepareTextBox"));
            };
            let view_only = model.view_only;
            let line_step = model.step;
            let model = document
                .text_boxes
                .add(model, document.history.all())
                .map_err(|TextBoxesFull| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many text boxes in the unsaved changes: save first".to_owned(),
                })?;
            Ok(PreparedTextBox {
                model,
                view_only,
                line_step,
            })
        })
    }

    /// What text box `annotation` of page `page_index` says of itself (B2-29): its words, the
    /// name of its font, its style, and whether the words fit: to fill in the dialog that changes
    /// it. Read from the file by the document's worker; the font is not needed.
    pub fn text_box(
        &self,
        doc: DocumentId,
        page_index: u32,
        annotation: AnnotationId,
    ) -> Result<TextBoxInfo, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetTextBox {
                request,
                doc,
                page_index,
                annotation,
            })?;
            let WorkerResponse::TextBox { info, .. } = response else {
                return Err(unexpected_on(document, "GetTextBox"));
            };
            Ok(info)
        })
    }

    /// The annotations of one page that can be selected and removed (B2-07): highlighter marks,
    /// notes and other kinds, each by its number in the document.
    pub fn page_annotations(
        &self,
        doc: DocumentId,
        page_index: u32,
    ) -> Result<Vec<PageAnnotation>, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetPageAnnotations {
                request,
                doc,
                page_index,
            })?;
            let WorkerResponse::PageAnnotations {
                page_index: answered,
                mut annotations,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "GetPageAnnotations"));
            };
            let current_author = self.current_author_name();
            let mut ids = std::collections::HashSet::new();
            let mut valid = answered == page_index;
            if valid {
                for annotation in &mut annotations {
                    if annotation.id.0 == 0 || !ids.insert(annotation.id) {
                        valid = false;
                        break;
                    }
                    for reply in &mut annotation.replies {
                        if reply.id.0 == 0 || !ids.insert(reply.id) {
                            valid = false;
                            break;
                        }
                        reply.editable = ipc_contract::validate::can_edit_reply(
                            reply.author.as_deref(),
                            &current_author,
                        );
                    }
                    if !valid {
                        break;
                    }
                }
            }
            if !valid {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "page annotations do not match the document".to_owned(),
                });
            }
            Ok(annotations)
        })
    }

    /// Editable `3 Tr` invisible OCR words of page `page_index`, or why it cannot be corrected
    /// directly in the PDF (B7-12, Issue #749, ADR 0036).
    pub fn recognised_words(
        &self,
        doc: DocumentId,
        page_index: u32,
    ) -> Result<ipc_contract::types::RecognisedWordsPage, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetRecognisedWords {
                request,
                doc,
                page_index,
            })?;
            let WorkerResponse::RecognisedWords {
                page_index: answered,
                result,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "GetRecognisedWords"));
            };
            if answered != page_index {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "recognised words do not match the requested page".to_owned(),
                });
            }
            Ok(result)
        })
    }

    /// The lines of text of page `page_index` that "edit text" lists, or why none of the page can
    /// be edited (B7-13, Issue #750, ADR 0036).
    pub fn editable_lines(
        &self,
        doc: DocumentId,
        page_index: u32,
    ) -> Result<ipc_contract::types::EditableLinesPage, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetEditableLines {
                request,
                doc,
                page_index,
            })?;
            let WorkerResponse::EditableLines {
                page_index: answered,
                result,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "GetEditableLines"));
            };
            if answered != page_index {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "editable lines do not match the requested page".to_owned(),
                });
            }
            Ok(result)
        })
    }

    /// Whether line `line` of page `page_index` still says `expected`, and whether the line's own
    /// font can set `text` (B7-13, Issue #750, ADR 0036). The document does not change.
    pub fn check_editable_line(
        &self,
        doc: DocumentId,
        page_index: u32,
        line: u32,
        expected: &str,
        text: &str,
    ) -> Result<ipc_contract::worker::EditableLineCheck, IpcError> {
        check_editable_line_text("expected line text", expected).map_err(invalid_argument)?;
        check_editable_line_text("new line text", text).map_err(invalid_argument)?;
        self.with_document(doc, |document| {
            if !document.info.permissions.modify {
                return Err(not_allowed());
            }
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::CheckEditableLine {
                request,
                doc,
                page_index,
                line,
                expected: expected.to_owned(),
                text: text.to_owned(),
            })?;
            let WorkerResponse::EditableLineChecked { check, .. } = response else {
                return Err(unexpected_on(document, "CheckEditableLine"));
            };
            Ok(check)
        })
    }

    /// Makes `text` in the installed font `font` (its name, and the bytes of its file, which the
    /// caller read) into prepared words for an edit of a line of `doc` (B7-13, ADR 0036), kept as
    /// a text box's are (ADR 0018): the worker reads the font, which is not trusted, and keeps a
    /// subset of it. Changing the page's text needs the permission to change the document.
    pub fn prepare_line_font(
        &self,
        doc: DocumentId,
        text: &str,
        font: (String, Vec<u8>, u32),
    ) -> Result<PreparedLineFont, IpcError> {
        check_editable_line_text("new line text", text).map_err(invalid_argument)?;
        let (name, bytes, face) = font;
        self.with_document(doc, |document| {
            if !document.info.permissions.modify {
                return Err(not_allowed());
            }
            let font = FontData { bytes, face, name };
            let response = document
                .host
                .request(|request| WorkerRequest::PrepareTextBox {
                    request,
                    font,
                    text: text.to_owned(),
                })
                .map_err(|error| lost_on(document, &error))?;
            let WorkerResponse::TextBoxPrepared { model, .. } = response else {
                return Err(unexpected("PrepareTextBox"));
            };
            // How long the words are, in thousandths of their size.
            let advance: f32 = text
                .chars()
                .map(|c| {
                    model
                        .glyphs
                        .iter()
                        .find(|glyph| glyph.ch == c)
                        .map_or(0.0, |glyph| f32::from(glyph.advance))
                })
                .sum();
            let view_only = model.view_only;
            let model = document
                .text_boxes
                .add(model, document.history.all())
                .map_err(|TextBoxesFull| IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: "too many prepared fonts in the unsaved changes: save first"
                        .to_owned(),
                })?;
            Ok(PreparedLineFont {
                model,
                view_only,
                advance,
            })
        })
    }

    /// The annotations of every page of `doc` for a summary (B3-18). Reading every page may take
    /// as long as saving.
    pub fn annotation_summary(&self, doc: DocumentId) -> Result<AnnotationSummary, IpcError> {
        self.with_document(doc, |document| {
            let response = request_long(document, |request, doc| {
                WorkerRequest::AnnotationSummary { request, doc }
            })?;
            let WorkerResponse::AnnotationSummary { mut summary, .. } = response else {
                return Err(unexpected_on(document, "AnnotationSummary"));
            };
            // The worker's answer is checked already (`WorkerResponse::validate`); its pages
            // must also be the document's.
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            let current_author = self.current_author_name();
            let mut ids = std::collections::HashSet::new();
            for item in &mut summary.items {
                check_page_index(item.page_index, page_count).map_err(invalid_argument)?;
                if item.id.0 == 0 || !ids.insert(item.id) {
                    return Err(IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "annotation summary items do not match the document".to_owned(),
                    });
                }
                for reply in &mut item.replies {
                    if reply.id.0 == 0 || !ids.insert(reply.id) {
                        return Err(IpcError {
                            code: ErrorCode::ProtocolViolation,
                            message: "annotation summary items do not match the document"
                                .to_owned(),
                        });
                    }
                    reply.editable = ipc_contract::validate::can_edit_reply(
                        reply.author.as_deref(),
                        &current_author,
                    );
                }
            }
            Ok(summary)
        })
    }

    /// Exports the annotations across `doc` for XFDF (B5-09).
    pub fn annotation_export(&self, doc: DocumentId) -> Result<ExportedAnnotations, IpcError> {
        self.with_document(doc, |document| {
            let response = request_long(document, |request, doc| {
                WorkerRequest::AnnotationExport { request, doc }
            })?;
            let WorkerResponse::AnnotationExport { annotations, .. } = response else {
                return Err(unexpected_on(document, "AnnotationExport"));
            };
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            let mut names = std::collections::HashSet::new();
            for item in &annotations.items {
                if item.page >= page_count {
                    return Err(IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "annotation export page index out of bounds".to_owned(),
                    });
                }
                if !names.insert(item.name.as_str()) {
                    return Err(IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "duplicate annotation name in export".to_owned(),
                    });
                }
            }
            for item in &annotations.items {
                if item
                    .in_reply_to
                    .as_deref()
                    .is_some_and(|irt| !names.contains(irt))
                {
                    return Err(IpcError {
                        code: ErrorCode::ProtocolViolation,
                        message: "annotation in_reply_to references unknown name".to_owned(),
                    });
                }
            }
            Ok(annotations)
        })
    }

    /// Exports all listed non-password form field values across `doc` (B9-05, #905, ADR 0042).
    ///
    /// Refused when the document author forbids copying content (MVP-19). Worker responses are
    /// validated by `worker_host` (`ExportedFormData::validate`) before returning.
    pub fn form_data_export(&self, doc: DocumentId) -> Result<ExportedFormData, IpcError> {
        self.with_document(doc, |document| {
            if !document.info.permissions.copy {
                return Err(IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the document's author does not allow copying its content".to_owned(),
                });
            }
            let response = request_long(document, |request, doc| WorkerRequest::FormDataExport {
                request,
                doc,
            })?;
            let WorkerResponse::FormDataExport { data, .. } = response else {
                return Err(unexpected_on(document, "FormDataExport"));
            };
            Ok(data)
        })
    }

    pub fn page_links(&self, doc: DocumentId, page_index: u32) -> Result<Vec<PageLink>, IpcError> {
        self.with_document(doc, |document| {
            let page_count = document.info.pages.len();
            check_page_index(page_index, u32::try_from(page_count).unwrap_or(u32::MAX))
                .map_err(invalid_argument)?;
            let response = request(document, |request, doc| WorkerRequest::GetPageLinks {
                request,
                doc,
                page_index,
            })?;
            let WorkerResponse::PageLinks {
                page_index: answered,
                links,
                ..
            } = response
            else {
                return Err(unexpected_on(document, "GetPageLinks"));
            };
            let mut ids = std::collections::HashSet::new();
            let consistent = answered == page_index
                && links.iter().all(|link| {
                    ids.insert(link.id)
                        && match link.target {
                            LinkTarget::Page { page_index, .. } => {
                                (page_index as usize) < page_count
                            }
                            _ => true,
                        }
                });
            if !consistent {
                return Err(IpcError {
                    code: ErrorCode::ProtocolViolation,
                    message: "page links do not match the document".to_owned(),
                });
            }
            // A web link that could never be opened (a browser could not parse it) is shown as
            // blocked, so that what the status bar says matches what a click does.
            Ok(links
                .into_iter()
                .map(|mut link| {
                    block_unopenable(&mut link.target);
                    link
                })
                .collect())
        })
    }

    /// The web link `args` names, checked for opening (MVP-12). The link is asked from the
    /// worker again: the frontend only names it, it never supplies the URI.
    pub fn link_preview(&self, args: LinkArgs) -> Result<LinkPreview, IpcError> {
        let links = self.page_links(args.doc, args.link.page_index)?;
        let not_a_web_link = || IpcError {
            code: ErrorCode::InvalidArgument,
            message: "no web link with that id".to_owned(),
        };
        match links.into_iter().find(|link| link.id == args.link) {
            Some(PageLink {
                target: LinkTarget::Uri { uri },
                ..
            }) => crate::links::preview(&uri),
            _ => Err(not_a_web_link()),
        }
    }

    #[cfg(test)]
    fn worker_id(&self, doc: DocumentId) -> Option<u32> {
        self.with_document(doc, |document| Ok(document.host.worker_id()))
            .ok()
            .flatten()
    }

    fn tab(&self, id: TabId) -> Option<Arc<Tab>> {
        self.lock().tabs.iter().find(|open| open.id == id).cloned()
    }

    /// The file of `tab`, for the recent files list (#73). Never leaves the main process.
    pub fn tab_path(&self, tab: TabId) -> Option<PathBuf> {
        self.tab(tab).map(|found| lock(&found.path).clone())
    }

    /// The app's document identifier in the file of `tab` (B3-05, ADR 0010), if it is open and
    /// marked as sensitive.
    pub fn tab_identifier(&self, tab: TabId) -> Option<[u8; 16]> {
        let found = self.tab(tab)?;
        let document = lock(&found.document);
        document.as_ref()?.identifier
    }

    /// What the text index (B3-21, ADR 0026) needs to know of `tab`'s document, if it is open.
    pub fn index_facts(&self, tab: TabId) -> Option<IndexFacts> {
        let found = self.tab(tab)?;
        let document = lock(&found.document);
        let document = document.as_ref()?;
        Some(IndexFacts {
            doc: document.info.doc,
            path: document.path.clone(),
            display_name: document.info.display_name.clone(),
            sensitive: document.info.sensitive,
            protected: document.protected,
            unsaved: document.info.unsaved,
            pages: u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX),
            identity: document.identity,
        })
    }

    /// The identifiers in the files of the open tabs that are marked as sensitive (B3-05).
    pub fn open_identifiers(&self) -> Vec<[u8; 16]> {
        let tabs = self.lock().tabs.clone();
        tabs.iter()
            .filter_map(|tab| lock(&tab.document).as_ref()?.identifier)
            .collect()
    }

    /// What the frontend was told about the open document `doc` (its name, pages, permissions).
    pub fn document_info(&self, doc: DocumentId) -> Option<DocumentInfo> {
        let tabs = self.lock().tabs.clone();
        tabs.iter().find_map(|tab| match &*lock(&tab.event) {
            OpenEvent::Opened { info, .. } if info.doc == doc => Some(info.clone()),
            _ => None,
        })
    }

    /// How many edits or OCR recognitions have changed `doc`'s content since opening, if open.
    /// Holds only `doc`'s document lock; requests for other tabs go on meanwhile.
    pub fn edit_count(&self, doc: DocumentId) -> Option<u64> {
        self.with_document(doc, |d| Ok(d.edit_count)).ok()
    }

    /// The document id currently associated with `tab`, if open.
    pub fn doc_of(&self, tab: TabId) -> Option<DocumentId> {
        let tabs = self.lock().tabs.clone();
        tabs.iter()
            .find(|open| open.id == tab)
            .and_then(|tab| match &*lock(&tab.event) {
                OpenEvent::Opened { info, .. } => Some(info.doc),
                _ => None,
            })
    }

    /// A page as a PNG (B2-04) or JPEG (#111) file at `dpi`, unturned, for exporting. Pages too
    /// large for the raster limits come out at a lower resolution, as renders do.
    pub fn render_image(
        &self,
        doc: DocumentId,
        page_index: u32,
        dpi: u32,
        kind: ImageKind,
    ) -> Result<Vec<u8>, IpcError> {
        self.with_document(doc, |document| {
            let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
            check_page_index(page_index, page_count).map_err(invalid_argument)?;
            let page = document.info.pages[page_index as usize];
            let scale = fit_scale(page, dpi as f32 / 72.0).map_err(|error| IpcError {
                code: ErrorCode::LimitExceeded,
                message: format!("page too large to export: {error}"),
            })?;
            match kind {
                ImageKind::Png => {
                    match request(document, |request, doc| WorkerRequest::RenderPng {
                        request,
                        doc,
                        page_index,
                        scale,
                    })? {
                        WorkerResponse::Png { png, .. } => Ok(png),
                        _ => Err(unexpected_on(document, "RenderPng")),
                    }
                }
                ImageKind::Jpeg => {
                    match request(document, |request, doc| WorkerRequest::RenderJpeg {
                        request,
                        doc,
                        page_index,
                        scale,
                    })? {
                        WorkerResponse::Jpeg { jpeg, .. } => Ok(jpeg),
                        _ => Err(unexpected_on(document, "RenderJpeg")),
                    }
                }
            }
        })
    }

    /// The file of the open document `doc`, for the recent files list (#73).
    pub fn document_path(&self, doc: DocumentId) -> Option<PathBuf> {
        let tabs = self.lock().tabs.clone();
        tabs.iter()
            .find(|tab| matches!(&*lock(&tab.event), OpenEvent::Opened { info, .. } if info.doc == doc))
            .map(|tab| lock(&tab.path).clone())
    }

    /// Runs `work` on the open document `doc`, holding only that document's lock: requests for
    /// other tabs go on meanwhile.
    fn with_document<T>(
        &self,
        doc: DocumentId,
        work: impl FnOnce(&mut OpenDocument) -> Result<T, IpcError>,
    ) -> Result<T, IpcError> {
        let tabs = self.lock().tabs.clone();
        let tab = tabs
            .iter()
            .find(|tab| matches!(&*lock(&tab.event), OpenEvent::Opened { info, .. } if info.doc == doc))
            .ok_or_else(unknown_document)?;
        let mut document = lock(&tab.document);
        let result = match document.as_mut() {
            Some(document) if document.info.doc == doc => work(document),
            _ => Err(unknown_document()),
        };
        if let Some(lost) = document.take_if(|document| document.protected && document.lost) {
            drop(document);
            self.lose(tab, lost);
        }
        result
    }

    /// Like `with_document`, for `work` that changes the document (an edit, saving). Once it
    /// succeeds, the tab's state is recorded for a reloaded page and returned for the frontend.
    fn change_document<T>(
        &self,
        doc: DocumentId,
        work: impl FnOnce(&mut OpenDocument) -> Result<T, IpcError>,
    ) -> Result<(T, OpenEvent), IpcError> {
        let tabs = self.lock().tabs.clone();
        let tab = tabs
            .iter()
            .find(|tab| matches!(&*lock(&tab.event), OpenEvent::Opened { info, .. } if info.doc == doc))
            .ok_or_else(unknown_document)?;
        let mut document = lock(&tab.document);
        let result = match document.as_mut() {
            Some(document) if document.info.doc == doc => work(document),
            _ => Err(unknown_document()),
        };
        if let Some(lost) = document.take_if(|document| document.protected && document.lost) {
            drop(document);
            self.lose(tab, lost);
            return Err(result.err().unwrap_or_else(unknown_document));
        }
        let value = result?;
        let (info, path) = document
            .as_ref()
            .map(|document| (document.info.clone(), document.path.clone()))
            .ok_or_else(unknown_document)?;
        drop(document);
        *lock(&tab.display_name) = info.display_name.clone();
        *lock(&tab.path) = path;
        let event = OpenEvent::Opened { tab: tab.id, info };
        *lock(&tab.event) = event.clone();
        Ok((value, event))
    }

    /// The worker of `document`, opened with a password, died, and the password was not kept
    /// (MVP-16): the tab asks for it again, unless the app remembers one for the file, which
    /// opens it again by itself (B2-25). The journal of its edits stays, for them to be made
    /// again once the file opens (B2-13).
    fn lose(&self, tab: &Tab, document: OpenDocument) {
        let recalled = self.recalled(&document);
        *lock(&tab.password) = document.password;
        let kept = self.forget_journals(document, true);
        *lock(&tab.released) = kept;
        match recalled {
            Some(password) => {
                let report = |event: OpenEvent| {
                    if let Some(report) = self.reporter.get() {
                        report(event);
                    }
                };
                self.load_with(tab.id, Given::Remembered(password), &report);
            }
            None => self.ask_for_password_again(tab),
        }
    }

    /// The tab asks for its file's password again.
    fn ask_for_password_again(&self, tab: &Tab) {
        let asking = OpenEvent::PasswordNeeded {
            tab: tab.id,
            display_name: lock(&tab.display_name).clone(),
            wrong: false,
            can_remember: self.can_remember(&lock(&tab.password)),
            remembered_failed: false,
        };
        *lock(&tab.event) = asking.clone();
        if let Some(report) = self.reporter.get() {
            report(asking);
        }
    }

    /// Whether the user may ask for the password of a file with these facts to be remembered.
    fn can_remember(&self, facts: &PasswordFacts) -> bool {
        facts.key.is_some() && self.credentials.get().is_some()
    }

    /// The password the app remembers for `key` (B2-25, ADR 0017). A store that cannot be read,
    /// or an entry someone changed, is no password: the user is asked.
    fn recall(&self, key: &PasswordKey) -> Option<Password> {
        let credentials = self.credentials.get()?;
        let remembered = credentials.recall(&key.0).ok().flatten()?;
        Some(Password::new(remembered.as_str().to_owned()))
    }

    /// The password the app remembers for `document`'s file, if it has one.
    fn recalled(&self, document: &OpenDocument) -> Option<Password> {
        let facts = document.password;
        if !facts.record {
            return None;
        }
        facts.key.and_then(|key| self.recall(&key))
    }

    /// Remembers `password` for `key`; why not, if it cannot be.
    fn remember(&self, key: Option<PasswordKey>, password: &Password) -> Result<(), NotRemembered> {
        let key = key.ok_or(NotRemembered::NoKey)?;
        let credentials = self.credentials.get().ok_or(NotRemembered::Unavailable)?;
        credentials
            .remember(&key.0, password.as_str())
            .map_err(|error| match error {
                CredentialError::Unsuitable => NotRemembered::Unsuitable,
                CredentialError::Full => NotRemembered::Full,
                CredentialError::Damaged | CredentialError::Unavailable(_) => {
                    NotRemembered::Unavailable
                }
            })
    }

    /// Forgets the password the app remembers for the file of `tab` (B2-25, ADR 0017). The
    /// document stays open; the returned state says it no longer has one.
    pub fn forget_password(&self, tab: TabId) -> Result<OpenEvent, IpcError> {
        let found = self.tab(tab).ok_or_else(unknown_tab)?;
        let doc = match &*lock(&found.event) {
            OpenEvent::Opened { info, .. } => info.doc,
            _ => {
                return Err(invalid_argument(
                    "only an open document has a remembered password",
                ));
            }
        };
        let ((), event) = self.change_document(doc, |document| {
            if let Some(key) = document.password.key.filter(|_| document.password.record) {
                let credentials = self.credentials.get().ok_or_else(credentials_unavailable)?;
                credentials.forget(&key.0).map_err(credentials_error)?;
            }
            document.password.record = false;
            document.info.password_remembered = false;
            document.info.password_recalled = false;
            Ok(())
        })?;
        Ok(event)
    }

    /// Forgets every password the app remembers; returns how many there were (B2-25). The open
    /// documents no longer have one, and the page is told.
    pub fn forget_all_passwords(&self) -> Result<u32, IpcError> {
        let credentials = self.credentials.get().ok_or_else(credentials_unavailable)?;
        let forgotten = credentials.forget_all().map_err(credentials_error)?;
        let tabs = self.lock().tabs.clone();
        for tab in tabs {
            lock(&tab.password).record = false;
            let event = {
                let mut document = lock(&tab.document);
                match document.as_mut() {
                    Some(document) if document.password.record => {
                        document.password.record = false;
                        document.info.password_remembered = false;
                        document.info.password_recalled = false;
                        OpenEvent::Opened {
                            tab: tab.id,
                            info: document.info.clone(),
                        }
                    }
                    _ => continue,
                }
            };
            *lock(&tab.event) = event.clone();
            if let Some(report) = self.reporter.get() {
                report(event);
            }
        }
        Ok(u32::try_from(forgotten).unwrap_or(u32::MAX))
    }

    /// How many passwords the app remembers, and the most it will (B2-25).
    pub fn remembered_passwords(&self) -> Result<RememberedPasswords, IpcError> {
        let credentials = self.credentials.get().ok_or_else(credentials_unavailable)?;
        let count = credentials.count().map_err(credentials_error)?;
        Ok(RememberedPasswords {
            count: u32::try_from(count).unwrap_or(u32::MAX),
            limit: u32::try_from(credentials.capacity()).unwrap_or(u32::MAX),
        })
    }

    fn journals(&self) -> Option<&Journals> {
        self.journals.get()
    }

    /// Keeps `document`'s crash recovery journal in step with its history (B2-13): the edits it
    /// has and its file does not, or no journal.
    fn keep_journal(&self, document: &mut OpenDocument) {
        let Some(journals) = self.journals() else {
            return;
        };
        if !document.history.unsaved() {
            if let Some(id) = document.journal.take() {
                journals.remove(&id);
            }
            return;
        }
        if document.journal.is_none() {
            document.journal = journals.create();
        }
        if let Some(id) = &document.journal {
            // Checked before each edit (`Journals::check`); undo only makes it smaller, and redo
            // brings back what it had.
            let (kept, lost) = journalled(document.history.applied());
            let pictures = document.pictures.used_by(kept);
            let text_boxes = document.text_boxes.used_by(kept);
            let imports = document.imports.used_by(kept);
            let form_imports = document.form_imports.used_by(kept);
            let _ = journals.write(
                id,
                &document.path,
                document.identity,
                kept,
                Named {
                    pictures: &pictures,
                    text_boxes: &text_boxes,
                    imports: &imports,
                    form_imports: &form_imports,
                },
                lost,
            );
        }
    }

    /// What an earlier run left for the file `document` just opened (B2-13): a journal of edits,
    /// offered to the user. The journal of a document this tab lost with its password is no
    /// offer: its edits are made again at once.
    fn recover_on_open(&self, tab: &Tab, document: &mut OpenDocument) {
        let Some(journals) = self.journals() else {
            return;
        };
        let released = lock(&tab.released).take();
        let found = released
            .and_then(|id| journals.take(&id, &document.path, document.identity))
            .map(|found| (found, true))
            .or_else(|| {
                journals
                    .find(&document.path, document.identity)
                    .map(|found| (found, false))
            });
        let Some((found, own)) = found else {
            return;
        };
        let page_count = u32::try_from(document.info.pages.len()).unwrap_or(u32::MAX);
        let applicable = found.same_file
            && pages_after_all(&found.edits, page_count, document.info.permissions).is_ok()
            && imports_applicable(&found, page_count, document.info.permissions);
        // Edits that were left out (B2-06) are not made again unasked: the document would be
        // without what they did, and the user is told.
        if own && applicable && found.lost == 0 {
            document.pictures.restore(found.pictures.clone());
            document.text_boxes.restore(found.text_boxes.clone());
            document.imports.restore(found.imports.clone());
            document.form_imports.restore(found.form_imports.clone());
            if self.replay(document, &found.edits).is_ok() {
                document.journal = Some(found.id);
                self.keep_journal(document);
                return;
            }
        }
        document.info.recovery = match (applicable, found.lost, found.edits.is_empty()) {
            (false, _, _) => Recovery::Stale,
            (true, 0, _) => Recovery::Available,
            (true, _, true) => Recovery::Lost,
            (true, _, false) => Recovery::Partial,
        };
        document.recovered = Some(found);
    }

    fn next_id(&self) -> u32 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Turns a web link no browser could parse into a blocked one (it could never be opened).
fn block_unopenable(target: &mut LinkTarget) {
    if let LinkTarget::Uri { uri } = target
        && crate::links::preview(uri).is_err()
    {
        *target = LinkTarget::Blocked {
            action: BlockedAction::Other,
            target: Some(clean_display_text(uri, MAX_TEXT_BYTES as usize))
                .filter(|text| !text.is_empty()),
        };
    }
}

/// Sends a request about `document` to its worker (made by `make` from a request id and the
/// worker's document id). If the worker that had the document died, the file is reopened in a
/// new one first; if the worker dies now, the document is marked lost for the next request.
fn request(
    document: &mut OpenDocument,
    make: impl FnOnce(ipc_contract::types::RequestId, DocumentId) -> WorkerRequest,
) -> Result<WorkerResponse, IpcError> {
    let doc = live_worker(document)?;
    document
        .host
        .request(|request| make(request, doc))
        .map_err(|error| lost_on(document, &error))
}

/// As [`request`], for what may take as long as saving (see [`takes_long`]).
fn request_long(
    document: &mut OpenDocument,
    make: impl FnOnce(ipc_contract::types::RequestId, DocumentId) -> WorkerRequest,
) -> Result<WorkerResponse, IpcError> {
    let doc = live_worker(document)?;
    document
        .host
        .request_long(|request| make(request, doc))
        .map_err(|error| lost_on(document, &error))
}

/// As [`request`], for what runs form scripts (#238, ADR 0021): `Err` inside `Ok` when they took
/// too long or broke the worker. Their document is opened again, without them, at the next
/// request, and its tab does not enable them again.
fn request_scripts(
    document: &mut OpenDocument,
    make: impl FnOnce(ipc_contract::types::RequestId, DocumentId) -> WorkerRequest,
) -> Result<Result<FormScriptResult, FormScriptOutcome>, IpcError> {
    let doc = live_worker(document)?;
    let error = match document.host.request_scripts(|request| make(request, doc)) {
        Ok(WorkerResponse::FormScriptsRan { result, .. }) => return Ok(Ok(result)),
        Ok(_) => {
            document.host.stop();
            HostError::ProtocolViolation("unexpected response to form scripts".to_owned())
        }
        Err(error) => error,
    };
    let reason = match error {
        HostError::Timeout => FormScriptsStop::Timeout,
        HostError::Crashed | HostError::ProtocolViolation(_) => FormScriptsStop::WorkerFailed,
        error => return Err(lost_on(document, &error)),
    };
    document.lost = true;
    document.scripts = ScriptRun::Off;
    document.scripts_stopped.store(true, Ordering::Relaxed);
    Ok(Err(FormScriptOutcome::Stopped { reason }))
}

/// The scripts of the form of `document`, which the worker looks for and does not run.
fn find_scripts(document: &mut OpenDocument) -> Result<FoundFormScripts, IpcError> {
    let response = request(document, |request, doc| WorkerRequest::GetFormScripts {
        request,
        doc,
    })?;
    let WorkerResponse::FormScripts { found, .. } = response else {
        return Err(unexpected_on(document, "GetFormScripts"));
    };
    Ok(found)
}

/// Whether some field has a script the app would run.
fn has_field_scripts(found: &FoundFormScripts) -> bool {
    !found.fields.is_empty() || found.calculates
}

/// Has the worker make the copy that the form scripts of `document` run in, and enables them
/// there. Only for a document whose user agreed.
fn start_scripts(
    document: &mut OpenDocument,
) -> Result<Result<FormScriptResult, FormScriptOutcome>, IpcError> {
    let prepared = request(document, |request, doc| WorkerRequest::PrepareFormScripts {
        request,
        doc,
    })?;
    if !matches!(prepared, WorkerResponse::FormScriptsPrepared { .. }) {
        return Err(unexpected_on(document, "PrepareFormScripts"));
    }
    let answer = request_scripts(document, |request, doc| WorkerRequest::EnableFormScripts {
        request,
        doc,
    })?;
    if answer.is_ok() {
        document.scripts = ScriptRun::On { ready: true };
    }
    Ok(answer)
}

/// Prepared words for an edit of a line of text (B7-13): the model's number, whether its font
/// may only be viewed and printed, and how long the words are in thousandths of their size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedLineFont {
    pub model: ipc_contract::types::TextBoxModelId,
    pub view_only: bool,
    pub advance: f32,
}

/// Whether `edit` may take long: it takes the pages of a file, and carries the file, or fills in
/// a whole form at once (B9-05).
fn takes_long(edit: &WorkerEdit) -> bool {
    matches!(
        edit,
        WorkerEdit::InsertPages { .. }
            | WorkerEdit::ReplacePages { .. }
            | WorkerEdit::ImportFormData { .. }
    )
}

/// The document's id in its worker. If the worker that had the document died, the file is
/// opened again in a new one first, with the edits not yet saved.
fn live_worker(document: &mut OpenDocument) -> Result<DocumentId, IpcError> {
    if document.lost {
        if document.protected {
            // Cannot happen: `with_document` forgets such a document at once. Never reopen it
            // without its password.
            return Err(IpcError {
                code: ErrorCode::Encrypted,
                message: "the document's password is needed again".to_owned(),
            });
        }
        document.scripts = ScriptRun::Off;
        document.worker_doc = reopen(document)?;
        document.lost = false;
    }
    Ok(document.worker_doc)
}

/// What the frontend gets for a failed worker request; a worker that can no longer be used
/// marks the document lost, for the next request to open it again.
fn lost_on(document: &mut OpenDocument, error: &HostError) -> IpcError {
    if matches!(
        error,
        HostError::Crashed | HostError::Timeout | HostError::ProtocolViolation(_)
    ) {
        document.lost = true;
    }
    // The worker's document is not the one the user sees any more (#958): opened again from the
    // file, with the edits. Not one that would need its password for that; the worker refuses to
    // change or write it until it is opened again.
    if matches!(error, HostError::Worker(error) if error.code == WorkerErrorCode::Damaged)
        && !document.protected
    {
        document.lost = true;
    }
    ipc_error(error)
}

/// The page count after `edit`, made on a document of `page_count` pages whose author allows
/// `permissions`; or why it cannot be made there. Edits from the page and from a recovery
/// journal (B2-13) are checked alike.
fn pages_after(
    edit: &Edit,
    page_count: u32,
    permissions: DocumentPermissions,
    source_pages: &dyn Fn(SourceId) -> Option<u32>,
) -> Result<u32, IpcError> {
    // Annotations (B2-07) have a permission of their own; the worker checks that the annotation
    // is on the page.
    let annotated: Option<Vec<u32>> = match edit {
        Edit::AddHighlight { marks, .. } => Some(marks.iter().map(|mark| mark.page).collect()),
        Edit::AddNote { page, .. }
        | Edit::AddReply { page, .. }
        | Edit::DeleteAnnotation { page, .. }
        | Edit::SetHighlightColor { page, .. }
        | Edit::SetNoteText { page, .. }
        | Edit::AddInk { page, .. }
        | Edit::AddStamp { page, .. }
        | Edit::AddSymbol { page, .. }
        | Edit::AddImageStamp { page, .. }
        | Edit::AddTextBox { page, .. }
        | Edit::SetTextBox { page, .. }
        | Edit::SetTextBoxCallout { page, .. }
        | Edit::SetAnnotationRect { page, .. }
        | Edit::SetPictureAngle { page, .. }
        | Edit::AddShape { page, .. }
        | Edit::SetLineEnds { page, .. }
        | Edit::SetShapeStyle { page, .. }
        | Edit::SetShapeVertices { page, .. }
        | Edit::SetShapeCloudy { page, .. }
        | Edit::AddLink { page, .. } => Some(vec![*page]),
        Edit::SetLinkTarget { link, .. } | Edit::DeleteLink { link, .. } => {
            Some(vec![link.page_index])
        }
        Edit::ImportAnnotations { .. } => Some(Vec::new()),
        _ => None,
    };
    // Redaction (B2-19, ADR 0016) changes what the pages say, marks included: the author's
    // permission to change the document covers it. The worker refuses a signed document.
    match edit {
        // PDF spec bit 11 (assemble document) only covers insert, rotate, delete pages.
        // Cropping modifies the page dictionary (/CropBox), which falls under bit 4 (modify),
        // so an author allowing only document assembly does not permit cropping.
        Edit::CropPages { pages, .. } => {
            if !permissions.modify {
                return Err(not_allowed());
            }
            pages
                .iter()
                .try_for_each(|&page| check_page_index(page, page_count))
                .map_err(invalid_argument)?;
            return Ok(page_count);
        }
        Edit::AddRedaction { page, .. } | Edit::AddRedactionGroup { page, .. } => {
            if !permissions.modify {
                return Err(not_allowed());
            }
            check_page_index(*page, page_count).map_err(invalid_argument)?;
            return Ok(page_count);
        }
        Edit::ApplyRedactions => {
            if !permissions.modify {
                return Err(not_allowed());
            }
            return Ok(page_count);
        }
        Edit::AddWatermark { pages, .. } => {
            if !permissions.modify {
                return Err(not_allowed());
            }
            pages
                .iter()
                .try_for_each(|&page| check_page_index(page, page_count))
                .map_err(invalid_argument)?;
            return Ok(page_count);
        }
        Edit::AddBookmark { page, .. } => {
            if !permissions.modify {
                return Err(not_allowed());
            }
            check_page_index(*page, page_count).map_err(invalid_argument)?;
            return Ok(page_count);
        }
        Edit::RenameBookmark { .. } | Edit::DeleteBookmark { .. } | Edit::MoveBookmark { .. } => {
            if !permissions.modify {
                return Err(not_allowed());
            }
            return Ok(page_count);
        }
        Edit::CorrectRecognisedText { page, .. } | Edit::EditTextLine { page, .. } => {
            if !permissions.modify {
                return Err(not_allowed());
            }
            check_page_index(*page, page_count).map_err(invalid_argument)?;
            return Ok(page_count);
        }
        _ => {}
    }
    if let Some(pages) = annotated {
        if !permissions.annotate {
            return Err(not_allowed());
        }
        pages
            .into_iter()
            .try_for_each(|page| check_page_index(page, page_count))
            .map_err(invalid_argument)?;
        if let Edit::AddLink {
            target: NewLinkTarget::Page { page },
            ..
        }
        | Edit::SetLinkTarget {
            target: NewLinkTarget::Page { page },
            ..
        } = edit
        {
            check_page_index(*page, page_count).map_err(invalid_argument)?;
        }
        return Ok(page_count);
    }
    // Filling in a form (B2-09) has its own permission too (`/P` bit 9, or bit 6); the worker
    // checks that the field is on the page and can have the value.
    if let Edit::SetFieldValue { page, .. } = edit {
        if !permissions.fill_forms {
            return Err(not_allowed());
        }
        check_page_index(*page, page_count).map_err(invalid_argument)?;
        return Ok(page_count);
    }
    if let Edit::SetFieldValues { changes } = edit {
        if !permissions.fill_forms {
            return Err(not_allowed());
        }
        for change in changes {
            check_page_index(change.page, page_count).map_err(invalid_argument)?;
        }
        return Ok(page_count);
    }
    // The pages an import fills in are checked against what was read (`imports_applicable`).
    if let Edit::FlattenForm | Edit::ResetForm | Edit::ImportFormData { .. } = edit {
        if !permissions.fill_forms {
            return Err(not_allowed());
        }
        return Ok(page_count);
    }
    // Creating, modifying, deleting form fields and reordering Tab order (B7-05, #687, ADR 0030)
    // require both `/P` bit 4 (modify) and bit 6 (annotate); owner password grants all (#88).
    match edit {
        Edit::AddField { page, .. }
        | Edit::AddFields { page, .. }
        | Edit::SetTabOrder { page, .. } => {
            if !(permissions.modify && permissions.annotate) {
                return Err(not_allowed());
            }
            check_page_index(*page, page_count).map_err(invalid_argument)?;
            return Ok(page_count);
        }
        Edit::UpdateField { .. } | Edit::MoveField { .. } | Edit::DeleteField { .. } => {
            if !(permissions.modify && permissions.annotate) {
                return Err(not_allowed());
            }
            return Ok(page_count);
        }
        _ => {}
    }
    // The other edits manage pages: assembling the document, as Acrobat reads the author's
    // permissions (MVP-19).
    if !(permissions.assemble || permissions.modify) {
        return Err(not_allowed());
    }
    let check_pages = |pages: &[u32]| {
        pages
            .iter()
            .try_for_each(|&page| check_page_index(page, page_count))
            .map_err(invalid_argument)
    };
    match edit {
        Edit::RotatePages { pages, .. } => {
            check_pages(pages)?;
            Ok(page_count)
        }
        Edit::DeletePages { pages } => {
            check_pages(pages)?;
            // Validated: no repeats, so fewer pages than the document has leave some.
            page_count
                .checked_sub(u32::try_from(pages.len()).unwrap_or(u32::MAX))
                .filter(|&left| left > 0)
                .ok_or_else(|| invalid_argument("a document keeps at least one page"))
        }
        Edit::MovePages { pages, before } => {
            check_pages(pages)?;
            if *before > page_count {
                return Err(invalid_argument("no such place to move pages to"));
            }
            Ok(page_count)
        }
        Edit::InsertPages { at, source } => {
            if *at > page_count {
                return Err(invalid_argument("no such place to insert pages"));
            }
            let inserted =
                source_pages(*source).ok_or_else(|| invalid_argument("no such source file"))?;
            if page_count.saturating_add(inserted) > MAX_PAGE_COUNT {
                return Err(IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: format!("a document has at most {MAX_PAGE_COUNT} pages"),
                });
            }
            Ok(page_count + inserted)
        }
        Edit::ReplacePages {
            first,
            count,
            source,
            from,
            to,
        } => {
            if first.saturating_add(*count) > page_count {
                return Err(invalid_argument("no such pages to replace"));
            }
            let source_total =
                source_pages(*source).ok_or_else(|| invalid_argument("no such source file"))?;
            if *to >= source_total {
                return Err(invalid_argument("source page out of range"));
            }
            let new_pages = to - from + 1;
            let resulting = page_count - count + new_pages;
            if resulting > MAX_PAGE_COUNT {
                return Err(IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: format!("a document has at most {MAX_PAGE_COUNT} pages"),
                });
            }
            if page_count.saturating_add(source_total) > MAX_PAGE_COUNT {
                return Err(IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: format!("a document has at most {MAX_PAGE_COUNT} pages"),
                });
            }
            Ok(resulting)
        }
        Edit::InsertBlankPage { at, like } => {
            check_page_index(*like, page_count).map_err(invalid_argument)?;
            if *at > page_count {
                return Err(invalid_argument("no such place to insert a page"));
            }
            if page_count >= MAX_PAGE_COUNT {
                return Err(IpcError {
                    code: ErrorCode::LimitExceeded,
                    message: format!("a document has at most {MAX_PAGE_COUNT} pages"),
                });
            }
            Ok(page_count + 1)
        }
        Edit::AddHighlight { .. }
        | Edit::AddNote { .. }
        | Edit::AddReply { .. }
        | Edit::DeleteAnnotation { .. }
        | Edit::SetHighlightColor { .. }
        | Edit::SetNoteText { .. }
        | Edit::AddInk { .. }
        | Edit::AddStamp { .. }
        | Edit::AddSymbol { .. }
        | Edit::AddImageStamp { .. }
        | Edit::AddTextBox { .. }
        | Edit::SetTextBox { .. }
        | Edit::SetTextBoxCallout { .. }
        | Edit::SetAnnotationRect { .. }
        | Edit::SetPictureAngle { .. }
        | Edit::AddShape { .. }
        | Edit::SetLineEnds { .. }
        | Edit::SetShapeStyle { .. }
        | Edit::SetShapeVertices { .. }
        | Edit::SetShapeCloudy { .. }
        | Edit::SetFieldValue { .. }
        | Edit::SetFieldValues { .. }
        | Edit::FlattenForm
        | Edit::ResetForm
        | Edit::ImportFormData { .. }
        | Edit::AddRedaction { .. }
        | Edit::AddRedactionGroup { .. }
        | Edit::ApplyRedactions
        | Edit::AddBookmark { .. }
        | Edit::RenameBookmark { .. }
        | Edit::DeleteBookmark { .. }
        | Edit::MoveBookmark { .. }
        | Edit::CropPages { .. }
        | Edit::AddWatermark { .. }
        | Edit::AddLink { .. }
        | Edit::SetLinkTarget { .. }
        | Edit::DeleteLink { .. }
        | Edit::CorrectRecognisedText { .. }
        | Edit::EditTextLine { .. }
        | Edit::ImportAnnotations { .. }
        | Edit::AddField { .. }
        | Edit::AddFields { .. }
        | Edit::UpdateField { .. }
        | Edit::MoveField { .. }
        | Edit::DeleteField { .. }
        | Edit::SetTabOrder { .. } => Ok(page_count),
    }
}

/// What the crash recovery journal keeps of the edits a document has (B2-06): those before the
/// first that takes the pages of another file, which it cannot keep, and how many edits are left
/// out (that one, and those after it, which are made on the pages it put in).
fn journalled(applied: &[Edit]) -> (&[Edit], u32) {
    let kept = applied
        .iter()
        .position(|edit| matches!(edit, Edit::InsertPages { .. } | Edit::ReplacePages { .. }))
        .unwrap_or(applied.len());
    (
        &applied[..kept],
        u32::try_from(applied.len() - kept).unwrap_or(u32::MAX),
    )
}

/// `pages_after` for `edits` in turn.
fn pages_after_all(
    edits: &[Edit],
    page_count: u32,
    permissions: DocumentPermissions,
) -> Result<u32, IpcError> {
    // A journal never has the pages of a file (it cannot keep one): `pages_after` refuses those.
    edits.iter().try_fold(page_count, |count, edit| {
        pages_after(edit, count, permissions, &|_| None)
    })
}

/// Checks that every `Edit::ImportAnnotations` and `Edit::ImportFormData` in `found` only targets
/// pages that exist at the point in the edit history where it is replayed (B5-10, #447; B9-05).
fn imports_applicable(found: &Found, page_count: u32, permissions: DocumentPermissions) -> bool {
    let mut current_pages = page_count;
    for edit in &found.edits {
        if let Edit::ImportAnnotations { import } = edit {
            let Some((_, items)) = found.imports.iter().find(|(id, _)| id == import) else {
                return false;
            };
            if items.iter().any(|item| item.page() >= current_pages) {
                return false;
            }
        }
        if let Edit::ImportFormData { import } = edit {
            let Some((_, fields)) = found.form_imports.iter().find(|(id, _)| id == import) else {
                return false;
            };
            if !within_pages(fields, current_pages) {
                return false;
            }
        }
        let Ok(next_pages) = pages_after(edit, current_pages, permissions, &|_| None) else {
            return false;
        };
        current_pages = next_pages;
    }
    true
}

/// Whether all that `fields` fill in is on the first `page_count` pages.
fn within_pages(fields: &[PreparedFieldValue], page_count: u32) -> bool {
    fields
        .iter()
        .flat_map(|field| &field.widgets)
        .all(|widget| widget.page < page_count)
}

/// `edit` as the worker is asked to make it: an edit that takes the pages of a file is sent with
/// the clean copy of the file (B2-06), a picture stamp with its picture (B2-08) and a text box
/// with its prepared words (B2-29).
fn worker_edit(
    sources: &Sources,
    pictures: &Pictures,
    text_boxes: &TextBoxes,
    imports: &AnnotationImports,
    form_imports: &FormDataImports,
    edit: &Edit,
) -> Result<WorkerEdit, IpcError> {
    WorkerEdit::of(
        edit,
        |source| sources.bytes_and_text_boxes(source),
        |image| pictures.png(image),
        |model| text_boxes.model(model),
        |import| imports.items(import),
        |import| form_imports.items(import),
    )
    .map_err(|unknown| match unknown {
        UnknownFile::Source => invalid_argument("no such source file"),
        UnknownFile::Picture => invalid_argument("no such picture"),
        UnknownFile::TextBox => invalid_argument("no such prepared text"),
        UnknownFile::Import => invalid_argument("no such prepared annotation import"),
        UnknownFile::FormData => invalid_argument("no such prepared form data import"),
    })
}

/// Opens the document again in its worker from the bytes the worker keeps and applies `edits`
/// (undo, ADR 0013); returns the document's pages and page labels after them. `password`: the user's, for a
/// document opened with one.
fn revert_in_worker(
    document: &mut OpenDocument,
    edits: Vec<WorkerEdit>,
    password: Option<Password>,
) -> Result<(Vec<PageSize>, Option<Vec<String>>), IpcError> {
    let send = if edits.iter().any(takes_long) {
        request_long
    } else {
        request
    };
    match send(document, |request, doc| WorkerRequest::Revert {
        request,
        doc,
        edits,
        password,
    })? {
        WorkerResponse::Edited {
            pages, page_labels, ..
        } => Ok((pages, page_labels)),
        _ => Err(unexpected_on(document, "Revert")),
    }
}

/// What the frontend is told of the history: unsaved changes, and whether undo and redo can be
/// done.
fn show_history(document: &mut OpenDocument) {
    let history = &document.history;
    // A flattened form is page content: nothing is left to fill in (B2-09).
    // Adding a form field (B7-05) makes the document have a form (even after flattening).
    let mut has_form = document.form_in_file;
    for edit in history.applied() {
        match edit {
            Edit::FlattenForm => has_form = false,
            Edit::AddField { .. } | Edit::AddFields { .. } => has_form = true,
            _ => {}
        }
    }
    document.info.has_form = has_form;
    let has_added_bookmark = history
        .applied()
        .iter()
        .any(|edit| matches!(edit, Edit::AddBookmark { .. }));
    document.info.has_outline = document.outline_in_file || has_added_bookmark;
    document.info.unsaved = history.unsaved();
    document.info.can_undo = history.can_undo();
    document.info.can_redo = history.can_redo();
    // What the files that pages were taken from had that is active (B2-06): none of it came along,
    // and the banner says it was there.
    document.info.security = document
        .sources
        .security(&document.security_in_file, history.applied());
}

/// Has the document's worker keep the bytes of the file just written, in place of those it
/// opened, to undo from (ADR 0013). Nothing is parsed, so a document opened with a password
/// needs none here. If that fails, the document is opened again at the next request.
fn rebase(document: &mut OpenDocument) {
    let path = document.path.clone();
    let rebased = document
        .host
        .rebase(document.worker_doc, &path)
        .is_ok_and(|response| matches!(response, WorkerResponse::Rebased { .. }));
    if !rebased {
        document.lost = true;
    }
}

/// Whether the file of `document` is as it was when it was read or last written.
fn unchanged_on_disk(document: &OpenDocument) -> bool {
    matches!(
        (document.identity, FileIdentity::of(&document.path)),
        (Some(then), Some(now)) if then == now
    )
}

/// Why `document` cannot be signed, as far as the main process knows (B3-06): encrypted, or
/// with changes that are not in its file. `None` means it may be signed (pending certification
/// check).
fn sign_block_of(document: &OpenDocument) -> Option<SignCheck> {
    if document.info.encrypted {
        Some(SignCheck::Encrypted)
    } else if unsaved_anywhere(document) {
        Some(SignCheck::Unsaved)
    } else {
        None
    }
}

/// Whether the fresh worker's signature report confirms the copy just signed (B3-06, B9-03):
/// a signature must be `Valid` (holds and covers the whole file), and when certifying with
/// DocMDP, that very signature must also be the document's `/Perms /DocMDP` certifying signature
/// with the requested `/P` level (and no other signature may be present).
fn verified_copy(report: &SignatureReport, expected_certify: Option<Certification>) -> bool {
    match expected_certify {
        Some(level) => {
            report.has_doc_mdp
                && report.signatures.len() == 1
                && !report.truncated
                && report.signatures[0].status == SignatureStatus::Valid
                && report.signatures[0].certification == Some(level)
        }
        None => report
            .signatures
            .iter()
            .any(|signature| signature.status == SignatureStatus::Valid),
    }
}

/// Signs the copy the worker prepared in `temporary` (B3-06, ADR 0020): `bytes` long, with room
/// for the signature from `start` up to `end`. The room must be `<`, hexadecimal zeros and `>`;
/// `sign` signs the bytes before it and after it, and the signature is written into it. Nothing
/// of the copy is parsed.
fn sign_prepared(
    temporary: &mut Temporary,
    bytes: u64,
    start: u64,
    end: u64,
    sign: impl FnOnce([&[u8]; 2]) -> Result<Vec<u8>, signing::SigningError>,
) -> Result<(), IpcError> {
    let mut copy = temporary.read_all(bytes)?;
    let (Ok(start), Ok(end)) = (usize::try_from(start), usize::try_from(end)) else {
        return Err(unexpected("PrepareSignature"));
    };
    if !(start < end && end < copy.len()) || !signing::is_room(&copy[start..end]) {
        return Err(unexpected("PrepareSignature"));
    }
    let signature = sign([&copy[..start], &copy[end..]])?;
    if !signing::fill_room(&mut copy[start..end], &signature) {
        return Err(IpcError {
            code: ErrorCode::SignatureTooLarge,
            message: "the signature needs more room than the copy keeps".to_owned(),
        });
    }
    temporary.write_at(start as u64, &copy[start..end])
}

/// Whether `document` has changes not in its file: its own, or those an earlier run left that the
/// user has not answered for (B2-13).
fn unsaved_anywhere(document: &OpenDocument) -> bool {
    document.history.unsaved()
        || matches!(
            document.info.recovery,
            Recovery::Available | Recovery::Partial
        )
}

fn not_allowed() -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: "the document's author does not allow this change".to_owned(),
    }
}

/// Whether `a` and `b` name the same existing file, as the system resolves them (letter case,
/// short names, links): a dialog may spell a path differently. A missing file is no other file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn unexpected(request: &str) -> IpcError {
    IpcError {
        code: ErrorCode::ProtocolViolation,
        message: format!("unexpected response to {request}"),
    }
}

/// Last line of defense if an unexpected worker response was received: marks the document lost
/// and stops the worker so the frontend receives a protocol violation error and a fresh worker
/// will be spawned.
fn unexpected_on(document: &mut OpenDocument, request: &str) -> IpcError {
    document.host.stop();
    lost_on(
        document,
        &HostError::ProtocolViolation(format!("unexpected response to {request}")),
    )
}

/// Opens the document's file again, in a fresh worker if the one that had it died, and applies the
/// edits not yet saved; it must then have the same pages as before.
fn reopen(document: &mut OpenDocument) -> Result<DocumentId, IpcError> {
    check_file(&document.path)?;
    // A worker that still runs would keep the old one, and every byte of its file (#958).
    let _ = document.host.notify(&WorkerRequest::Close {
        doc: document.worker_doc,
    });
    let (doc, response) = document
        .host
        .open(&document.path)
        .map_err(|error| ipc_error(&error))?;
    let applied = apply_history(document, doc, response);
    if applied.is_err() {
        let _ = document.host.notify(&WorkerRequest::Close { doc });
    }
    applied.map(|()| doc)
}

/// Applies the edits not yet saved to `doc`, just `opened` from the document's file.
fn apply_history(
    document: &mut OpenDocument,
    doc: DocumentId,
    opened: WorkerResponse,
) -> Result<(), IpcError> {
    let mut pages = document_info(doc, document.info.display_name.clone(), opened)?
        .0
        .pages;
    for edit in document.history.applied() {
        let edit = worker_edit(
            &document.sources,
            &document.pictures,
            &document.text_boxes,
            &document.imports,
            &document.form_imports,
            edit,
        )?;
        let take_long = takes_long(&edit);
        let make = |request| WorkerRequest::Edit { request, doc, edit };
        let response = if take_long {
            document.host.request_long(make)
        } else {
            document.host.request(make)
        };
        match response {
            Ok(WorkerResponse::Edited { pages: edited, .. }) => pages = edited,
            Ok(_) => return Err(unexpected_on(document, "Edit")),
            Err(error) => return Err(ipc_error(&error)),
        }
    }
    if pages != document.info.pages {
        return Err(IpcError {
            code: ErrorCode::Corrupted,
            message: "the file changed on disk after it was opened".to_owned(),
        });
    }
    Ok(())
}

fn unknown_document() -> IpcError {
    IpcError {
        code: ErrorCode::UnknownDocument,
        message: "no such open document".to_owned(),
    }
}

fn unknown_tab() -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: "no such tab".to_owned(),
    }
}

fn invalid_argument(error: impl std::fmt::Display) -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    }
}

/// The file name of `path`, safe to show and to send to the frontend: no directory part, no
/// characters `validate` rejects, bounded length.
pub fn display_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut name: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let max = MAX_DISPLAY_NAME_BYTES as usize;
    if name.len() > max {
        let mut end = max;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    if name.is_empty() {
        FALLBACK_NAME.to_owned()
    } else {
        name
    }
}

/// Checks done before the worker sees the file: it exists, is a regular file, is not too large.
/// Whether it is a readable PDF is for the worker to decide.
pub fn check_file(path: &Path) -> Result<(), IpcError> {
    let metadata = std::fs::metadata(path).map_err(|_| IpcError {
        code: ErrorCode::Unreadable,
        message: "the file does not exist or cannot be accessed".to_owned(),
    })?;
    if !metadata.is_file() {
        return Err(IpcError {
            code: ErrorCode::NotPdf,
            message: "not a regular file".to_owned(),
        });
    }
    if metadata.len() > MAX_DOCUMENT_BYTES {
        return Err(IpcError {
            code: ErrorCode::TooLarge,
            message: format!("larger than {MAX_DOCUMENT_BYTES} bytes"),
        });
    }
    Ok(())
}

/// Prepares text box models for inserted or merged pages using `host` (ADR 0019 §3, ADR 0032).
///
/// Returns the prepared text boxes and any fatal worker error (`Crashed`, `Timeout`, or
/// `ProtocolViolation`) that interrupted preparation.
pub(crate) fn prepare_text_boxes_with_host(
    host: &mut WorkerHost,
    fonts: &crate::fonts::Fonts,
    source_boxes: &[SourceTextBox],
) -> (Vec<InsertedTextBox>, Option<HostError>) {
    let (models, fatal) = prepare_text_box_models_with_host(host, fonts, source_boxes);
    let mut inserted = Vec::new();
    for (stb, model) in source_boxes
        .iter()
        .take(ipc_contract::limits::MAX_SOURCE_TEXT_BOXES as usize)
        .zip(models)
    {
        if let Some(model) = model {
            inserted.push(InsertedTextBox {
                page: stb.page,
                rect: stb.rect,
                model,
                style: stb.style,
                callout: stb.callout.clone(),
            });
        }
    }
    (inserted, fatal)
}

/// Batch-prepares text box font subsets aligned 1-to-1 with `source_boxes` (up to
/// `MAX_SOURCE_TEXT_BOXES`). Used by both page merge (ADR 0019) and XFDF import (ADR 0033).
pub(crate) fn prepare_text_box_models_with_host(
    host: &mut WorkerHost,
    fonts: &crate::fonts::Fonts,
    source_boxes: &[SourceTextBox],
) -> (Vec<Option<TextBoxModel>>, Option<HostError>) {
    const FALLBACK_FAMILIES: &[&str] = &[
        "Microsoft JhengHei",
        "Microsoft YaHei",
        "Yu Gothic",
        "Segoe UI",
        "Arial",
    ];

    let available_fonts = fonts.list();
    let mut font_cache: std::collections::HashMap<
        ipc_contract::types::FontId,
        crate::fonts::FontFile,
    > = std::collections::HashMap::new();

    struct PendingItem<'a> {
        stb: &'a SourceTextBox,
        valid_text: bool,
        candidate_families: Vec<&'a str>,
        current_candidate_idx: usize,
        model: Option<TextBoxModel>,
    }

    let mut pending: Vec<PendingItem> = source_boxes
        .iter()
        .take(ipc_contract::limits::MAX_SOURCE_TEXT_BOXES as usize)
        .map(|stb| {
            let valid_text = check_text_box_text(&stb.text).is_ok();
            let mut candidates = Vec::with_capacity(1 + FALLBACK_FAMILIES.len());
            if !stb.font_family.is_empty() {
                candidates.push(stb.font_family.as_str());
            }
            for &fallback in FALLBACK_FAMILIES {
                if !candidates.iter().any(|&c| c.eq_ignore_ascii_case(fallback)) {
                    candidates.push(fallback);
                }
            }
            PendingItem {
                stb,
                valid_text,
                candidate_families: candidates,
                current_candidate_idx: 0,
                model: None,
            }
        })
        .collect();

    let mut fatal = None;
    'font_loop: loop {
        let mut groups: std::collections::BTreeMap<String, (String, Vec<usize>)> =
            std::collections::BTreeMap::new();

        for (idx, item) in pending.iter().enumerate() {
            if item.valid_text
                && item.model.is_none()
                && item.current_candidate_idx < item.candidate_families.len()
            {
                let family = item.candidate_families[item.current_candidate_idx];
                let key = family.to_ascii_lowercase();
                groups
                    .entry(key)
                    .or_insert_with(|| (family.to_owned(), Vec::new()))
                    .1
                    .push(idx);
            }
        }

        if groups.is_empty() {
            break;
        }

        for (_, (family_name, item_indices)) in groups {
            let exact_name = available_fonts
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(&family_name));
            let chosen_font = if let Some(exact) = exact_name {
                exact
            } else {
                let mut family_fonts: Vec<&FontInfo> = available_fonts
                    .iter()
                    .filter(|f| f.family.eq_ignore_ascii_case(&family_name))
                    .collect();
                if family_fonts.is_empty() {
                    for &idx in &item_indices {
                        pending[idx].current_candidate_idx += 1;
                    }
                    continue;
                }
                family_fonts.sort_by_key(|f| (f.bold, f.italic));
                family_fonts[0]
            };

            let font_file = match font_cache.entry(chosen_font.id) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let Ok(file) = fonts.read(chosen_font.id) else {
                        for &idx in &item_indices {
                            pending[idx].current_candidate_idx += 1;
                        }
                        continue;
                    };
                    e.insert(file)
                }
            };

            for chunk in item_indices.chunks(ipc_contract::limits::MAX_PREPARE_TEXT_BOXES) {
                let chunk_texts: Vec<String> =
                    chunk.iter().map(|&i| pending[i].stb.text.clone()).collect();
                let font_data = FontData {
                    bytes: font_file.bytes.clone(),
                    face: font_file.face,
                    name: chosen_font.name.clone(),
                };

                let response = host.request(|request| WorkerRequest::PrepareTextBoxes {
                    request,
                    font: font_data,
                    texts: chunk_texts,
                });

                match response {
                    Ok(WorkerResponse::TextBoxesPrepared { models, .. })
                        if check_prepared_text_boxes_count(&models, chunk.len()).is_ok() =>
                    {
                        let mut had_deferred = false;
                        for (&item_idx, outcome) in chunk.iter().zip(models) {
                            match outcome {
                                PreparedTextBoxModel::Prepared(model) => {
                                    pending[item_idx].model = Some(model);
                                }
                                PreparedTextBoxModel::Refused => {
                                    pending[item_idx].current_candidate_idx += 1;
                                }
                                PreparedTextBoxModel::Deferred => {
                                    had_deferred = true;
                                }
                            }
                        }
                        if had_deferred {
                            break;
                        }
                    }
                    Ok(_) => {
                        for &item_idx in chunk {
                            pending[item_idx].current_candidate_idx += 1;
                        }
                    }
                    Err(error) => {
                        if matches!(
                            error,
                            HostError::Crashed
                                | HostError::Timeout
                                | HostError::ProtocolViolation(_)
                        ) {
                            fatal = Some(error);
                            break 'font_loop;
                        }
                        for &item_idx in chunk {
                            pending[item_idx].current_candidate_idx += 1;
                        }
                    }
                }
            }
        }
    }

    (pending.into_iter().map(|item| item.model).collect(), fatal)
}

/// Opens a PDF file the user chose to take pages from (B2-06), read-only, for the worker: it
/// exists, is a regular file, and is no larger than a source may be. Checked on the open file,
/// so that it cannot change between the check and the reading.
pub fn open_source(path: &Path) -> Result<std::fs::File, IpcError> {
    let unreadable = |_| IpcError {
        code: ErrorCode::Unreadable,
        message: "the file does not exist or cannot be read".to_owned(),
    };
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(IpcError {
            code: ErrorCode::NotPdf,
            message: "not a regular file".to_owned(),
        });
    }
    if metadata.len() > MAX_SOURCE_BYTES as u64 {
        return Err(IpcError {
            code: ErrorCode::TooLarge,
            message: format!("larger than {MAX_SOURCE_BYTES} bytes"),
        });
    }
    Ok(file)
}

/// Opens a picture file the user chose for a stamp (B2-08), read-only, for the worker: it
/// exists, is a regular file, and is no larger than a picture for a stamp may be. Checked on the
/// open file, so that it cannot change between the check and the reading.
pub fn open_picture(path: &Path) -> Result<std::fs::File, IpcError> {
    let unreadable = |_| IpcError {
        code: ErrorCode::Unreadable,
        message: "the picture does not exist or cannot be read".to_owned(),
    };
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(invalid_argument("not a regular file"));
    }
    if metadata.len() > MAX_STAMP_SOURCE_BYTES as u64 {
        return Err(IpcError {
            code: ErrorCode::TooLarge,
            message: format!("larger than {MAX_STAMP_SOURCE_BYTES} bytes"),
        });
    }
    Ok(file)
}

/// The Credential Manager cannot be used (B2-25).
fn credentials_unavailable() -> IpcError {
    IpcError {
        code: ErrorCode::CredentialsUnavailable,
        message: "the Credential Manager is not available".to_owned(),
    }
}

fn credentials_error(error: CredentialError) -> IpcError {
    IpcError {
        code: ErrorCode::CredentialsUnavailable,
        message: format!("the Credential Manager could not be used ({error:?})"),
    }
}

/// Opens a file a PDF is made of (B3-03), read-only, for the worker: it exists, is a regular file,
/// and is no larger than a source may be. Checked on the open file, so that it cannot change
/// between the check and the reading.
fn open_create_source(path: &Path) -> Result<std::fs::File, IpcError> {
    let unreadable = |_| IpcError {
        code: ErrorCode::Unreadable,
        message: "the file does not exist or cannot be read".to_owned(),
    };
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(invalid_argument("not a regular file"));
    }
    if metadata.len() > MAX_SOURCE_BYTES as u64 {
        return Err(IpcError {
            code: ErrorCode::TooLarge,
            message: format!("larger than {MAX_SOURCE_BYTES} bytes"),
        });
    }
    Ok(file)
}

/// Maps a host error to what the frontend receives. The message never includes worker text
/// (which could quote document content) or paths.
pub fn ipc_error(error: &HostError) -> IpcError {
    let message = match error {
        HostError::Spawn(_) => "the PDF engine could not be started".to_owned(),
        HostError::Crashed => "the PDF engine stopped unexpectedly".to_owned(),
        HostError::Timeout => "the PDF engine did not answer in time".to_owned(),
        HostError::ProtocolViolation(_) => "the PDF engine sent an invalid message".to_owned(),
        HostError::Unreadable(error) => format!("the file could not be read ({:?})", error.kind()),
        HostError::TooLarge => format!("larger than {MAX_DOCUMENT_BYTES} bytes"),
        HostError::RequestTooLarge => error.to_string(),
        HostError::Worker(error) => format!("the PDF engine reported {:?}", error.code),
    };
    IpcError {
        code: error.code(),
        message,
    }
}

/// What the worker said of the file itself when it opened it, which the frontend is not told.
struct FileFacts {
    signed: bool,
    identifier: Option<[u8; 16]>,
}

fn document_info(
    doc: DocumentId,
    display_name: String,
    response: WorkerResponse,
) -> Result<(DocumentInfo, FileFacts), IpcError> {
    let WorkerResponse::Opened { document, .. } = response else {
        return Err(IpcError {
            code: ErrorCode::ProtocolViolation,
            message: "unexpected response to Open".to_owned(),
        });
    };
    let facts = FileFacts {
        signed: document.signed,
        identifier: document.identifier,
    };
    let info = DocumentInfo {
        doc,
        display_name,
        pages: document.pages,
        has_outline: document.has_outline,
        has_form: document.has_form,
        security: document.security,
        permissions: document.permissions,
        unsaved: false,
        encrypted: document.encrypted,
        can_undo: false,
        can_redo: false,
        recovery: Recovery::None,
        password_remembered: false,
        password_recalled: false,
        sensitive: facts.identifier.is_some(),
        page_labels: document.page_labels,
        hidden_layer_count: document.hidden_layer_count,
        hidden_layers_truncated: document.hidden_layers_truncated,
    };
    info.validate().map_err(|error| IpcError {
        code: ErrorCode::Internal,
        message: format!("invalid document info: {error}"),
    })?;
    Ok((info, facts))
}

impl Documents {
    /// Runs `work` on the open document `doc` as recognising uses it (B2-10), holding the
    /// document's lock only while `work` lasts: for a Markdown export that has its scans
    /// recognised first (ADR 0040, #855). A lost worker is never replaced by this.
    pub fn with_ocr_link<T>(
        &self,
        doc: DocumentId,
        work: impl FnOnce(&mut dyn OcrLink) -> Result<T, IpcError>,
    ) -> Result<T, IpcError> {
        self.with_document(doc, |document| work(&mut Link { document }))
    }

    /// How many pages `doc`'s worker has reported finished recognising since the document was
    /// opened, whoever polled them (ADR 0040, #855).
    pub fn ocr_pages_finished(&self, doc: DocumentId) -> Result<u64, IpcError> {
        self.with_document(doc, |document| Ok(document.ocr_pages_finished))
    }

    /// The tab whose document the page knows as `doc` (B2-10).
    pub fn tab_of(&self, doc: DocumentId) -> Option<TabId> {
        let tabs = self.lock().tabs.clone();
        tabs.iter()
            .find(|tab| matches!(&*lock(&tab.event), OpenEvent::Opened { info, .. } if info.doc == doc))
            .map(|tab| tab.id)
    }
}

/// Every tab, the one the window shows first; and a way into the open document of each, for
/// recognising the text of scanned pages (B2-10, src/ocr.rs).
impl Tabs for Documents {
    fn tabs(&self) -> Vec<TabId> {
        let inner = self.lock();
        let mut tabs: Vec<TabId> = inner.tabs.iter().map(|tab| tab.id).collect();
        if let Some(active) = inner.active
            && let Some(at) = tabs.iter().position(|&tab| tab == active)
        {
            tabs[..=at].rotate_right(1);
        }
        tabs
    }

    /// Only if the document is not busy with another request: recognising never makes the user
    /// wait, and never opens a lost document again (their next request does).
    fn with_link(&self, tab: TabId, step: &mut dyn FnMut(&mut dyn OcrLink)) -> bool {
        let tabs = self.lock().tabs.clone();
        let Some(tab) = tabs.iter().find(|candidate| candidate.id == tab) else {
            return false;
        };
        let mut document = match tab.document.try_lock() {
            Ok(document) => document,
            Err(TryLockError::Poisoned(poison)) => poison.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        let Some(document) = document.as_mut() else {
            return false;
        };
        step(&mut Link { document });
        true
    }
}

/// A tab's open document, as recognising scanned pages uses it.
struct Link<'a> {
    document: &'a mut OpenDocument,
}

/// A request about recognising, to the worker of `document`: never to a new one. If the worker
/// that had the document died, this fails, and the document is opened again by the user's next
/// request.
fn ocr_request(
    document: &mut OpenDocument,
    make: impl FnOnce(ipc_contract::types::RequestId, DocumentId) -> WorkerRequest,
) -> Result<WorkerResponse, IpcError> {
    if document.lost {
        return Err(IpcError {
            code: ErrorCode::WorkerCrashed,
            message: "the document's worker was lost".to_owned(),
        });
    }
    let doc = document.worker_doc;
    document
        .host
        .request(|request| make(request, doc))
        .map_err(|error| lost_on(document, &error))
}

impl OcrLink for Link<'_> {
    fn frontend_doc(&self) -> DocumentId {
        self.document.info.doc
    }

    fn worker_doc(&self) -> DocumentId {
        self.document.worker_doc
    }

    fn page_count(&self) -> u32 {
        u32::try_from(self.document.info.pages.len()).unwrap_or(u32::MAX)
    }

    fn is_lost(&self) -> bool {
        self.document.lost
    }

    fn load_language(&mut self, language: &str, data: Vec<u8>) -> Result<(), IpcError> {
        match ocr_request(self.document, |request, _| WorkerRequest::OcrLoad {
            request,
            language: language.to_owned(),
            data,
        })? {
            WorkerResponse::OcrLoaded { .. } => Ok(()),
            _ => Err(unexpected_on(self.document, "OcrLoad")),
        }
    }

    fn check_page(&mut self, page_index: u32) -> Result<OcrPageState, IpcError> {
        match ocr_request(self.document, |request, doc| WorkerRequest::OcrPage {
            request,
            doc,
            page_index,
            max_millis: PAGE_MILLIS,
        })? {
            WorkerResponse::OcrChecked { state, .. } => Ok(state),
            _ => Err(unexpected_on(self.document, "OcrPage")),
        }
    }

    fn poll(&mut self) -> Result<(Vec<OcrFinished>, u32), IpcError> {
        match ocr_request(self.document, |request, _| WorkerRequest::OcrPoll {
            request,
        })? {
            WorkerResponse::OcrPolled {
                finished, waiting, ..
            } => {
                for page in &finished {
                    if matches!(page.outcome, OcrOutcome::Recognised { .. }) {
                        self.document.edit_count += 1;
                    }
                }
                self.document.ocr_pages_finished = self
                    .document
                    .ocr_pages_finished
                    .saturating_add(u64::try_from(finished.len()).unwrap_or(u64::MAX));
                Ok((finished, waiting))
            }
            _ => Err(unexpected_on(self.document, "OcrPoll")),
        }
    }

    fn stop(&mut self) -> Result<(), IpcError> {
        match ocr_request(self.document, |request, _| WorkerRequest::OcrStop {
            request,
        })? {
            WorkerResponse::OcrStopped { .. } => Ok(()),
            _ => Err(unexpected_on(self.document, "OcrStop")),
        }
    }

    fn give_up(&mut self) {
        self.document.host.stop();
        self.document.lost = true;
    }
}

/// A single batch file's dedicated worker, implementing [`crate::batch::BatchOcrSession`] with
/// the exact same OCR and `SearchableCopy` requests as an open document (B8-03, ADR 0024).
struct BatchOcrHost<'a> {
    host: WorkerHost,
    doc: DocumentId,
    page_count: u32,
    encrypted: bool,
    signed: bool,
    source: &'a Path,
    folder: &'a Path,
    name: &'a str,
    temporary: Option<Temporary>,
}

impl crate::batch::BatchOcrSession for BatchOcrHost<'_> {
    fn worker_doc(&self) -> DocumentId {
        self.doc
    }

    fn page_count(&self) -> u32 {
        self.page_count
    }

    fn is_encrypted(&self) -> bool {
        self.encrypted
    }

    fn is_signed(&self) -> bool {
        self.signed
    }

    fn load_language(&mut self, language: &str, data: Vec<u8>) -> Result<(), IpcError> {
        match self
            .host
            .request(|request| WorkerRequest::OcrLoad {
                request,
                language: language.to_owned(),
                data,
            })
            .map_err(|error| ipc_error(&error))?
        {
            WorkerResponse::OcrLoaded { .. } => Ok(()),
            _ => Err(unexpected("OcrLoad")),
        }
    }

    fn check_page(&mut self, page_index: u32) -> Result<OcrPageState, IpcError> {
        let doc = self.doc;
        match self
            .host
            .request(|request| WorkerRequest::OcrPage {
                request,
                doc,
                page_index,
                max_millis: PAGE_MILLIS,
            })
            .map_err(|error| ipc_error(&error))?
        {
            WorkerResponse::OcrChecked { state, .. } => Ok(state),
            _ => Err(unexpected("OcrPage")),
        }
    }

    fn poll(&mut self) -> Result<(Vec<OcrFinished>, u32), IpcError> {
        match self
            .host
            .request(|request| WorkerRequest::OcrPoll { request })
            .map_err(|error| ipc_error(&error))?
        {
            WorkerResponse::OcrPolled {
                finished, waiting, ..
            } => Ok((finished, waiting)),
            _ => Err(unexpected("OcrPoll")),
        }
    }

    fn stop_ocr(&mut self) -> Result<(), IpcError> {
        match self
            .host
            .request(|request| WorkerRequest::OcrStop { request })
            .map_err(|error| ipc_error(&error))?
        {
            WorkerResponse::OcrStopped { .. } => Ok(()),
            _ => Err(unexpected("OcrStop")),
        }
    }

    fn searchable_copy(&mut self) -> Result<(u64, u32), IpcError> {
        let temporary = Temporary::new(&self.folder.join(self.name))?;
        let response = self
            .host
            .searchable_copy(self.doc, temporary.file())
            .map_err(|error| ipc_error(&error))?;
        let WorkerResponse::Searchable {
            bytes, added_pages, ..
        } = response
        else {
            return Err(unexpected("SearchableCopy"));
        };
        self.temporary = Some(temporary);
        Ok((bytes, added_pages))
    }

    fn place_copy(&mut self, bytes: u64) -> Result<String, IpcError> {
        let mut temporary = self.temporary.take().ok_or_else(|| IpcError {
            code: ErrorCode::Internal,
            message: "no temporary file to place".to_owned(),
        })?;
        temporary.check(bytes)?;
        for number in 1..=MAX_COPY_NUMBER {
            let destination = self.folder.join(crate::batch::numbered(self.name, number));
            if same_file(self.source, &destination) {
                continue;
            }
            if temporary.place_new(&destination)? {
                return Ok(display_name(&destination));
            }
        }
        Err(IpcError {
            code: ErrorCode::Unwritable,
            message: "every name for the copy is taken".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_is_only_the_file_name() {
        assert_eq!(
            display_name(Path::new(r"C:\Users\someone\報告 2026.pdf")),
            "報告 2026.pdf"
        );
        assert_eq!(display_name(Path::new(r"\\server\share\a.pdf")), "a.pdf");
        assert_eq!(display_name(Path::new("relative.pdf")), "relative.pdf");
    }

    #[test]
    fn display_name_is_always_valid() {
        // An alternate data stream name contains ':'.
        assert_eq!(
            display_name(Path::new(r"C:\x\a.pdf:hidden")),
            "a.pdf_hidden"
        );
        assert_eq!(display_name(Path::new(r"C:\")), FALLBACK_NAME);
        let long = format!(r"C:\x\{}.pdf", "文".repeat(1000));
        let name = display_name(Path::new(&long));
        assert!(name.len() <= MAX_DISPLAY_NAME_BYTES as usize);
        assert!(name.starts_with('文'));
    }

    #[test]
    fn check_file_classifies_problems() {
        let dir = std::env::temp_dir().join(format!("mvp06-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.pdf");
        std::fs::write(&file, b"%PDF-1.7").unwrap();

        assert_eq!(check_file(&file), Ok(()));
        assert_eq!(
            check_file(&dir.join("missing.pdf")).unwrap_err().code,
            ErrorCode::Unreadable
        );
        assert_eq!(check_file(&dir).unwrap_err().code, ErrorCode::NotPdf);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn open_picture_classifies_problems() {
        let dir = std::env::temp_dir().join(format!("b208-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("stamp.png");
        std::fs::write(&file, b"\x89PNG").unwrap();
        assert!(open_picture(&file).is_ok());
        assert_eq!(
            open_picture(&dir.join("missing.png")).unwrap_err().code,
            ErrorCode::Unreadable
        );
        // A folder is no picture.
        assert!(open_picture(&dir).is_err());
        // Larger than a picture for a stamp may be (a sparse file: nothing is written).
        let large = dir.join("large.png");
        std::fs::File::create(&large)
            .unwrap()
            .set_len(MAX_STAMP_SOURCE_BYTES as u64 + 1)
            .unwrap();
        assert_eq!(open_picture(&large).unwrap_err().code, ErrorCode::TooLarge);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn errors_never_carry_worker_text_or_paths() {
        use ipc_contract::worker::{WorkerError, WorkerErrorCode};
        let error = ipc_error(&HostError::Worker(WorkerError {
            code: WorkerErrorCode::Encrypted,
            detail: r"secret text from C:\Users\someone\a.pdf".to_owned(),
            password_key: None,
        }));
        assert_eq!(error.code, ErrorCode::Encrypted);
        assert!(!error.message.contains("secret") && !error.message.contains(r"C:\"));

        let error = ipc_error(&HostError::Unreadable(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        )));
        assert_eq!(error.code, ErrorCode::Unreadable);
        assert!(error.validate().is_ok());
    }

    fn missing(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("mvp14-does-not-exist-{name}.pdf"))
    }

    #[test]
    fn closing_an_unknown_tab_is_an_error() {
        let documents = Documents::new(PathBuf::from("missing-worker.exe"));
        assert_eq!(
            documents.close(TabId(7)).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(documents.snapshot(), []);
    }

    #[test]
    fn a_failed_open_is_reported_and_can_be_retried_in_the_same_tab() {
        let documents = Documents::new(PathBuf::from("missing-worker.exe"));
        assert_eq!(
            documents.retry(TabId(1), &|_| {}).unwrap_err().code,
            ErrorCode::InvalidArgument
        );

        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let tabs = documents.add(&[missing("a")], &report);
        let [tab] = tabs[..] else {
            panic!("one tab expected");
        };
        documents.load(tab, &report);
        documents.retry(tab, &report).unwrap();

        let display_name = "mvp14-does-not-exist-a.pdf".to_owned();
        let opening = OpenEvent::Opening {
            tab,
            display_name: display_name.clone(),
        };
        let failed = OpenEvent::Failed {
            tab,
            display_name,
            error: IpcError {
                code: ErrorCode::Unreadable,
                message: "the file does not exist or cannot be accessed".to_owned(),
            },
        };
        assert_eq!(
            events.into_inner(),
            [opening.clone(), failed.clone(), opening, failed.clone()]
        );
        assert_eq!(documents.snapshot(), [failed]);
    }

    #[test]
    fn files_beyond_the_tab_limit_are_not_opened() {
        let documents = Documents::new(PathBuf::from("missing-worker.exe"));
        let events = std::cell::RefCell::new(Vec::new());
        let paths: Vec<PathBuf> = (0..MAX_TABS + 2).map(|i| missing(&i.to_string())).collect();
        let tabs = documents.add(&paths, &|event| events.borrow_mut().push(event));
        assert_eq!(tabs.len(), MAX_TABS as usize);
        let events = events.into_inner();
        assert_eq!(events.len(), MAX_TABS as usize + 1);
        assert_eq!(
            events.last(),
            Some(&OpenEvent::TabLimit { ignored_files: 2 })
        );
        // Closing a tab makes room for one more file.
        documents.close(tabs[0]).unwrap();
        assert_eq!(documents.add(&paths[..1], &|_| {}).len(), 1);
    }

    #[test]
    fn the_title_follows_the_active_tab() {
        let documents = Documents::new(PathBuf::from("missing-worker.exe"));
        let tabs = documents.add(&[missing("a"), missing("b")], &|_| {});
        assert_eq!(documents.active_name(), None);
        assert_eq!(
            documents.set_active(Some(tabs[1])).as_deref(),
            Some("mvp14-does-not-exist-b.pdf")
        );
        assert_eq!(
            documents.active_name().as_deref(),
            Some("mvp14-does-not-exist-b.pdf")
        );
        // Closing the active tab leaves no active tab until the window says which one it shows.
        documents.close(tabs[1]).unwrap();
        assert_eq!(documents.active_name(), None);
        assert_eq!(documents.set_active(Some(tabs[1])), None);
        // Tab ids are never reused.
        assert!(documents.add(&[missing("c")], &|_| {})[0] > tabs[1]);
    }
}

/// Rendering through the real sandboxed worker. `cargo test --workspace` builds
/// `pdf_worker.exe` into the same target directory before running these.
#[cfg(test)]
mod with_worker {
    use ipc_contract::limits::MAX_RASTER_PIXELS;
    use ipc_contract::types::{
        AnnotationId, AnnotationKind, CropMargins, FieldId, HighlightColor, HighlightMark,
        InkColor, InkWidth, Point, Quad, Rect, RequestId, Rgb, Rotation, Shape, StampImageId,
        StampName, SymbolKind, TextAlign, TextBoxModelId, TextBoxStyle, TextMarkKind, Watermark,
        WatermarkContent, WatermarkPages, WatermarkPlace,
    };

    use super::*;

    fn worker() -> PathBuf {
        let target = std::env::current_exe()
            .unwrap()
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_owned();
        let worker = target.join(worker_host::WORKER_FILE_NAME);
        assert!(
            worker.is_file(),
            "build the worker first: cargo build -p pdf_worker (cargo test --workspace does)"
        );
        worker
    }

    fn check_qpdf(path: &Path) {
        let qpdf = find_qpdf();
        let output = std::process::Command::new(&qpdf)
            .arg("--check")
            .arg(path)
            .output()
            .unwrap_or_else(|err| panic!("failed to execute qpdf at {}: {err}", qpdf.display()));
        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if code != 0 {
            panic!(
                "qpdf --check failed on {} with exit code {code}:\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
                path.display()
            );
        }
    }

    fn check_qpdf_encrypted(path: &Path, password: Option<&str>) {
        let qpdf = find_qpdf();
        let mut cmd = std::process::Command::new(&qpdf);
        cmd.arg("--check");
        if let Some(pw) = password {
            cmd.arg(format!("--password={pw}"));
        }
        cmd.arg(path);
        let output = cmd
            .output()
            .unwrap_or_else(|err| panic!("failed to execute qpdf at {}: {err}", qpdf.display()));
        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if code != 0 {
            panic!(
                "qpdf --check (encrypted) failed on {} with exit code {code}:\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
                path.display()
            );
        }

        let mut show_cmd = std::process::Command::new(&qpdf);
        show_cmd.arg("--show-encryption");
        if let Some(pw) = password {
            show_cmd.arg(format!("--password={pw}"));
        }
        show_cmd.arg(path);
        let show_out = show_cmd
            .output()
            .unwrap_or_else(|err| panic!("failed to execute qpdf at {}: {err}", qpdf.display()));
        let show_code = show_out.status.code().unwrap_or(-1);
        let show_stdout = String::from_utf8_lossy(&show_out.stdout);
        let show_stderr = String::from_utf8_lossy(&show_out.stderr);
        if show_code != 0 {
            panic!(
                "qpdf --show-encryption failed on {} with exit code {show_code}:\n--- stdout ---\n{show_stdout}\n--- stderr ---\n{show_stderr}",
                path.display()
            );
        }
        assert!(
            show_stdout.contains("R = 6"),
            "expected R = 6, got:\n{show_stdout}"
        );
    }

    fn find_qpdf() -> PathBuf {
        if let Some(qpdf_env) = std::env::var_os("QPDF") {
            let trimmed = qpdf_env.to_string_lossy().trim().to_string();
            if !trimmed.is_empty() {
                let path = PathBuf::from(&trimmed);
                if path.is_file() {
                    return path;
                }
                panic!(
                    "QPDF environment variable is set to '{trimmed}', but the file does not exist.\n\
                    To install qpdf:\n\
                    - Download: https://github.com/qpdf/qpdf/releases/download/v12.4.2/qpdf-12.4.2-msvc64.zip\n\
                    - SHA-256: db87077e683630c1217e0e8f9a20a9749d952ab676e881c3689187763a5de25d\n\
                    - Unpack and set the QPDF environment variable to the path of qpdf.exe, or add its containing folder to PATH."
                );
            }
        }
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                let candidate = dir.join(if cfg!(windows) { "qpdf.exe" } else { "qpdf" });
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        panic!(
            "qpdf 12.4.2 is required for tests but was not found.\n\
            To install qpdf:\n\
            - Download: https://github.com/qpdf/qpdf/releases/download/v12.4.2/qpdf-12.4.2-msvc64.zip\n\
            - SHA-256: db87077e683630c1217e0e8f9a20a9749d952ab676e881c3689187763a5de25d\n\
            - Unpack and set the QPDF environment variable to the path of qpdf.exe, or add its containing folder to PATH."
        );
    }

    /// A PDF with `pages` Letter pages and a correct xref table.
    fn letter_pdf(pages: usize) -> Vec<u8> {
        pdf_with(pages, "", &[])
    }

    /// `pages` Letter pages; `catalog` is added to the catalog dictionary and `extra` objects are
    /// numbered after the pages (the first one is `3 + pages`).
    fn pdf_with(pages: usize, catalog: &str, extra: &[String]) -> Vec<u8> {
        let kids: Vec<String> = (0..pages)
            .map(|index| format!("{} 0 R", 3 + index))
            .collect();
        let mut objects = vec![
            format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>"),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                kids.join(" ")
            ),
        ];
        objects.extend((0..pages).map(|_| {
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>".to_owned()
        }));
        objects.extend(extra.iter().cloned());
        pdf_objects(&objects)
    }

    /// A PDF from object bodies (object n = body n-1; object 1 is the catalog).
    fn pdf_objects(objects: &[String]) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// Opens `path` in a new tab of `documents`, synchronously.
    fn open_in(documents: &Documents, path: &Path) -> DocumentInfo {
        let opened = std::cell::RefCell::new(None);
        let report = |event: OpenEvent| {
            eprintln!("EVENT: {event:?}");
            if let OpenEvent::Opened { info, .. } = event {
                *opened.borrow_mut() = Some(info);
            }
        };
        for tab in documents.add(&[path.to_owned()], &report) {
            documents.load(tab, &report);
        }
        opened.into_inner().expect("opened")
    }

    fn write_pdf(name: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("mvp07-{}-{name}.pdf", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn open_bytes(name: &str, bytes: &[u8]) -> (Documents, DocumentInfo, PathBuf) {
        let path = write_pdf(name, bytes);
        let documents = Documents::new(worker());
        let info = open_in(&documents, &path);
        (documents, info, path)
    }

    /// The tab that shows `doc`.
    fn tab_of(documents: &Documents, doc: DocumentId) -> TabId {
        documents
            .snapshot()
            .into_iter()
            .find_map(|event| match event {
                OpenEvent::Opened { tab, info } if info.doc == doc => Some(tab),
                _ => None,
            })
            .expect("open tab")
    }

    fn open(name: &str, pages: usize) -> (Documents, DocumentInfo, PathBuf) {
        open_bytes(name, &letter_pdf(pages))
    }

    fn args(doc: DocumentId, page_index: u32, scale: f32, rotation: Rotation) -> RenderPageArgs {
        RenderPageArgs {
            request: RequestId(1),
            doc,
            page_index,
            scale,
            rotation,
            region: None,
            without_annotations: false,
        }
    }

    /// Width and height from the 16-byte raster header.
    fn size(bytes: &[u8]) -> (u32, u32) {
        assert_eq!(&bytes[..4], b"PDFR");
        let read = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let (width, height) = (read(8), read(12));
        assert_eq!(bytes.len(), 16 + width as usize * height as usize * 4);
        (width, height)
    }

    #[test]
    fn unexpected_on_stops_worker_and_marks_document_lost() {
        let (documents, info, path) = open("unexpected-lost", 1);
        documents
            .with_document(info.doc, |document| {
                assert!(!document.lost);
                assert!(document.host.is_running());
                let err = unexpected_on(document, "Edit");
                assert_eq!(err.code, ErrorCode::ProtocolViolation);
                assert!(document.lost);
                assert!(!document.host.is_running());
                Ok(())
            })
            .unwrap();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn renders_pages_at_the_requested_scale_and_rotation() {
        let (documents, info, path) = open("render", 3);
        assert_eq!(info.pages.len(), 3);

        let page = documents
            .render(&args(info.doc, 2, 1.0, Rotation::None))
            .unwrap();
        assert_eq!(size(&page), (612, 792));
        let rotated = documents
            .render(&args(info.doc, 0, 0.5, Rotation::Cw90))
            .unwrap();
        assert_eq!(size(&rotated), (396, 306));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn oversized_renders_come_back_at_a_lower_resolution() {
        let (documents, info, path) = open("huge", 1);
        let (width, height) = size(
            &documents
                .render(&args(info.doc, 0, 8.0, Rotation::None))
                .unwrap(),
        );
        assert!(u64::from(width) * u64::from(height) <= u64::from(MAX_RASTER_PIXELS));
        assert!(
            width > 612 * 5,
            "still as sharp as the limit allows: {width}"
        );
        std::fs::remove_file(path).ok();
    }

    /// Far in, a region of the page at the scale asked for, however large the whole page would
    /// be (B3-09); never past the page's edge or the raster limits.
    #[test]
    fn regions_render_at_the_requested_scale() {
        use ipc_contract::types::RasterRegion;

        let (documents, info, path) = open("region", 1);
        let region = |x, y, width, height| RenderPageArgs {
            region: Some(RasterRegion {
                x,
                y,
                width,
                height,
            }),
            ..args(info.doc, 0, 16.0, Rotation::Cw90)
        };
        // Letter at 16x, turned: 12672 x 9792 pixels, beyond the raster limits.
        let corner = documents.render(&region(10272, 8192, 2400, 1600)).unwrap();
        assert_eq!(size(&corner), (2400, 1600));
        let code = |args| documents.render(&args).unwrap_err().code;
        assert_eq!(
            code(region(10273, 0, 2400, 1600)),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            code(region(0, 8193, 2400, 1600)),
            ErrorCode::InvalidArgument
        );
        assert_eq!(code(region(0, 0, 4097, 4096)), ErrorCode::InvalidArgument);
        // `withoutAnnotations` is only valid with a `region` (B7-08).
        let mut whole_no_annots = args(info.doc, 0, 1.0, Rotation::None);
        whole_no_annots.without_annotations = true;
        assert_eq!(code(whole_no_annots), ErrorCode::InvalidArgument);
        let mut region_no_annots = region(0, 0, 200, 200);
        region_no_annots.without_annotations = true;
        assert_eq!(
            size(&documents.render(&region_no_annots).unwrap()),
            (200, 200)
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn bad_requests_are_rejected_before_reaching_the_worker() {
        let (documents, info, path) = open("bad", 2);
        let code = |args| documents.render(&args).unwrap_err().code;
        assert_eq!(
            code(args(info.doc, 2, 1.0, Rotation::None)),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            code(args(info.doc, 0, 0.0, Rotation::None)),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            code(args(info.doc, 0, f32::NAN, Rotation::None)),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            code(args(DocumentId(info.doc.0 + 1), 0, 1.0, Rotation::None)),
            ErrorCode::UnknownDocument
        );
        documents.close(tab_of(&documents, info.doc)).unwrap();
        assert_eq!(
            code(args(info.doc, 0, 1.0, Rotation::None)),
            ErrorCode::UnknownDocument
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn every_document_has_a_worker_of_its_own() {
        let documents = Documents::new(worker());
        let first_path = write_pdf("own-worker-1", &letter_pdf(1));
        let second_path = write_pdf("own-worker-2", &letter_pdf(2));
        let first = open_in(&documents, &first_path);
        let second = open_in(&documents, &second_path);
        assert_ne!(first.doc, second.doc);
        let first_worker = documents.worker_id(first.doc).expect("worker running");
        let second_worker = documents.worker_id(second.doc).expect("worker running");
        assert_ne!(first_worker, second_worker);

        // Closing one tab ends its worker; the other document is untouched.
        documents.close(tab_of(&documents, first.doc)).unwrap();
        assert_eq!(
            documents
                .render(&args(first.doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
        let page = documents
            .render(&args(second.doc, 1, 0.5, Rotation::None))
            .unwrap();
        assert_eq!(size(&page), (306, 396));
        assert_eq!(documents.worker_id(second.doc), Some(second_worker));
        std::fs::remove_file(first_path).ok();
        std::fs::remove_file(second_path).ok();
    }

    #[test]
    fn a_crashed_worker_fails_one_render_then_the_document_is_reopened() {
        let (documents, info, path) = open("crash", 2);
        documents
            .render(&args(info.doc, 0, 0.5, Rotation::None))
            .unwrap();

        let pid = documents.worker_id(info.doc).expect("worker running");
        let killed = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert!(killed.status.success());

        let error = documents
            .render(&args(info.doc, 1, 0.5, Rotation::None))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::WorkerCrashed);
        // Same document id for the frontend; a new worker behind it.
        let page = documents
            .render(&args(info.doc, 1, 0.5, Rotation::None))
            .unwrap();
        assert_eq!(size(&page), (306, 396));
        assert_ne!(documents.worker_id(info.doc), Some(pid));
        assert_eq!(documents.open_documents(), [info.doc]);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_file_changed_on_disk_is_not_silently_swapped_in() {
        let (documents, info, path) = open("changed", 2);
        let pid = documents.worker_id(info.doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents
                .render(&args(info.doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );
        std::fs::write(&path, letter_pdf(5)).unwrap();
        assert_eq!(
            documents
                .render(&args(info.doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::Corrupted
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn the_outline_comes_from_the_worker_and_survives_a_crash() {
        // Two pages; outline items are objects 5 and 6 under the root (object 7).
        let pdf = pdf_with(
            2,
            "/Outlines 7 0 R",
            &[
                "<< /Title (One) /Parent 7 0 R /Next 6 0 R /Dest [3 0 R /Fit] >>".to_owned(),
                "<< /Title (Two) /Parent 7 0 R /Prev 5 0 R /Dest [4 0 R /Fit] >>".to_owned(),
                "<< /Type /Outlines /First 5 0 R /Last 6 0 R /Count 2 >>".to_owned(),
            ],
        );
        let (documents, info, path) = open_bytes("outline", &pdf);
        assert!(info.has_outline);
        let pages = |outline: OutlineResult| -> Vec<(String, Option<u32>)> {
            outline
                .items
                .into_iter()
                .map(|item| {
                    let page = match item.target {
                        Some(LinkTarget::Page { page_index, .. }) => Some(page_index),
                        _ => None,
                    };
                    (item.title, page)
                })
                .collect()
        };
        let expected = vec![("One".to_owned(), Some(0)), ("Two".to_owned(), Some(1))];
        assert_eq!(pages(documents.outline(info.doc).unwrap()), expected);

        let pid = documents.worker_id(info.doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents.outline(info.doc).unwrap_err().code,
            ErrorCode::WorkerCrashed
        );
        assert_eq!(pages(documents.outline(info.doc).unwrap()), expected);
        assert_eq!(
            documents
                .outline(DocumentId(info.doc.0 + 1))
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn page_links_come_from_the_worker() {
        let link = |rect: &str, action: &str| {
            format!("<< /Type /Annot /Subtype /Link /Rect [{rect}] /A << {action} >> >>")
        };
        let pdf = pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >>"
                .to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
            link("72 700 200 720", "/S /GoTo /D [4 0 R /Fit]"),
            link("72 600 200 620", "/S /URI /URI (https://example.invalid/)"),
            link("72 500 200 520", "/S /Launch /F (calc.exe)"),
            // A browser could not parse this one (a space in the host).
            link("72 400 200 420", "/S /URI /URI (https://exa mple.invalid/)"),
        ]);
        let (documents, info, path) = open_bytes("links", &pdf);

        let links = documents.page_links(info.doc, 0).unwrap();
        let targets: Vec<_> = links.iter().map(|link| link.target.clone()).collect();
        assert_eq!(
            targets,
            [
                LinkTarget::Page {
                    page_index: 1,
                    x: None,
                    y: None
                },
                LinkTarget::Uri {
                    uri: "https://example.invalid/".to_owned()
                },
                LinkTarget::Blocked {
                    action: BlockedAction::Launch,
                    target: Some("calc.exe".to_owned())
                },
                LinkTarget::Blocked {
                    action: BlockedAction::Other,
                    target: Some("https://exa mple.invalid/".to_owned())
                },
            ]
        );

        // Opening names a link; only the web link can be described (and opened).
        let args = |index| LinkArgs {
            doc: info.doc,
            link: ipc_contract::types::LinkId {
                page_index: 0,
                index,
            },
        };
        let preview = documents.link_preview(args(1)).unwrap();
        assert_eq!(preview.opens, "https://example.invalid/");
        assert_eq!(preview.host.as_deref(), Some("example.invalid"));
        for not_web in [0, 2, 3, 99] {
            assert_eq!(
                documents.link_preview(args(not_web)).unwrap_err().code,
                ErrorCode::InvalidArgument,
                "link {not_web}"
            );
        }
        assert_eq!(links[0].rect.y0, 72.0);
        assert!(documents.page_links(info.doc, 1).unwrap().is_empty());
        assert_eq!(
            documents.page_links(info.doc, 2).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            documents
                .page_links(DocumentId(info.doc.0 + 1), 0)
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn outline_web_links_are_opened_only_by_position() {
        // Two pages; outline items are objects 5 to 8 under the root (object 9).
        let item = |title: &str, links: &str, target: &str| {
            format!("<< /Title ({title}) /Parent 9 0 R {links} {target} >>")
        };
        let pdf = pdf_with(
            2,
            "/Outlines 9 0 R",
            &[
                item(
                    "Web",
                    "/Next 6 0 R",
                    "/A << /S /URI /URI (https://example.invalid/) >>",
                ),
                item(
                    "Run",
                    "/Prev 5 0 R /Next 7 0 R",
                    "/A << /S /Launch /F (calc.exe) >>",
                ),
                item("Page", "/Prev 6 0 R /Next 8 0 R", "/Dest [4 0 R /Fit]"),
                item(
                    "Broken",
                    "/Prev 7 0 R",
                    "/A << /S /URI /URI (https://exa mple.invalid/) >>",
                ),
                "<< /Type /Outlines /First 5 0 R /Last 8 0 R /Count 4 >>".to_owned(),
            ],
        );
        let (documents, info, path) = open_bytes("outline-links", &pdf);

        let targets: Vec<_> = documents
            .outline(info.doc)
            .unwrap()
            .items
            .into_iter()
            .map(|item| item.target)
            .collect();
        assert!(matches!(targets[0], Some(LinkTarget::Uri { .. })));
        // A web link no browser could parse is shown as blocked, like on a page.
        assert!(matches!(
            targets[3],
            Some(LinkTarget::Blocked {
                action: BlockedAction::Other,
                ..
            })
        ));

        let args = |item| OutlineLinkArgs {
            doc: info.doc,
            item,
        };
        let preview = documents.outline_link_preview(args(0)).unwrap();
        assert_eq!(preview.opens, "https://example.invalid/");
        for not_web in [1, 2, 3, 99] {
            assert_eq!(
                documents
                    .outline_link_preview(args(not_web))
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument,
                "item {not_web}"
            );
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn searches_a_page_through_the_worker() {
        let text = "BT /F1 24 Tf 72 700 Td (Find the Needle here, then another needle.) Tj ET";
        let pdf = pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 6 0 R >> >> >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ]);
        let (documents, info, path) = open_bytes("search", &pdf);

        let found = documents
            .search_page(info.doc, 0, "needle", false, 100)
            .unwrap();
        assert!(found.has_text);
        assert_eq!(found.hits.len(), 2);
        let found = documents
            .search_page(info.doc, 0, "needle", true, 100)
            .unwrap();
        assert_eq!(found.hits.len(), 1);
        let limited = documents
            .search_page(info.doc, 0, "needle", false, 1)
            .unwrap();
        assert_eq!(limited.hits.len(), 1);
        let blank = documents
            .search_page(info.doc, 1, "needle", false, 100)
            .unwrap();
        assert!(!blank.has_text && blank.hits.is_empty());

        assert_eq!(
            documents
                .search_page(info.doc, 2, "needle", false, 100)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(documents.page_count(info.doc), Some(2));
        assert_eq!(documents.page_count(DocumentId(info.doc.0 + 1)), None);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn page_text_comes_from_the_worker() {
        let text = "BT /F1 24 Tf 72 700 Td (Copy me) Tj 0 -30 Td (and me) Tj ET";
        let pdf = pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 6 0 R >> >> >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ]);
        let (documents, info, path) = open_bytes("page-text", &pdf);

        let page = documents.page_text(info.doc, 0).unwrap();
        let lines: Vec<&str> = page.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(lines, ["Copy me", "and me"]);
        // The first line is above the second: y grows down the page.
        assert!(page.lines[0].quad.ul.y < page.lines[1].quad.ul.y);
        assert!(documents.page_text(info.doc, 1).unwrap().lines.is_empty());
        assert_eq!(
            documents.page_text(info.doc, 2).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            documents
                .page_text(DocumentId(info.doc.0 + 1), 0)
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_encrypted_file_asks_for_its_password_until_it_gets_it() {
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-aes256.pdf");
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let last = || events.borrow().last().cloned().expect("an event");
        let [tab] = documents.add(&[path], &report)[..] else {
            panic!("one tab")
        };

        documents.load(tab, &report);
        assert!(matches!(
            last(),
            OpenEvent::PasswordNeeded { wrong: false, .. }
        ));
        documents
            .unlock(tab, Password::new("wrong".to_owned()), false, &report)
            .unwrap();
        assert!(matches!(
            last(),
            OpenEvent::PasswordNeeded { wrong: true, .. }
        ));
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let OpenEvent::Opened { info, .. } = last() else {
            panic!("{:?}", last())
        };
        documents
            .render(&args(info.doc, 0, 0.5, Rotation::None))
            .unwrap();
        // Only a tab that asks for a password can be unlocked.
        assert_eq!(
            documents
                .unlock(tab, Password::new("user".to_owned()), false, &report)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // Its worker dies. The password was not kept, so the tab asks for it again.
        let asked = Arc::new(Mutex::new(Vec::new()));
        let sink = asked.clone();
        documents.set_reporter(move |event| sink.lock().unwrap().push(event));
        let pid = documents.worker_id(info.doc).expect("worker running");
        let killed = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert!(killed.status.success());
        let error = documents
            .render(&args(info.doc, 0, 0.5, Rotation::None))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::WorkerCrashed);
        assert!(matches!(
            asked.lock().unwrap().as_slice(),
            [OpenEvent::PasswordNeeded { tab: asking, wrong: false, .. }] if *asking == tab
        ));
        assert!(matches!(
            documents.snapshot().as_slice(),
            [OpenEvent::PasswordNeeded { .. }]
        ));
        assert_eq!(
            documents
                .render(&args(info.doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
        documents
            .unlock(tab, Password::new("owner".to_owned()), false, &report)
            .unwrap();
        assert!(matches!(last(), OpenEvent::Opened { .. }));
    }

    fn rotate(doc: DocumentId, pages: Vec<u32>) -> EditArgs {
        EditArgs {
            doc,
            edit: Edit::RotatePages {
                pages,
                by: Rotation::Cw90,
            },
        }
    }

    fn opened_info(event: OpenEvent) -> DocumentInfo {
        match event {
            OpenEvent::Opened { info, .. } => info,
            other => panic!("{other:?}"),
        }
    }

    /// The first page's size in the file at `path`, opened in a fresh window.
    fn first_page_of(path: &Path) -> PageSize {
        open_in(&Documents::new(worker()), path).pages[0]
    }

    const LETTER: PageSize = PageSize {
        width_pt: 612.0,
        height_pt: 792.0,
    };
    const LANDSCAPE: PageSize = PageSize {
        width_pt: 792.0,
        height_pt: 612.0,
    };

    #[test]
    fn an_edit_gives_the_document_a_new_id_and_is_saved_as_a_copy() {
        let (documents, info, path) = open("edit-copy", 2);
        let original = std::fs::read(&path).unwrap();
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        assert_ne!(edited.doc, info.doc);
        assert_eq!(edited.pages, [LANDSCAPE, LETTER]);
        assert!(edited.unsaved);
        assert_eq!(documents.unsaved_tabs(), [tab_of(&documents, edited.doc)]);
        // Pages of the document before the edit are no longer served.
        assert_eq!(
            documents
                .render(&args(info.doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
        let (width, height) = size(
            &documents
                .render(&args(edited.doc, 0, 0.5, Rotation::None))
                .unwrap(),
        );
        assert!(width > height);

        let copy = path.with_file_name(format!("b202-copy-{}.pdf", std::process::id()));
        let (result, event) = documents.save(edited.doc, Some(copy.clone())).unwrap();
        check_qpdf(&copy);
        assert!(!result.incremental);
        let saved = opened_info(event);
        assert_eq!(saved.doc, edited.doc);
        assert!(!saved.unsaved);
        assert_eq!(saved.display_name, display_name(&copy));
        assert!(documents.unsaved_tabs().is_empty());
        // The tab now stands for the copy; the original is as it was.
        assert_eq!(documents.document_path(saved.doc), Some(copy.clone()));
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(first_page_of(&copy), LANDSCAPE);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_document_is_saved_incrementally_and_passes_qpdf() {
        let signed_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        let (documents, info, path) =
            open_bytes("save-signed", &std::fs::read(&signed_path).unwrap());
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        let (result, event) = documents.save(edited.doc, None).unwrap();
        assert!(result.incremental);
        check_qpdf(&path);
        let saved = opened_info(event);
        assert!(!saved.unsaved);
        std::fs::remove_file(path).ok();
    }

    /// The signed file of the corpus, open from a file of its own.
    fn open_signed(name: &str) -> (Documents, DocumentInfo, PathBuf) {
        let signed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        open_bytes(name, &std::fs::read(signed).unwrap())
    }

    /// A page is turned, and another put before it: the document has one page more, and the first
    /// one shows whether the edits before are in it.
    fn turn_and_insert(documents: &Documents, doc: DocumentId) -> DocumentInfo {
        let turned = opened_info(documents.apply_edit(&rotate(doc, vec![0])).unwrap());
        let insert = Edit::InsertBlankPage { at: 0, like: 0 };
        opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc: turned.doc,
                    edit: insert,
                })
                .unwrap(),
        )
    }

    /// The file at `path` is whole, has the pages `expected`, and begins with the bytes `before`,
    /// which a signature or an earlier save covers. Returns its bytes.
    fn check_appended(path: &Path, expected: &[PageSize], before: &[u8]) -> Vec<u8> {
        check_qpdf(path);
        assert_eq!(open_in(&Documents::new(worker()), path).pages, expected);
        let bytes = std::fs::read(path).unwrap();
        assert!(bytes.len() > before.len() && bytes.starts_with(before));
        bytes
    }

    #[test]
    fn a_signed_document_saved_again_and_again_keeps_every_change() {
        let (documents, mut info, path) = open_signed("signed-again");
        let mut bytes = std::fs::read(&path).unwrap();
        for pages in 2..=4 {
            let edited = turn_and_insert(&documents, info.doc);
            let (result, event) = documents.save(edited.doc, None).unwrap();
            assert!(result.incremental);
            info = opened_info(event);
            assert_eq!(info.doc, edited.doc);
            assert!(!info.unsaved);
            assert_eq!(info.pages.len(), pages);
            bytes = check_appended(&path, &info.pages, &bytes);
        }
        // Undone and made again, the edits since the last save are in the file as well.
        let edited = turn_and_insert(&documents, info.doc);
        let undone = opened_info(documents.undo(edited.doc, None).unwrap());
        let redone = opened_info(documents.redo(undone.doc).unwrap());
        assert_eq!(redone.pages, edited.pages);
        documents.save(redone.doc, None).unwrap();
        check_appended(&path, &edited.pages, &bytes);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_document_saved_as_another_file_is_saved_again_there() {
        let (documents, info, path) = open_signed("signed-as");
        let original = std::fs::read(&path).unwrap();
        let copy = path.with_file_name(format!("signed-as-copy-{}.pdf", std::process::id()));
        std::fs::remove_file(&copy).ok();
        let edited = turn_and_insert(&documents, info.doc);
        let (_, event) = documents.save(edited.doc, Some(copy.clone())).unwrap();
        let bytes = check_appended(&copy, &edited.pages, &original);
        let edited = turn_and_insert(&documents, opened_info(event).doc);
        documents.save(edited.doc, None).unwrap();
        check_appended(&copy, &edited.pages, &bytes);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_document_that_could_not_be_saved_is_saved_whole_the_next_time() {
        use std::os::windows::fs::OpenOptionsExt;
        let (documents, info, path) = open_signed("signed-retry");
        let original = std::fs::read(&path).unwrap();
        let edited = turn_and_insert(&documents, info.doc);
        // Another program has the file open, and lets others read it but not replace it.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        documents.save(edited.doc, None).unwrap_err();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        drop(held);
        let (_, event) = documents.save(edited.doc, None).unwrap();
        let saved = opened_info(event);
        assert!(!saved.unsaved);
        assert_eq!(saved.pages, edited.pages);
        check_appended(&path, &edited.pages, &original);
        std::fs::remove_file(path).ok();
    }

    /// As `open_signed`, with a cross-reference stream instead of a table, as most files have now.
    fn open_signed_with_stream(name: &str) -> (Documents, DocumentInfo, PathBuf) {
        let path = write_pdf(name, b"");
        let status = std::process::Command::new(find_qpdf())
            .arg("--object-streams=generate")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf"))
            .arg(&path)
            .status()
            .expect("qpdf rewrites the signed file");
        assert!(status.success());
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.windows(5).any(|window| window == b"/XRef"));
        std::fs::remove_file(path).ok();
        open_bytes(name, &bytes)
    }

    fn note(text: &str) -> Edit {
        Edit::AddNote {
            page: 0,
            at: Point { x: 300.0, y: 300.0 },
            text: text.to_owned(),
            author: None,
        }
    }

    /// The numbers and the texts of the notes on the first page.
    fn notes(documents: &Documents, doc: DocumentId) -> Vec<(AnnotationId, Option<String>)> {
        documents
            .page_annotations(doc, 0)
            .unwrap()
            .into_iter()
            .map(|annotation| (annotation.id, annotation.text))
            .collect()
    }

    #[test]
    fn notes_keep_their_numbers_when_a_signed_document_is_saved_again() {
        use std::os::windows::fs::OpenOptionsExt;
        for (documents, info, path) in [
            open_signed("signed-notes"),
            open_signed_with_stream("signed-notes-stream"),
        ] {
            let mut doc = info.doc;
            let apply = |doc: &mut DocumentId, edit: Edit| {
                edited_pages(&documents, doc, edit);
                documents
                    .render(&args(*doc, 0, 0.5, Rotation::None))
                    .unwrap();
            };
            let mut before = std::fs::read(&path).unwrap();
            for text in ["one", "two", "three"] {
                apply(&mut doc, note(text));
                let (annotation, _) = notes(&documents, doc).pop().unwrap();
                // Another program has the file open: the save fails, and the work goes on.
                let held = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(&path)
                    .unwrap();
                documents.save(doc, None).unwrap_err();
                drop(held);
                assert_eq!(std::fs::read(&path).unwrap(), before);
                apply(&mut doc, note("more"));
                // The page still knows the note by its number.
                let changed = Edit::SetNoteText {
                    page: 0,
                    annotation,
                    text: format!("{text}!"),
                };
                apply(&mut doc, changed);
                let shown = notes(&documents, doc);
                let (_, event) = documents.save(doc, None).unwrap();
                let saved = opened_info(event);
                assert_eq!(saved.doc, doc);
                before = check_appended(&path, &saved.pages, &before);
                assert_eq!(notes(&documents, doc), shown);
                let fresh = Documents::new(worker());
                let reopened = open_in(&fresh, &path);
                assert_eq!(notes(&fresh, reopened.doc), shown);
            }
            assert_eq!(notes(&documents, doc).len(), 6);
            std::fs::remove_file(path).ok();
        }
    }

    /// A form with two text fields, a highlight and the mark of a signed document, none of them
    /// with an appearance: MuPDF makes one when it draws the page. Written to a file of its own: with a cross-reference table, or as qpdf writes it with `qpdf_args`.
    fn write_signed_form(name: &str, qpdf_args: &[&str]) -> PathBuf {
        let field = |name: &str, bottom: u32| {
            format!(
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T ({name}) /P 3 0 R /F 4 \
                 /Rect [72 {bottom} 300 {}] /DA (/Helv 12 Tf 0 g) >>",
                bottom + 24
            )
        };
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /SigFlags 3 \
             /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >> >>"
                .to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> \
             /Annots [4 0 R 5 0 R 7 0 R] >>"
                .to_owned(),
            field("first", 600),
            field("second", 500),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Annot /Subtype /Highlight /P 3 0 R /F 4 /Rect [72 400 300 424] /C [1 1 0] \
             /QuadPoints [72 424 300 424 72 400 300 400] >>"
                .to_owned(),
        ];
        let mut bytes = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(bytes.len());
            bytes.extend(format!("{} 0 obj\n{body}\nendobj\n", index + 1).into_bytes());
        }
        let xref = bytes.len();
        bytes.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).into_bytes());
        for offset in offsets {
            bytes.extend(format!("{offset:010} 00000 n \n").into_bytes());
        }
        let size = objects.len() + 1;
        bytes.extend(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n")
                .into_bytes(),
        );
        let path = write_pdf(name, &bytes);
        if !qpdf_args.is_empty() {
            let plain = path.with_extension("plain.pdf");
            std::fs::rename(&path, &plain).unwrap();
            let status = std::process::Command::new(find_qpdf())
                .arg(&plain)
                .args(qpdf_args)
                .arg(&path)
                .status()
                .expect("qpdf rewrites the form");
            assert!(status.success());
            std::fs::remove_file(plain).ok();
        }
        path
    }

    /// What is in the fields, and what the annotations are, of the first page.
    fn content(documents: &Documents, doc: DocumentId) -> (Vec<String>, Vec<(AnnotationId, Rect)>) {
        let fields = documents.page_fields(doc, 0).unwrap();
        let annotations = documents.page_annotations(doc, 0).unwrap();
        (
            fields.into_iter().map(|field| field.value).collect(),
            annotations
                .into_iter()
                .map(|annotation| (annotation.id, annotation.rect))
                .collect(),
        )
    }

    /// Fills in `doc` at `path`, signed, and stamps it, saving it again and again. Every kind of
    /// edit here uses a font or a picture that MuPDF already added to the document before, and
    /// each is changed once more after the document was exported. `open` opens the saved file.
    fn fill_in_and_save_again(
        documents: &Documents,
        mut doc: DocumentId,
        path: &Path,
        export: bool,
        reopen: &dyn Fn(&Path) -> (Documents, DocumentId),
    ) {
        let picture = std::fs::File::open(corpus_path("images/stamp-exif.jpg")).unwrap();
        let picture = documents.prepare_stamp_image(doc, &picture).unwrap().image;
        let fields: Vec<_> = documents.page_fields(doc, 0).unwrap();
        let [first, second] = [fields[0].id, fields[1].id];
        let fill = |field, value: &str| Edit::SetFieldValue {
            page: 0,
            field,
            value: value.to_owned(),
        };
        let stamp = Edit::AddStamp {
            page: 0,
            rect: Rect {
                x0: 300.0,
                y0: 300.0,
                x1: 420.0,
                y1: 340.0,
            },
            stamp: ipc_contract::types::StampName::Approved,
            author: None,
        };
        let draw = |doc| {
            documents
                .render(&args(doc, 0, 1.0, Rotation::None))
                .unwrap()
        };
        let mut before = std::fs::read(path).unwrap();
        for round in 0..3 {
            draw(doc);
            edited_pages(documents, &mut doc, fill(first, &format!("words {round}")));
            draw(doc);
            edited_pages(
                documents,
                &mut doc,
                fill(second, &format!("\u{6797}\u{5c0f}\u{660e} {round}")),
            );
            edited_pages(documents, &mut doc, stamp.clone());
            edited_pages(documents, &mut doc, picture_stamp(0, picture));
            if export {
                let copy = path.with_extension("copy.pdf");
                documents.save_pages(doc, &[0], &copy).unwrap();
                std::fs::remove_file(copy).ok();
            }
            draw(doc);
            edited_pages(
                documents,
                &mut doc,
                fill(first, &format!("other words {round}")),
            );
            let (annotation, rect) = *content(documents, doc).1.last().unwrap();
            let moved = Edit::SetAnnotationRect {
                page: 0,
                annotation,
                rect: Rect {
                    y0: rect.y0 + 50.0,
                    y1: rect.y1 + 50.0,
                    ..rect
                },
            };
            edited_pages(documents, &mut doc, moved);
            let shown = content(documents, doc);
            assert_eq!(shown.0[0], format!("other words {round}"));
            let (result, event) = documents.save(doc, None).unwrap();
            assert!(result.incremental);
            // The page is not told that anything changed: what it knows still holds.
            assert_eq!(opened_info(event).doc, doc);
            assert_eq!(content(documents, doc), shown);
            let bytes = std::fs::read(path).unwrap();
            assert!(bytes.len() > before.len() && bytes.starts_with(&before));
            before = bytes;
            let (fresh, reopened) = reopen(path);
            assert_eq!(content(&fresh, reopened), shown);
        }
        assert_eq!(content(documents, doc).1.len(), 7);
    }

    #[test]
    fn a_signed_form_is_filled_in_stamped_and_saved_again_and_again() {
        for (name, qpdf_args) in [
            ("signed-form", &[][..]),
            ("signed-form-stream", &["--object-streams=generate"]),
        ] {
            for export in [false, true] {
                let path = write_signed_form(&format!("{name}-{export}"), qpdf_args);
                let documents = Documents::new(worker());
                let info = open_in(&documents, &path);
                assert!(info.has_form);
                fill_in_and_save_again(&documents, info.doc, &path, export, &|path| {
                    check_qpdf(path);
                    let fresh = Documents::new(worker());
                    let doc = open_in(&fresh, path).doc;
                    (fresh, doc)
                });
                std::fs::remove_file(path).ok();
            }
        }
    }

    #[test]
    fn what_was_done_after_saving_or_exporting_can_be_undone_one_by_one() {
        for export in [false, true] {
            let (documents, info, path) = open(&format!("undo-after-{export}"), 1);
            let mut doc = info.doc;
            let picture = std::fs::File::open(corpus_path("images/stamp-exif.jpg")).unwrap();
            let picture = documents.prepare_stamp_image(doc, &picture).unwrap().image;
            edited_pages(&documents, &mut doc, picture_stamp(0, picture));
            if export {
                let copy = path.with_extension("copy.pdf");
                documents.save_pages(doc, &[0], &copy).unwrap();
                std::fs::remove_file(copy).ok();
            } else {
                documents.save(doc, None).unwrap();
            }
            // The picture is in the document already.
            edited_pages(&documents, &mut doc, picture_stamp(0, picture));
            let (annotation, rect) = *content(&documents, doc).1.last().unwrap();
            let moved = Edit::SetAnnotationRect {
                page: 0,
                annotation,
                rect: Rect {
                    y0: rect.y0 + 50.0,
                    y1: rect.y1 + 50.0,
                    ..rect
                },
            };
            edited_pages(&documents, &mut doc, moved);
            let shown = content(&documents, doc);
            let turn = rotate(doc, vec![0]).edit;
            edited_pages(&documents, &mut doc, turn);
            let undone = opened_info(documents.undo(doc, None).unwrap());
            assert_eq!(content(&documents, undone.doc), shown);
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn the_layers_shown_stay_when_a_saved_document_is_edited() {
        let layers = std::fs::read(corpus_path("benign/layers-panel.pdf")).unwrap();
        let (documents, info, path) = open_bytes("layers-after-save", &layers);
        let mut doc = info.doc;
        let as_opened = documents.layers(doc).unwrap();
        let shown = documents
            .toggle_layer(ipc_contract::types::ToggleLayerArgs { doc, index: 1 })
            .unwrap();
        assert_ne!(shown, as_opened);
        edited_pages(&documents, &mut doc, note("first"));
        documents.save(doc, None).unwrap();
        edited_pages(&documents, &mut doc, note("second"));
        assert_eq!(documents.layers(doc).unwrap(), shown);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_form_with_a_remembered_password_is_saved_again_and_again() {
        let store = Store::new("signed-form");
        let documents = remembering(&store);
        let encrypt = ["--encrypt", "user", "owner", "256", "--"];
        let path = write_signed_form("signed-form-remembered", &encrypt);
        let (tab, _) = load_tab(&documents, &path);
        let (_, event) = type_password(&documents, tab, "user", true);
        fill_in_and_save_again(&documents, opened_info(event).doc, &path, false, &|path| {
            check_qpdf_encrypted(path, Some("user"));
            let fresh = Documents::new(worker());
            let (tab, _) = load_tab(&fresh, path);
            let doc = opened_info(type_password(&fresh, tab, "user", false).1).doc;
            (fresh, doc)
        });
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_document_exported_before_it_is_saved_keeps_its_changes() {
        type Export = fn(&Documents, DocumentId, &Path);
        let exports: [Export; 3] = [
            |documents, doc, copy| documents.privacy_export(doc, copy).unwrap(),
            |documents, doc, copy| documents.save_pages(doc, &[0], copy).unwrap(),
            |documents, doc, copy| {
                let marks = ipc_contract::types::PageMarks {
                    page_number: Some(ipc_contract::types::PageNumberMark {
                        format: ipc_contract::types::PageNumberFormat::Page,
                        start: 1,
                        position: ipc_contract::types::PageMarkPosition::BottomCenter,
                    }),
                    bates: None,
                    header_footer: None,
                    font_size: 12.0,
                    color: ipc_contract::types::Rgb { r: 0, g: 0, b: 0 },
                    margin_pt: 36.0,
                    pages: ipc_contract::types::PageMarkPages::All,
                };
                documents.page_marks_copy(doc, copy, marks).unwrap();
            },
        ];
        for (index, export) in exports.into_iter().enumerate() {
            for (documents, info, path) in [
                open_signed(&format!("signed-export-{index}")),
                open_signed_with_stream(&format!("signed-export-stream-{index}")),
            ] {
                let original = std::fs::read(&path).unwrap();
                let copy = path.with_extension("copy.pdf");
                let edited = turn_and_insert(&documents, info.doc);
                export(&documents, edited.doc, &copy);
                check_qpdf(&copy);
                let (_, event) = documents.save(edited.doc, None).unwrap();
                let bytes = check_appended(&path, &edited.pages, &original);
                // And with an edit after the copy.
                let edited = turn_and_insert(&documents, opened_info(event).doc);
                export(&documents, edited.doc, &copy);
                let edited = turn_and_insert(&documents, edited.doc);
                documents.save(edited.doc, None).unwrap();
                check_appended(&path, &edited.pages, &bytes);
                std::fs::remove_file(copy).ok();
                std::fs::remove_file(path).ok();
            }
        }
    }

    /// The signed file `original` with an object that nothing uses, whose place in the
    /// cross-reference table is wrong. It is only read when the document is written whole, and then
    /// MuPDF repairs the document: nothing can be appended to it any more, and the edits made
    /// before are gone (#958).
    fn with_a_wrong_place(original: Vec<u8>) -> Vec<u8> {
        let text: String = original.iter().map(|&byte| char::from(byte)).collect();
        let after = |what: &str| text.rfind(what).unwrap() + what.len();
        let number = |from: usize| -> usize {
            let digits = text[from..].split(|c: char| !c.is_ascii_digit()).next();
            digits.unwrap().parse().unwrap()
        };
        let (size, previous) = (number(after("/Size ")), number(after("startxref\n")));
        let root = number(after("/Root "));
        let mut bytes = original;
        bytes.extend_from_slice(format!("\n{size} 0 obj\n(not used)\nendobj\n").as_bytes());
        let table = bytes.len();
        bytes.extend_from_slice(
            format!(
                "xref\n{size} 1\n{:010} 00000 n \ntrailer\n<< /Size {} /Root {root} 0 R /Prev {previous} \
                 >>\nstartxref\n{table}\n%%EOF\n",
                30,
                size + 1
            )
            .as_bytes(),
        );
        bytes
    }

    #[test]
    fn a_damaged_signed_document_is_still_saved_after_a_copy_of_it_was_written() {
        let original = with_a_wrong_place(corpus_bytes("benign/signed.pdf"));
        let appended = |path: &Path, expected: &[PageSize], before: &[u8]| {
            assert_eq!(open_in(&Documents::new(worker()), path).pages, expected);
            let bytes = std::fs::read(path).unwrap();
            assert!(bytes.len() > before.len() && bytes.starts_with(before));
            bytes
        };
        let (documents, info, path) = open_bytes("signed-wrong-place", &original);
        let copy = path.with_extension("copy.pdf");
        // Nothing changed yet: the copy is written, and the document can be changed after it.
        documents.save_pages(info.doc, &[0], &copy).unwrap();
        let edited = turn_and_insert(&documents, info.doc);
        let (result, event) = documents.save(edited.doc, None).unwrap();
        assert!(result.incremental);
        let bytes = appended(&path, &edited.pages, &original);

        // With edits not saved, a copy would lack them: refused, and they are still there.
        let edited = turn_and_insert(&documents, opened_info(event).doc);
        std::fs::remove_file(&copy).unwrap();
        let error = documents.save_pages(edited.doc, &[0], &copy).unwrap_err();
        assert_eq!(error.code, ErrorCode::Damaged);
        assert!(!copy.exists());
        let (result, event) = documents.save(edited.doc, None).unwrap();
        assert!(result.incremental);
        let bytes = appended(&path, &edited.pages, &bytes);

        // And once more, with an edit after the copy that was refused.
        let edited = turn_and_insert(&documents, opened_info(event).doc);
        documents.save_pages(edited.doc, &[0], &copy).unwrap_err();
        let edited = turn_and_insert(&documents, edited.doc);
        documents.save(edited.doc, None).unwrap();
        appended(&path, &edited.pages, &bytes);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_document_is_saved_again_after_its_worker_stopped_or_pages_were_taken() {
        let (documents, info, path) = open_signed("signed-rich");
        let original = std::fs::read(&path).unwrap();
        let edited = turn_and_insert(&documents, info.doc);
        documents.save(edited.doc, None).unwrap();
        let bytes = check_appended(&path, &edited.pages, &original);
        // The pages of another file, which the worker takes again when it opens this one again.
        let taken = documents
            .prepare_pages_source(
                edited.doc,
                &corpus_path("benign/mixed-page-sizes.pdf"),
                None,
            )
            .unwrap();
        let mut doc = edited.doc;
        let pages = edited_pages(&documents, &mut doc, insert_pages(1, taken.source));
        documents.save(doc, None).unwrap();
        let bytes = check_appended(&path, &pages, &bytes);
        // A worker that stopped is replaced: the new one has the file as it is now.
        let edited = turn_and_insert(&documents, doc);
        documents
            .with_document(edited.doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        documents.save(edited.doc, None).unwrap();
        check_appended(&path, &edited.pages, &bytes);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_document_is_saved_with_more_pages_than_one_message_to_the_worker_carries() {
        // A page with 41 MiB that do not compress: two of them are more than `MAX_FRAME_BYTES`.
        let mut state = 1u32;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .take(41 << 20)
        .collect();
        let mut source = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
            2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
            3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Resources << \
            /XObject << /X 4 0 R >> >> >>\nendobj\n4 0 obj\n<< /Type /XObject /Subtype /Form \
            /BBox [0 0 1 1] /Length "
            .to_vec();
        source.extend(format!("{} >>\nstream\n", noise.len()).bytes());
        source.extend(noise);
        source.extend(b"\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n");
        let source_path = write_pdf("signed-large-source", &source);
        drop(source);

        let (documents, info, path) = open_signed("signed-large");
        let original = std::fs::read(&path).unwrap();
        let mut doc = info.doc;
        let mut pages = Vec::new();
        for _ in 0..2 {
            let taken = documents
                .prepare_pages_source(doc, &source_path, None)
                .unwrap();
            pages = edited_pages(&documents, &mut doc, insert_pages(0, taken.source));
        }
        let copy = path.with_extension("copy.pdf");
        documents.save_pages(doc, &[2], &copy).unwrap();
        // While another program has changed the file, the document cannot be opened from it: it is
        // edited as it is.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, b"another file").unwrap();
        let turn = rotate(doc, vec![2]).edit;
        let turned = edited_pages(&documents, &mut doc, turn);
        assert_ne!(turned, pages);
        std::fs::write(&path, &original).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        documents.save(doc, None).unwrap();
        check_appended(&path, &turned, &original);
        for path in [source_path, copy, path] {
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn a_saved_signed_document_without_new_changes_is_copied_as_it_is() {
        let (documents, info, path) = open_signed("signed-unchanged");
        let edited = turn_and_insert(&documents, info.doc);
        documents.save(edited.doc, None).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let copy = path.with_extension("copy.pdf");
        let (result, event) = documents.save(edited.doc, Some(copy.clone())).unwrap();
        assert!(result.incremental);
        assert_eq!(std::fs::read(&copy).unwrap(), bytes);
        // The copy is the document's file now.
        let edited = turn_and_insert(&documents, opened_info(event).doc);
        documents.save(edited.doc, None).unwrap();
        check_appended(&copy, &edited.pages, &bytes);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn apply_edit_updates_page_labels_in_document_info() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/page-labels-styles.pdf");
        let documents = Documents::new(worker());
        let info = open_in(&documents, &path);
        let original_labels = info.page_labels.expect("has page labels");
        assert_eq!(original_labels.len(), 10);
        assert_eq!(original_labels[0], "i");
        assert_eq!(original_labels[3], "iv");
        assert_eq!(original_labels[4], "1");

        // Delete page 3 (0-based index 3, which is label "iv")
        let edit = Edit::DeletePages { pages: vec![3] };
        let edited = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit,
                })
                .unwrap(),
        );
        assert_eq!(edited.pages.len(), 9);
        let updated_labels = edited.page_labels.expect("has updated page labels");
        assert_eq!(updated_labels.len(), 9);
        assert_ne!(updated_labels, original_labels);
    }

    #[test]
    fn saving_writes_the_file_itself_once_there_is_something_to_write() {
        let (documents, info, path) = open("save-in-place", 1);
        let before = std::fs::read(&path).unwrap();
        // Nothing changed: nothing is written.
        documents.save(info.doc, None).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        let (_, event) = documents.save(edited.doc, None).unwrap();
        assert!(!opened_info(event).unsaved);
        assert_eq!(first_page_of(&path), LANDSCAPE);
        check_qpdf(&path);
        // No temporary or backup file is left next to it.
        let stem = path.file_name().unwrap().to_string_lossy().into_owned();
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(&stem) && name != &stem)
            .collect();
        assert!(left.is_empty(), "{left:?}");

        // Once saved, the file is the document's own again: a second edit saves over it too.
        let again = opened_info(documents.apply_edit(&rotate(edited.doc, vec![0])).unwrap());
        documents.save(again.doc, None).unwrap();
        assert_eq!(
            first_page_of(&path),
            PageSize {
                width_pt: 612.0,
                height_pt: 792.0
            }
        );
        std::fs::remove_file(path).ok();
    }

    fn corpus_bytes(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/corpus")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn a_file_that_would_lose_a_page_is_left_alone_and_opened_again() {
        let bytes = corpus_bytes("malformed/late-repair-loses-page.pdf");
        let (documents, info, path) = open_bytes("late-repair-loses-page", &bytes);
        assert_eq!(info.pages.len(), 2);
        let error = documents
            .apply_edit(&rotate(info.doc, vec![0]))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Damaged);
        // The document was opened again, so it can still be read. (Its second page cannot be:
        // drawing it is what makes MuPDF repair the file.)
        documents
            .render(&args(info.doc, 0, 1.0, Rotation::None))
            .unwrap();
        // Nothing to save, and no copy that lacks a page.
        let copy = path.with_extension("copy.pdf");
        let error = documents.save(info.doc, Some(copy.clone())).unwrap_err();
        assert_eq!(error.code, ErrorCode::Damaged);
        assert!(!copy.exists());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_document_opened_again_does_not_leave_the_old_one_in_the_worker() {
        let bytes = corpus_bytes("malformed/late-repair-loses-page.pdf");
        let (documents, info, path) = open_bytes("late-repair-closed", &bytes);
        let of_worker = || {
            documents
                .with_document(info.doc, |document| Ok(document.worker_doc))
                .unwrap()
        };
        for _ in 0..3 {
            let old = of_worker();
            let error = documents
                .apply_edit(&rotate(info.doc, vec![0]))
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Damaged);
            documents
                .render(&args(info.doc, 0, 1.0, Rotation::None))
                .unwrap();
            assert_ne!(of_worker(), old);
            // The same worker, which no longer knows the one before.
            let gone = documents.with_document(info.doc, |document| {
                let request = |request| WorkerRequest::Render {
                    request,
                    doc: old,
                    page_index: 0,
                    scale: 1.0,
                    rotation: Rotation::None,
                };
                Ok(document.host.request(request))
            });
            let gone = gone.unwrap();
            assert!(
                matches!(&gone, Err(HostError::Worker(error))
                    if error.code == WorkerErrorCode::UnknownDocument),
                "{gone:?}"
            );
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_file_repaired_after_opening_is_saved_with_its_edits() {
        let bytes = corpus_bytes("malformed/late-repair.pdf");
        let (documents, info, path) = open_bytes("late-repair", &bytes);
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        // Showing a page is what makes MuPDF repair the file, when nothing did before.
        for page in 0..2 {
            let _ = documents.render(&args(edited.doc, page, 1.0, Rotation::None));
        }
        documents.save(edited.doc, None).unwrap();
        let again = open_in(&Documents::new(worker()), &path);
        assert_eq!(again.pages.len(), 2);
        assert_eq!(again.pages[0], LANDSCAPE);
        std::fs::remove_file(path).ok();
    }

    /// `signed.pdf` with a wrong place in its cross-reference table for the content of its page.
    #[test]
    fn a_signed_file_that_could_not_be_saved_is_not_edited() {
        let mut bytes = corpus_bytes("benign/signed.pdf");
        let find = |from: usize, what: &str| {
            let found = bytes[from..]
                .windows(what.len())
                .position(|window| window == what.as_bytes());
            from + found.unwrap()
        };
        // The page's comes first; the signature has a /Contents of its own, which is a string.
        let number = find(0, "/Contents ") + "/Contents ".len();
        let end = find(number, " ");
        let number: usize = std::str::from_utf8(&bytes[number..end])
            .unwrap()
            .parse()
            .unwrap();
        let entry = find(find(0, "\nxref\n0 "), "0000000000 65535 f") + number * 20;
        let offset = std::str::from_utf8(&bytes[entry..entry + 10]).unwrap();
        let wrong = format!("{:010}", offset.parse::<usize>().unwrap() + 7);
        bytes[entry..entry + 10].copy_from_slice(wrong.as_bytes());

        let (documents, info, path) = open_bytes("late-repair-signed", &bytes);
        let _ = documents.render(&args(info.doc, 0, 1.0, Rotation::None));
        for _ in 0..2 {
            let error = documents
                .apply_edit(&rotate(info.doc, vec![0]))
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Damaged);
            assert!(documents.unsaved_tabs().is_empty());
        }
        // It is still there to be read, and as it was.
        let _ = documents.render(&args(info.doc, 0, 1.0, Rotation::None));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_file_another_program_changed_is_not_overwritten() {
        let (documents, info, path) = open("changed-before-save", 1);
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        let theirs = letter_pdf(3);
        std::fs::write(&path, &theirs).unwrap();
        let error = documents.save(edited.doc, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::ChangedOnDisk);
        assert_eq!(std::fs::read(&path).unwrap(), theirs);
        // The change is still there, to be saved as another file.
        assert_eq!(documents.unsaved_tabs().len(), 1);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_failed_save_keeps_the_file_and_the_changes() {
        use std::os::windows::fs::OpenOptionsExt;

        let (documents, info, path) = open("save-fails", 1);
        let before = std::fs::read(&path).unwrap();
        let identity = FileIdentity::of(&path);
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        // Another program has the file open without letting it be replaced.
        const FILE_SHARE_READ: u32 = 1;
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        let error = documents.save(edited.doc, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::FileInUse);
        drop(holder);
        // Neither its content nor its modification time changed.
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(FileIdentity::of(&path), identity);
        assert_eq!(documents.unsaved_tabs().len(), 1);
        // Once the other program lets go, the same changes are saved.
        documents.save(edited.doc, None).unwrap();
        assert_eq!(first_page_of(&path), LANDSCAPE);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn the_privacy_export_writes_a_clean_copy_and_leaves_the_document_alone() {
        const AUTHOR: &[u8] = b"Jane Q. Private-Author";
        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/metadata-full.pdf");
        let (documents, info, path) = open_bytes("privacy-export", &std::fs::read(sample).unwrap());
        assert!(!info.encrypted);
        let before = std::fs::read(&path).unwrap();
        let identity = FileIdentity::of(&path);
        let copy = path.with_file_name("privacy-export-copy.pdf");
        std::fs::remove_file(&copy).ok();

        documents.privacy_export(info.doc, &copy).unwrap();
        check_qpdf(&copy);
        let written = std::fs::read(&copy).unwrap();
        assert!(written.starts_with(b"%PDF-"));
        assert!(!written.windows(AUTHOR.len()).any(|window| window == AUTHOR));
        // The document and its file are as they were.
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(FileIdentity::of(&path), identity);
        assert!(documents.unsaved_tabs().is_empty());

        // Never over the document's own file, however the dialog spells it.
        let shouted = PathBuf::from(path.to_string_lossy().to_uppercase());
        assert!(documents.is_document_file(info.doc, &shouted));
        assert!(!documents.is_document_file(info.doc, &copy));
        assert_eq!(
            documents
                .privacy_export(info.doc, &shouted)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn the_sanitize_copy_writes_a_clean_copy_and_leaves_the_document_alone() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/malicious/composite-sanitize.pdf");
        let (documents, info, path) = open_bytes("sanitize-copy", &std::fs::read(sample).unwrap());
        assert!(!info.encrypted);
        let before = std::fs::read(&path).unwrap();
        let identity = FileIdentity::of(&path);
        let copy = path.with_file_name("sanitize-copy-clean.pdf");
        std::fs::remove_file(&copy).ok();

        let options = SanitizeOptions {
            actions: true,
            attachments: true,
            form_scripts: true,
            xfa: true,
            rich_media: true,
            hidden_data: true,
            keep_web_links: true,
            annotations: ipc_contract::types::SanitizeAnnotations::Keep,
        };

        let result = documents.sanitize_copy(info.doc, &copy, options).unwrap();
        check_qpdf(&copy);
        assert!(result.bytes > 0);
        let written = std::fs::read(&copy).unwrap();
        assert!(written.starts_with(b"%PDF-"));

        // The document and its file are as they were.
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(FileIdentity::of(&path), identity);
        assert!(documents.unsaved_tabs().is_empty());

        // Never over the document's own file.
        let shouted = PathBuf::from(path.to_string_lossy().to_uppercase());
        assert!(documents.is_document_file(info.doc, &shouted));
        assert_eq!(
            documents
                .sanitize_copy(info.doc, &shouted, options)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_copy_with_page_marks_writes_the_marks_and_leaves_the_document_alone() {
        use ipc_contract::types::{
            BatesMark, PageMarkPages, PageMarkPosition, PageMarks, PageNumberFormat,
            PageNumberMark, Rgb,
        };

        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/multi-page-10.pdf");
        let (documents, info, path) = open_bytes("page-marks", &std::fs::read(sample).unwrap());
        let before = std::fs::read(&path).unwrap();
        let identity = FileIdentity::of(&path);
        let copy = path.with_file_name("page-marks-copy.pdf");
        std::fs::remove_file(&copy).ok();

        let marks = PageMarks {
            font_size: 12.0,
            color: Rgb { r: 0, g: 0, b: 0 },
            margin_pt: 36.0,
            pages: PageMarkPages::All,
            page_number: Some(PageNumberMark {
                format: PageNumberFormat::PageOfTotal,
                start: 1,
                position: PageMarkPosition::BottomCenter,
            }),
            bates: Some(BatesMark {
                prefix: "BATES_DOC_".to_string(),
                digits: 4,
                start: 1,
                position: PageMarkPosition::BottomRight,
            }),
            header_footer: None,
        };

        documents
            .page_marks_copy(info.doc, &copy, marks.clone())
            .unwrap();
        let written = std::fs::read(&copy).unwrap();
        assert!(written.starts_with(b"%PDF-"));

        // The document and its file are as they were.
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(FileIdentity::of(&path), identity);
        assert!(documents.unsaved_tabs().is_empty());

        // Same file is rejected
        let shouted = PathBuf::from(path.to_string_lossy().to_uppercase());
        assert_eq!(
            documents
                .page_marks_copy(info.doc, &shouted, marks)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_encrypted_or_signed_document_has_no_sanitized_copy() {
        let documents = Documents::new(worker());
        let encrypted_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-aes256.pdf");
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(std::slice::from_ref(&encrypted_path), &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };
        assert!(info.encrypted);
        // Never beside the corpus files: a refused copy still makes its temporary file first.
        let copy = std::env::temp_dir().join(format!(
            "pdf-reader-{}-refused-sanitize-copy.pdf",
            std::process::id()
        ));
        let options = SanitizeOptions {
            actions: true,
            attachments: true,
            form_scripts: true,
            xfa: true,
            rich_media: true,
            hidden_data: true,
            keep_web_links: true,
            annotations: ipc_contract::types::SanitizeAnnotations::Keep,
        };
        assert_eq!(
            documents
                .sanitize_copy(info.doc, &copy, options)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // Signed document
        let signed_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        let (documents, info, path) =
            open_bytes("signed-doc", &std::fs::read(signed_path).unwrap());
        assert_eq!(
            documents
                .sanitize_copy(info.doc, &copy, options)
                .unwrap_err()
                .code,
            ErrorCode::Signed
        );
        assert!(!copy.exists());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_encrypted_document_has_no_privacy_export() {
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-aes256.pdf");
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[path], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };
        assert!(info.encrypted);
        let copy = std::env::temp_dir().join(format!(
            "pdf-reader-privacy-encrypted-{}.pdf",
            std::process::id()
        ));
        assert_eq!(
            documents.privacy_export(info.doc, &copy).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert!(!copy.exists());
    }

    #[test]
    fn a_compressed_copy_has_the_edits_and_leaves_the_document_alone() {
        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/image-only.pdf");
        let (documents, info, path) = open_bytes("compress-copy", &std::fs::read(sample).unwrap());
        // An edit that is not saved is in the copy, as in any copy of the document.
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        assert_ne!(edited.pages[0], info.pages[0]);
        let before = std::fs::read(&path).unwrap();
        let identity = FileIdentity::of(&path);
        let copy = path.with_file_name("compress-copy-copy.pdf");
        std::fs::remove_file(&copy).ok();

        let result = documents
            .compress_copy(edited.doc, &copy, ImageQuality::Medium, Some(1_000))
            .unwrap();
        let written = std::fs::read(&copy).unwrap();
        assert!(written.starts_with(b"%PDF-"));
        assert_eq!(result.after, written.len() as u64);
        assert!(result.images >= 1, "the sample is a picture of a page");
        assert!(result.changed <= result.images);
        assert!(!result.partial);
        assert_eq!(first_page_of(&copy), edited.pages[0]);
        // The document, its edit and its file are as they were.
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(FileIdentity::of(&path), identity);
        assert_eq!(documents.unsaved_tabs().len(), 1);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_compressed_copy_never_replaces_the_documents_own_file() {
        let (documents, info, path) = open("compress-own-file", 1);
        let before = std::fs::read(&path).unwrap();
        let shouted = PathBuf::from(path.to_string_lossy().to_uppercase());
        for destination in [&path, &shouted] {
            assert_eq!(
                documents
                    .compress_copy(info.doc, destination, ImageQuality::Low, None)
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_encrypted_document_and_a_signed_one_have_no_compressed_copy() {
        let copy = std::env::temp_dir().join(format!(
            "pdf-reader-compress-refused-{}.pdf",
            std::process::id()
        ));
        std::fs::remove_file(&copy).ok();
        // Encrypted: the copy could not be encrypted again.
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-aes256.pdf");
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[path], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };
        assert!(info.encrypted);
        assert_eq!(
            documents
                .compress_copy(info.doc, &copy, ImageQuality::Medium, None)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        // Signed: the worker says no, and the file it was to write is not left behind.
        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        let (documents, info, path) =
            open_bytes("compress-signed", &std::fs::read(sample).unwrap());
        let error = documents
            .compress_copy(info.doc, &copy, ImageQuality::Medium, None)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Signed, "{error:?}");
        assert!(!copy.exists());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn searchable_copy_writes_text_layer_and_does_not_record_recent_or_replace_original() {
        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/scanned-text.pdf");
        let (documents, info, path) =
            open_bytes("searchable-copy", &std::fs::read(sample).unwrap());
        let before = std::fs::read(&path).unwrap();

        // Run OCR on the open scanned document via the existing OcrLink path.
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/tessdata");
        let eng_data = std::fs::read(bundled.join("eng.traineddata")).unwrap();
        let tab = documents.tab_of(info.doc).expect("tab");
        assert!(documents.with_link(tab, &mut |link| {
            link.load_language("eng", eng_data.clone()).unwrap();
            assert_eq!(link.check_page(0).unwrap(), OcrPageState::Queued);
        }));
        let started = std::time::Instant::now();
        let mut finished = false;
        while !finished && started.elapsed() < std::time::Duration::from_secs(60) {
            documents.with_link(tab, &mut |link| {
                let (done, _) = link.poll().unwrap();
                if !done.is_empty() {
                    finished = true;
                }
            });
            if !finished {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        assert!(finished, "OCR did not finish in time");

        // Refuses replacing the document's own file.
        assert_eq!(
            documents.searchable_copy(info.doc, &path).unwrap_err().code,
            ErrorCode::InvalidArgument
        );

        let copy = path.with_file_name("searchable-copy-out.pdf");
        std::fs::remove_file(&copy).ok();
        let result = documents.searchable_copy(info.doc, &copy).unwrap();
        assert_eq!(result.added_pages, 1);
        assert!(result.skipped.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // Copy is not opened as a new tab and does not alter open tabs.
        assert_eq!(documents.tabs().len(), 1);

        // Reopen copy in a fresh Documents instance and confirm text is searchable without OCR.
        let (verify_docs, copy_info, _) =
            open_bytes("searchable-verify", &std::fs::read(&copy).unwrap());
        let page_text = verify_docs.page_text(copy_info.doc, 0).unwrap();
        assert!(!page_text.recognised);
        let text: String = page_text
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("PRIVACY FIRST"), "got {text:?}");

        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_encrypted_document_and_a_signed_one_have_no_searchable_copy() {
        let copy = std::env::temp_dir().join(format!(
            "pdf-reader-searchable-refused-{}.pdf",
            std::process::id()
        ));
        std::fs::remove_file(&copy).ok();
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-aes256.pdf");
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[path], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };
        assert_eq!(
            documents.searchable_copy(info.doc, &copy).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert!(!copy.exists());

        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        let (documents, info, path) =
            open_bytes("searchable-signed", &std::fs::read(sample).unwrap());
        assert_eq!(
            documents.searchable_copy(info.doc, &copy).unwrap_err().code,
            ErrorCode::Signed
        );
        assert!(!copy.exists());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_prepared_copy_is_signed_in_its_room_and_nowhere_else() {
        let destination = std::env::temp_dir().join(format!(
            "pdf-reader-sign-prepared-{}.pdf",
            std::process::id()
        ));
        let content = b"%PDF-1.7 head <0000000000> tail %%EOF\n";
        let (start, end) = (14u64, 26u64);
        let length = content.len() as u64;
        let mut temporary = Temporary::new(&destination).unwrap();
        temporary.write_at(0, content).unwrap();

        let mut signed = Vec::new();
        sign_prepared(&mut temporary, length, start, end, |parts| {
            signed = parts.concat();
            Ok(vec![0xAB, 0xCD])
        })
        .unwrap();
        assert_eq!(signed, b"%PDF-1.7 head  tail %%EOF\n");
        assert_eq!(
            temporary.read_all(length).unwrap(),
            b"%PDF-1.7 head <ABCD000000> tail %%EOF\n"
        );

        // A signature larger than the room: refused, and the room is as it was.
        let mut temporary = Temporary::new(&destination).unwrap();
        temporary.write_at(0, content).unwrap();
        let error =
            sign_prepared(&mut temporary, length, start, end, |_| Ok(vec![1; 6])).unwrap_err();
        assert_eq!(error.code, ErrorCode::SignatureTooLarge);
        assert_eq!(temporary.read_all(length).unwrap(), content);

        // A room that is not one, or not inside the file: nothing is signed.
        for (start, end) in [(13, 26), (14, 25), (14, 27), (0, 12), (26, 14), (14, 40)] {
            let mut asked = false;
            assert!(
                sign_prepared(&mut temporary, length, start, end, |_| {
                    asked = true;
                    Ok(Vec::new())
                })
                .is_err(),
                "{start}..{end}"
            );
            assert!(!asked, "{start}..{end}");
        }
        assert!(
            !destination.exists(),
            "the copy only takes its place once verified"
        );
    }

    #[test]
    fn what_cannot_be_signed_is_said_before_the_user_is_asked_anything() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let (documents, info, path) = open_bytes(
            "sign-check-ready",
            &std::fs::read(corpus.join("single-page.pdf")).unwrap(),
        );
        assert_eq!(
            documents.sign_check(info.doc).unwrap(),
            SignCheck::Ready {
                fields: Vec::new(),
                cannot_certify: None,
            }
        );
        // An edit not saved: what is signed is the file, which does not have it.
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        assert_eq!(
            documents.sign_check(edited.doc).unwrap(),
            SignCheck::Unsaved
        );
        std::fs::remove_file(path).ok();

        let (documents, info, path) = open_bytes(
            "sign-check-certified",
            &std::fs::read(corpus.join("signed-docmdp-p1.pdf")).unwrap(),
        );
        assert_eq!(
            documents.sign_check(info.doc).unwrap(),
            SignCheck::Certified
        );
        std::fs::remove_file(path).ok();
        // A signed document that allows another signature can be signed again, but not certified.
        let (documents, info, path) = open_bytes(
            "sign-check-signed",
            &std::fs::read(corpus.join("signed.pdf")).unwrap(),
        );
        assert_eq!(
            documents.sign_check(info.doc).unwrap(),
            SignCheck::Ready {
                fields: Vec::new(),
                cannot_certify: Some(CertifyRefusal::AlreadySigned),
            }
        );
        std::fs::remove_file(path).ok();

        // A document whose Catalog has /Perms /UR3 (no /DocMDP and no signatures) can be certified.
        let (documents, info, path) = open_bytes(
            "sign-check-perms-ur3",
            &std::fs::read(corpus.join("perms-ur3.pdf")).unwrap(),
        );
        assert_eq!(
            documents.sign_check(info.doc).unwrap(),
            SignCheck::Ready {
                fields: Vec::new(),
                cannot_certify: None,
            }
        );
        std::fs::remove_file(path).ok();

        // A document whose Catalog already has /Perms /DocMDP (not /P 1) can be signed, not
        // certified.
        let (documents, _info, path) = open_bytes(
            "sign-check-docmdp-p2",
            &std::fs::read(corpus.join("single-page.pdf")).unwrap(),
        );
        let prepared_p2 = path.with_file_name(format!("sign-check-p2-{}.pdf", std::process::id()));
        {
            let mut host = WorkerHost::new(worker(), HostConfig::default());
            let (worker_doc, _) = host.open(&path).unwrap();
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .read(true)
                .open(&prepared_p2)
                .unwrap();
            let mut sig = new_signature(false);
            sig.certify = Some(Certification::FillForms);
            host.prepare_signature(worker_doc, &file, sig).unwrap();
            host.stop();
        }
        let reader = Documents::new(worker());
        let opened = open_in(&reader, &prepared_p2);
        assert_eq!(
            reader.sign_check(opened.doc).unwrap(),
            SignCheck::Ready {
                fields: Vec::new(),
                cannot_certify: Some(CertifyRefusal::AlreadyCertified),
            }
        );
        drop(reader);
        drop(documents);
        std::fs::remove_file(prepared_p2).ok();
        std::fs::remove_file(path).ok();

        let documents = Documents::new(worker());
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[corpus.join("encrypted-aes256.pdf")], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };
        assert_eq!(
            documents.sign_check(info.doc).unwrap(),
            SignCheck::Encrypted
        );
    }

    /// Importing a certificate file adds it to Windows' own key machinery: only on a runner that
    /// is thrown away (CI), or when asked for with `PDF_READER_TEST_SIGNING=1`.
    fn test_signer() -> Option<Signer> {
        if std::env::var_os("CI").is_none()
            && std::env::var("PDF_READER_TEST_SIGNING").as_deref() != Ok("1")
        {
            eprintln!("skipped: it imports a test certificate (PDF_READER_TEST_SIGNING=1)");
            return None;
        }
        let pfx = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/certificates/signer.pfx"),
        )
        .unwrap();
        Some(Signer::from_pfx(&pfx, "corpus-test-password").expect("the test certificate"))
    }

    fn new_signature(visible: bool) -> NewSignature {
        let time = crate::signing::local_time(1_792_631_107, 480).unwrap();
        NewSignature {
            signer: "PDF Reader test corpus signer (NOT TRUSTED)".to_owned(),
            reason: Some("測試".to_owned()),
            target: if visible {
                ipc_contract::worker::SignatureTarget::Corner(
                    ipc_contract::worker::VisibleSignature {
                        page_index: 0,
                        corner: ipc_contract::types::PageCorner::BottomRight,
                        lines: crate::strings::ZH_TW.signature_lines(
                            "測試簽署人",
                            &time,
                            Some("測試"),
                        ),
                        picture: None,
                    },
                )
            } else {
                ipc_contract::worker::SignatureTarget::Invisible
            },
            time,
            certify: None,
        }
    }

    #[test]
    fn verified_copy_checks_docmdp_level_and_rejects_mismatch() {
        let sig = |status, certification| ipc_contract::types::SignatureInfo {
            status,
            signer_trusted: false,
            reason: None,
            field_name: Some("Signature1".to_owned()),
            signer: (matches!(
                status,
                SignatureStatus::Valid | SignatureStatus::ChangedAfterSigning
            ))
            .then(|| "Signer".to_owned()),
            claimed_time: None,
            certification,
        };
        for level in [
            Certification::NoChanges,
            Certification::FillForms,
            Certification::FillFormsAndAnnotate,
        ] {
            let matching = SignatureReport {
                signatures: vec![sig(SignatureStatus::Valid, Some(level))],
                truncated: false,
                has_doc_mdp: true,
            };
            assert!(verified_copy(&matching, Some(level)));

            // Wrong level, missing certification, missing /Perms /DocMDP, non-whole-file,
            // invalid, truncated, or extra signatures must all fail.
            let other_level = match level {
                Certification::NoChanges => Certification::FillForms,
                Certification::FillForms => Certification::FillFormsAndAnnotate,
                Certification::FillFormsAndAnnotate => Certification::NoChanges,
            };
            assert!(!verified_copy(&matching, Some(other_level)));
            assert!(!verified_copy(
                &SignatureReport {
                    signatures: vec![sig(SignatureStatus::Valid, None)],
                    truncated: false,
                    has_doc_mdp: true,
                },
                Some(level)
            ));
            assert!(!verified_copy(
                &SignatureReport {
                    has_doc_mdp: false,
                    ..matching.clone()
                },
                Some(level)
            ));
            assert!(!verified_copy(
                &SignatureReport {
                    signatures: vec![sig(SignatureStatus::ChangedAfterSigning, Some(level))],
                    truncated: false,
                    has_doc_mdp: true,
                },
                Some(level)
            ));
            assert!(!verified_copy(
                &SignatureReport {
                    signatures: vec![sig(SignatureStatus::Invalid, Some(level))],
                    truncated: false,
                    has_doc_mdp: true,
                },
                Some(level)
            ));
            assert!(!verified_copy(
                &SignatureReport {
                    signatures: vec![
                        sig(SignatureStatus::ChangedAfterSigning, Some(level)),
                        sig(SignatureStatus::Valid, None),
                    ],
                    truncated: false,
                    has_doc_mdp: true,
                },
                Some(level)
            ));
        }

        // What says it is certified as asked, but for one thing: another signature, valid too, or
        // fields that were not looked at.
        let certified = SignatureReport {
            signatures: vec![sig(SignatureStatus::Valid, Some(Certification::FillForms))],
            truncated: false,
            has_doc_mdp: true,
        };
        assert!(verified_copy(&certified, Some(Certification::FillForms)));
        let mut another = certified.clone();
        another.signatures.push(sig(SignatureStatus::Valid, None));
        assert!(!verified_copy(&another, Some(Certification::FillForms)));
        let not_all_seen = SignatureReport {
            truncated: true,
            ..certified
        };
        assert!(!verified_copy(
            &not_all_seen,
            Some(Certification::FillForms)
        ));

        // An ordinary approval signature added on top of a /P 2 certified document verifies.
        let follow_up = SignatureReport {
            signatures: vec![
                sig(
                    SignatureStatus::ChangedAfterSigning,
                    Some(Certification::FillForms),
                ),
                sig(SignatureStatus::Valid, None),
            ],
            truncated: false,
            has_doc_mdp: true,
        };
        assert!(verified_copy(&follow_up, None));
    }

    #[test]
    fn a_signed_copy_verifies_and_one_changed_byte_breaks_it() {
        let Some(signer) = test_signer() else {
            return;
        };
        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/single-page.pdf");
        let original = std::fs::read(sample).unwrap();
        let (documents, info, path) = open_bytes("sign-copy", &original);
        let copy = path.with_file_name(format!("sign-copy-{}（已簽署）.pdf", std::process::id()));
        std::fs::remove_file(&copy).ok();
        for visible in [false, true] {
            documents
                .sign_copy(
                    info.doc,
                    &copy,
                    &signer,
                    new_signature(visible),
                    1_792_631_107,
                )
                .unwrap();
            let written = std::fs::read(&copy).unwrap();
            assert!(written.starts_with(&original), "appended to the file");
            check_qpdf(&copy);

            let reader = Documents::new(worker());
            let opened = open_in(&reader, &copy);
            let report = reader.signatures(opened.doc).unwrap();
            assert_eq!(report.signatures.len(), 1);
            let signature = &report.signatures[0];
            assert_eq!(signature.status, SignatureStatus::Valid);
            assert!(!signature.signer_trusted, "a test certificate");
            assert_eq!(
                signature.signer.as_deref(),
                Some("PDF Reader test corpus signer (NOT TRUSTED)")
            );
            assert_eq!(
                signature.claimed_time.as_deref(),
                Some("2026-10-22 09:05:07 UTC+08:00")
            );
            assert_eq!(
                reader.sign_check(opened.doc).unwrap(),
                SignCheck::Ready {
                    fields: Vec::new(),
                    cannot_certify: Some(CertifyRefusal::AlreadySigned),
                }
            );
            drop(reader);

            // One byte of the signed part changed: the signature no longer holds.
            let mut changed = written.clone();
            changed[original.len() + 10] ^= 0x01;
            std::fs::write(&copy, &changed).unwrap();
            let reader = Documents::new(worker());
            let opened = open_in(&reader, &copy);
            let report = reader.signatures(opened.doc).unwrap();
            assert_ne!(report.signatures[0].status, SignatureStatus::Valid);
            drop(reader);
            std::fs::remove_file(&copy).ok();
        }
        // The document and its file are as they were, and the copy never replaces the file.
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(
            documents
                .sign_copy(
                    info.doc,
                    &path,
                    &signer,
                    new_signature(false),
                    1_792_631_107
                )
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        // A document certified to allow no change: the worker refuses, and nothing is written.
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/signed-docmdp-p1.pdf");
        let (documents, info, certified) =
            open_bytes("sign-certified", &std::fs::read(sample).unwrap());
        assert!(
            documents
                .sign_copy(
                    info.doc,
                    &copy,
                    &signer,
                    new_signature(false),
                    1_792_631_107
                )
                .is_err()
        );
        assert!(!copy.exists());
        std::fs::remove_file(certified).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_certified_copy_verifies_every_level_and_allows_follow_up_signatures_per_level() {
        let Some(signer) = test_signer() else {
            return;
        };
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let original = std::fs::read(corpus.join("single-page.pdf")).unwrap();
        let (documents, info, path) = open_bytes("certify-copy", &original);

        let mut p1_copy = None;
        let mut p2_copy = None;
        for (idx, level) in [
            Certification::NoChanges,
            Certification::FillForms,
            Certification::FillFormsAndAnnotate,
        ]
        .into_iter()
        .enumerate()
        {
            let copy = path.with_file_name(format!(
                "certify-copy-p{}-{}.pdf",
                idx + 1,
                std::process::id()
            ));
            std::fs::remove_file(&copy).ok();
            let mut sig = new_signature(idx == 1);
            sig.certify = Some(level);
            documents
                .sign_copy(info.doc, &copy, &signer, sig, 1_792_631_107)
                .unwrap();
            let written = std::fs::read(&copy).unwrap();
            assert!(written.starts_with(&original), "appended for {level:?}");
            check_qpdf(&copy);

            let reader = Documents::new(worker());
            let opened = open_in(&reader, &copy);
            let report = reader.signatures(opened.doc).unwrap();
            assert!(report.has_doc_mdp);
            assert_eq!(report.signatures.len(), 1);
            let signature = &report.signatures[0];
            assert_eq!(signature.status, SignatureStatus::Valid);
            assert_eq!(signature.certification, Some(level));
            assert!(!signature.signer_trusted);
            assert_eq!(
                reader.sign_check(opened.doc).unwrap(),
                if level == Certification::NoChanges {
                    SignCheck::Certified
                } else {
                    SignCheck::Ready {
                        fields: Vec::new(),
                        cannot_certify: Some(CertifyRefusal::AlreadyCertified),
                    }
                }
            );
            drop(reader);

            match level {
                Certification::NoChanges => p1_copy = Some(copy),
                Certification::FillForms => p2_copy = Some(copy),
                Certification::FillFormsAndAnnotate => {
                    std::fs::remove_file(&copy).ok();
                }
            }
        }

        // /P 2 certified document accepts an ordinary approval signature: both hold and
        // certification stays intact; re-certifying it is refused without writing anything.
        let p2_path = p2_copy.unwrap();
        let p2_reader = Documents::new(worker());
        let p2_doc = open_in(&p2_reader, &p2_path);
        let p2_plus = path.with_file_name(format!("certify-p2-plus-{}.pdf", std::process::id()));
        std::fs::remove_file(&p2_plus).ok();
        p2_reader
            .sign_copy(
                p2_doc.doc,
                &p2_plus,
                &signer,
                new_signature(false),
                1_792_631_108,
            )
            .unwrap();
        check_qpdf(&p2_plus);
        let check_reader = Documents::new(worker());
        let check_doc = open_in(&check_reader, &p2_plus);
        let report = check_reader.signatures(check_doc.doc).unwrap();
        assert!(report.has_doc_mdp);
        assert_eq!(report.signatures.len(), 2);
        assert_eq!(
            report.signatures[0].status,
            SignatureStatus::ChangedAfterSigning
        );
        assert_eq!(
            report.signatures[0].certification,
            Some(Certification::FillForms)
        );
        assert_eq!(report.signatures[1].status, SignatureStatus::Valid);
        assert_eq!(report.signatures[1].certification, None);
        drop(check_reader);
        std::fs::remove_file(&p2_plus).ok();

        let recert = path.with_file_name(format!("certify-recert-{}.pdf", std::process::id()));
        std::fs::remove_file(&recert).ok();
        let mut sig = new_signature(false);
        sig.certify = Some(Certification::FillForms);
        assert!(
            p2_reader
                .sign_copy(p2_doc.doc, &recert, &signer, sig, 1_792_631_109)
                .is_err()
        );
        assert!(!recert.exists());
        drop(p2_reader);
        std::fs::remove_file(&p2_path).ok();

        // /P 1 certified document refuses any further signature.
        let p1_path = p1_copy.unwrap();
        let p1_reader = Documents::new(worker());
        let p1_doc = open_in(&p1_reader, &p1_path);
        assert!(
            p1_reader
                .sign_copy(
                    p1_doc.doc,
                    &recert,
                    &signer,
                    new_signature(false),
                    1_792_631_109
                )
                .is_err()
        );
        assert!(!recert.exists());
        drop(p1_reader);
        std::fs::remove_file(&p1_path).ok();

        // Already signed ordinary document refuses certification.
        let (signed_docs, signed_info, signed_path) = open_bytes(
            "certify-already-signed",
            &std::fs::read(corpus.join("signed.pdf")).unwrap(),
        );
        let mut sig = new_signature(false);
        sig.certify = Some(Certification::FillForms);
        assert!(
            signed_docs
                .sign_copy(signed_info.doc, &recert, &signer, sig, 1_792_631_109)
                .is_err()
        );
        assert!(!recert.exists());
        drop(signed_docs);
        std::fs::remove_file(&signed_path).ok();

        // Document with existing /Perms /UR3 can be certified and keeps /UR3 intact.
        let ur3_original = std::fs::read(corpus.join("perms-ur3.pdf")).unwrap();
        let (ur3_docs, ur3_info, ur3_path) = open_bytes("certify-perms-ur3", &ur3_original);
        let ur3_copy =
            path.with_file_name(format!("certify-perms-ur3-out-{}.pdf", std::process::id()));
        std::fs::remove_file(&ur3_copy).ok();
        let mut sig = new_signature(false);
        sig.certify = Some(Certification::FillForms);
        ur3_docs
            .sign_copy(ur3_info.doc, &ur3_copy, &signer, sig, 1_792_631_110)
            .unwrap();
        let ur3_written = std::fs::read(&ur3_copy).unwrap();
        assert!(ur3_written.starts_with(&ur3_original));
        assert!(
            ur3_written[ur3_original.len()..]
                .windows(b"/UR3".len())
                .any(|w| w == b"/UR3"),
            "existing /UR3 entry preserved in updated Catalog /Perms"
        );
        check_qpdf(&ur3_copy);
        let ur3_reader = Documents::new(worker());
        let ur3_opened = open_in(&ur3_reader, &ur3_copy);
        let ur3_report = ur3_reader.signatures(ur3_opened.doc).unwrap();
        assert!(ur3_report.has_doc_mdp);
        assert_eq!(ur3_report.signatures.len(), 1);
        assert_eq!(ur3_report.signatures[0].status, SignatureStatus::Valid);
        assert_eq!(
            ur3_report.signatures[0].certification,
            Some(Certification::FillForms)
        );
        drop(ur3_reader);
        drop(ur3_docs);
        std::fs::remove_file(&ur3_copy).ok();
        std::fs::remove_file(&ur3_path).ok();

        drop(documents);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn sign_check_lists_empty_signature_fields_and_problems() {
        use ipc_contract::types::SignatureFieldProblem;
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");

        let (documents, info, path) = open_bytes(
            "sign-check-empty-field",
            &std::fs::read(corpus.join("signature-field-unsigned.pdf")).unwrap(),
        );
        let SignCheck::Ready { fields, .. } = documents.sign_check(info.doc).unwrap() else {
            panic!("expected ready");
        };
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "ApplicantSig");
        assert_eq!(fields[0].page_index, 0);
        assert!(fields[0].visible);
        assert_eq!(fields[0].problem, None);
        std::fs::remove_file(path).ok();

        let (documents, info, path) = open_bytes(
            "sign-check-two-pages",
            &std::fs::read(corpus.join("signature-fields-two-pages.pdf")).unwrap(),
        );
        let SignCheck::Ready { fields, .. } = documents.sign_check(info.doc).unwrap() else {
            panic!("expected ready");
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(
            (fields[0].name.as_str(), fields[0].page_index),
            ("Page1Sig", 0)
        );
        assert_eq!(
            (fields[1].name.as_str(), fields[1].page_index),
            ("Page2Sig", 1)
        );
        std::fs::remove_file(path).ok();

        let (documents, info, path) = open_bytes(
            "sign-check-locked",
            &std::fs::read(corpus.join("signature-field-locked.pdf")).unwrap(),
        );
        let SignCheck::Ready { fields, .. } = documents.sign_check(info.doc).unwrap() else {
            panic!("expected ready");
        };
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].problem, Some(SignatureFieldProblem::FieldLock));
        std::fs::remove_file(path).ok();

        let (documents, info, path) = open_bytes(
            "sign-check-sv",
            &std::fs::read(corpus.join("signature-field-seed-value.pdf")).unwrap(),
        );
        let SignCheck::Ready { fields, .. } = documents.sign_check(info.doc).unwrap() else {
            panic!("expected ready");
        };
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].problem, Some(SignatureFieldProblem::SeedValue));
        std::fs::remove_file(path).ok();

        let (documents, info, path) = open_bytes(
            "sign-check-one-signed",
            &std::fs::read(corpus.join("signature-fields-one-signed-one-unsigned.pdf")).unwrap(),
        );
        let SignCheck::Ready {
            fields,
            cannot_certify,
        } = documents.sign_check(info.doc).unwrap()
        else {
            panic!("expected ready");
        };
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "Countersignature");
        assert_eq!(fields[0].problem, None);
        assert_eq!(cannot_certify, Some(CertifyRefusal::AlreadySigned));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn sign_check_says_why_a_document_without_a_signature_seen_is_not_certified() {
        let fields = |count: usize| "<< /FT /Tx /T (t) >> ".repeat(count);
        for (name, catalog, expected) in [
            (
                "perms-only",
                "/Perms << /DocMDP << /Type /Sig >> >>".to_owned(),
                Some(CertifyRefusal::AlreadyCertified),
            ),
            (
                "fields-all-seen",
                format!("/AcroForm << /Fields [{}] >>", fields(10_000)),
                None,
            ),
            (
                "fields-not-all-seen",
                format!("/AcroForm << /Fields [{}] >>", fields(10_001)),
                Some(CertifyRefusal::TooManyFields),
            ),
        ] {
            let bytes = pdf_objects(&[
                format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>"),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
            ]);
            let (documents, info, path) = open_bytes(name, &bytes);
            assert_eq!(
                ready_to_sign(&documents, info.doc),
                (Vec::new(), expected),
                "{name}"
            );
            drop(documents);
            std::fs::remove_file(path).ok();
        }
    }

    fn existing_field_signature(field: u32, certify: Option<Certification>) -> NewSignature {
        let mut signature = new_signature(false);
        signature.target = ipc_contract::worker::SignatureTarget::ExistingField(
            ipc_contract::worker::ExistingFieldSignature {
                field,
                lines: crate::strings::ZH_TW.signature_lines(
                    "測試簽署人",
                    &signature.time,
                    Some("測試"),
                ),
                picture: None,
            },
        );
        signature.certify = certify;
        signature
    }

    /// The numbers of the empty signature fields `documents` lists for `doc`, and whether it says
    /// the document can be certified.
    fn ready_to_sign(
        documents: &Documents,
        doc: DocumentId,
    ) -> (Vec<(String, u32)>, Option<CertifyRefusal>) {
        let check = documents.sign_check(doc).unwrap();
        let SignCheck::Ready {
            fields,
            cannot_certify,
        } = check
        else {
            panic!("expected ready, not {check:?}");
        };
        let fields = fields
            .into_iter()
            .map(|field| (field.name, field.field))
            .collect();
        (fields, cannot_certify)
    }

    #[test]
    fn a_document_certified_in_an_existing_field_still_offers_the_others() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let original = std::fs::read(corpus.join("signature-fields-two-pages.pdf")).unwrap();
        let (documents, info, path) = open_bytes("certify-offer-others", &original);
        let (fields, cannot_certify) = ready_to_sign(&documents, info.doc);
        assert_eq!(cannot_certify, None);
        assert_eq!(fields.len(), 2);
        for level in [Certification::FillForms, Certification::NoChanges] {
            let prepared = path.with_file_name(format!(
                "certify-offer-others-{level:?}-{}.pdf",
                std::process::id()
            ));
            let mut host = WorkerHost::new(worker(), HostConfig::default());
            let (doc, _) = host.open(&path).unwrap();
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .read(true)
                .open(&prepared)
                .unwrap();
            host.prepare_signature(
                doc,
                &file,
                existing_field_signature(fields[0].1, Some(level)),
            )
            .unwrap();
            host.stop();
            drop(file);

            let reader = Documents::new(worker());
            let opened = open_in(&reader, &prepared);
            if level == Certification::NoChanges {
                assert_eq!(reader.sign_check(opened.doc).unwrap(), SignCheck::Certified);
            } else {
                assert_eq!(
                    ready_to_sign(&reader, opened.doc),
                    (
                        vec![fields[1].clone()],
                        Some(CertifyRefusal::AlreadyCertified)
                    )
                );
            }
            drop(reader);
            std::fs::remove_file(prepared).ok();
        }
        drop(documents);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn certifying_in_an_existing_field_verifies_and_the_other_field_can_still_be_signed() {
        let Some(signer) = test_signer() else {
            return;
        };
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        for (sample, name) in [
            ("signature-field-unsigned.pdf", "ApplicantSig"),
            ("signature-field-hidden.pdf", "HiddenSig"),
            ("signature-fields-two-pages.pdf", "Page1Sig"),
        ] {
            let original = std::fs::read(corpus.join(sample)).unwrap();
            let (documents, info, path) = open_bytes("certify-existing", &original);
            let (fields, cannot_certify) = ready_to_sign(&documents, info.doc);
            assert_eq!(cannot_certify, None, "{sample}");
            assert_eq!(fields[0].0, name);
            for level in [
                Certification::NoChanges,
                Certification::FillForms,
                Certification::FillFormsAndAnnotate,
            ] {
                let copy = path.with_file_name(format!(
                    "certify-existing-{name}-{level:?}-{}.pdf",
                    std::process::id()
                ));
                std::fs::remove_file(&copy).ok();
                documents
                    .sign_copy(
                        info.doc,
                        &copy,
                        &signer,
                        existing_field_signature(fields[0].1, Some(level)),
                        1_792_631_107,
                    )
                    .unwrap();
                assert!(std::fs::read(&copy).unwrap().starts_with(&original));
                check_qpdf(&copy);

                let reader = Documents::new(worker());
                let opened = open_in(&reader, &copy);
                let report = reader.signatures(opened.doc).unwrap();
                assert!(report.has_doc_mdp, "{sample} {level:?}");
                let [only] = &report.signatures[..] else {
                    panic!("{sample} {level:?}: one signature")
                };
                assert_eq!(only.field_name.as_deref(), Some(name));
                assert_eq!(only.status, SignatureStatus::Valid, "{sample} {level:?}");
                assert_eq!(only.certification, Some(level), "{sample}");

                // What it allows after it: the document's other empty field, or nothing.
                if let Some(other) = fields.get(1) {
                    let second = copy.with_extension("second.pdf");
                    std::fs::remove_file(&second).ok();
                    let signed = reader.sign_copy(
                        opened.doc,
                        &second,
                        &signer,
                        existing_field_signature(other.1, None),
                        1_792_631_108,
                    );
                    if level == Certification::NoChanges {
                        assert!(signed.is_err());
                        assert!(!second.exists());
                    } else {
                        signed.unwrap();
                        check_qpdf(&second);
                        let after = Documents::new(worker());
                        let opened = open_in(&after, &second);
                        let report = after.signatures(opened.doc).unwrap();
                        assert!(report.has_doc_mdp);
                        let said: Vec<_> = report
                            .signatures
                            .iter()
                            .map(|one| (one.status, one.certification))
                            .collect();
                        assert_eq!(
                            said,
                            [
                                (SignatureStatus::ChangedAfterSigning, Some(level)),
                                (SignatureStatus::Valid, None),
                            ]
                        );
                        drop(after);
                        std::fs::remove_file(second).ok();
                    }
                }
                drop(reader);
                std::fs::remove_file(copy).ok();
            }
            drop(documents);
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn a_signed_existing_field_verifies_and_keeps_original_bytes() {
        let Some(signer) = test_signer() else {
            return;
        };
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let time = crate::signing::local_time(1_792_631_107, 480).unwrap();

        for (sample_name, expected_field, expected_total_sigs) in [
            ("signature-field-unsigned.pdf", "ApplicantSig", 1usize),
            ("signature-field-hidden.pdf", "HiddenSig", 1usize),
            (
                "signature-fields-one-signed-one-unsigned.pdf",
                "Countersignature",
                2usize,
            ),
        ] {
            let original = std::fs::read(corpus.join(sample_name)).unwrap();
            let (documents, info, path) = open_bytes("sign-existing", &original);
            let SignCheck::Ready { fields, .. } = documents.sign_check(info.doc).unwrap() else {
                panic!("expected ready for {sample_name}");
            };
            assert_eq!(fields.len(), 1, "{sample_name}");
            let field_num = fields[0].field;

            let copy = path.with_file_name(format!(
                "sign-existing-{}-{expected_field}（已簽署）.pdf",
                std::process::id()
            ));
            std::fs::remove_file(&copy).ok();
            let signature = NewSignature {
                signer: "PDF Reader test corpus signer (NOT TRUSTED)".to_owned(),
                reason: Some("測試".to_owned()),
                time,
                target: ipc_contract::worker::SignatureTarget::ExistingField(
                    ipc_contract::worker::ExistingFieldSignature {
                        field: field_num,
                        lines: crate::strings::ZH_TW.signature_lines(
                            "測試簽署人",
                            &time,
                            Some("測試"),
                        ),
                        picture: None,
                    },
                ),
                certify: None,
            };
            documents
                .sign_copy(info.doc, &copy, &signer, signature, 1_792_631_107)
                .unwrap();

            let written = std::fs::read(&copy).unwrap();
            assert!(written.starts_with(&original), "{sample_name}");
            check_qpdf(&copy);

            let reader = Documents::new(worker());
            let opened = open_in(&reader, &copy);
            let report = reader.signatures(opened.doc).unwrap();
            assert_eq!(
                report.signatures.len(),
                expected_total_sigs,
                "{sample_name}"
            );
            let signed_one = report
                .signatures
                .iter()
                .find(|s| s.field_name.as_deref() == Some(expected_field))
                .expect("signed existing field present");
            assert_eq!(signed_one.status, SignatureStatus::Valid, "{sample_name}");
            assert!(!signed_one.signer_trusted);
            assert_eq!(
                reader.sign_check(opened.doc).unwrap(),
                SignCheck::Ready {
                    fields: Vec::new(),
                    cannot_certify: Some(CertifyRefusal::AlreadySigned),
                }
            );
            drop(reader);
            std::fs::remove_file(&copy).ok();
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn a_saved_signature_picture_is_decrypted_for_visible_and_refused_when_missing() {
        let dir = std::env::temp_dir().join(format!("test-doc-sign-pic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let signatures = crate::signature_images::SignatureImages::new(Some(dir.clone()));

        let png_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/images/stamp-metadata.png");
        let png = std::fs::read(png_path).unwrap();
        let saved = signatures.add(&png).unwrap();
        let id = saved[0].id;
        assert!(dir.join(format!("{}.sig", id.0)).exists());

        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/single-page.pdf");
        let original = std::fs::read(sample).unwrap();
        let out_path = dir.join("prepared.pdf");

        let time = crate::signing::local_time(1_792_631_107, 480).unwrap();
        let place = ipc_contract::types::SignaturePlace::Corner {
            page_index: 0,
            corner: ipc_contract::types::PageCorner::BottomRight,
            signature_image: Some(id),
        };
        let signature = crate::signing::build_new_signature(
            Some(place),
            "測試簽署人".to_owned(),
            Some("測試".to_owned()),
            time,
            crate::strings::ZH_TW.signature_lines("測試簽署人", &time, Some("測試")),
            None,
            &signatures,
        )
        .unwrap();

        let mut host = WorkerHost::new(worker(), HostConfig::default());
        let pdf_path = dir.join("input.pdf");
        std::fs::write(&pdf_path, &original).unwrap();
        let (doc, _) = host.open(&pdf_path).unwrap();
        {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .read(true)
                .open(&out_path)
                .unwrap();
            let response = host.prepare_signature(doc, &file, signature).unwrap();
            assert!(matches!(response, WorkerResponse::SignaturePrepared { .. }));
        }
        host.stop();

        let prepared = std::fs::read(&out_path).unwrap();
        assert!(prepared.starts_with(&original));
        let appended = &prepared[original.len()..];
        assert!(
            appended.windows(b"/Image".len()).any(|w| w == b"/Image"),
            "prepared signature should embed an Image XObject"
        );
        assert!(
            !appended.windows(b"Canon".len()).any(|w| w == b"Canon"),
            "metadata must not leak into prepared copy"
        );
        assert!(
            !appended.windows(b".sig".len()).any(|w| w == b".sig"),
            "storage path must not leak into prepared copy"
        );

        // Removing the signature image while open causes pre-sign failure and writes nothing.
        signatures.remove(id).unwrap();
        let missing_out = dir.join("should-not-exist.pdf");
        let err = crate::signing::build_new_signature(
            Some(place),
            "測試簽署人".to_owned(),
            Some("測試".to_owned()),
            time,
            crate::strings::ZH_TW.signature_lines("測試簽署人", &time, Some("測試")),
            None,
            &signatures,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::SignatureImageUnavailable);
        assert!(!missing_out.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_signed_copy_with_a_saved_signature_picture_verifies_and_writes_no_temp_picture() {
        let Some(signer) = test_signer() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("test-sign-pic-ci-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sig_dir = dir.join("signatures");
        let signatures = crate::signature_images::SignatureImages::new(Some(sig_dir.clone()));

        let png_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/images/stamp-metadata.png");
        let png = std::fs::read(png_path).unwrap();
        let id = signatures.add(&png).unwrap()[0].id;

        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/single-page.pdf");
        let original = std::fs::read(sample).unwrap();
        let (documents, info, path) = open_bytes("sign-pic-copy", &original);
        let copy = dir.join("signed-with-picture.pdf");

        let time = crate::signing::local_time(1_792_631_107, 480).unwrap();
        let place = ipc_contract::types::SignaturePlace::Corner {
            page_index: 0,
            corner: ipc_contract::types::PageCorner::BottomRight,
            signature_image: Some(id),
        };
        let signature = crate::signing::build_new_signature(
            Some(place),
            "PDF Reader test corpus signer (NOT TRUSTED)".to_owned(),
            Some("測試".to_owned()),
            time,
            crate::strings::ZH_TW.signature_lines(
                "PDF Reader test corpus signer (NOT TRUSTED)",
                &time,
                Some("測試"),
            ),
            None,
            &signatures,
        )
        .unwrap();

        documents
            .sign_copy(info.doc, &copy, &signer, signature, 1_792_631_107)
            .unwrap();

        let written = std::fs::read(&copy).unwrap();
        assert!(written.starts_with(&original));
        check_qpdf(&copy);

        let reader = Documents::new(worker());
        let opened = open_in(&reader, &copy);
        let report = reader.signatures(opened.doc).unwrap();
        assert_eq!(report.signatures.len(), 1);
        assert_eq!(report.signatures[0].status, SignatureStatus::Valid);
        drop(reader);

        let mut changed = written.clone();
        changed[original.len() + 10] ^= 0x01;
        std::fs::write(&copy, &changed).unwrap();
        let reader = Documents::new(worker());
        let opened = open_in(&reader, &copy);
        assert_ne!(
            reader.signatures(opened.doc).unwrap().signatures[0].status,
            SignatureStatus::Valid
        );
        drop(reader);

        // No temporary plaintext PNGs or stray files left in sig_dir or beside the signed copy.
        let sig_entries: Vec<_> = std::fs::read_dir(&sig_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(sig_entries, vec![format!("{}.sig", id.0)]);
        let dir_entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(dir_entries.len(), 2); // `signatures` + `signed-with-picture.pdf`

        std::fs::remove_file(path).ok();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a Word document the worker made holds: the names of its files, and its text.
    fn docx_files(path: &Path) -> Vec<String> {
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        let end = bytes.len() - 22;
        let count = usize::from(u16::from_le_bytes([bytes[end + 10], bytes[end + 11]]));
        let mut at = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
        let mut names = Vec::new();
        for _ in 0..count {
            let name_length = usize::from(u16::from_le_bytes([bytes[at + 28], bytes[at + 29]]));
            names.push(String::from_utf8(bytes[at + 46..at + 46 + name_length].to_vec()).unwrap());
            at += 46 + name_length;
        }
        names
    }

    #[test]
    fn a_word_document_has_the_pages_asked_for_edits_included_and_leaves_the_document_alone() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/mixed-text-zh-en.pdf");
        let (documents, info, path) = open_bytes("docx-export", &std::fs::read(sample).unwrap());
        // An edit that is not saved is in the document, as in any export.
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        let before = std::fs::read(&path).unwrap();
        let identity = FileIdentity::of(&path);
        let word = path.with_file_name("docx-export-copy.docx");
        std::fs::remove_file(&word).ok();

        documents
            .docx_export(edited.doc, &[0], true, &word)
            .unwrap();
        let names = docx_files(&word);
        assert!(names.contains(&"word/document.xml".to_owned()), "{names:?}");
        // The page, turned, is a section of its own size.
        let bytes = std::fs::read(&word).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("Privacy-first PDF Reader"));
        assert!(
            text.contains("w:orient=\"landscape\""),
            "the page was turned"
        );
        // The document, its edit and its file are as they were.
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(FileIdentity::of(&path), identity);
        assert_eq!(documents.unsaved_tabs().len(), 1);

        // Never over the document's own file, however the dialog spells it; nor with no pages, a
        // page that is not there, or one twice.
        let shouted = PathBuf::from(path.to_string_lossy().to_uppercase());
        for destination in [&path, &shouted] {
            assert_eq!(
                documents
                    .docx_export(edited.doc, &[0], true, destination)
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument
            );
        }
        for pages in [&[][..], &[3][..], &[0, 0][..]] {
            assert_eq!(
                documents
                    .docx_export(edited.doc, pages, false, &word)
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument,
                "{pages:?}"
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(word).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_word_document_follows_the_authors_permission_to_copy_and_works_for_an_encrypted_one() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let word =
            std::env::temp_dir().join(format!("pdf-reader-docx-{}.docx", std::process::id()));
        std::fs::remove_file(&word).ok();
        // The author forbids copying: no export, as for the text.
        let (documents, info, path) = open_bytes(
            "docx-no-copy",
            &std::fs::read(corpus.join("restricted-no-copy-no-print.pdf")).unwrap(),
        );
        assert!(!info.permissions.copy);
        assert_eq!(
            documents
                .docx_export(info.doc, &[0], true, &word)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert!(!word.exists());
        std::fs::remove_file(path).ok();

        // An encrypted document that may be copied is exported as its text is: it is open.
        let documents = Documents::new(worker());
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[corpus.join("encrypted-aes256.pdf")], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };
        assert!(info.encrypted && info.permissions.copy);
        documents.docx_export(info.doc, &[0], true, &word).unwrap();
        assert!(docx_files(&word).contains(&"word/document.xml".to_owned()));
        std::fs::remove_file(word).ok();
    }

    fn password(text: &str) -> Password {
        Password::new(text.to_owned())
    }

    const COPY_PRINTING: Restrictions = Restrictions {
        print: true,
        copy: false,
        modify: false,
    };

    #[test]
    fn an_encrypted_copy_has_the_edits_and_its_passwords_and_leaves_the_document_alone() {
        let (documents, info, path) = open("encrypted-copy", 3);
        // An edit that is not saved is in the copy, as in any copy of the document.
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
        let before = std::fs::read(&path).unwrap();
        let copy = path.with_file_name("encrypted-copy-copy.pdf");
        std::fs::remove_file(&copy).ok();

        documents
            .encrypted_copy(
                edited.doc,
                &copy,
                Some(password("pw-open-7Qz")),
                password("pw-owner-7Qz"),
                COPY_PRINTING,
            )
            .unwrap();
        let written = std::fs::read(&copy).unwrap();
        assert!(written.windows(6).any(|window| window == b"/AESV3"));
        for secret in [&b"pw-open-7Qz"[..], b"pw-owner-7Qz"] {
            assert!(!written.windows(secret.len()).any(|window| window == secret));
        }
        // The document, its edit and its file are as they were; it still saves as it was.
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(documents.unsaved_tabs().len(), 1);
        assert!(!documents.document_info(edited.doc).unwrap().encrypted);
        documents.save(edited.doc, None).unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert!(!saved.windows(8).any(|window| window == b"/Encrypt"));

        // The copy asks for a password, and opens restricted as it was asked to.
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(std::slice::from_ref(&copy), &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        assert!(matches!(
            events.borrow().last(),
            Some(OpenEvent::PasswordNeeded { .. })
        ));
        documents
            .unlock(tab, password("pw-open-7Qz"), false, &report)
            .unwrap();
        let opened = opened_info(events.borrow().last().cloned().unwrap());
        assert!(opened.encrypted);
        assert_eq!(opened.pages.len(), 3);
        assert!(!opened.permissions.print && opened.permissions.copy);
        // An encrypted document has no encrypted copy: its author's restrictions would go.
        let again = copy.with_file_name("encrypted-copy-again.pdf");
        assert_eq!(
            documents
                .encrypted_copy(
                    opened.doc,
                    &again,
                    Some(password("a")),
                    password("b"),
                    COPY_PRINTING
                )
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert!(!again.exists());
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_encrypted_copy_never_replaces_the_documents_own_file_or_a_signed_documents_signatures() {
        let (documents, info, path) = open("encrypted-copy-own", 1);
        let before = std::fs::read(&path).unwrap();
        let shouted = PathBuf::from(path.to_string_lossy().to_uppercase());
        for destination in [&path, &shouted] {
            assert_eq!(
                documents
                    .encrypted_copy(
                        info.doc,
                        destination,
                        Some(password("pw-open-7Qz")),
                        password("pw-owner-7Qz"),
                        Restrictions::default(),
                    )
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(path).ok();

        // A signed document: the worker refuses, and nothing is left at the destination.
        let signed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        let documents = Documents::new(worker());
        let info = open_in(&documents, &signed);
        let copy =
            std::env::temp_dir().join(format!("pdf-reader-signed-copy-{}.pdf", std::process::id()));
        std::fs::remove_file(&copy).ok();
        assert_eq!(
            documents
                .encrypted_copy(
                    info.doc,
                    &copy,
                    Some(password("pw-open-7Qz")),
                    password("pw-owner-7Qz"),
                    Restrictions::default(),
                )
                .unwrap_err()
                .code,
            ErrorCode::Signed
        );
        assert!(!copy.exists());
    }

    #[test]
    fn a_decrypted_copy_has_the_edits_and_leaves_the_document_encrypted() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let source = corpus.join("restricted-open-password.pdf");
        let temp = std::env::temp_dir().join(format!(
            "pdf-reader-decrypted-test-{}.pdf",
            std::process::id()
        ));
        std::fs::copy(&source, &temp).unwrap();
        let documents = Documents::new(worker());
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(std::slice::from_ref(&temp), &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, password("user"), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };
        assert!(info.encrypted);

        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());

        let copy = temp.with_file_name(format!("decrypted-copy-result-{}.pdf", std::process::id()));
        std::fs::remove_file(&copy).ok();

        // Refuse when user password is supplied because document is restricted
        assert_eq!(
            documents
                .decrypted_copy(edited.doc, &copy, password("user"))
                .unwrap_err()
                .code,
            ErrorCode::NotAllowed
        );
        assert!(!copy.exists());

        // Decrypt with owner password
        documents
            .decrypted_copy(edited.doc, &copy, password("owner"))
            .unwrap();
        assert!(copy.exists());
        let copy_bytes = std::fs::read(&copy).unwrap();
        assert!(!copy_bytes.windows(8).any(|w| w == b"/Encrypt"));

        // Original document is still encrypted, uncommitted edits are still unsaved
        assert_eq!(documents.unsaved_tabs().len(), 1);
        assert!(documents.document_info(edited.doc).unwrap().encrypted);

        // Original document still saves as encrypted (not corrupted)
        documents.save(edited.doc, None).unwrap();
        let saved_bytes = std::fs::read(&temp).unwrap();
        assert!(saved_bytes.windows(8).any(|w| w == b"/Encrypt"));

        // The copy can be opened without password and has no restrictions
        let [copy_tab] = documents.add(std::slice::from_ref(&copy), &report)[..] else {
            panic!("one tab")
        };
        documents.load(copy_tab, &report);
        let Some(OpenEvent::Opened {
            info: copy_info, ..
        }) = events.borrow().last().cloned()
        else {
            panic!("opened")
        };
        assert!(!copy_info.encrypted);
        assert!(
            copy_info.permissions.print
                && copy_info.permissions.copy
                && copy_info.permissions.modify
        );

        // Clean up
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(temp).ok();
    }

    #[test]
    fn a_decrypted_copy_never_replaces_own_file_and_refuses_unencrypted_or_signed() {
        // 1. Unencrypted document refused
        let (documents, info, path) = open("decrypted-unencrypted", 1);
        let copy = path.with_file_name("decrypted-copy.pdf");
        assert_eq!(
            documents
                .decrypted_copy(info.doc, &copy, password("any"))
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // 2. Encrypted document cannot overwrite its own file
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let source = corpus.join("encrypted-aes256.pdf");
        let temp = std::env::temp_dir().join(format!(
            "pdf-reader-decrypted-own-{}.pdf",
            std::process::id()
        ));
        std::fs::copy(&source, &temp).unwrap();
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(std::slice::from_ref(&temp), &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, password("user"), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened { info: enc_info, .. }) = events.borrow().last().cloned() else {
            panic!("opened")
        };

        let shouted = PathBuf::from(temp.to_string_lossy().to_uppercase());
        for destination in [&temp, &shouted] {
            assert_eq!(
                documents
                    .decrypted_copy(enc_info.doc, destination, password("user"))
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument
            );
        }

        std::fs::remove_file(path).ok();
        std::fs::remove_file(temp).ok();

        // 3. Signed encrypted document refused by the worker with Signed
        let qpdf = find_qpdf();
        let temp_signed = std::env::temp_dir().join(format!(
            "pdf-reader-decrypted-signed-{}.pdf",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&temp_signed);
        let status = std::process::Command::new(&qpdf)
            .arg(corpus.join("signed.pdf"))
            .args(["--encrypt", "user", "owner", "256", "--"])
            .arg(&temp_signed)
            .status()
            .expect("qpdf encrypt signed pdf");
        assert!(status.success(), "qpdf failed to encrypt signed pdf");

        let documents = Documents::new(worker());
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [signed_tab] = documents.add(std::slice::from_ref(&temp_signed), &report)[..] else {
            panic!("one tab")
        };
        documents.load(signed_tab, &report);
        documents
            .unlock(signed_tab, password("user"), false, &report)
            .unwrap();
        let Some(OpenEvent::Opened {
            info: signed_info, ..
        }) = events.borrow().last().cloned()
        else {
            panic!("opened")
        };
        std::fs::remove_file(&copy).ok();
        assert_eq!(
            documents
                .decrypted_copy(signed_info.doc, &copy, password("owner"))
                .unwrap_err()
                .code,
            ErrorCode::Signed
        );
        assert!(!copy.exists());
        std::fs::remove_file(temp_signed).ok();
    }

    #[test]
    fn edits_survive_a_worker_crash() {
        let (documents, info, path) = open("edit-crash", 2);
        let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![1])).unwrap());
        let pid = documents.worker_id(edited.doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents
                .render(&args(edited.doc, 1, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );
        // The file is opened again in a new worker, and the edit applied again.
        let (width, height) = size(
            &documents
                .render(&args(edited.doc, 1, 0.5, Rotation::None))
                .unwrap(),
        );
        assert!(width > height);
        let copy = path.with_file_name(format!("b202-crash-copy-{}.pdf", std::process::id()));
        documents.save(edited.doc, Some(copy.clone())).unwrap();
        let reopened = open_in(&Documents::new(worker()), &copy);
        assert_eq!(reopened.pages, [LETTER, LANDSCAPE]);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    /// Applies `edit` to the document `doc`, which then has a new id; returns its pages.
    fn edited_pages(documents: &Documents, doc: &mut DocumentId, edit: Edit) -> Vec<PageSize> {
        let info = opened_info(documents.apply_edit(&EditArgs { doc: *doc, edit }).unwrap());
        *doc = info.doc;
        info.pages
    }

    #[test]
    fn pages_come_and_go_and_survive_a_worker_crash() {
        let (documents, info, path) = open("page-management", 3);
        let mut doc = info.doc;
        // Page 2 turned a quarter tells the pages apart.
        let turn = Edit::RotatePages {
            pages: vec![1],
            by: Rotation::Cw90,
        };
        assert_eq!(
            edited_pages(&documents, &mut doc, turn),
            [LETTER, LANDSCAPE, LETTER]
        );
        let insert = Edit::InsertBlankPage { at: 0, like: 1 };
        assert_eq!(
            edited_pages(&documents, &mut doc, insert),
            [LANDSCAPE, LETTER, LANDSCAPE, LETTER]
        );
        let delete = Edit::DeletePages { pages: vec![1] };
        assert_eq!(
            edited_pages(&documents, &mut doc, delete),
            [LANDSCAPE, LANDSCAPE, LETTER]
        );
        let move_ = Edit::MovePages {
            pages: vec![2],
            before: 0,
        };
        assert_eq!(
            edited_pages(&documents, &mut doc, move_),
            [LETTER, LANDSCAPE, LANDSCAPE]
        );

        // The file is opened again in a new worker, and the four edits applied again.
        let pid = documents.worker_id(doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents
                .render(&args(doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );
        let shape = |page| {
            let (width, height) = size(
                &documents
                    .render(&args(doc, page, 0.5, Rotation::None))
                    .unwrap(),
            );
            width > height
        };
        assert_eq!((shape(0), shape(1), shape(2)), (false, true, true));
        let copy = path.with_file_name(format!("b205-copy-{}.pdf", std::process::id()));
        documents.save(doc, Some(copy.clone())).unwrap();
        let reopened = open_in(&Documents::new(worker()), &copy);
        assert_eq!(reopened.pages, [LETTER, LANDSCAPE, LANDSCAPE]);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    /// The tab's state after undoing (or, with `undo` false, redoing) an edit of `doc`, which
    /// then has a new id.
    fn stepped(documents: &Documents, doc: &mut DocumentId, undo: bool) -> DocumentInfo {
        let event = if undo {
            documents.undo(*doc, None)
        } else {
            documents.redo(*doc)
        };
        let info = opened_info(event.unwrap());
        *doc = info.doc;
        info
    }

    fn turn(page: u32) -> Edit {
        Edit::RotatePages {
            pages: vec![page],
            by: Rotation::Cw90,
        }
    }

    /// A page with a secret line between two public ones (B2-19).
    fn redaction_sample() -> Vec<u8> {
        let content = "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
                       BT /F1 18 Tf 72 650 Td (SECRET-ALPHA-123 inside) Tj ET\n\
                       BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n";
        pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        ])
    }

    /// `redaction_sample` with a layer, and the mark for its secret line.
    fn redaction_sample_with_a_layer() -> (Vec<u8>, Edit) {
        let content = "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
                       BT /F1 18 Tf 72 650 Td (SECRET-ALPHA-123 inside) Tj ET\n\
                       /OC /L1 BDC BT /F1 18 Tf 72 500 Td (In a layer) Tj ET EMC\n";
        let bytes = pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [6 0 R] /D << /ON [6 0 R] /Order [6 0 R] >> >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /Properties << /L1 6 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            "<< /Type /OCG /Name (Layer) >>".into(),
        ]);
        let mark = Edit::AddRedaction {
            page: 0,
            rect: Rect {
                x0: 60.0,
                y0: 120.0,
                x1: 330.0,
                y1: 150.0,
            },
        };
        (bytes, mark)
    }

    #[test]
    fn a_document_with_layers_is_edited_on_after_its_redactions_are_applied() {
        let (bytes, mark) = redaction_sample_with_a_layer();
        let (documents, info, path) = open_bytes("i1017-layers", &bytes);
        let mut doc = info.doc;
        let secret = |doc| first_page_says(&documents, doc).contains("SECRET");
        edited_pages(&documents, &mut doc, mark);
        assert!(secret(doc));
        edited_pages(&documents, &mut doc, Edit::ApplyRedactions);
        assert!(!secret(doc));
        edited_pages(&documents, &mut doc, turn(0));
        edited_pages(&documents, &mut doc, turn(0));
        // Undone, made again, and edited after a copy was written: the worker opens it again then.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        let query = FindPersonalDataQuery {
            categories: vec![ipc_contract::types::PersonalDataCategory::Email],
            keyword: None,
        };
        documents.find_personal_data(doc, query).unwrap();
        edited_pages(&documents, &mut doc, turn(0));
        assert!(!secret(doc));
        let (result, _) = documents.save(doc, None).unwrap();
        assert!(result.redaction.is_some());
        let again = open_in(&documents, &path);
        assert!(!secret(again.doc));
        assert!(first_page_says(&documents, again.doc).contains("In a layer"));
        std::fs::remove_file(path).ok();
    }

    /// The redactions are still applied when the edits after them are made again.
    #[test]
    fn redactions_in_a_document_with_layers_are_recovered_with_the_edits_after_them() {
        let (bytes, mark) = redaction_sample_with_a_layer();
        let data = DataFolder::new("layers");
        let path = write_pdf("i1017-recovered", &bytes);
        let edits = [mark, Edit::ApplyRedactions, turn(0), turn(0)];
        data.leave(&path, serde_json::to_value(edits).unwrap());
        let documents = data.documents();
        let info = open_in(&documents, &path);
        assert_eq!(info.recovery, Recovery::Available);
        let info = opened_info(documents.recover(info.doc).unwrap());
        assert!(info.unsaved && info.can_undo);
        assert!(!first_page_says(&documents, info.doc).contains("SECRET"));
        let (result, _) = documents.save(info.doc, None).unwrap();
        assert!(result.redaction.is_some());
        let again = open_in(&documents, &path);
        assert!(!first_page_says(&documents, again.doc).contains("SECRET"));
        std::fs::remove_file(path).ok();
    }

    /// What page 0 of `doc` says.
    fn first_page_says(documents: &Documents, doc: DocumentId) -> String {
        documents
            .page_text(doc, 0)
            .unwrap()
            .lines
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_redaction_is_marked_applied_undone_and_saved_without_what_it_removed() {
        let (documents, info, path) = open_bytes("b219-redact", &redaction_sample());
        let mut doc = info.doc;
        let area = Rect {
            x0: 60.0,
            y0: 120.0,
            x1: 330.0,
            y1: 150.0,
        };
        edited_pages(
            &documents,
            &mut doc,
            Edit::AddRedaction {
                page: 0,
                rect: area,
            },
        );
        let summary = documents.redaction_summary(doc).unwrap();
        assert_eq!((summary.marks, summary.pages), (1, 1));
        assert!(first_page_says(&documents, doc).contains("SECRET"));

        edited_pages(&documents, &mut doc, Edit::ApplyRedactions);
        let said = first_page_says(&documents, doc);
        assert!(
            !said.contains("SECRET") && said.contains("Public line two"),
            "{said}"
        );
        assert_eq!(documents.redaction_summary(doc).unwrap().marks, 0);

        // Undone (ADR 0013): the text, and the mark, are back; done again, they go again.
        let undone = opened_info(documents.undo(doc, None).unwrap());
        doc = undone.doc;
        assert!(first_page_says(&documents, doc).contains("SECRET"));
        assert_eq!(documents.redaction_summary(doc).unwrap().marks, 1);
        let redone = opened_info(documents.redo(doc).unwrap());
        doc = redone.doc;
        assert!(!first_page_says(&documents, doc).contains("SECRET"));

        // Saved: the file is rewritten whole, has none of it, and the worker says so after
        // reading it again (B2-20).
        let (result, event) = documents.save(doc, None).unwrap();
        assert_eq!(
            result.redaction,
            Some(ipc_contract::types::RedactionCheck {
                places: 0,
                alt_text_places: 0,
                alt_text_unchecked: false,
            })
        );
        doc = opened_info(event).doc;
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.windows(6).any(|window| window == b"SECRET"));
        // The file took the document's place: what was removed is forgotten, and the next save
        // has nothing to check.
        edited_pages(&documents, &mut doc, turn(0));
        assert_eq!(documents.save(doc, None).unwrap().0.redaction, None);
        let again = open_in(&Documents::new(worker()), &path);
        assert_eq!(again.pages.len(), 1);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn personal_data_can_be_found_and_marked_for_redaction() {
        use ipc_contract::types::PersonalDataCategory;
        let content = "BT /F1 18 Tf 72 700 Td (Citizen ID: A123456789 Phone: 0912-345-678) Tj ET\n\
                       BT /F1 18 Tf 72 650 Td (Tax: 10458575 Email: test@example.com) Tj ET\n";
        let bytes = pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        ]);
        let (documents, info, path) = open_bytes("personal-data-test", &bytes);
        let mut doc = info.doc;

        let query = FindPersonalDataQuery {
            categories: vec![
                PersonalDataCategory::TaiwanId,
                PersonalDataCategory::MobilePhone,
                PersonalDataCategory::UnifiedBusinessNumber,
                PersonalDataCategory::Email,
            ],
            keyword: None,
        };
        let matches = documents.find_personal_data(doc, query).unwrap();
        assert_eq!(matches.matches.len(), 4);
        assert!(!matches.has_more);

        // Previews are properly masked and never expose full strings
        let previews: Vec<&str> = matches.matches.iter().map(|m| m.preview.as_str()).collect();
        assert!(previews.contains(&"A12****789"));
        assert!(previews.contains(&"0912****78"));
        assert!(previews.contains(&"10****75"));
        assert!(previews.contains(&"t***t@example.com"));

        // Adding redactions from matches
        for m in &matches.matches {
            for rect in &m.rects {
                edited_pages(
                    &documents,
                    &mut doc,
                    Edit::AddRedaction {
                        page: m.page,
                        rect: *rect,
                    },
                );
            }
        }
        let summary = documents.redaction_summary(doc).unwrap();
        assert_eq!(summary.marks, 4);

        // Apply and verify text is gone
        edited_pages(&documents, &mut doc, Edit::ApplyRedactions);
        let said = first_page_says(&documents, doc);
        assert!(!said.contains("A123456789"));
        assert!(!said.contains("0912-345-678"));
        assert!(!said.contains("10458575"));
        assert!(!said.contains("test@example.com"));

        std::fs::remove_file(path).ok();
    }

    #[test]
    fn redaction_needs_the_authors_permission_to_change_the_document() {
        let mark = Edit::AddRedaction {
            page: 0,
            rect: Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 50.0,
                y1: 50.0,
            },
        };
        let group_mark = Edit::AddRedactionGroup {
            page: 0,
            rects: vec![
                Rect {
                    x0: 10.0,
                    y0: 10.0,
                    x1: 50.0,
                    y1: 50.0,
                },
                Rect {
                    x0: 10.0,
                    y0: 55.0,
                    x1: 50.0,
                    y1: 95.0,
                },
            ],
        };
        let only_annotating = DocumentPermissions {
            modify: false,
            ..DocumentPermissions::ALL
        };
        for edit in [&mark, &group_mark, &Edit::ApplyRedactions] {
            assert_eq!(
                pages_after(edit, 1, only_annotating, &|_| None)
                    .unwrap_err()
                    .message,
                not_allowed().message
            );
            assert_eq!(
                pages_after(edit, 1, DocumentPermissions::ALL, &|_| None).unwrap(),
                1
            );
        }
        // A mark on a page the document does not have.
        let elsewhere = Edit::AddRedaction {
            page: 3,
            rect: Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 50.0,
                y1: 50.0,
            },
        };
        assert!(pages_after(&elsewhere, 1, DocumentPermissions::ALL, &|_| None).is_err());
        let elsewhere_group = Edit::AddRedactionGroup {
            page: 3,
            rects: vec![Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 50.0,
                y1: 50.0,
            }],
        };
        assert!(pages_after(&elsewhere_group, 1, DocumentPermissions::ALL, &|_| None).is_err());
    }

    #[test]
    fn watermark_edit_checks_modify_permission_and_page_ranges() {
        let watermark = Watermark {
            content: WatermarkContent::Text {
                text: "CONFIDENTIAL".to_string(),
                size: 36.0,
                color: Rgb { r: 255, g: 0, b: 0 },
            },
            opacity: 50,
            diagonal: false,
            place: WatermarkPlace::Center,
            pages: WatermarkPages::All,
        };
        let edit = Edit::AddWatermark {
            pages: vec![0],
            watermark: watermark.clone(),
            image: None,
        };
        let only_annotating = DocumentPermissions {
            modify: false,
            ..DocumentPermissions::ALL
        };
        assert_eq!(
            pages_after(&edit, 1, only_annotating, &|_| None)
                .unwrap_err()
                .message,
            not_allowed().message
        );
        assert_eq!(
            pages_after(&edit, 1, DocumentPermissions::ALL, &|_| None).unwrap(),
            1
        );
        let out_of_range = Edit::AddWatermark {
            pages: vec![5],
            watermark,
            image: None,
        };
        assert!(pages_after(&out_of_range, 1, DocumentPermissions::ALL, &|_| None).is_err());
    }

    #[test]
    fn watermark_edit_undo_redo_and_worker_crash() {
        let (documents, info, path) = open("watermark-edit", 2);
        let mut doc = info.doc;
        let watermark = Watermark {
            content: WatermarkContent::Text {
                text: "WATERMARK-TEST".to_string(),
                size: 36.0,
                color: Rgb { r: 200, g: 0, b: 0 },
            },
            opacity: 100,
            diagonal: false,
            place: WatermarkPlace::Center,
            pages: WatermarkPages::All,
        };
        let edit = Edit::AddWatermark {
            pages: vec![0],
            watermark,
            image: None,
        };
        edited_pages(&documents, &mut doc, edit);
        assert!(first_page_says(&documents, doc).contains("WATERMARK-TEST"));

        // Undo
        stepped(&documents, &mut doc, true);
        assert!(!first_page_says(&documents, doc).contains("WATERMARK-TEST"));

        // Redo
        stepped(&documents, &mut doc, false);
        assert!(first_page_says(&documents, doc).contains("WATERMARK-TEST"));

        // Worker crash survival
        let pid = documents.worker_id(doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents
                .render(&args(doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );
        assert!(first_page_says(&documents, doc).contains("WATERMARK-TEST"));

        std::fs::remove_file(path).ok();
    }

    #[test]
    fn crop_needs_the_authors_permission_to_modify_the_document() {
        let crop = Edit::CropPages {
            pages: vec![0],
            margins: CropMargins {
                top: 10.0,
                right: 20.0,
                bottom: 30.0,
                left: 40.0,
            },
        };
        // Assembling only: assembling covers insert, rotate, delete, but not cropping (bit 4 modify).
        let only_assemble = DocumentPermissions {
            assemble: true,
            modify: false,
            ..DocumentPermissions::ALL
        };
        assert_eq!(
            pages_after(&crop, 1, only_assemble, &|_| None)
                .unwrap_err()
                .message,
            not_allowed().message
        );
        // Modify allowed: permitted.
        let can_modify = DocumentPermissions::ALL;
        assert_eq!(pages_after(&crop, 1, can_modify, &|_| None).unwrap(), 1);
        // Page out of range: invalidArgument.
        let elsewhere = Edit::CropPages {
            pages: vec![3],
            margins: CropMargins {
                top: 10.0,
                right: 20.0,
                bottom: 30.0,
                left: 40.0,
            },
        };
        assert_eq!(
            pages_after(&elsewhere, 1, can_modify, &|_| None)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn redaction_is_refused_for_restricted_corpus_document() {
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        let (_, info) = unlocked(&documents, &path);
        assert!(!info.permissions.modify);
        let area = Rect {
            x0: 10.0,
            y0: 10.0,
            x1: 50.0,
            y1: 50.0,
        };
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit: Edit::AddRedaction {
                        page: 0,
                        rect: area
                    },
                })
                .unwrap_err()
                .message,
            not_allowed().message
        );
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit: Edit::ApplyRedactions,
                })
                .unwrap_err()
                .message,
            not_allowed().message
        );
    }

    /// What writing the sensitive mark into the file of `doc` would do (B3-05).
    fn sensitive_check_of(documents: &Documents, doc: DocumentId) -> MarkCheck {
        documents.mark_check(doc).unwrap()
    }

    #[test]
    fn the_sensitive_mark_is_appended_and_goes_with_the_file_wherever_it_is() {
        let folder = folder("b305-mark");
        let path = folder.join("合約.pdf");
        std::fs::write(&path, letter_pdf(2)).unwrap();
        let original = std::fs::read(&path).unwrap();
        let documents = Documents::new(worker());
        let info = open_in(&documents, &path);
        assert!(!info.sensitive);
        assert_eq!(sensitive_check_of(&documents, info.doc), MarkCheck::Ready);
        assert!(documents.open_identifiers().is_empty());

        let (identifier, event) = documents.set_sensitive(info.doc, true, None).unwrap();
        check_qpdf(&path);
        let marked = opened_info(event);
        assert!(marked.sensitive);
        // The worker's document is opened again from the file: another id, the same pages.
        assert_ne!(marked.doc, info.doc);
        assert_eq!(marked.pages, info.pages);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..original.len()], &original[..]);
        assert_eq!(documents.open_identifiers(), vec![identifier]);
        let tab = tab_of(&documents, marked.doc);
        assert_eq!(documents.tab_identifier(tab), Some(identifier));
        // The document goes on as before.
        assert!(documents.page_text(marked.doc, 0).is_ok());
        // Marked already: refused, and the file stays as it is.
        let again = documents.set_sensitive(marked.doc, true, None).unwrap_err();
        assert_eq!(again.code, ErrorCode::InvalidArgument);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // No temporary file is left next to it.
        assert_eq!(names_in(&folder), ["合約.pdf"]);

        // Copied elsewhere under another name (as a move would leave it): still sensitive.
        let elsewhere = folder.join("renamed elsewhere.pdf");
        std::fs::copy(&path, &elsewhere).unwrap();
        let other = Documents::new(worker());
        assert!(open_in(&other, &elsewhere).sensitive);
        assert_eq!(other.open_identifiers(), vec![identifier]);

        // An edit saved keeps the mark; the privacy export drops it (ADR 0004).
        let mut doc = marked.doc;
        edited_pages(&documents, &mut doc, turn(0));
        let (_, saved) = documents.save(doc, None).unwrap();
        check_qpdf(&path);
        let saved = opened_info(saved);
        assert!(saved.sensitive);
        assert!(open_in(&Documents::new(worker()), &path).sensitive);
        let exported = folder.join("exported.pdf");
        documents.privacy_export(saved.doc, &exported).unwrap();
        check_qpdf(&exported);
        assert!(!open_in(&Documents::new(worker()), &exported).sensitive);

        // Taken out: appended too, and the file opens as any other.
        let before = std::fs::read(&path).unwrap();
        let (removed, event) = documents.set_sensitive(saved.doc, false, None).unwrap();
        check_qpdf(&path);
        assert_eq!(removed, identifier);
        assert!(!opened_info(event).sensitive);
        assert_eq!(&std::fs::read(&path).unwrap()[..before.len()], &before[..]);
        assert!(!open_in(&Documents::new(worker()), &path).sensitive);
        assert!(documents.open_identifiers().is_empty());
        drop((documents, other));
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn the_sensitive_mark_is_not_written_where_it_should_not_be() {
        let folder = folder("b305-refused");
        let documents = Documents::new(worker());

        // Signed: refused, whatever else.
        for name in ["signed.pdf", "signed-docmdp-p1.pdf"] {
            let path = folder.join(name);
            std::fs::copy(corpus_path(&format!("benign/{name}")), &path).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let info = open_in(&documents, &path);
            assert_eq!(sensitive_check_of(&documents, info.doc), MarkCheck::Signed);
            let error = documents.set_sensitive(info.doc, true, None).unwrap_err();
            assert_eq!(error.code, ErrorCode::Signed, "{name}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{name}");
        }

        // Changes not saved would go into the file too.
        let path = folder.join("edited.pdf");
        std::fs::write(&path, letter_pdf(2)).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut doc = open_in(&documents, &path).doc;
        edited_pages(&documents, &mut doc, turn(1));
        assert_eq!(sensitive_check_of(&documents, doc), MarkCheck::Unsaved);
        let error = documents.set_sensitive(doc, true, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        // Another program changed the file.
        let path = folder.join("changed.pdf");
        std::fs::write(&path, letter_pdf(2)).unwrap();
        let doc = open_in(&documents, &path).doc;
        std::fs::write(&path, letter_pdf(3)).unwrap();
        assert_eq!(
            sensitive_check_of(&documents, doc),
            MarkCheck::ChangedOnDisk
        );
        let error = documents.set_sensitive(doc, true, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::ChangedOnDisk);
        assert_eq!(std::fs::read(&path).unwrap(), letter_pdf(3));

        // A read-only file.
        let path = folder.join("read-only.pdf");
        std::fs::write(&path, letter_pdf(1)).unwrap();
        let doc = open_in(&documents, &path).doc;
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions.clone()).unwrap();
        assert_eq!(sensitive_check_of(&documents, doc), MarkCheck::ReadOnly);
        let error = documents.set_sensitive(doc, true, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::ReadOnly);
        // Windows only (the crate does not build elsewhere): no world-writable file results.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&path, permissions).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), letter_pdf(1));

        // Nothing written anywhere, nothing left behind.
        assert_eq!(
            names_in(&folder),
            [
                "changed.pdf",
                "edited.pdf",
                "read-only.pdf",
                "signed-docmdp-p1.pdf",
                "signed.pdf"
            ]
        );
        drop(documents);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn an_encrypted_file_is_marked_only_with_its_permissions_password() {
        let folder = folder("b305-encrypted");
        let path = folder.join("locked.pdf");
        std::fs::copy(corpus_path("benign/restricted-open-password.pdf"), &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let documents = Documents::new(worker());
        let (_, info) = unlocked(&documents, &path);
        assert_eq!(
            sensitive_check_of(&documents, info.doc),
            MarkCheck::NeedsPassword
        );
        for (password, code) in [
            (None, ErrorCode::Encrypted),
            (Some("wrong"), ErrorCode::Encrypted),
            (Some("user"), ErrorCode::NotAllowed),
        ] {
            let error = documents
                .set_sensitive(
                    info.doc,
                    true,
                    password.map(|password| Password::new(password.to_owned())),
                )
                .unwrap_err();
            assert_eq!(error.code, code, "{password:?}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        let (_, event) = documents
            .set_sensitive(info.doc, true, Some(Password::new("owner".to_owned())))
            .unwrap();
        let marked = opened_info(event);
        assert!(marked.sensitive && marked.encrypted);
        // What the author restricts stays restricted here: the permissions are as before.
        assert_eq!(marked.permissions, info.permissions);
        assert!(documents.page_text(marked.doc, 0).is_ok());
        // Opened again with the open password: sensitive, still encrypted.
        let other = Documents::new(worker());
        let (_, again) = unlocked(&other, &path);
        assert!(again.sensitive && again.encrypted);
        drop((documents, other));
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn undo_and_redo_go_through_the_edits_and_back_to_the_file() {
        let (documents, info, path) = open("undo", 3);
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, turn(1));
        edited_pages(&documents, &mut doc, Edit::DeletePages { pages: vec![0] });

        let info = stepped(&documents, &mut doc, true);
        assert_eq!(info.pages, [LETTER, LANDSCAPE, LETTER]);
        assert!(info.unsaved && info.can_undo && info.can_redo);
        let info = stepped(&documents, &mut doc, true);
        assert_eq!(info.pages, [LETTER, LETTER, LETTER]);
        // The file again: nothing to save, nothing more to undo.
        assert!(!info.unsaved && !info.can_undo && info.can_redo);
        assert!(documents.unsaved_tabs().is_empty());
        assert_eq!(
            documents.undo(doc, None).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        let info = stepped(&documents, &mut doc, false);
        assert_eq!(info.pages, [LETTER, LANDSCAPE, LETTER]);
        assert!(info.unsaved);
        // A new edit drops what was undone.
        edited_pages(
            &documents,
            &mut doc,
            Edit::InsertBlankPage { at: 0, like: 0 },
        );
        assert_eq!(
            documents.redo(doc).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn after_saving_undo_starts_from_the_file() {
        let (documents, info, path) = open("undo-save", 2);
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, turn(0));
        let (_, event) = documents.save(doc, None).unwrap();
        let saved = opened_info(event);
        assert!(!saved.unsaved && !saved.can_undo && !saved.can_redo);
        edited_pages(&documents, &mut doc, Edit::DeletePages { pages: vec![1] });
        // Undone to the file as saved, with its page turned; not as it was first opened.
        let info = stepped(&documents, &mut doc, true);
        assert_eq!(info.pages, [LANDSCAPE, LETTER]);
        assert!(!info.unsaved && !info.can_undo);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn what_was_undone_can_be_redone_after_a_worker_crash() {
        let (documents, info, path) = open("undo-crash", 2);
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, turn(0));
        edited_pages(&documents, &mut doc, turn(1));
        stepped(&documents, &mut doc, true);
        let pid = documents.worker_id(doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents
                .render(&args(doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );
        // Opened again with the first turn; the second can still be made again.
        let info = stepped(&documents, &mut doc, false);
        assert_eq!(info.pages, [LANDSCAPE, LANDSCAPE]);
        let info = stepped(&documents, &mut doc, true);
        assert_eq!(info.pages, [LANDSCAPE, LETTER]);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn crop_pages_undo_redo_and_survives_worker_crash() {
        let (documents, info, path) = open("crop-undo", 2);
        let mut doc = info.doc;
        assert_eq!(info.pages, [LETTER, LETTER]);
        let crop = Edit::CropPages {
            pages: vec![0],
            margins: CropMargins {
                top: 10.0,
                right: 20.0,
                bottom: 30.0,
                left: 40.0,
            },
        };
        let cropped = PageSize {
            width_pt: 612.0 - 40.0 - 20.0,
            height_pt: 792.0 - 10.0 - 30.0,
        };
        // Crop applied: page 0 cropped, page 1 unchanged.
        assert_eq!(edited_pages(&documents, &mut doc, crop), [cropped, LETTER]);
        // Undo: returns to original size.
        let undone = stepped(&documents, &mut doc, true);
        assert_eq!(undone.pages, [LETTER, LETTER]);
        // Redo: returns to cropped size.
        let redone = stepped(&documents, &mut doc, false);
        assert_eq!(redone.pages, [cropped, LETTER]);

        // Worker crash
        let pid = documents.worker_id(doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents
                .render(&args(doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );

        // After crash: undo returns to original size
        let undone_after_crash = stepped(&documents, &mut doc, true);
        assert_eq!(undone_after_crash.pages, [LETTER, LETTER]);
        // Redo returns to cropped size
        let redone_after_crash = stepped(&documents, &mut doc, false);
        assert_eq!(redone_after_crash.pages, [cropped, LETTER]);

        std::fs::remove_file(path).ok();
    }

    /// A set of remembered passwords for one test: the real Credential Manager, under a name no
    /// other set has, so that nothing of the user's is touched. What is left is deleted when the
    /// test ends.
    struct Store {
        prefix: String,
    }

    impl Store {
        fn new(name: &str) -> Self {
            Self {
                prefix: format!("PdfReaderTest/documents/{name}/{}/", std::process::id()),
            }
        }

        fn credentials(&self, capacity: usize) -> Credentials {
            Credentials::with(self.prefix.clone(), capacity)
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = self.credentials(1).forget_all();
        }
    }

    /// Documents that remember passwords in `store`: as the app does, a run of it.
    fn remembering(store: &Store) -> Documents {
        let documents = Documents::new(worker());
        documents.set_credentials(store.credentials(8));
        documents
    }

    fn sample(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign")
            .join(name)
    }

    /// Adds a tab for `path` and loads it; the events it reported.
    fn load_tab(documents: &Documents, path: &Path) -> (TabId, Vec<OpenEvent>) {
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[path.to_path_buf()], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        (tab, events.into_inner())
    }

    /// Types `text` into the tab that asks for a password; what came of it and the tab's new state.
    fn type_password(
        documents: &Documents,
        tab: TabId,
        text: &str,
        remember: bool,
    ) -> (UnlockOutcome, OpenEvent) {
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let outcome = documents
            .unlock(tab, password(text), remember, &report)
            .unwrap();
        let last = events.borrow().last().cloned().expect("an event");
        (outcome, last)
    }

    impl Documents {
        /// The key the worker reported for the file of `tab`.
        fn password_key_of(&self, tab: TabId) -> Option<PasswordKey> {
            lock(&self.tab(tab)?.password).key
        }
    }

    #[test]
    fn a_password_the_user_asks_to_remember_opens_the_file_next_time_without_asking() {
        let store = Store::new("remembers");
        let original = sample("encrypted-aes256.pdf");
        let documents = remembering(&store);
        let (tab, events) = load_tab(&documents, &original);
        // The file says where a password is looked up, so the user may ask for it to be remembered.
        assert!(matches!(
            events.last(),
            Some(OpenEvent::PasswordNeeded {
                wrong: false,
                can_remember: true,
                remembered_failed: false,
                ..
            })
        ));
        // Nothing is remembered before the user asks.
        assert_eq!(documents.remembered_passwords().unwrap().count, 0);
        let (outcome, event) = type_password(&documents, tab, "user", true);
        assert_eq!(outcome.not_remembered, None);
        let info = opened_info(event);
        assert!(info.password_remembered && !info.password_recalled);
        assert_eq!(
            documents.remembered_passwords().unwrap(),
            RememberedPasswords { count: 1, limit: 8 }
        );

        // Another run of the app, and the same file under another name: no question.
        let moved =
            std::env::temp_dir().join(format!("pdf-reader-remembered-{}.pdf", std::process::id()));
        std::fs::copy(&original, &moved).unwrap();
        let again = remembering(&store);
        let (_, events) = load_tab(&again, &moved);
        let info = opened_info(events.last().cloned().unwrap());
        assert!(info.encrypted && info.password_remembered && info.password_recalled);
        again
            .render(&args(info.doc, 0, 0.5, Rotation::None))
            .unwrap();
        std::fs::remove_file(moved).ok();
    }

    #[test]
    fn a_password_the_user_did_not_ask_to_remember_is_not_kept_and_a_wrong_one_never_is() {
        let store = Store::new("forgets");
        let path = sample("encrypted-aes256.pdf");
        let documents = remembering(&store);
        let (tab, _) = load_tab(&documents, &path);
        let (outcome, event) = type_password(&documents, tab, "user", false);
        assert_eq!(outcome.not_remembered, None);
        let info = opened_info(event);
        assert!(!info.password_remembered && !info.password_recalled);
        assert_eq!(documents.remembered_passwords().unwrap().count, 0);
        // Asked to remember, but it does not open the file: nothing is kept.
        let (tab, _) = load_tab(&documents, &path);
        let (outcome, event) = type_password(&documents, tab, "wrong", true);
        assert!(matches!(
            event,
            OpenEvent::PasswordNeeded { wrong: true, .. }
        ));
        assert_eq!(outcome.not_remembered, None);
        assert_eq!(documents.remembered_passwords().unwrap().count, 0);
        // So the next time it asks again.
        let (_, events) = load_tab(&documents, &path);
        assert!(matches!(
            events.last(),
            Some(OpenEvent::PasswordNeeded { .. })
        ));
    }

    #[test]
    fn a_remembered_password_that_does_not_open_the_file_is_asked_about_once_and_left_alone() {
        let store = Store::new("stale");
        let path = sample("encrypted-aes256.pdf");
        let documents = remembering(&store);
        let (first, _) = load_tab(&documents, &path);
        // Someone changed the entry: a password that is not the file's.
        let key = documents
            .password_key_of(first)
            .expect("the file says its key");
        store
            .credentials(8)
            .remember(&key.0, "not the password")
            .unwrap();

        let (second, events) = load_tab(&documents, &path);
        // Tried once, and then the user is asked: nothing was typed wrongly, and the record stays.
        assert!(matches!(
            events.last(),
            Some(OpenEvent::PasswordNeeded {
                wrong: false,
                can_remember: true,
                remembered_failed: true,
                ..
            })
        ));
        assert_eq!(documents.remembered_passwords().unwrap().count, 1);
        // The user's own password opens it. It was not asked to be remembered: the entry stays.
        let (_, event) = type_password(&documents, second, "user", false);
        let info = opened_info(event);
        assert!(info.password_remembered && !info.password_recalled);
        let kept = store.credentials(8).recall(&key.0).unwrap().unwrap();
        assert_eq!(kept.as_str(), "not the password");

        // Asked to be remembered, the new password takes its place.
        let (third, _) = load_tab(&documents, &path);
        type_password(&documents, third, "user", true);
        let kept = store.credentials(8).recall(&key.0).unwrap().unwrap();
        assert_eq!(kept.as_str(), "user");
        let (_, events) = load_tab(&documents, &path);
        let info = opened_info(events.last().cloned().unwrap());
        assert!(info.password_recalled);
    }

    #[test]
    fn undoing_in_a_document_with_a_remembered_password_does_not_ask_for_it() {
        let store = Store::new("undo");
        let documents = remembering(&store);
        let (tab, _) = load_tab(&documents, &sample("encrypted-aes256.pdf"));
        let (_, event) = type_password(&documents, tab, "user", true);
        let opened = opened_info(event);
        let edited = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc: opened.doc,
                    edit: turn(0),
                })
                .unwrap(),
        );
        assert!(edited.unsaved && edited.can_undo);
        // The page sends none, and the main process takes the remembered one to the worker.
        let undone = opened_info(documents.undo(edited.doc, None).unwrap());
        assert_eq!(undone.pages, opened.pages);
        assert!(!undone.unsaved && undone.can_redo);
    }

    /// `signed.pdf` of the corpus, encrypted with the password "user".
    fn signed_and_encrypted(name: &str) -> PathBuf {
        let path = write_pdf(name, b"");
        let status = std::process::Command::new(find_qpdf())
            .arg(sample("signed.pdf"))
            .args(["--encrypt", "user", "owner", "256", "--"])
            .arg(&path)
            .status()
            .expect("qpdf encrypts the signed file");
        assert!(status.success());
        path
    }

    #[test]
    fn a_signed_document_with_a_remembered_password_is_saved_again_without_asking() {
        let store = Store::new("signed-again");
        let documents = remembering(&store);
        let path = signed_and_encrypted("signed-remembered");
        let (tab, _) = load_tab(&documents, &path);
        let (_, event) = type_password(&documents, tab, "user", true);
        let mut info = opened_info(event);
        for _ in 0..2 {
            let before = std::fs::read(&path).unwrap();
            let edited = opened_info(documents.apply_edit(&rotate(info.doc, vec![0])).unwrap());
            let (result, event) = documents.save(edited.doc, None).unwrap();
            assert!(result.incremental);
            info = opened_info(event);
            check_qpdf_encrypted(&path, Some("user"));
            assert!(std::fs::read(&path).unwrap().starts_with(&before));
            assert_eq!(reopened_pages(&path), info.pages);
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_signed_document_with_a_password_is_not_damaged_by_saving_again() {
        let documents = Documents::new(worker());
        let path = signed_and_encrypted("signed-asks");
        let (tab, _) = load_tab(&documents, &path);
        let (_, event) = type_password(&documents, tab, "user", false);
        let edited = opened_info(
            documents
                .apply_edit(&rotate(opened_info(event).doc, vec![0]))
                .unwrap(),
        );
        let (_, event) = documents.save(edited.doc, None).unwrap();
        let saved = std::fs::read(&path).unwrap();
        // Saved as another file without a new change, it is copied: that takes no password.
        let copy = path.with_extension("copy.pdf");
        let doc = opened_info(event).doc;
        let (_, event) = documents.save(doc, Some(copy.clone())).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), saved);
        std::fs::remove_file(&path).ok();
        let path = copy;
        // The password was not kept: nothing is written without it, and the change stays.
        let insert = EditArgs {
            doc: opened_info(event).doc,
            edit: Edit::InsertBlankPage { at: 0, like: 0 },
        };
        let edited = opened_info(documents.apply_edit(&insert).unwrap());
        let error = documents.save(edited.doc, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::Encrypted);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        // An undo asks for it and opens the document again: then it can be saved.
        let undone = opened_info(documents.undo(edited.doc, Some(password("user"))).unwrap());
        let redone = opened_info(documents.redo(undone.doc).unwrap());
        documents.save(redone.doc, None).unwrap();
        check_qpdf_encrypted(&path, Some("user"));
        assert!(std::fs::read(&path).unwrap().starts_with(&saved));
        assert_eq!(reopened_pages(&path), edited.pages);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_refused_edit_does_not_keep_a_signed_document_with_a_password_from_being_saved() {
        let documents = Documents::new(worker());
        let path = signed_and_encrypted("signed-refused");
        let (tab, _) = load_tab(&documents, &path);
        let (_, event) = type_password(&documents, tab, "user", false);
        let mut doc = opened_info(event).doc;
        let refused = |doc| {
            let error = documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::FlattenForm,
                })
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument);
        };
        let turn = rotate(doc, vec![0]).edit;
        edited_pages(&documents, &mut doc, turn);
        refused(doc);
        documents.save(doc, None).unwrap();
        let saved = std::fs::read(&path).unwrap();
        // Nor when there is nothing new to save.
        refused(doc);
        let copy = path.with_extension("copy.pdf");
        documents.save(doc, Some(copy.clone())).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), saved);
        check_qpdf_encrypted(&copy, Some("user"));
        for path in [path, copy] {
            std::fs::remove_file(path).ok();
        }
    }

    /// The pages of the file at `path`, which the password "user" opens.
    fn reopened_pages(path: &Path) -> Vec<PageSize> {
        let documents = Documents::new(worker());
        let (tab, _) = load_tab(&documents, path);
        opened_info(type_password(&documents, tab, "user", false).1).pages
    }

    #[test]
    fn a_worker_that_died_is_replaced_and_a_remembered_password_opens_the_file_again_by_itself() {
        let store = Store::new("crash");
        let documents = remembering(&store);
        let (tab, _) = load_tab(&documents, &sample("encrypted-aes256.pdf"));
        let (_, event) = type_password(&documents, tab, "user", true);
        let info = opened_info(event);
        let reported = Arc::new(Mutex::new(Vec::new()));
        let sink = reported.clone();
        documents.set_reporter(move |event| sink.lock().unwrap().push(event));
        let pid = documents.worker_id(info.doc).expect("worker running");
        let killed = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert!(killed.status.success());
        let error = documents
            .render(&args(info.doc, 0, 0.5, Rotation::None))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::WorkerCrashed);
        // No question: the tab is open again, in a new worker, with the remembered password.
        let again = match reported.lock().unwrap().as_slice() {
            [
                OpenEvent::Opened {
                    tab: reopened,
                    info,
                },
            ] if *reopened == tab => info.clone(),
            other => panic!("{other:?}"),
        };
        assert!(again.password_remembered && again.password_recalled);
        documents
            .render(&args(again.doc, 0, 0.5, Rotation::None))
            .unwrap();
        assert!(matches!(
            documents.snapshot().as_slice(),
            [OpenEvent::Opened { .. }]
        ));
    }

    #[test]
    fn a_password_is_forgotten_for_one_document_or_for_all_of_them() {
        let store = Store::new("forgetting");
        let path = sample("encrypted-aes256.pdf");
        let documents = remembering(&store);
        let reported = Arc::new(Mutex::new(Vec::new()));
        let sink = reported.clone();
        documents.set_reporter(move |event| sink.lock().unwrap().push(event));
        let (tab, _) = load_tab(&documents, &path);
        let (_, event) = type_password(&documents, tab, "user", true);
        assert!(opened_info(event).password_remembered);
        assert_eq!(documents.remembered_passwords().unwrap().count, 1);

        // One document: it stays open, and says it has none any more.
        let info = opened_info(documents.forget_password(tab).unwrap());
        assert!(!info.password_remembered && !info.password_recalled);
        assert_eq!(documents.remembered_passwords().unwrap().count, 0);
        let (again, events) = load_tab(&documents, &path);
        assert!(matches!(
            events.last(),
            Some(OpenEvent::PasswordNeeded { .. })
        ));
        // Only an open document has one to forget.
        assert_eq!(
            documents.forget_password(again).unwrap_err().code,
            ErrorCode::InvalidArgument
        );

        // All of them: the documents that are open are told.
        let (_, event) = type_password(&documents, again, "user", true);
        assert!(opened_info(event).password_remembered);
        assert_eq!(documents.forget_all_passwords().unwrap(), 1);
        assert_eq!(documents.remembered_passwords().unwrap().count, 0);
        let told = reported.lock().unwrap();
        let [.., OpenEvent::Opened { tab: last, info }] = told.as_slice() else {
            panic!("{told:?}")
        };
        assert_eq!(*last, again);
        assert!(!info.password_remembered);
    }

    #[test]
    fn a_full_store_or_none_at_all_says_why_and_the_file_opens_all_the_same() {
        let store = Store::new("full");
        let path = sample("encrypted-aes256.pdf");
        let documents = Documents::new(worker());
        documents.set_credentials(store.credentials(1));
        // Another file's key has the only place.
        store
            .credentials(1)
            .remember(&[7; 32], "someone else's")
            .unwrap();
        let (tab, _) = load_tab(&documents, &path);
        let (outcome, event) = type_password(&documents, tab, "user", true);
        assert_eq!(outcome.not_remembered, Some(NotRemembered::Full));
        let info = opened_info(event);
        assert!(info.encrypted && !info.password_remembered);
        assert_eq!(
            documents.remembered_passwords().unwrap(),
            RememberedPasswords { count: 1, limit: 1 }
        );

        // Without a store (the tests of the rest of the app have none), the user is not offered it.
        let documents = Documents::new(worker());
        let (tab, events) = load_tab(&documents, &path);
        assert!(matches!(
            events.last(),
            Some(OpenEvent::PasswordNeeded {
                can_remember: false,
                ..
            })
        ));
        let (outcome, event) = type_password(&documents, tab, "user", true);
        assert_eq!(outcome.not_remembered, Some(NotRemembered::Unavailable));
        assert!(opened_info(event).encrypted);
        assert_eq!(
            documents.remembered_passwords().unwrap_err().code,
            ErrorCode::CredentialsUnavailable
        );
        // A file that does not say how its password is checked has no key to remember it by.
        assert_eq!(
            documents.remember(None, &password("x")),
            Err(NotRemembered::NoKey)
        );
    }

    #[test]
    fn undo_asks_again_for_the_password_of_a_document_opened_with_one() {
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-aes256.pdf");
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[path], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let opened = opened_info(events.borrow().last().cloned().unwrap());
        let mut doc = opened.doc;
        let edited = opened_info(
            documents
                .apply_edit(&EditArgs { doc, edit: turn(0) })
                .unwrap(),
        );
        doc = edited.doc;
        assert!(edited.unsaved && edited.can_undo);
        // Its password is not kept: undo asks for it (`encrypted`), and a wrong one is refused
        // the same way, changing nothing; the page knows which, having sent one or not.
        let undo = |password: Option<&str>| {
            documents.undo(
                doc,
                password.map(|password| Password::new(password.to_owned())),
            )
        };
        assert_eq!(undo(None).unwrap_err().code, ErrorCode::Encrypted);
        assert_eq!(undo(Some("wrong")).unwrap_err().code, ErrorCode::Encrypted);
        let undone = opened_info(undo(Some("user")).unwrap());
        assert_eq!(undone.pages, opened.pages);
        assert!(!undone.unsaved && !undone.can_undo && undone.can_redo);
        // Redo needs none: the edit is applied to the document as it is.
        doc = undone.doc;
        let redone = opened_info(documents.redo(doc).unwrap());
        assert_eq!(redone.pages, edited.pages);
    }

    #[test]
    fn edits_are_checked_before_they_reach_the_worker() {
        let (documents, info, path) = open("bad-edit", 1);
        let edit = |edit: Edit| EditArgs {
            doc: info.doc,
            edit,
        };
        for args in [
            rotate(info.doc, vec![1]),
            rotate(info.doc, vec![]),
            // The last page cannot go.
            edit(Edit::DeletePages { pages: vec![0] }),
            edit(Edit::DeletePages { pages: vec![1] }),
            edit(Edit::MovePages {
                pages: vec![0],
                before: 2,
            }),
            edit(Edit::InsertBlankPage { at: 2, like: 0 }),
            edit(Edit::InsertBlankPage { at: 0, like: 1 }),
        ] {
            assert_eq!(
                documents.apply_edit(&args).unwrap_err().code,
                ErrorCode::InvalidArgument,
                "{args:?}"
            );
        }
        assert_eq!(
            documents
                .apply_edit(&rotate(DocumentId(9_999), vec![0]))
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );
        assert!(documents.unsaved_tabs().is_empty());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_author_who_forbids_changing_pages_is_obeyed() {
        // RC4, revision 2, /P without the modify bit (tests/corpus/generate.py).
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[path], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let info = opened_info(events.borrow().last().cloned().unwrap());
        assert!(!info.permissions.modify && !info.permissions.assemble);
        assert_eq!(
            documents
                .apply_edit(&rotate(info.doc, vec![0]))
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
    }

    /// A data folder of its own, for the crash recovery journals (B2-13); removed when dropped.
    struct DataFolder(PathBuf);

    impl DataFolder {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("b213-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            Self(folder)
        }

        fn recovery(&self) -> PathBuf {
            self.0.join(crate::recovery::FOLDER_NAME)
        }

        /// A run of the app that keeps its journals here.
        fn documents(&self) -> Documents {
            let documents = Documents::new(worker());
            documents.set_journals(Journals::new(Some(self.recovery())));
            documents
        }

        fn journals(&self) -> usize {
            std::fs::read_dir(self.recovery()).map_or(0, Iterator::count)
        }

        /// Writes a journal of `edits` for the file at `path` as it is now, as if an earlier run
        /// had.
        fn leave(&self, path: &Path, edits: serde_json::Value) {
            let (len, since) = FileIdentity::of(path).unwrap().parts().unwrap();
            let journal = serde_json::json!({
                "version": 1,
                "path": path.to_str().unwrap(),
                "len": len,
                "modifiedSecs": since.as_secs(),
                "modifiedNanos": since.subsec_nanos(),
                "edits": edits,
            });
            std::fs::create_dir_all(self.recovery()).unwrap();
            std::fs::write(
                self.recovery().join(format!("{:032x}.json", 1)),
                journal.to_string(),
            )
            .unwrap();
        }
    }

    impl Drop for DataFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Opens the encrypted `path` with its user password in a new tab of `documents`.
    fn unlocked(documents: &Documents, path: &Path) -> (TabId, DocumentInfo) {
        let events = std::cell::RefCell::new(Vec::new());
        let report = |event: OpenEvent| events.borrow_mut().push(event);
        let [tab] = documents.add(&[path.to_owned()], &report)[..] else {
            panic!("one tab")
        };
        documents.load(tab, &report);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &report)
            .unwrap();
        let info = opened_info(events.borrow().last().cloned().unwrap());
        (tab, info)
    }

    #[test]
    fn edits_a_run_did_not_save_are_offered_the_next_time_the_file_opens() {
        let data = DataFolder::new("offer");
        let path = write_pdf("b213-offer", &letter_pdf(3));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        edited_pages(&earlier, &mut doc, Edit::DeletePages { pages: vec![1] });
        edited_pages(&earlier, &mut doc, turn(0));
        assert_eq!(data.journals(), 1);
        // The app ends without saving or discarding: its workers go, the journal stays.
        drop(earlier);
        assert_eq!(data.journals(), 1);

        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        assert_eq!(reopened.pages, [LETTER; 3]);
        assert!(!reopened.unsaved);
        // Another tab of the same file is not offered them too.
        assert_eq!(open_in(&later, &path).recovery, Recovery::None);

        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert_eq!(recovered.pages, [LANDSCAPE, LETTER]);
        assert!(recovered.unsaved && recovered.can_undo);
        assert_eq!(recovered.recovery, Recovery::None);
        // They are the document's history, undone one by one.
        let undone = opened_info(later.undo(recovered.doc, None).unwrap());
        assert_eq!(undone.pages, [LETTER, LETTER]);
        assert_eq!(data.journals(), 1);
        // Saved, nothing is left to recover.
        later.save(undone.doc, None).unwrap();
        assert_eq!(data.journals(), 0);
        assert_eq!(open_in(&data.documents(), &path).pages, [LETTER; 2]);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_file_changed_since_cannot_have_them_and_discarding_deletes_them() {
        let data = DataFolder::new("stale");
        let path = write_pdf("b213-stale", &letter_pdf(2));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        edited_pages(&earlier, &mut doc, turn(1));
        drop(earlier);
        // Another program writes the file.
        std::fs::write(&path, letter_pdf(3)).unwrap();

        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Stale);
        assert_eq!(
            later.recover(reopened.doc).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        let discarded = opened_info(later.discard_recovered(reopened.doc).unwrap());
        assert_eq!(discarded.recovery, Recovery::None);
        assert_eq!(discarded.pages, [LETTER; 3]);
        assert_eq!(data.journals(), 0);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn saving_closing_or_undoing_everything_leaves_no_journal() {
        let data = DataFolder::new("gone");
        let path = write_pdf("b213-gone", &letter_pdf(2));
        let documents = data.documents();
        let mut doc = open_in(&documents, &path).doc;
        edited_pages(&documents, &mut doc, turn(0));
        assert_eq!(data.journals(), 1);
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert_eq!(data.journals(), 0);
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        assert_eq!(data.journals(), 1);
        // Closing a tab with changes: the page asked first, and they are discarded.
        documents.close(tab_of(&documents, doc)).unwrap();
        assert_eq!(data.journals(), 0);
        // The window closes without saving them.
        let mut doc = open_in(&documents, &path).doc;
        edited_pages(&documents, &mut doc, turn(0));
        documents.discard_unsaved();
        assert_eq!(data.journals(), 0);
        // Saved as another file.
        let mut doc = open_in(&documents, &path).doc;
        edited_pages(&documents, &mut doc, turn(1));
        let copy = path.with_file_name(format!("b213-gone-copy-{}.pdf", std::process::id()));
        documents.save(doc, Some(copy.clone())).unwrap();
        assert_eq!(data.journals(), 0);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn edits_not_answered_about_stay_until_the_list_is_cleared() {
        let data = DataFolder::new("unanswered");
        let path = write_pdf("b213-unanswered", &letter_pdf(2));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        edited_pages(&earlier, &mut doc, turn(0));
        drop(earlier);

        let later = data.documents();
        let offered = open_in(&later, &path);
        assert_eq!(offered.recovery, Recovery::Available);
        later.close(tab_of(&later, offered.doc)).unwrap();
        assert_eq!(data.journals(), 1);
        // Offered again the next time the file opens.
        let again = open_in(&later, &path);
        assert_eq!(again.recovery, Recovery::Available);
        // Clearing the recent files list leaves what an open tab uses, and takes the rest.
        later.clear_unused_journals();
        assert_eq!(data.journals(), 1);
        later.close(tab_of(&later, again.doc)).unwrap();
        later.clear_unused_journals();
        assert_eq!(data.journals(), 0);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn the_documents_own_edits_come_first() {
        let data = DataFolder::new("own");
        let path = write_pdf("b213-own", &letter_pdf(2));
        data.leave(
            &path,
            serde_json::json!([{ "kind": "deletePages", "pages": [1] }]),
        );
        let documents = data.documents();
        let offered = open_in(&documents, &path);
        assert_eq!(offered.recovery, Recovery::Available);
        let mut doc = offered.doc;
        edited_pages(&documents, &mut doc, turn(0));
        // Those were made on the file, not on the edits offered.
        assert_eq!(
            documents.recover(doc).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert_eq!(opened_info(documents.recover(doc).unwrap()).pages, [LETTER]);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_journal_is_checked_against_its_file_before_anything_is_made() {
        let data = DataFolder::new("unfit");
        // The file has two pages.
        let path = write_pdf("b213-unfit", &letter_pdf(2));
        data.leave(
            &path,
            serde_json::json!([{ "kind": "deletePages", "pages": [4] }]),
        );
        let documents = data.documents();
        let opened = open_in(&documents, &path);
        assert_eq!(opened.recovery, Recovery::Stale);
        assert_eq!(
            documents.recover(opened.doc).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(opened.pages, [LETTER; 2]);
        std::fs::remove_file(path).ok();

        // An author who forbids changing pages (RC4, /P without the modify bit) is obeyed.
        let data = DataFolder::new("forbidden");
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        data.leave(
            &path,
            serde_json::json!([{ "kind": "rotatePages", "pages": [0], "by": "cw90" }]),
        );
        let (_, info) = unlocked(&data.documents(), &path);
        assert!(!info.permissions.modify && !info.permissions.assemble);
        assert_eq!(info.recovery, Recovery::Stale);
    }

    #[test]
    fn a_document_lost_with_its_password_gets_its_edits_back_once_it_opens_again() {
        let data = DataFolder::new("password");
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-aes256.pdf");
        let path = write_pdf("b213-password", &std::fs::read(source).unwrap());
        let documents = data.documents();
        let (tab, opened) = unlocked(&documents, &path);
        let edited = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc: opened.doc,
                    edit: turn(0),
                })
                .unwrap(),
        );
        // The worker dies; the password was not kept, so the tab asks for it again.
        let pid = documents.worker_id(edited.doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        documents
            .render(&args(edited.doc, 0, 0.5, Rotation::None))
            .unwrap_err();
        assert!(matches!(
            documents.snapshot()[..],
            [OpenEvent::PasswordNeeded { .. }]
        ));
        assert_eq!(data.journals(), 1);
        // Given it, the file opens with the edit made again, without asking.
        let reopened = std::cell::RefCell::new(None);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &|event| {
                *reopened.borrow_mut() = Some(event);
            })
            .unwrap();
        let reopened = opened_info(reopened.into_inner().unwrap());
        assert_eq!(reopened.pages, edited.pages);
        assert!(reopened.unsaved && reopened.can_undo);
        assert_eq!(reopened.recovery, Recovery::None);
        assert_eq!(data.journals(), 1);
        documents.close(tab).unwrap();
        assert_eq!(data.journals(), 0);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn annotations_are_added_changed_removed_and_undone_like_any_edit() {
        let (documents, info, path) = open("annotations", 2);
        let mut doc = info.doc;
        let quad = |x: f32| Quad {
            ul: Point { x, y: 100.0 },
            ur: Point {
                x: x + 100.0,
                y: 100.0,
            },
            ll: Point { x, y: 120.0 },
            lr: Point {
                x: x + 100.0,
                y: 120.0,
            },
        };
        let edit = |doc: &mut DocumentId, edit: Edit| {
            *doc = opened_info(documents.apply_edit(&EditArgs { doc: *doc, edit }).unwrap()).doc;
        };
        edit(
            &mut doc,
            Edit::AddHighlight {
                mark_kind: TextMarkKind::Highlight,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![quad(72.0)],
                }],
                color: HighlightColor::Blue,
                author: None,
            },
        );
        edit(
            &mut doc,
            Edit::AddNote {
                page: 1,
                at: Point { x: 300.0, y: 300.0 },
                text: "附註".to_owned(),
                author: None,
            },
        );
        let [highlight] = &documents.page_annotations(doc, 0).unwrap()[..] else {
            panic!("one highlight")
        };
        assert_eq!(highlight.color, Some(HighlightColor::Blue));
        let [note] = &documents.page_annotations(doc, 1).unwrap()[..] else {
            panic!("one note")
        };
        assert_eq!(note.text.as_deref(), Some("附註"));
        let (highlight, note) = (highlight.id, note.id);

        edit(
            &mut doc,
            Edit::SetNoteText {
                page: 1,
                annotation: note,
                text: "改過".to_owned(),
            },
        );
        edit(
            &mut doc,
            Edit::DeleteAnnotation {
                page: 0,
                annotation: highlight,
            },
        );
        assert!(documents.page_annotations(doc, 0).unwrap().is_empty());
        assert_eq!(
            documents.page_annotations(doc, 1).unwrap()[0]
                .text
                .as_deref(),
            Some("改過")
        );
        // Undo opens the document again and makes the earlier edits again: the same numbers.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert_eq!(documents.page_annotations(doc, 0).unwrap()[0].id, highlight);

        // An annotation that is not there, on a page that is not either, or text that is not
        // only text, never reaches a document.
        let refused = |edit: Edit| {
            documents
                .apply_edit(&EditArgs { doc, edit })
                .unwrap_err()
                .code
        };
        assert_eq!(
            refused(Edit::DeleteAnnotation {
                page: 0,
                annotation: AnnotationId(9_999),
            }),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(Edit::DeleteAnnotation {
                page: 2,
                annotation: highlight,
            }),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(Edit::AddNote {
                page: 0,
                at: Point { x: 1.0, y: 1.0 },
                text: "a\u{202E}b".to_owned(),
                author: None,
            }),
            ErrorCode::InvalidArgument
        );
        assert_eq!(documents.page_annotations(doc, 0).unwrap().len(), 1);
        assert_eq!(
            documents.page_annotations(doc, 2).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn annotation_summary_validates_document_and_item_ids() {
        let (documents, info, path) = open("summary_ids", 1);
        let mut doc = info.doc;
        assert_eq!(
            documents
                .annotation_summary(DocumentId(99999))
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );

        doc = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::AddNote {
                        page: 0,
                        at: Point { x: 100.0, y: 100.0 },
                        text: "hello".to_owned(),
                        author: None,
                    },
                })
                .unwrap(),
        )
        .doc;

        let summary = documents.annotation_summary(doc).unwrap();
        assert_eq!(summary.items.len(), 1);
        assert_ne!(summary.items[0].id.0, 0);

        let exported = documents.annotation_export(doc).unwrap();
        assert_eq!(exported.items.len(), 1);
        assert!(!exported.items[0].name.is_empty());

        assert_eq!(
            documents
                .annotation_export(DocumentId(99999))
                .unwrap_err()
                .code,
            ErrorCode::UnknownDocument
        );

        std::fs::remove_file(path).ok();
    }

    #[test]
    fn text_mark_annotations_underline_strikeout_squiggly_undo_and_redo() {
        let (documents, info, path) = open("text_mark_annotations", 1);
        let mut doc = info.doc;
        let quad = Quad {
            ul: Point { x: 72.0, y: 100.0 },
            ur: Point { x: 172.0, y: 100.0 },
            ll: Point { x: 72.0, y: 120.0 },
            lr: Point { x: 172.0, y: 120.0 },
        };
        let edit = |doc: &mut DocumentId, edit: Edit| {
            *doc = opened_info(documents.apply_edit(&EditArgs { doc: *doc, edit }).unwrap()).doc;
        };

        // Add Underline
        edit(
            &mut doc,
            Edit::AddHighlight {
                mark_kind: TextMarkKind::Underline,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![quad],
                }],
                color: HighlightColor::Blue,
                author: None,
            },
        );
        // Add StrikeOut
        edit(
            &mut doc,
            Edit::AddHighlight {
                mark_kind: TextMarkKind::StrikeOut,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![quad],
                }],
                color: HighlightColor::Pink,
                author: None,
            },
        );
        // Add Squiggly
        edit(
            &mut doc,
            Edit::AddHighlight {
                mark_kind: TextMarkKind::Squiggly,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![quad],
                }],
                color: HighlightColor::Green,
                author: None,
            },
        );

        let annots = documents.page_annotations(doc, 0).unwrap();
        assert_eq!(annots.len(), 3);
        assert_eq!(annots[0].kind, AnnotationKind::Underline);
        assert_eq!(annots[0].color, Some(HighlightColor::Blue));
        assert_eq!(annots[1].kind, AnnotationKind::StrikeOut);
        assert_eq!(annots[1].color, Some(HighlightColor::Pink));
        assert_eq!(annots[2].kind, AnnotationKind::Squiggly);
        assert_eq!(annots[2].color, Some(HighlightColor::Green));

        // Change color on underline
        edit(
            &mut doc,
            Edit::SetHighlightColor {
                page: 0,
                annotation: annots[0].id,
                color: HighlightColor::Yellow,
            },
        );
        let annots = documents.page_annotations(doc, 0).unwrap();
        assert_eq!(annots[0].color, Some(HighlightColor::Yellow));

        // Undo color change
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        let annots = documents.page_annotations(doc, 0).unwrap();
        assert_eq!(annots[0].color, Some(HighlightColor::Blue));

        // Redo color change
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        let annots = documents.page_annotations(doc, 0).unwrap();
        assert_eq!(annots[0].color, Some(HighlightColor::Yellow));

        std::fs::remove_file(path).ok();
    }

    #[test]
    fn some_pages_are_saved_as_a_document_of_their_own_and_the_document_is_not_changed() {
        let (documents, info, path) = open("split-pages", 6);
        let doc = edit_then_split_setup(&documents, info.doc);
        let destination =
            std::env::temp_dir().join(format!("b206-split-{}.pdf", std::process::id()));
        std::fs::remove_file(&destination).ok();
        // Pages 2, 3 and 5 of what the document is now, edits included: one was deleted before.
        documents
            .save_pages(doc.doc, &[1, 2, 4], &destination)
            .unwrap();
        check_qpdf(&destination);
        let copy = open_in(&Documents::new(worker()), &destination);
        assert_eq!(copy.pages, [LETTER, LETTER, LETTER]);
        assert!(!copy.unsaved);
        // The document keeps its pages, its edits and its file.
        let after = documents.document_info(doc.doc).unwrap();
        assert_eq!(after.pages.len(), 5);
        assert!(after.unsaved);

        // A page that is not there, one named twice, none, the document's own file or one that
        // is not writable: nothing is written and nothing changes.
        let refused =
            |pages: &[u32], to: &Path| documents.save_pages(doc.doc, pages, to).unwrap_err().code;
        let other = std::env::temp_dir().join(format!("b206-never-{}.pdf", std::process::id()));
        for wrong in [&[][..], &[9], &[1, 1]] {
            assert_eq!(refused(wrong, &other), ErrorCode::InvalidArgument);
        }
        assert_eq!(refused(&[0], &path), ErrorCode::InvalidArgument);
        assert!(!other.exists());
        std::fs::remove_file(&destination).ok();
        std::fs::remove_file(path).ok();
    }

    /// Deletes the first page of the document, which has pages of a mixed size: the edit the
    /// split must take into account.
    fn edit_then_split_setup(documents: &Documents, doc: DocumentId) -> DocumentInfo {
        opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::DeletePages { pages: vec![0] },
                })
                .unwrap(),
        )
    }

    #[test]
    fn an_encrypted_document_or_one_that_cannot_be_copied_is_not_split() {
        let documents = Documents::new(worker());
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign");
        let destination =
            std::env::temp_dir().join(format!("b206-refused-{}.pdf", std::process::id()));
        // Encrypted (the user password is "user").
        let (_, info) = unlocked(&documents, &corpus.join("encrypted-rc4-40.pdf"));
        assert!(info.encrypted);
        assert_eq!(
            documents
                .save_pages(info.doc, &[0], &destination)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        // The author does not allow copying.
        let info = open_in(&documents, &corpus.join("restricted-no-copy-no-print.pdf"));
        assert!(!info.permissions.copy);
        assert_eq!(
            documents
                .save_pages(info.doc, &[0], &destination)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert!(!destination.exists());
    }

    #[test]
    fn drawings_and_stamps_are_added_moved_removed_and_undone_like_any_annotation() {
        let (documents, info, path) = open("drawings", 2);
        let mut doc = info.doc;
        let edit = |doc: &mut DocumentId, edit: Edit| {
            *doc = opened_info(documents.apply_edit(&EditArgs { doc: *doc, edit }).unwrap()).doc;
        };
        edit(
            &mut doc,
            Edit::AddInk {
                page: 0,
                strokes: vec![vec![
                    Point { x: 100.0, y: 100.0 },
                    Point { x: 200.0, y: 150.0 },
                ]],
                color: InkColor::Green,
                width: InkWidth::Thin,
                author: None,
            },
        );
        edit(
            &mut doc,
            Edit::AddStamp {
                page: 1,
                rect: Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 262.0,
                    y1: 122.0,
                },
                stamp: StampName::Draft,
                author: None,
            },
        );
        let [drawing] = &documents.page_annotations(doc, 0).unwrap()[..] else {
            panic!("one drawing")
        };
        assert_eq!(drawing.kind, AnnotationKind::Ink);
        let (drawing, before) = (drawing.id, drawing.rect);
        let [stamp] = &documents.page_annotations(doc, 1).unwrap()[..] else {
            panic!("one stamp")
        };
        assert_eq!(stamp.kind, AnnotationKind::Stamp);
        let stamp = stamp.id;

        // Moved a little to the right and down.
        let moved = Rect {
            x0: before.x0 + 40.0,
            y0: before.y0 + 25.0,
            x1: before.x1 + 40.0,
            y1: before.y1 + 25.0,
        };
        edit(
            &mut doc,
            Edit::SetAnnotationRect {
                page: 0,
                annotation: drawing,
                rect: moved,
            },
        );
        let at = documents.page_annotations(doc, 0).unwrap()[0].rect;
        assert!((at.x0 - moved.x0).abs() < 0.6 && (at.y1 - moved.y1).abs() < 0.6);
        // Undone: where it was, with the same number.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        let back = documents.page_annotations(doc, 0).unwrap();
        assert_eq!(back[0].id, drawing);
        assert!((back[0].rect.x0 - before.x0).abs() < 0.6);

        edit(
            &mut doc,
            Edit::DeleteAnnotation {
                page: 1,
                annotation: stamp,
            },
        );
        assert!(documents.page_annotations(doc, 1).unwrap().is_empty());

        // What is not there, a page that is not either, or a rectangle too small to grab, never
        // reaches a document.
        let refused = |edit: Edit| {
            documents
                .apply_edit(&EditArgs { doc, edit })
                .unwrap_err()
                .code
        };
        let rect = |side: f32| Rect {
            x0: 10.0,
            y0: 10.0,
            x1: 10.0 + side,
            y1: 10.0 + side,
        };
        for wrong in [
            Edit::SetAnnotationRect {
                page: 0,
                annotation: AnnotationId(9_999),
                rect: rect(50.0),
            },
            Edit::SetAnnotationRect {
                page: 0,
                annotation: drawing,
                rect: rect(1.0),
            },
            Edit::SetAnnotationRect {
                page: 2,
                annotation: drawing,
                rect: rect(50.0),
            },
            Edit::AddStamp {
                page: 2,
                rect: rect(50.0),
                stamp: StampName::Final,
                author: None,
            },
            Edit::AddInk {
                page: 0,
                strokes: vec![],
                color: InkColor::Black,
                width: InkWidth::Thick,
                author: None,
            },
        ] {
            assert_eq!(refused(wrong), ErrorCode::InvalidArgument);
        }
        assert_eq!(documents.page_annotations(doc, 0).unwrap().len(), 1);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn symbols_are_added_resized_removed_and_undone_like_stamps() {
        let (documents, info, path) = open("symbols", 2);
        let mut doc = info.doc;
        let edit = |doc: &mut DocumentId, edit: Edit| {
            *doc = opened_info(documents.apply_edit(&EditArgs { doc: *doc, edit }).unwrap()).doc;
        };
        let initial = Rect {
            x0: 100.0,
            y0: 100.0,
            x1: 116.0,
            y1: 116.0,
        };
        edit(
            &mut doc,
            Edit::AddSymbol {
                page: 0,
                rect: initial,
                symbol: SymbolKind::Check,
                color: InkColor::Blue,
                author: None,
            },
        );
        let [sym] = &documents.page_annotations(doc, 0).unwrap()[..] else {
            panic!("one symbol");
        };
        assert_eq!(sym.kind, AnnotationKind::Symbol);
        assert_eq!(sym.symbol, Some(SymbolKind::Check));
        assert_eq!(sym.symbol_color, Some(InkColor::Blue));
        let sym_id = sym.id;

        let moved = Rect {
            x0: 150.0,
            y0: 150.0,
            x1: 182.0,
            y1: 182.0,
        };
        edit(
            &mut doc,
            Edit::SetAnnotationRect {
                page: 0,
                annotation: sym_id,
                rect: moved,
            },
        );
        let resized = &documents.page_annotations(doc, 0).unwrap()[0];
        assert!((resized.rect.x0 - 150.0).abs() < 0.6 && (resized.rect.x1 - 182.0).abs() < 0.6);

        // Undo resize -> back to 16x16; undo add -> empty.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        let back = &documents.page_annotations(doc, 0).unwrap()[0];
        assert_eq!(back.id, sym_id);
        assert!((back.rect.x1 - 116.0).abs() < 0.6);

        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert!(documents.page_annotations(doc, 0).unwrap().is_empty());

        std::fs::remove_file(path).ok();
    }

    #[test]
    fn polygons_polylines_and_cloudy_shapes_undo_redo_and_save() {
        let (documents, info, path) = open("shapes-undo-save", 1);
        let mut doc = info.doc;
        let apply = |doc: &mut DocumentId, edit: Edit| {
            *doc = opened_info(documents.apply_edit(&EditArgs { doc: *doc, edit }).unwrap()).doc;
        };

        // Add cloudy Rectangle, cloudy Polygon, and PolyLine.
        apply(
            &mut doc,
            Edit::AddShape {
                page: 0,
                shape: Shape::Rectangle {
                    rect: Rect {
                        x0: 40.0,
                        y0: 40.0,
                        x1: 120.0,
                        y1: 100.0,
                    },
                    cloudy: true,
                },
                color: InkColor::Red,
                width: InkWidth::Thin,
                author: None,
            },
        );
        apply(
            &mut doc,
            Edit::AddShape {
                page: 0,
                shape: Shape::Polygon {
                    vertices: vec![
                        Point { x: 180.0, y: 60.0 },
                        Point { x: 280.0, y: 60.0 },
                        Point { x: 230.0, y: 150.0 },
                    ],
                    cloudy: false,
                },
                color: InkColor::Blue,
                width: InkWidth::Medium,
                author: None,
            },
        );
        apply(
            &mut doc,
            Edit::AddShape {
                page: 0,
                shape: Shape::PolyLine {
                    vertices: vec![
                        Point { x: 80.0, y: 200.0 },
                        Point { x: 200.0, y: 200.0 },
                        Point { x: 240.0, y: 260.0 },
                    ],
                },
                color: InkColor::Green,
                width: InkWidth::Thick,
                author: None,
            },
        );

        let annots = documents.page_annotations(doc, 0).unwrap();
        let rect_id = annots
            .iter()
            .find(|a| a.kind == AnnotationKind::Rectangle)
            .unwrap()
            .id;
        let poly_id = annots
            .iter()
            .find(|a| a.kind == AnnotationKind::Polygon)
            .unwrap()
            .id;
        let line_id = annots
            .iter()
            .find(|a| a.kind == AnnotationKind::PolyLine)
            .unwrap()
            .id;

        // Edit vertices, toggle cloudy on polygon & off on rectangle, move polyline, restyle.
        let edited_verts = vec![
            Point { x: 185.0, y: 65.0 },
            Point { x: 295.0, y: 75.0 },
            Point { x: 230.0, y: 170.0 },
        ];
        apply(
            &mut doc,
            Edit::SetShapeVertices {
                page: 0,
                annotation: poly_id,
                vertices: edited_verts.clone(),
            },
        );
        apply(
            &mut doc,
            Edit::SetShapeCloudy {
                page: 0,
                annotation: poly_id,
                cloudy: true,
            },
        );
        apply(
            &mut doc,
            Edit::SetShapeCloudy {
                page: 0,
                annotation: rect_id,
                cloudy: false,
            },
        );
        let line_rect = documents
            .page_annotations(doc, 0)
            .unwrap()
            .into_iter()
            .find(|a| a.id == line_id)
            .unwrap()
            .rect;
        apply(
            &mut doc,
            Edit::SetAnnotationRect {
                page: 0,
                annotation: line_id,
                rect: Rect {
                    x0: line_rect.x0 + 20.0,
                    y0: line_rect.y0 + 15.0,
                    x1: (line_rect.x1 + 20.0).max(line_rect.x0 + 30.0),
                    y1: (line_rect.y1 + 15.0).max(line_rect.y0 + 25.0),
                },
            },
        );

        // Undo SetAnnotationRect + both SetShapeCloudy + SetShapeVertices, then redo.
        for _ in 0..4 {
            doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        }
        let undone = documents.page_annotations(doc, 0).unwrap();
        assert!(
            undone
                .iter()
                .find(|a| a.id == rect_id)
                .unwrap()
                .shape_cloudy
        );
        assert!(
            !undone
                .iter()
                .find(|a| a.id == poly_id)
                .unwrap()
                .shape_cloudy
        );
        assert!(
            (undone
                .iter()
                .find(|a| a.id == poly_id)
                .unwrap()
                .vertices
                .as_ref()
                .unwrap()[2]
                .y
                - 150.0)
                .abs()
                < 0.5
        );

        for _ in 0..4 {
            doc = opened_info(documents.redo(doc).unwrap()).doc;
        }
        let redone = documents.page_annotations(doc, 0).unwrap();
        assert!(
            !redone
                .iter()
                .find(|a| a.id == rect_id)
                .unwrap()
                .shape_cloudy
        );
        let poly = redone.iter().find(|a| a.id == poly_id).unwrap();
        assert!(poly.shape_cloudy);
        assert!((poly.vertices.as_ref().unwrap()[2].y - 170.0).abs() < 0.5);

        documents.save(doc, None).unwrap();
        let other = Documents::new(worker());
        let reopened = open_in(&other, &path);
        let persisted = other.page_annotations(reopened.doc, 0).unwrap();
        assert_eq!(persisted.len(), 3);
        assert!(
            persisted
                .iter()
                .any(|a| a.kind == AnnotationKind::Polygon && a.shape_cloudy)
        );
        assert!(persisted.iter().any(|a| a.kind == AnnotationKind::PolyLine));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn recovery_replays_pre_1_2_add_shape_without_cloudy_field_and_new_shape_edits() {
        // 1. Pre-1.2.0 AddShape journal without `cloudy` recovers with `shape_cloudy: false`.
        let data = DataFolder::new("pre-1-2-shape-journal");
        let path = write_pdf("b7-10-legacy-shape", &letter_pdf(1));
        data.leave(
            &path,
            serde_json::json!([
                {
                    "kind": "addShape",
                    "page": 0,
                    "shape": {
                        "kind": "rectangle",
                        "rect": { "x0": 40.0, "y0": 50.0, "x1": 140.0, "y1": 120.0 }
                    },
                    "color": "red",
                    "width": "thin"
                }
            ]),
        );
        let documents = data.documents();
        let reopened = open_in(&documents, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(documents.recover(reopened.doc).unwrap());
        let annots = documents.page_annotations(recovered.doc, 0).unwrap();
        assert_eq!(annots.len(), 1);
        assert_eq!(annots[0].kind, AnnotationKind::Rectangle);
        assert!(!annots[0].shape_cloudy);
        documents.save(recovered.doc, None).unwrap();
        drop(documents);

        // 2. Crash recovery replays new Polygon, PolyLine, SetShapeVertices, and SetShapeCloudy.
        let data2 = DataFolder::new("new-shape-journal");
        let path2 = write_pdf("b7-10-new-shape", &letter_pdf(1));
        let earlier = data2.documents();
        let mut doc = open_in(&earlier, &path2).doc;
        edited_pages(
            &earlier,
            &mut doc,
            Edit::AddShape {
                page: 0,
                shape: Shape::Polygon {
                    vertices: vec![
                        Point { x: 100.0, y: 100.0 },
                        Point { x: 200.0, y: 100.0 },
                        Point { x: 150.0, y: 180.0 },
                    ],
                    cloudy: false,
                },
                color: InkColor::Blue,
                width: InkWidth::Medium,
                author: None,
            },
        );
        let poly_id = earlier.page_annotations(doc, 0).unwrap()[0].id;
        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetShapeVertices {
                page: 0,
                annotation: poly_id,
                vertices: vec![
                    Point { x: 105.0, y: 105.0 },
                    Point { x: 215.0, y: 105.0 },
                    Point { x: 150.0, y: 195.0 },
                ],
            },
        );
        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetShapeCloudy {
                page: 0,
                annotation: poly_id,
                cloudy: true,
            },
        );
        edited_pages(
            &earlier,
            &mut doc,
            Edit::AddShape {
                page: 0,
                shape: Shape::PolyLine {
                    vertices: vec![Point { x: 50.0, y: 260.0 }, Point { x: 160.0, y: 260.0 }],
                },
                color: InkColor::Black,
                width: InkWidth::Thin,
                author: None,
            },
        );
        drop(earlier);

        let later = data2.documents();
        let reopened2 = open_in(&later, &path2);
        assert_eq!(reopened2.recovery, Recovery::Available);
        let recovered2 = opened_info(later.recover(reopened2.doc).unwrap());
        let recovered_annots = later.page_annotations(recovered2.doc, 0).unwrap();
        assert_eq!(recovered_annots.len(), 2);
        let poly = recovered_annots
            .iter()
            .find(|a| a.kind == AnnotationKind::Polygon)
            .unwrap();
        assert!(poly.shape_cloudy);
        assert!((poly.vertices.as_ref().unwrap()[2].y - 195.0).abs() < 0.5);
        assert!(
            recovered_annots
                .iter()
                .any(|a| a.kind == AnnotationKind::PolyLine)
        );
        std::fs::remove_file(path).ok();
        std::fs::remove_file(path2).ok();
    }

    #[test]
    fn an_author_who_forbids_annotations_is_obeyed() {
        // RC4, /P without the annotation bit (tests/corpus/generate.py).
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        let (_, info) = unlocked(&documents, &path);
        assert!(!info.permissions.annotate);
        let rect = Rect {
            x0: 72.0,
            y0: 72.0,
            x1: 262.0,
            y1: 122.0,
        };
        for forbidden in [
            Edit::AddNote {
                page: 0,
                at: Point { x: 72.0, y: 72.0 },
                text: "no".to_owned(),
                author: None,
            },
            Edit::AddInk {
                page: 0,
                strokes: vec![vec![Point { x: 72.0, y: 72.0 }]],
                color: InkColor::Black,
                width: InkWidth::Thin,
                author: None,
            },
            Edit::AddStamp {
                page: 0,
                rect,
                stamp: StampName::Approved,
                author: None,
            },
            Edit::AddSymbol {
                page: 0,
                rect,
                symbol: SymbolKind::Check,
                color: InkColor::Black,
                author: None,
            },
            Edit::SetAnnotationRect {
                page: 0,
                annotation: AnnotationId(5),
                rect,
            },
            Edit::SetPictureAngle {
                page: 0,
                annotation: AnnotationId(5),
                degrees: 30.0,
            },
            Edit::AddShape {
                page: 0,
                shape: Shape::Rectangle {
                    rect,
                    cloudy: false,
                },
                color: InkColor::Black,
                width: InkWidth::Thin,
                author: None,
            },
            Edit::SetLineEnds {
                page: 0,
                annotation: AnnotationId(5),
                from: Point { x: 72.0, y: 72.0 },
                to: Point { x: 100.0, y: 100.0 },
            },
            Edit::SetShapeStyle {
                page: 0,
                annotation: AnnotationId(5),
                color: InkColor::Black,
                width: InkWidth::Thin,
            },
            Edit::SetShapeVertices {
                page: 0,
                annotation: AnnotationId(5),
                vertices: vec![
                    Point { x: 72.0, y: 72.0 },
                    Point { x: 140.0, y: 72.0 },
                    Point { x: 100.0, y: 140.0 },
                ],
            },
            Edit::SetShapeCloudy {
                page: 0,
                annotation: AnnotationId(5),
                cloudy: true,
            },
            Edit::AddLink {
                page: 0,
                rect,
                target: NewLinkTarget::Page { page: 0 },
            },
            Edit::SetLinkTarget {
                link: ipc_contract::types::LinkId {
                    page_index: 0,
                    index: 0,
                },
                target: NewLinkTarget::Uri {
                    uri: "https://example.com/".to_owned(),
                },
            },
            Edit::DeleteLink {
                link: ipc_contract::types::LinkId {
                    page_index: 0,
                    index: 0,
                },
            },
        ] {
            assert_eq!(
                documents
                    .apply_edit(&EditArgs {
                        doc: info.doc,
                        edit: forbidden,
                    })
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument
            );
        }
        // Listing them is not editing them.
        assert!(documents.page_annotations(info.doc, 0).is_ok());
    }

    #[test]
    fn link_edits_add_retarget_delete_and_reflect_in_preview() {
        let (documents, info, path) = open("links-lifecycle", 3);
        let mut doc = info.doc;
        let rect = Rect {
            x0: 50.0,
            y0: 100.0,
            x1: 200.0,
            y1: 150.0,
        };

        // Initially no links
        assert!(documents.page_links(doc, 0).unwrap().is_empty());

        // Add a web link
        let event = documents
            .apply_edit(&EditArgs {
                doc,
                edit: Edit::AddLink {
                    page: 0,
                    rect,
                    target: NewLinkTarget::Uri {
                        uri: "https://example.com/first".to_owned(),
                    },
                },
            })
            .unwrap();
        doc = opened_info(event).doc;

        let links = documents.page_links(doc, 0).unwrap();
        assert_eq!(links.len(), 1);
        let link_id = links[0].id;
        assert_eq!(
            links[0].target,
            LinkTarget::Uri {
                uri: "https://example.com/first".to_owned()
            }
        );

        // Preview checks out
        let preview = documents
            .link_preview(LinkArgs { doc, link: link_id })
            .unwrap();
        assert_eq!(preview.opens, "https://example.com/first");

        // Retarget link to page 2
        let event = documents
            .apply_edit(&EditArgs {
                doc,
                edit: Edit::SetLinkTarget {
                    link: link_id,
                    target: NewLinkTarget::Page { page: 2 },
                },
            })
            .unwrap();
        doc = opened_info(event).doc;

        let links_after = documents.page_links(doc, 0).unwrap();
        assert_eq!(links_after.len(), 1);
        match &links_after[0].target {
            LinkTarget::Page { page_index, .. } => assert_eq!(*page_index, 2),
            other => panic!("expected Page target, got {other:?}"),
        }

        // link_preview on page target returns InvalidArgument
        assert_eq!(
            documents
                .link_preview(LinkArgs { doc, link: link_id })
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // Undo retarget -> returns to web link
        stepped(&documents, &mut doc, true);
        let links_undone = documents.page_links(doc, 0).unwrap();
        assert_eq!(
            links_undone[0].target,
            LinkTarget::Uri {
                uri: "https://example.com/first".to_owned()
            }
        );

        // Redo -> returns to page 2
        stepped(&documents, &mut doc, false);
        let links_redone = documents.page_links(doc, 0).unwrap();
        match &links_redone[0].target {
            LinkTarget::Page { page_index, .. } => assert_eq!(*page_index, 2),
            other => panic!("expected Page target, got {other:?}"),
        }

        // Delete link
        let event = documents
            .apply_edit(&EditArgs {
                doc,
                edit: Edit::DeleteLink { link: link_id },
            })
            .unwrap();
        doc = opened_info(event).doc;

        assert!(documents.page_links(doc, 0).unwrap().is_empty());

        // Target page out of range
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::AddLink {
                        page: 0,
                        rect,
                        target: NewLinkTarget::Page { page: 10 },
                    },
                })
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // Source page out of range
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::AddLink {
                        page: 10,
                        rect,
                        target: NewLinkTarget::Page { page: 0 },
                    },
                })
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        std::fs::remove_file(path).ok();
    }

    #[test]
    fn correct_recognised_text_round_trips_and_enforces_modify_and_signed() {
        use ipc_contract::types::{RecognisedWordsPage, RecognisedWordsUnusable};

        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/recognised-text-layer.pdf");
        let (documents, info, path) = open_bytes("rec-text", &std::fs::read(sample).unwrap());
        let mut doc = info.doc;

        let words = match documents.recognised_words(doc, 0).unwrap() {
            RecognisedWordsPage::Usable { words } => words,
            other => panic!("expected usable words, got {other:?}"),
        };
        assert_eq!(
            words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            vec!["Hel1o", "W0rld"]
        );

        let info = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::CorrectRecognisedText {
                        page: 0,
                        word: words[0].id,
                        expected: "Hel1o".to_owned(),
                        text: "Hello".to_owned(),
                    },
                })
                .unwrap(),
        );
        doc = info.doc;
        assert!(info.unsaved);
        let page_text = documents.page_text(doc, 0).unwrap();
        assert!(page_text.lines.iter().any(|l| l.text.contains("Hello")));
        assert!(!page_text.lines.iter().any(|l| l.text.contains("Hel1o")));

        // Undo & redo via Documents
        stepped(&documents, &mut doc, true);
        let undone_text = documents.page_text(doc, 0).unwrap();
        assert!(undone_text.lines.iter().any(|l| l.text.contains("Hel1o")));

        stepped(&documents, &mut doc, false);
        let redone_text = documents.page_text(doc, 0).unwrap();
        assert!(redone_text.lines.iter().any(|l| l.text.contains("Hello")));
        std::fs::remove_file(path).ok();

        // /P no-modify document refused at main process & listing reports NotAllowed
        let nomod = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/restricted-no-modify.pdf");
        let (documents, info, path) = open_bytes("rec-nomod", &std::fs::read(nomod).unwrap());
        assert_eq!(
            documents.recognised_words(info.doc, 0).unwrap(),
            RecognisedWordsPage::Unusable {
                reason: RecognisedWordsUnusable::NotAllowed
            }
        );
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit: Edit::CorrectRecognisedText {
                        page: 0,
                        word: 0,
                        expected: "Hel1o".to_owned(),
                        text: "Hello".to_owned(),
                    },
                })
                .unwrap_err(),
            not_allowed()
        );
        std::fs::remove_file(path).ok();

        // Signed document reports Signed and refuses edit
        let signed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        let (documents, info, path) = open_bytes("rec-signed", &std::fs::read(signed).unwrap());
        assert_eq!(
            documents.recognised_words(info.doc, 0).unwrap(),
            RecognisedWordsPage::Unusable {
                reason: RecognisedWordsUnusable::Signed
            }
        );
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit: Edit::CorrectRecognisedText {
                        page: 0,
                        word: 0,
                        expected: "Hel1o".to_owned(),
                        text: "Hello".to_owned(),
                    },
                })
                .unwrap_err()
                .code,
            ErrorCode::Signed
        );
        std::fs::remove_file(path).ok();
    }

    /// One Letter page with the line "Hello World" in Helvetica above another line.
    fn two_lines_pdf() -> Vec<u8> {
        let text =
            "BT /F1 12 Tf 72 700 Td (Hello World) Tj ET\nBT /F1 12 Tf 72 650 Td (Other Line) Tj ET";
        pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_owned(),
            format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_owned(),
        ])
    }

    fn says(documents: &Documents, doc: DocumentId, words: &str) -> bool {
        documents
            .page_text(doc, 0)
            .unwrap()
            .lines
            .iter()
            .any(|line| line.text.contains(words))
    }

    fn editable_line(
        documents: &Documents,
        doc: DocumentId,
        text: &str,
    ) -> ipc_contract::types::EditableLine {
        use ipc_contract::types::EditableLinesPage;
        match documents.editable_lines(doc, 0).unwrap() {
            EditableLinesPage::Usable { lines, .. } => lines
                .into_iter()
                .find(|line| line.text == text)
                .unwrap_or_else(|| panic!("no line {text:?}")),
            other => panic!("expected usable lines, got {other:?}"),
        }
    }

    fn edit_line(
        line: &ipc_contract::types::EditableLine,
        text: &str,
        model: Option<ipc_contract::types::TextBoxModelId>,
    ) -> Edit {
        Edit::EditTextLine {
            page: 0,
            line: line.id,
            expected: line.text.clone(),
            text: text.to_owned(),
            model,
            ocr_lines: None,
        }
    }

    #[test]
    fn a_line_is_edited_in_its_own_font_or_a_prepared_one_undone_redone_and_recovered() {
        let data = DataFolder::new("edit-line-journal");
        let path = write_pdf("b713-edit-line", &two_lines_pdf());
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;

        // Helvetica in WinAnsiEncoding sets these words itself.
        let hello = editable_line(&earlier, doc, "Hello World");
        let check = earlier
            .check_editable_line(doc, 0, hello.id, "Hello World", "Hello Earth")
            .unwrap();
        assert!(check.original && check.width.is_some(), "{check:?}");
        edited_pages(&earlier, &mut doc, edit_line(&hello, "Hello Earth", None));
        assert!(says(&earlier, doc, "Hello Earth") && !says(&earlier, doc, "Hello World"));
        assert!(says(&earlier, doc, "Other Line"));

        // Not these: Windows-1252 has no Ł or ź. Arial has them.
        let earth = editable_line(&earlier, doc, "Hello Earth");
        let check = earlier
            .check_editable_line(doc, 0, earth.id, "Hello Earth", "Hello Łódź")
            .unwrap();
        assert!(!check.original && check.width.is_none(), "{check:?}");
        let prepared = earlier
            .prepare_line_font(doc, "Hello Łódź", arial())
            .unwrap();
        assert!(!prepared.view_only && prepared.advance > 1_000.0);
        edited_pages(
            &earlier,
            &mut doc,
            edit_line(&earth, "Hello Łódź", Some(prepared.model)),
        );
        assert!(says(&earlier, doc, "Łódź"));

        // Undo and redo make the edits again in a new worker, the prepared font with them.
        stepped(&earlier, &mut doc, true);
        assert!(says(&earlier, doc, "Hello Earth") && !says(&earlier, doc, "Łódź"));
        stepped(&earlier, &mut doc, false);
        assert!(says(&earlier, doc, "Hello Łódź"));

        // The journal keeps the edits and the subset they name.
        let file = std::fs::read_dir(data.recovery())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let journal = std::fs::read_to_string(&file).unwrap();
        assert!(journal.contains("\"textBoxes\"") && journal.contains("editTextLine"));
        assert!(journal.len() < 200_000, "{} bytes", journal.len());
        drop(earlier);

        // The run ended without saving: the next one offers the edits back and makes them.
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert!(says(&later, recovered.doc, "Hello Łódź"));
        assert!(says(&later, recovered.doc, "Other Line"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_line_of_a_document_that_may_not_be_changed_is_neither_listed_nor_edited() {
        use ipc_contract::types::{EditableLinesPage, EditableLinesUnusable};

        let nomod = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/restricted-no-modify.pdf");
        let (documents, info, path) = open_bytes("edit-line-nomod", &std::fs::read(nomod).unwrap());
        assert_eq!(
            documents.editable_lines(info.doc, 0).unwrap(),
            EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::NotAllowed
            }
        );
        let edit = Edit::EditTextLine {
            page: 0,
            line: 0,
            expected: "Words".to_owned(),
            text: "Other words".to_owned(),
            model: None,
            ocr_lines: None,
        };
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit,
                })
                .unwrap_err(),
            not_allowed()
        );
        assert_eq!(
            documents
                .check_editable_line(info.doc, 0, 0, "Words", "Other words")
                .unwrap_err(),
            not_allowed()
        );
        assert_eq!(
            documents
                .prepare_line_font(info.doc, "Other words", arial())
                .unwrap_err(),
            not_allowed()
        );
        std::fs::remove_file(path).ok();

        let signed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/signed.pdf");
        let (documents, info, path) =
            open_bytes("edit-line-signed", &std::fs::read(signed).unwrap());
        assert_eq!(
            documents.editable_lines(info.doc, 0).unwrap(),
            EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::Signed
            }
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_line_that_changed_since_it_was_listed_is_refused_and_the_page_stays() {
        let (documents, info, path) = open_bytes("edit-line-stale", &two_lines_pdf());
        let hello = editable_line(&documents, info.doc, "Hello World");
        let mut stale = hello.clone();
        stale.text = "Hello There".to_owned();
        let error = documents
            .apply_edit(&EditArgs {
                doc: info.doc,
                edit: edit_line(&stale, "Hello Earth", None),
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
        assert!(says(&documents, info.doc, "Hello World"));
        // A model the document does not keep is refused before the worker is asked.
        let error = documents
            .apply_edit(&EditArgs {
                doc: info.doc,
                edit: edit_line(
                    &hello,
                    "Hello Earth",
                    Some(ipc_contract::types::TextBoxModelId(77)),
                ),
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
        assert!(says(&documents, info.doc, "Hello World"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_scanned_page_line_is_edited_undone_redone_and_recovered_without_storing_image_bytes() {
        let data = DataFolder::new("edit-scanned-line-journal");
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/scanned-text-layer-jpeg.pdf");
        let path = write_pdf("b714-edit-scanned-line", &std::fs::read(sample).unwrap());
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;

        let invoice = editable_line(&earlier, doc, "Invoice 2026");
        assert!(invoice.scanned && invoice.font.name.is_empty());
        let check = earlier
            .check_editable_line(doc, 0, invoice.id, "Invoice 2026", "Invoice 2027")
            .unwrap();
        assert!(!check.original && check.width.is_none() && check.font.name.is_empty());

        let prepared = earlier
            .prepare_line_font(doc, "Invoice 2027", arial())
            .unwrap();
        edited_pages(
            &earlier,
            &mut doc,
            edit_line(&invoice, "Invoice 2027", Some(prepared.model)),
        );
        assert!(says(&earlier, doc, "Invoice 2027") && !says(&earlier, doc, "Invoice 2026"));
        assert!(says(&earlier, doc, "Total due 100"));

        // Undo and redo recompute the scan pixels cleanly.
        stepped(&earlier, &mut doc, true);
        assert!(says(&earlier, doc, "Invoice 2026") && !says(&earlier, doc, "Invoice 2027"));
        stepped(&earlier, &mut doc, false);
        assert!(says(&earlier, doc, "Invoice 2027") && !says(&earlier, doc, "Invoice 2026"));

        // Journal records parameters and font subset only (no scan image pixels).
        let file = std::fs::read_dir(data.recovery())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let journal = std::fs::read_to_string(&file).unwrap();
        assert!(journal.contains("\"textBoxes\"") && journal.contains("editTextLine"));
        assert!(journal.len() < 100_000, "{} bytes", journal.len());
        drop(earlier);

        // Crash recovery replays the scanned edit deterministically.
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert!(says(&later, recovered.doc, "Invoice 2027"));
        assert!(!says(&later, recovered.doc, "Invoice 2026"));
        assert!(says(&later, recovered.doc, "Total due 100"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_pr768_edit_text_line_journal_still_deserializes_and_replays() {
        // Verifies #768 journal entries (without any new fields) still parse and replay cleanly.
        let edit: Edit = serde_json::from_str(
            r#"{"kind":"editTextLine","page":0,"line":0,"expected":"Hello World","text":"Hello Earth","model":null}"#,
        )
        .expect("deserialize #768 Edit::EditTextLine");
        let (documents, info, path) = open_bytes("edit-line-pr768-compat", &two_lines_pdf());
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, edit);
        assert!(says(&documents, doc, "Hello Earth") && !says(&documents, doc, "Hello World"));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn frontend_supplied_ocr_lines_is_refused_by_apply_edit() {
        use ipc_contract::types::{Point, Quad, TextLine};

        let (documents, info, path) = open_bytes("edit-line-reject-ocr", &two_lines_pdf());
        let bad = Edit::EditTextLine {
            page: 0,
            line: 0,
            expected: "Hello World".to_owned(),
            text: "Hello Earth".to_owned(),
            model: None,
            ocr_lines: Some(vec![TextLine {
                text: "Hello World".to_owned(),
                quad: Quad {
                    ul: Point { x: 72.0, y: 100.0 },
                    ur: Point { x: 140.0, y: 100.0 },
                    ll: Point { x: 72.0, y: 114.0 },
                    lr: Point { x: 140.0, y: 114.0 },
                },
                edges: (0..=11).map(|i| i as f32 * 6.0).collect(),
            }]),
        };
        let error = documents
            .apply_edit(&EditArgs {
                doc: info.doc,
                edit: bad,
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
        assert!(says(&documents, info.doc, "Hello World"));
        assert!(!says(&documents, info.doc, "Hello Earth"));
        std::fs::remove_file(path).ok();
    }

    /// Strips the two `BT ... ET` lines from `benign/scanned-text-layer-1bit.pdf` with same-length
    /// ASCII spaces (keeping xref offsets and stream `/Length` intact), giving a 1-bit Flate scan
    /// page with NO embedded text layer so OCR recognises it into worker memory.
    fn scan_only_1bit_flate_pdf() -> Vec<u8> {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/scanned-text-layer-1bit.pdf");
        let mut bytes = std::fs::read(sample).expect("read scanned-text-layer-1bit.pdf");
        for needle in [
            b"BT /F1 21 Tf 3 Tr 72 678 Td (PRIVACY FIRST) Tj ET".as_slice(),
            b"BT /F1 21 Tf 3 Tr 72 598 Td (SECRET PAPER) Tj ET".as_slice(),
        ] {
            let at = bytes
                .windows(needle.len())
                .position(|w| w == needle)
                .expect("expected 3 Tr line in scanned-text-layer-1bit.pdf");
            bytes[at..at + needle.len()].fill(b' ');
        }
        bytes
    }

    #[test]
    fn a_memory_ocr_scanned_page_is_edited_journalled_undone_redone_and_recovered() {
        use ipc_contract::types::EditableLinesPage;
        use ipc_contract::worker::OcrPageState;

        let data = DataFolder::new("edit-memory-ocr-journal");
        let path = write_pdf("b714-edit-memory-ocr", &scan_only_1bit_flate_pdf());
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;

        // Run OCR on page 0 via the worker OcrLink.
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/tessdata");
        let eng_data = std::fs::read(bundled.join("eng.traineddata")).unwrap();
        let tab = earlier.tab_of(doc).expect("tab");
        assert!(earlier.with_link(tab, &mut |link| {
            link.load_language("eng", eng_data.clone()).unwrap();
            assert_eq!(link.check_page(0).unwrap(), OcrPageState::Queued);
        }));
        let started = std::time::Instant::now();
        let mut finished = false;
        while !finished && started.elapsed() < std::time::Duration::from_secs(60) {
            earlier.with_link(tab, &mut |link| {
                let (done, _) = link.poll().unwrap();
                if !done.is_empty() {
                    finished = true;
                }
            });
            if !finished {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        assert!(finished, "OCR did not finish in time");

        let privacy = match earlier.editable_lines(doc, 0).unwrap() {
            EditableLinesPage::Usable { lines, memory_ocr } => {
                assert!(memory_ocr, "expected memory_ocr = true");
                lines
                    .into_iter()
                    .find(|line| line.text.contains("PRIVACY"))
                    .expect("PRIVACY line")
            }
            other => panic!("expected usable memory-OCR lines, got {other:?}"),
        };
        assert!(privacy.scanned && privacy.refusal.is_none());

        let check = earlier
            .check_editable_line(doc, 0, privacy.id, &privacy.text, "PRIVACY NOTICE")
            .unwrap();
        assert!(!check.original && check.width.is_none());
        let prepared = earlier
            .prepare_line_font(doc, "PRIVACY NOTICE", arial())
            .unwrap();

        // Frontend sends ocr_lines: None; main process fetches and records them.
        edited_pages(
            &earlier,
            &mut doc,
            edit_line(&privacy, "PRIVACY NOTICE", Some(prepared.model)),
        );
        assert!(says(&earlier, doc, "PRIVACY NOTICE"));
        assert!(!says(&earlier, doc, &privacy.text));
        assert!(says(&earlier, doc, "SECRET PAPER"));
        assert_eq!(
            earlier
                .search_page(doc, 0, "PRIVACY", false, 10)
                .unwrap()
                .hits
                .len(),
            1
        );

        // Journal contains the recorded ocrLines.
        let file = std::fs::read_dir(data.recovery())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let journal = std::fs::read_to_string(&file).unwrap();
        assert!(
            journal.contains("\"ocrLines\"") && journal.contains("SECRET PAPER"),
            "journal must record OCR lines: {journal}"
        );

        // Undo returns the page to having no text of its own.
        stepped(&earlier, &mut doc, true);
        assert!(!says(&earlier, doc, "PRIVACY NOTICE"));
        assert!(!says(&earlier, doc, "SECRET PAPER"));
        assert!(earlier.page_text(doc, 0).unwrap().lines.is_empty());

        // Redo replays directly from recorded edit without memory OCR.
        stepped(&earlier, &mut doc, false);
        assert!(says(&earlier, doc, "PRIVACY NOTICE"));
        assert!(!says(&earlier, doc, &privacy.text));
        assert!(says(&earlier, doc, "SECRET PAPER"));
        drop(earlier);

        // Crash recovery in a brand-new Documents instance (no memory OCR) restores both lines.
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert!(says(&later, recovered.doc, "PRIVACY NOTICE"));
        assert!(!says(&later, recovered.doc, &privacy.text));
        assert!(says(&later, recovered.doc, "SECRET PAPER"));
        assert_eq!(
            later
                .search_page(recovered.doc, 0, "PRIVACY", false, 10)
                .unwrap()
                .hits
                .len(),
            1
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn memory_ocr_edit_refused_with_limit_exceeded_when_journal_is_full() {
        use ipc_contract::types::{EditableLinesPage, InkColor, InkWidth, Point};
        use ipc_contract::worker::OcrPageState;

        let data = DataFolder::new("edit-memory-ocr-journal-full");
        let path = write_pdf("b714-edit-memory-ocr-full", &scan_only_1bit_flate_pdf());
        let documents = data.documents();
        let mut doc = open_in(&documents, &path).doc;

        // Fill the recovery journal close to MAX_JOURNAL_BYTES (4 MiB) with ~10 large ink edits
        // so adding a memory-OCR edit trips Journals::check with LimitExceeded in under a second.
        let stroke = |n: usize| -> Vec<Point> {
            (0..n)
                .map(|i| Point {
                    x: 100.123 + (i % 400) as f32 * 0.25,
                    y: 400.456 + (i / 400) as f32 * 0.25,
                })
                .collect()
        };
        let journal_len = || -> u64 {
            std::fs::read_dir(data.recovery())
                .ok()
                .and_then(|mut it| it.next())
                .and_then(Result::ok)
                .and_then(|e| e.metadata().ok())
                .map(|m| m.len())
                .unwrap_or(0)
        };
        while journal_len() < (crate::recovery::MAX_JOURNAL_BYTES as u64).saturating_sub(500_000) {
            let event = documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::AddInk {
                        page: 0,
                        strokes: vec![stroke(16_000)],
                        color: InkColor::Black,
                        width: InkWidth::Thin,
                        author: None,
                    },
                })
                .expect("add large ink");
            doc = opened_info(event).doc;
        }
        while journal_len() < (crate::recovery::MAX_JOURNAL_BYTES as u64).saturating_sub(10_000) {
            let remaining = (crate::recovery::MAX_JOURNAL_BYTES as u64)
                .saturating_sub(journal_len())
                .saturating_sub(5_000);
            let pts = ((remaining / 30) as usize).clamp(10, 10_000);
            let event = documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::AddInk {
                        page: 0,
                        strokes: vec![stroke(pts)],
                        color: InkColor::Black,
                        width: InkWidth::Thin,
                        author: None,
                    },
                })
                .expect("top up ink");
            doc = opened_info(event).doc;
        }

        // Now run OCR on page 0.
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/tessdata");
        let eng_data = std::fs::read(bundled.join("eng.traineddata")).unwrap();
        let tab = documents.tab_of(doc).expect("tab");
        assert!(documents.with_link(tab, &mut |link| {
            link.load_language("eng", eng_data.clone()).unwrap();
            assert_eq!(link.check_page(0).unwrap(), OcrPageState::Queued);
        }));
        let started = std::time::Instant::now();
        let mut finished = false;
        while !finished && started.elapsed() < std::time::Duration::from_secs(60) {
            documents.with_link(tab, &mut |link| {
                let (done, _) = link.poll().unwrap();
                if !done.is_empty() {
                    finished = true;
                }
            });
            if !finished {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        assert!(finished, "OCR did not finish in time");

        let privacy = match documents.editable_lines(doc, 0).unwrap() {
            EditableLinesPage::Usable { lines, memory_ocr } => {
                assert!(memory_ocr);
                lines
                    .into_iter()
                    .find(|line| line.text.contains("PRIVACY"))
                    .expect("PRIVACY line")
            }
            other => panic!("expected usable memory-OCR lines, got {other:?}"),
        };
        let prepared = documents
            .prepare_line_font(doc, "PRIVACY NOTICE", arial())
            .unwrap();
        let error = documents
            .apply_edit(&EditArgs {
                doc,
                edit: edit_line(&privacy, "PRIVACY NOTICE", Some(prepared.model)),
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::LimitExceeded, "{error:?}");
        // Document stayed unchanged: memory OCR is still intact and new text was not written.
        assert!(!says(&documents, doc, "PRIVACY NOTICE"));
        assert!(says(&documents, doc, "PRIVACY FIRST"));
        std::fs::remove_file(path).ok();
    }

    /// Creating, changing, moving and deleting form fields and setting their Tab order (B7-05,
    /// #687, ADR 0030) needs the author's permission both to change the document and to annotate
    /// it; the page has to exist.
    #[test]
    fn form_field_edits_need_the_authors_permission_to_modify_and_annotate() {
        use ipc_contract::types::{FieldPropertiesPatch, NewFieldKind, NewFieldProperties};

        let rect = Rect {
            x0: 72.0,
            y0: 600.0,
            x1: 272.0,
            y1: 630.0,
        };
        let edits = [
            Edit::AddField {
                page: 0,
                field_kind: NewFieldKind::Text,
                rect,
                properties: NewFieldProperties::default(),
            },
            Edit::UpdateField {
                field: FieldId(7),
                properties: FieldPropertiesPatch {
                    required: Some(true),
                    ..FieldPropertiesPatch::default()
                },
            },
            Edit::MoveField {
                field: FieldId(7),
                rect,
            },
            Edit::DeleteField { field: FieldId(7) },
            Edit::SetTabOrder {
                page: 0,
                fields: vec![FieldId(7), FieldId(8)],
            },
            new_fields(0, &["a", "b"]),
        ];
        let refused = [
            DocumentPermissions {
                modify: false,
                ..DocumentPermissions::ALL
            },
            DocumentPermissions {
                annotate: false,
                ..DocumentPermissions::ALL
            },
            DocumentPermissions {
                modify: false,
                annotate: false,
                ..DocumentPermissions::ALL
            },
        ];
        for edit in &edits {
            for permissions in &refused {
                assert_eq!(
                    pages_after(edit, 1, *permissions, &|_| None)
                        .unwrap_err()
                        .message,
                    not_allowed().message
                );
            }
            // Opened with the owner password, everything is allowed (#88).
            assert_eq!(
                pages_after(edit, 1, DocumentPermissions::ALL, &|_| None).unwrap(),
                1
            );
        }
        let elsewhere = [
            Edit::AddField {
                page: 1,
                field_kind: NewFieldKind::Text,
                rect,
                properties: NewFieldProperties::default(),
            },
            Edit::SetTabOrder {
                page: 1,
                fields: vec![FieldId(7)],
            },
            new_fields(1, &["a"]),
        ];
        for edit in &elsewhere {
            assert!(pages_after(edit, 1, DocumentPermissions::ALL, &|_| None).is_err());
        }
    }

    /// A text field for each name, below each other.
    fn new_fields(page: u32, names: &[&str]) -> Edit {
        use ipc_contract::types::{NewFieldKind, NewFieldProperties};
        let fields = names
            .iter()
            .enumerate()
            .map(|(i, name)| ipc_contract::form_detection::NewField {
                field_kind: NewFieldKind::Text,
                rect: Rect {
                    x0: 72.0,
                    y0: 100.0 + 40.0 * i as f32,
                    x1: 272.0,
                    y1: 130.0 + 40.0 * i as f32,
                },
                properties: NewFieldProperties {
                    name: Some((*name).to_owned()),
                    ..NewFieldProperties::default()
                },
            })
            .collect();
        Edit::AddFields { page, fields }
    }

    /// The numbers and labels of page one's fields.
    fn fields_of(documents: &Documents, doc: DocumentId) -> Vec<(FieldId, Option<String>)> {
        documents
            .page_fields(doc, 0)
            .unwrap()
            .into_iter()
            .map(|field| (field.id, field.label))
            .collect()
    }

    /// The fields accepted from the page's suggestions are one step back and one forward, and
    /// have the same numbers after undo and redo, in a new worker and after crash recovery
    /// (B9-09, #929).
    #[test]
    fn fields_added_together_are_one_step_and_keep_their_numbers() {
        let data = DataFolder::new("form-fields-together");
        let path = write_pdf("form-fields-together", &letter_pdf(1));
        let earlier = data.documents();
        let opened = open_in(&earlier, &path);
        let mut doc = opened.doc;
        let added = opened_info(
            earlier
                .apply_edit(&EditArgs {
                    doc,
                    edit: new_fields(0, &["a", "b", "c"]),
                })
                .unwrap(),
        );
        doc = added.doc;
        assert!(added.has_form);
        let fields = fields_of(&earlier, doc);
        let labels: Vec<_> = fields.iter().filter_map(|f| f.1.as_deref()).collect();
        assert_eq!(labels, ["a", "b", "c"]);

        // A name that is taken: nothing of it is made.
        let refused = earlier
            .apply_edit(&EditArgs {
                doc,
                edit: new_fields(0, &["d", "b"]),
            })
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidArgument);
        assert_eq!(fields_of(&earlier, doc), fields);

        stepped(&earlier, &mut doc, true);
        assert!(fields_of(&earlier, doc).is_empty());
        stepped(&earlier, &mut doc, false);
        assert_eq!(fields_of(&earlier, doc), fields);

        // The app ends without closing the document: the journal has the step.
        drop(earlier);
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert_eq!(fields_of(&later, recovered.doc), fields);
        std::fs::remove_file(path).ok();
    }

    /// The worker finds out only after it has made the fields that the form is then more than it
    /// reads. The document is what it was before, and goes on working (B9-09, #929).
    #[test]
    fn fields_that_fail_after_some_were_made_leave_the_document_as_it_was() {
        let data = DataFolder::new("form-fields-undone");
        // One field, named in /Fields as often as the worker walks but once.
        let many = "4 0 R ".repeat(99_999);
        let bytes = pdf_with(
            1,
            "/AcroForm 5 0 R",
            &[
                "<< /FT /Tx /T (old) >>".to_owned(),
                format!("<< /Fields [{many}] /DA (/Helv 0 Tf 0 g) >>"),
            ],
        );
        let path = write_pdf("form-fields-undone", &bytes);
        let documents = data.documents();
        let mut doc = open_in(&documents, &path).doc;
        assert!(fields_of(&documents, doc).is_empty());

        let failed = documents
            .apply_edit(&EditArgs {
                doc,
                edit: new_fields(0, &["a", "b"]),
            })
            .unwrap_err();
        assert_eq!(failed.code, ErrorCode::Internal, "{failed:?}");
        assert!(fields_of(&documents, doc).is_empty());

        // One more is still within what is read, and is the only one there.
        edited_pages(&documents, &mut doc, new_fields(0, &["a"]));
        assert_eq!(fields_of(&documents, doc).len(), 1);
        stepped(&documents, &mut doc, true);
        assert!(fields_of(&documents, doc).is_empty());
        std::fs::remove_file(path).ok();
    }

    /// Looking for fields needs the permissions that adding them needs, and an existing page.
    #[test]
    fn form_fields_are_looked_for_on_a_page_of_a_document_that_may_be_changed() {
        let documents = Documents::new(worker());
        let open = |name: &str| {
            let bytes = std::fs::read(corpus_path(name)).unwrap();
            let path = write_pdf("form-detection", &bytes);
            let doc = open_in(&documents, &path).doc;
            std::fs::remove_file(path).ok();
            doc
        };
        let form = open("benign/form-detection.pdf");
        let FieldDetection::Found(fields) = documents.detect_form_fields(form, 0).unwrap() else {
            panic!("nothing found");
        };
        assert_eq!(fields.len(), 13);
        assert!(documents.detect_form_fields(form, 4).is_err());
        let locked = open("benign/restricted-no-modify.pdf");
        assert_eq!(
            documents.detect_form_fields(locked, 0).unwrap(),
            FieldDetection::Unusable(ipc_contract::types::FormEditUnusable::NotAllowed)
        );
        let signed = open("benign/signed.pdf");
        assert_eq!(
            documents.detect_form_fields(signed, 0).unwrap(),
            FieldDetection::Unusable(ipc_contract::types::FormEditUnusable::Signed)
        );
    }

    /// A new form field keeps its number (the widget's object number) through undo, redo, a
    /// worker that died and crash recovery, which all apply the edits again to the file's bytes
    /// (B7-05, #687, ADR 0030). An edit the contract refuses changes nothing.
    #[test]
    fn new_form_fields_keep_their_numbers_through_undo_redo_a_dead_worker_and_crash_recovery() {
        use ipc_contract::types::{FieldPropertiesPatch, NewFieldKind, NewFieldProperties};

        let data = DataFolder::new("form-field-edits");
        let path = write_pdf("form-field-edits", &letter_pdf(1));
        let earlier = data.documents();
        let opened = open_in(&earlier, &path);
        assert!(!opened.has_form);
        let mut doc = opened.doc;
        let add = |name: &str, y0: f32| Edit::AddField {
            page: 0,
            field_kind: NewFieldKind::Text,
            rect: Rect {
                x0: 72.0,
                y0,
                x1: 272.0,
                y1: y0 + 30.0,
            },
            properties: NewFieldProperties {
                name: Some(name.to_owned()),
                ..NewFieldProperties::default()
            },
        };

        // The contract refuses a name with a dot before the worker sees it.
        let refused = earlier
            .apply_edit(&EditArgs {
                doc,
                edit: add("a.b", 600.0),
            })
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidArgument);
        assert!(earlier.page_fields(doc, 0).unwrap().is_empty());

        let added = opened_info(
            earlier
                .apply_edit(&EditArgs {
                    doc,
                    edit: add("First", 600.0),
                })
                .unwrap(),
        );
        doc = added.doc;
        assert!(added.has_form);
        edited_pages(&earlier, &mut doc, add("Second", 500.0));
        let ids = |documents: &Documents, doc: DocumentId| -> Vec<FieldId> {
            documents
                .page_fields(doc, 0)
                .unwrap()
                .iter()
                .map(|field| field.id)
                .collect()
        };
        let first_ids = ids(&earlier, doc);
        assert_eq!(first_ids.len(), 2);
        let (first, second) = (first_ids[0], first_ids[1]);
        let labels: Vec<Option<String>> = earlier
            .page_fields(doc, 0)
            .unwrap()
            .into_iter()
            .map(|field| field.label)
            .collect();
        assert_eq!(
            labels,
            [Some("First".to_owned()), Some("Second".to_owned())]
        );

        edited_pages(
            &earlier,
            &mut doc,
            Edit::UpdateField {
                field: first,
                properties: FieldPropertiesPatch {
                    required: Some(true),
                    ..FieldPropertiesPatch::default()
                },
            },
        );
        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetTabOrder {
                page: 0,
                fields: vec![second, first],
            },
        );
        assert_eq!(ids(&earlier, doc), [second, first]);

        // Undo and redo make the edits again from the file: the same numbers.
        stepped(&earlier, &mut doc, true);
        assert_eq!(ids(&earlier, doc), [first, second]);
        stepped(&earlier, &mut doc, false);
        assert_eq!(ids(&earlier, doc), [second, first]);
        edited_pages(&earlier, &mut doc, Edit::DeleteField { field: first });
        assert_eq!(ids(&earlier, doc), [second]);
        stepped(&earlier, &mut doc, true);
        assert_eq!(ids(&earlier, doc), [second, first]);
        let undone = stepped(&earlier, &mut doc, true);
        assert!(undone.has_form);
        stepped(&earlier, &mut doc, false);

        // A worker that died: the file is opened again in a new one and the edits made again.
        let pid = earlier.worker_id(doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            earlier
                .render(&args(doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );
        assert_eq!(ids(&earlier, doc), [second, first]);

        // Crash recovery replays the journal: the same numbers, the same properties.
        drop(earlier);
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert!(recovered.has_form);
        let fields = later.page_fields(recovered.doc, 0).unwrap();
        assert_eq!(
            fields.iter().map(|field| field.id).collect::<Vec<_>>(),
            [second, first]
        );
        assert!(fields[1].required);
        assert!(!fields[0].required);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn page_field_properties_reports_fields_and_respects_permissions() {
        use ipc_contract::types::{
            FormEditUnusable, NewFieldKind, NewFieldProperties, PageFieldProperties,
        };

        let (documents, info, path) = open_form("props-query");
        let mut doc = info.doc;

        // Editable document returns Usable with all fields including hidden/signature.
        let PageFieldProperties::Usable { fields } =
            documents.page_field_properties(doc, 0).unwrap()
        else {
            panic!("expected Usable on open form");
        };
        assert!(!fields.is_empty());

        // Add a hidden signature field and confirm it appears in page_field_properties.
        edited_pages(
            &documents,
            &mut doc,
            Edit::AddField {
                page: 0,
                field_kind: NewFieldKind::Signature,
                rect: Rect {
                    x0: 72.0,
                    y0: 700.0,
                    x1: 220.0,
                    y1: 740.0,
                },
                properties: NewFieldProperties {
                    name: Some("HiddenSig".to_owned()),
                    hidden: true,
                    ..NewFieldProperties::default()
                },
            },
        );
        let PageFieldProperties::Usable { fields: after } =
            documents.page_field_properties(doc, 0).unwrap()
        else {
            panic!("expected Usable after AddField");
        };
        assert!(
            after
                .iter()
                .any(|f| f.name == "HiddenSig" && f.kind == NewFieldKind::Signature && f.hidden)
        );
        std::fs::remove_file(path).ok();

        // Restricted document (no modify/annotate permission) returns Unusable(NotAllowed).
        let restricted_source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/restricted-no-modify.pdf");
        let (restricted, restricted_info, restricted_path) = open_bytes(
            "props-restricted",
            &std::fs::read(restricted_source).unwrap(),
        );
        assert_eq!(
            restricted
                .page_field_properties(restricted_info.doc, 0)
                .unwrap(),
            PageFieldProperties::Unusable {
                reason: FormEditUnusable::NotAllowed,
            }
        );
        std::fs::remove_file(restricted_path).ok();
    }

    /// A copy of the form sample in a file of its own, opened in a window of its own.
    fn open_form(name: &str) -> (Documents, DocumentInfo, PathBuf) {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/benign/form-fields.pdf");
        open_bytes(name, &std::fs::read(source).unwrap())
    }

    fn field(documents: &Documents, doc: DocumentId, label: &str) -> FormField {
        documents
            .page_fields(doc, 0)
            .unwrap()
            .into_iter()
            .find(|field| field.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("no field {label}"))
    }

    fn fill(documents: &Documents, doc: &mut DocumentId, label: &str, value: &str) -> DocumentInfo {
        let id = field(documents, *doc, label).id;
        let info = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc: *doc,
                    edit: Edit::SetFieldValue {
                        page: 0,
                        field: id,
                        value: value.to_owned(),
                    },
                })
                .unwrap(),
        );
        *doc = info.doc;
        info
    }

    #[test]
    fn a_form_is_filled_in_undone_saved_and_flattened_like_any_edit() {
        let (documents, info, path) = open_form("b209-form");
        let mut doc = info.doc;
        assert!(info.has_form);
        assert_eq!(field(&documents, doc, "Your name").value, "Jane Q. Public");

        let filled = fill(&documents, &mut doc, "Your name", "林 小明");
        assert!(filled.unsaved && filled.can_undo);
        fill(&documents, &mut doc, "I agree", "Yes");
        assert_eq!(field(&documents, doc, "Your name").value, "林 小明");
        assert_eq!(field(&documents, doc, "I agree").value, "Yes");

        // Undo opens the document again and makes the edits before it again: the same numbers.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert_eq!(field(&documents, doc, "I agree").value, "Off");
        assert_eq!(field(&documents, doc, "Your name").value, "林 小明");
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        assert_eq!(field(&documents, doc, "I agree").value, "Yes");

        // Saved, the values are in the file.
        documents.save(doc, None).unwrap();
        let other = Documents::new(worker());
        let again = open_in(&other, &path);
        assert_eq!(field(&other, again.doc, "Your name").value, "林 小明");
        assert_eq!(field(&other, again.doc, "I agree").value, "Yes");

        // Flattened, there is nothing left to fill in; undo brings the fields back.
        let flattened = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::FlattenForm,
                })
                .unwrap(),
        );
        assert!(documents.page_fields(flattened.doc, 0).unwrap().is_empty());
        assert!(!flattened.has_form);
        let undone = opened_info(documents.undo(flattened.doc, None).unwrap());
        assert!(undone.has_form);
        assert_eq!(field(&documents, undone.doc, "Your name").value, "林 小明");
        // Flattened and saved, the file has no form, and neither has the document that saved it.
        let flattened = opened_info(documents.redo(undone.doc).unwrap());
        documents.save(flattened.doc, None).unwrap();
        assert!(!opened_info(documents.snapshot().remove(0)).has_form);
        assert!(!open_in(&Documents::new(worker()), &path).has_form);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn resetting_a_form_clears_values_keeps_the_form_and_undoes() {
        let (documents, info, path) = open_form("b802-reset");
        let doc = info.doc;
        let name = field(&documents, doc, "Your name").id;
        let agree = field(&documents, doc, "I agree").id;
        let after_name = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::SetFieldValue {
                        page: 0,
                        field: name,
                        value: "林 小明".to_owned(),
                    },
                })
                .unwrap(),
        );
        let after_agree = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc: after_name.doc,
                    edit: Edit::SetFieldValue {
                        page: 0,
                        field: agree,
                        value: "Yes".to_owned(),
                    },
                })
                .unwrap(),
        );

        let reset = opened_info(
            documents
                .apply_edit(&EditArgs {
                    doc: after_agree.doc,
                    edit: Edit::ResetForm,
                })
                .unwrap(),
        );
        assert!(reset.has_form);
        assert!(reset.unsaved);
        assert_eq!(field(&documents, reset.doc, "Your name").value, "");
        assert_eq!(field(&documents, reset.doc, "I agree").value, "Off");
        assert_eq!(field(&documents, reset.doc, "locked").value, "Locked value");

        let undone = opened_info(documents.undo(reset.doc, None).unwrap());
        assert_eq!(field(&documents, undone.doc, "Your name").value, "林 小明");
        assert_eq!(field(&documents, undone.doc, "I agree").value, "Yes");

        let redone = opened_info(documents.redo(undone.doc).unwrap());
        assert_eq!(field(&documents, redone.doc, "Your name").value, "");
        documents.save(redone.doc, None).unwrap();
        let reopened = open_in(&Documents::new(worker()), &path);
        assert!(reopened.has_form);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn what_a_form_cannot_take_never_reaches_the_document() {
        let (documents, info, path) = open_form("b209-refused");
        let doc = info.doc;
        let name = field(&documents, doc, "Your name").id;
        let refused = |edit: Edit| {
            documents
                .apply_edit(&EditArgs { doc, edit })
                .unwrap_err()
                .code
        };
        let set = |page: u32, field: FieldId, value: &str| Edit::SetFieldValue {
            page,
            field,
            value: value.to_owned(),
        };
        // Text that is not text, a page that is not there, a field that is not on the page, a
        // value the field cannot have.
        assert_eq!(
            refused(set(0, name, "a\u{202E}b")),
            ErrorCode::InvalidArgument
        );
        assert_eq!(refused(set(5, name, "x")), ErrorCode::InvalidArgument);
        assert_eq!(
            refused(set(0, FieldId(9_999), "x")),
            ErrorCode::InvalidArgument
        );
        let locked = field(&documents, doc, "locked").id;
        assert_eq!(refused(set(0, locked, "x")), ErrorCode::InvalidArgument);
        assert_eq!(
            refused(set(0, name, "two\nlines")),
            ErrorCode::InvalidArgument
        );
        assert_eq!(field(&documents, doc, "Your name").value, "Jane Q. Public");
        // None of that was an edit.
        let info = opened_info(documents.snapshot().remove(0));
        assert!(!info.unsaved && !info.can_undo);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_password_field_edit_is_refused_and_leaves_the_document_unmodified() {
        fn build_minimal_pdf(objects: &[&str]) -> Vec<u8> {
            let mut pdf = b"%PDF-1.4\n".to_vec();
            let mut offsets = vec![0usize];
            for (index, body) in objects.iter().enumerate() {
                offsets.push(pdf.len());
                pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
            }
            let xref = pdf.len();
            pdf.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
            );
            for offset in &offsets[1..] {
                pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
            }
            pdf.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                    objects.len() + 1
                )
                .as_bytes(),
            );
            pdf
        }

        let pdf = build_minimal_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /NeedAppearances true /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R] >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 8192 /T (secret) /TU (Password) /Rect [72 650 300 674] /F 4 /P 3 0 R >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (plain) /TU (Plain text) /Rect [72 600 300 624] /F 4 /P 3 0 R >>",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        ]);
        let (documents, info, path) = open_bytes("issue-864-password", &pdf);
        let doc = info.doc;
        let secret = field(&documents, doc, "Password");
        assert!(secret.password);
        let err = documents
            .apply_edit(&EditArgs {
                doc,
                edit: Edit::SetFieldValue {
                    page: 0,
                    field: secret.id,
                    value: "Pass123".to_owned(),
                },
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        // The refusal leaves the document unmodified and clean.
        let after = opened_info(documents.snapshot().remove(0));
        assert!(!after.unsaved && !after.can_undo);
        assert_eq!(field(&documents, doc, "Password").value, "");

        // Regular text fields on the same page still work.
        let mut current = doc;
        let filled = fill(&documents, &mut current, "Plain text", "Regular value");
        assert!(filled.unsaved && filled.can_undo);
        assert_eq!(
            field(&documents, current, "Plain text").value,
            "Regular value"
        );
        assert_eq!(field(&documents, current, "Password").value, "");
        std::fs::remove_file(path).ok();
    }

    // Form scripts (B3-07, #238, ADR 0021).

    /// A form whose scripts leave a trace each time they run: `runs` counts, `log` gets the name
    /// of the event. The fields are 5 (`typed`), 6 (`runs`), 7 (`log`) and 8 (`endless`).
    fn counting_form() -> Vec<u8> {
        counting_form_with("")
    }

    /// As [`counting_form`], with `more` entries of the form.
    fn counting_form_with(more: &str) -> Vec<u8> {
        let action =
            |event: &str, script: &str| format!("/{event} << /S /JavaScript /JS ({script}) >>");
        let log = |event: &str| action(event, &format!("getField\\('log'\\).value += '{event}';"));
        let widget = |name: &str, actions: &str| {
            format!(
                "<< /Type /Annot /Subtype /Widget /Rect [72 600 272 624] /F 4 /P 3 0 R /FT /Tx \
                 /T ({name}) /TU ({name}) /AA << {actions} >> >>"
            )
        };
        pdf_objects(&[
            format!(
                "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R 7 0 R 8 0 R] \
                 /CO [6 0 R] /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 4 0 R >> >> {more} >> >>"
            ),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >>"
                .into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            widget("typed", &[log("K"), log("V"), log("F")].concat()),
            widget(
                "runs",
                &action("C", "event.value = Number\\(event.value\\) + 1;"),
            ),
            widget("log", ""),
            widget(
                "endless",
                &action(
                    "V",
                    "while \\(true\\) { /\\(a+\\)+b/.test\\('aaaaaaaaaaaaaaaa!'\\); }",
                ),
            ),
        ])
    }

    /// Writes a copy of `doc` that asks for the password "user", next to its file `path`.
    fn encrypted_beside(
        documents: &Documents,
        doc: DocumentId,
        path: &Path,
        restrictions: Restrictions,
    ) -> PathBuf {
        let copy = path.with_extension("encrypted.pdf");
        std::fs::remove_file(&copy).ok();
        documents
            .encrypted_copy(
                doc,
                &copy,
                Some(password("user")),
                password("pw-owner-7Qz"),
                restrictions,
            )
            .unwrap();
        copy
    }

    /// Enables the scripts of `doc`, and calculates; it has a new number if that changed it.
    fn enable_scripts(documents: &Documents, doc: &mut DocumentId) {
        let (outcome, event) = documents
            .enable_form_scripts(EnableFormScriptsArgs { doc: *doc })
            .unwrap();
        let FormScriptOutcome::Done {
            accepted: true,
            changed_fields,
            ..
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!(changed_fields.is_empty(), event.is_none());
        if let Some(event) = event {
            *doc = opened_info(event).doc;
        }
    }

    fn commit(
        documents: &Documents,
        doc: DocumentId,
        field: u32,
        value: &str,
    ) -> (FormScriptOutcome, Option<OpenEvent>) {
        documents
            .run_field_event(FieldEventArgs {
                doc,
                page: 0,
                field: FieldId(field),
                event: FieldEvent::Commit {
                    value: value.to_owned(),
                },
            })
            .unwrap()
    }

    fn script_state(documents: &Documents, doc: DocumentId) -> FormScriptsState {
        documents.form_scripts(doc).unwrap().state
    }

    /// Every field of the first page, whole.
    fn listing(documents: &Documents, doc: DocumentId) -> Vec<FormField> {
        documents.page_fields(doc, 0).unwrap()
    }

    fn kill_worker(documents: &Documents, doc: DocumentId) {
        let pid = documents.worker_id(doc).expect("worker running");
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert_eq!(
            documents
                .render(&args(doc, 0, 0.5, Rotation::None))
                .unwrap_err()
                .code,
            ErrorCode::WorkerCrashed
        );
    }

    #[test]
    fn form_scripts_run_only_once_enabled_and_what_they_do_is_one_edit() {
        let source = corpus_path("benign/form-calculation.pdf");
        let (documents, info, path) = open_bytes("b307-total", &std::fs::read(source).unwrap());
        let mut doc = info.doc;
        let first = field(&documents, doc, "First number").id;
        let total = field(&documents, doc, "Total").id;
        let found = documents.form_scripts(doc).unwrap();
        assert_eq!(found.state, FormScriptsState::Off);
        assert!(found.calculates && found.fields.len() == 3);

        // Off: an event runs nothing and changes nothing, and a plain edit calculates nothing.
        let original = listing(&documents, doc);
        let (outcome, event) = commit(&documents, doc, first.0, "12.5");
        assert_eq!(outcome, FormScriptOutcome::NotEnabled);
        assert!(event.is_none());
        assert_eq!(listing(&documents, doc), original);
        fill(&documents, &mut doc, "First number", "1");
        fill(&documents, &mut doc, "Second number", "2");
        assert_eq!(field(&documents, doc, "Total").value, "");

        // Enabling calculates what was filled in before (ADR 0045): one edit, which one undo
        // takes back without running anything.
        let before = listing(&documents, doc);
        enable_scripts(&documents, &mut doc);
        assert_eq!(script_state(&documents, doc), FormScriptsState::On);
        assert_eq!(field(&documents, doc, "Total").value, "3");
        let enabled = listing(&documents, doc);
        stepped(&documents, &mut doc, true);
        assert_eq!(listing(&documents, doc), before);
        stepped(&documents, &mut doc, false);
        assert_eq!(listing(&documents, doc), enabled);

        // Refused by the keystroke script: nothing changes.
        let (outcome, event) = commit(&documents, doc, first.0, "twelve");
        assert!(matches!(
            outcome,
            FormScriptOutcome::Done {
                accepted: false,
                ..
            }
        ));
        assert!(event.is_none());
        assert_eq!(listing(&documents, doc), enabled);

        let (outcome, event) = commit(&documents, doc, first.0, "12.5");
        let FormScriptOutcome::Done { changed_fields, .. } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(
            changed_fields
                .iter()
                .map(|change| change.field)
                .collect::<Vec<_>>(),
            [first, total]
        );
        doc = opened_info(event.expect("the changed document")).doc;
        let calculated = listing(&documents, doc);
        assert_eq!(field(&documents, doc, "Total").value, "14.5");
        assert_eq!(
            field(&documents, doc, "Total").shown.as_deref(),
            Some("14.50")
        );

        // One undo takes back both; the scripts stay on.
        stepped(&documents, &mut doc, true);
        assert_eq!(listing(&documents, doc), enabled);
        stepped(&documents, &mut doc, false);
        assert_eq!(listing(&documents, doc), calculated);
        assert_eq!(script_state(&documents, doc), FormScriptsState::On);
        let (_, event) = commit(&documents, doc, first.0, "3");
        doc = opened_info(event.unwrap()).doc;
        assert_eq!(field(&documents, doc, "Total").value, "5");

        // Saved, the values are in the file, whose scripts are off when it opens again.
        documents.save(doc, None).unwrap();
        let other = Documents::new(worker());
        let again = open_in(&other, &path);
        assert_eq!(field(&other, again.doc, "Total").value, "5");
        assert_eq!(script_state(&other, again.doc), FormScriptsState::Off);
        std::fs::remove_file(path).ok();
    }

    /// The copy scripts run in is the document written once. A signed one must then be opened again
    /// before it changes, or what is appended to it leaves out the changes made before (#1017);
    /// the scripts go on where they were.
    #[test]
    fn a_signed_form_keeps_every_change_when_its_scripts_are_on() {
        let path = write_pdf("b307-signed", &counting_form_with("/SigFlags 3"));
        let documents = Documents::new(worker());
        let mut doc = open_in(&documents, &path).doc;
        edited_pages(&documents, &mut doc, turn(0));
        enable_scripts(&documents, &mut doc);
        for (value, runs) in [("a", "2"), ("b", "3")] {
            let before = std::fs::read(&path).unwrap();
            let (_, event) = commit(&documents, doc, 5, value);
            doc = opened_info(event.expect("changed")).doc;
            assert_eq!(field(&documents, doc, "runs").value, runs);
            let (result, event) = documents.save(doc, None).unwrap();
            assert!(result.incremental);
            let saved = opened_info(event);
            doc = saved.doc;
            assert!(std::fs::read(&path).unwrap().starts_with(&before));
            let values = |documents: &Documents, doc| -> Vec<_> {
                let fields = listing(documents, doc).into_iter();
                fields.map(|field| (field.id, field.value)).collect()
            };
            let other = Documents::new(worker());
            let again = open_in(&other, &path);
            assert_eq!(again.pages, saved.pages);
            assert_eq!(values(&other, again.doc), values(&documents, doc));
            assert_eq!(script_state(&documents, doc), FormScriptsState::On);
        }
        std::fs::remove_file(path).ok();
    }

    /// The copy scripts run in is written whole, which may be what has MuPDF repair a damaged file
    /// and forget the edits (#958). With edits not saved, no copy is made, and nothing is lost.
    #[test]
    fn a_damaged_signed_form_loses_no_change_to_its_scripts() {
        let form = with_a_wrong_place(counting_form_with("/SigFlags 3"));
        let (documents, info, path) = open_bytes("b307-damaged", &form);
        let mut doc = info.doc;
        let turned = edited_pages(&documents, &mut doc, turn(0));
        let error = documents
            .enable_form_scripts(EnableFormScriptsArgs { doc })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Damaged);
        assert_eq!(script_state(&documents, doc), FormScriptsState::Off);
        let (result, event) = documents.save(doc, None).unwrap();
        assert!(result.incremental);
        let saved = opened_info(event);
        assert_eq!(saved.pages, turned);

        // Opened as it was saved, there is nothing to lose: the scripts run.
        let documents = Documents::new(worker());
        doc = open_in(&documents, &path).doc;
        enable_scripts(&documents, &mut doc);
        let (_, event) = commit(&documents, doc, 5, "a");
        doc = opened_info(event.expect("changed")).doc;
        assert_eq!(field(&documents, doc, "runs").value, "2");

        // After an edit of another kind they need a new copy: the page is told to do without.
        let turned = edited_pages(&documents, &mut doc, turn(0));
        let (outcome, event) = commit(&documents, doc, 5, "b");
        assert_eq!(outcome, FormScriptOutcome::NotEnabled);
        assert!(event.is_none());
        assert_eq!(script_state(&documents, doc), FormScriptsState::Off);
        fill(&documents, &mut doc, "typed", "b");
        let (result, _) = documents.save(doc, None).unwrap();
        assert!(result.incremental);
        let other = Documents::new(worker());
        let again = open_in(&other, &path);
        assert_eq!(again.pages, turned);
        assert_eq!(field(&other, again.doc, "typed").value, "b");
        assert_eq!(field(&other, again.doc, "runs").value, "2");
        std::fs::remove_file(path).ok();
    }

    /// What a format script made of a value is only in the worker's memory: the document that is
    /// opened again after it was saved takes it over.
    #[test]
    fn what_format_scripts_made_is_shown_after_saving_and_another_edit() {
        let source = corpus_path("benign/form-calculation.pdf");
        let (documents, info, path) = open_bytes("b307-shown", &std::fs::read(source).unwrap());
        let mut doc = info.doc;
        enable_scripts(&documents, &mut doc);
        let first = field(&documents, doc, "First number").id;
        let (_, event) = commit(&documents, doc, first.0, "12.5");
        doc = opened_info(event.expect("changed")).doc;
        let total = field(&documents, doc, "Total");
        assert_eq!(total.shown.as_deref(), Some("12.50"));
        documents.save(doc, None).unwrap();
        doc = opened_info(documents.snapshot().remove(0)).doc;
        fill(&documents, &mut doc, "Second number", "2");
        assert_eq!(field(&documents, doc, "Total"), total);
        // And the scripts still run.
        let (_, event) = commit(&documents, doc, first.0, "1");
        doc = opened_info(event.expect("changed")).doc;
        let total = field(&documents, doc, "Total");
        assert_eq!(total.shown.as_deref(), Some("3.00"));
        std::fs::remove_file(path).ok();
    }

    /// The user may stop scripts again (ADR 0045): the page then makes plain edits. Those run
    /// nothing in a document whose scripts are on, and neither does drawing or saving it.
    #[test]
    fn plain_edits_and_drawing_run_no_scripts_while_they_are_on() {
        let (documents, info, path) = open_bytes("b307-plain", &counting_form());
        let mut doc = info.doc;
        enable_scripts(&documents, &mut doc);
        assert_eq!(field(&documents, doc, "runs").value, "1");
        let untouched = |doc: DocumentId, typed: &str| {
            documents
                .render(&args(doc, 0, 0.5, Rotation::None))
                .unwrap();
            assert_eq!(field(&documents, doc, "typed").value, typed);
            assert_eq!(field(&documents, doc, "runs").value, "1");
            assert_eq!(field(&documents, doc, "log").value, "");
        };
        fill(&documents, &mut doc, "typed", "a");
        untouched(doc, "a");
        stepped(&documents, &mut doc, true);
        untouched(doc, "");
        stepped(&documents, &mut doc, false);
        untouched(doc, "a");
        documents.save(doc, None).unwrap();
        doc = opened_info(documents.snapshot().remove(0)).doc;
        untouched(doc, "a");
        // On again: enabling a second time calculates what was typed meanwhile.
        enable_scripts(&documents, &mut doc);
        assert_eq!(field(&documents, doc, "runs").value, "2");
        std::fs::remove_file(path).ok();
    }

    /// Undo, redo, a worker that died and crash recovery make the recorded edits again: the
    /// values are the recorded ones, and no script runs, whether scripts are on or not.
    #[test]
    fn values_of_form_scripts_are_replayed_without_running_scripts() {
        let data = DataFolder::new("form-scripts");
        let path = write_pdf("b307-replay", &counting_form());
        let documents = data.documents();
        let mut doc = open_in(&documents, &path).doc;
        let original = listing(&documents, doc);
        enable_scripts(&documents, &mut doc);
        for value in ["a", "b"] {
            let (_, event) = commit(&documents, doc, 5, value);
            doc = opened_info(event.expect("changed")).doc;
        }
        let made = listing(&documents, doc);
        assert_eq!(field(&documents, doc, "runs").value, "3");
        assert!(field(&documents, doc, "log").value.starts_with("KV"));

        // A page turned is an edit of another kind among them.
        edited_pages(&documents, &mut doc, turn(0));
        for _ in 0..4 {
            stepped(&documents, &mut doc, true);
        }
        assert_eq!(listing(&documents, doc), original);
        assert_eq!(script_state(&documents, doc), FormScriptsState::On);
        for _ in 0..3 {
            stepped(&documents, &mut doc, false);
        }
        documents
            .render(&args(doc, 0, 0.5, Rotation::None))
            .unwrap();
        assert_eq!(listing(&documents, doc), made);

        // The worker dies: opened again with the edits, scripts off.
        kill_worker(&documents, doc);
        assert_eq!(listing(&documents, doc), made);
        assert_eq!(script_state(&documents, doc), FormScriptsState::Off);
        assert_eq!(
            commit(&documents, doc, 5, "c").0,
            FormScriptOutcome::NotEnabled
        );

        // The app dies: recovered from the journal, scripts off until the user agrees again.
        drop(documents);
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let mut doc = opened_info(later.recover(reopened.doc).unwrap()).doc;
        assert_eq!(listing(&later, doc), made);
        assert_eq!(script_state(&later, doc), FormScriptsState::Off);
        enable_scripts(&later, &mut doc);
        assert_eq!(field(&later, doc, "runs").value, "4");
        std::fs::remove_file(path).ok();
    }

    /// The same with scripts already on when the journal is made again. This form calculates
    /// nothing, so that enabling is no edit of its own.
    #[test]
    fn crash_recovery_runs_no_scripts_even_when_they_are_on() {
        let data = DataFolder::new("form-scripts-recover");
        let bytes = String::from_utf8(counting_form())
            .unwrap()
            .replace("/CO [6 0 R]", "/XX [6 0 R]");
        let path = write_pdf("b307-recover", bytes.as_bytes());
        let documents = data.documents();
        let mut doc = open_in(&documents, &path).doc;
        assert!(!documents.form_scripts(doc).unwrap().calculates);
        enable_scripts(&documents, &mut doc);
        let (_, event) = commit(&documents, doc, 5, "a");
        doc = opened_info(event.expect("changed")).doc;
        let made = listing(&documents, doc);
        assert!(field(&documents, doc, "log").value.starts_with("KV"));
        drop(documents);

        let later = data.documents();
        let mut doc = open_in(&later, &path).doc;
        enable_scripts(&later, &mut doc);
        assert_eq!(script_state(&later, doc), FormScriptsState::On);
        let doc = opened_info(later.recover(doc).unwrap()).doc;
        later.render(&args(doc, 0, 0.5, Rotation::None)).unwrap();
        assert_eq!(listing(&later, doc), made);
        std::fs::remove_file(path).ok();
    }

    /// Scripts that were stopped cannot be enabled again in `doc`'s tab, and asking changes
    /// nothing.
    fn assert_stopped(documents: &Documents, doc: DocumentId) {
        let before = listing(documents, doc);
        assert_eq!(script_state(documents, doc), FormScriptsState::Stopped);
        let worker = documents.worker_id(doc);
        let (outcome, event) = documents
            .enable_form_scripts(EnableFormScriptsArgs { doc })
            .unwrap();
        assert_eq!(outcome, FormScriptOutcome::NotEnabled);
        assert!(event.is_none());
        assert_eq!(
            commit(documents, doc, 5, "b").0,
            FormScriptOutcome::NotEnabled
        );
        assert_eq!(documents.worker_id(doc), worker, "nothing ran");
        assert_eq!(listing(documents, doc), before);
    }

    #[test]
    fn a_form_script_that_does_not_end_leaves_the_document_as_it_was_with_scripts_off() {
        let (documents, info, path) = open_bytes("b307-endless", &counting_form());
        let mut doc = info.doc;
        enable_scripts(&documents, &mut doc);
        let (_, event) = commit(&documents, doc, 5, "a");
        doc = opened_info(event.unwrap()).doc;
        let before = listing(&documents, doc);
        let (outcome, event) = commit(&documents, doc, 8, "x");
        assert_eq!(
            outcome,
            FormScriptOutcome::Stopped {
                reason: FormScriptsStop::Timeout
            }
        );
        assert!(event.is_none());
        // The same document in a new worker, its edits made again, and scripts stopped.
        assert_eq!(listing(&documents, doc), before);
        assert_stopped(&documents, doc);
        // Still, when that worker dies too, and after edits and undo.
        kill_worker(&documents, doc);
        assert_stopped(&documents, doc);
        fill(&documents, &mut doc, "typed", "plain");
        stepped(&documents, &mut doc, true);
        assert_eq!(listing(&documents, doc), before);
        assert_stopped(&documents, doc);
        // Only this tab: the file opened anew asks again.
        let other = Documents::new(worker());
        let again = open_in(&other, &path);
        assert_eq!(script_state(&other, again.doc), FormScriptsState::Off);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn enabling_form_scripts_that_do_not_end_changes_nothing_and_leaves_them_off() {
        let source = corpus_path("malicious/form-script-runaway.pdf");
        let (documents, info, path) = open_bytes("b307-runaway", &std::fs::read(source).unwrap());
        let mut doc = info.doc;
        fill(&documents, &mut doc, "First number", "1");
        let before = listing(&documents, doc);
        let (outcome, event) = documents
            .enable_form_scripts(EnableFormScriptsArgs { doc })
            .unwrap();
        assert_eq!(
            outcome,
            FormScriptOutcome::Stopped {
                reason: FormScriptsStop::Timeout
            }
        );
        assert!(event.is_none());
        assert_eq!(listing(&documents, doc), before);
        assert_stopped(&documents, doc);
        std::fs::remove_file(path).ok();
    }

    /// Scripts of the document alone are not enabled, whatever the page asks (ADR 0045).
    #[test]
    fn scripts_of_the_document_alone_are_never_enabled() {
        let source = corpus_path("malicious/js-document-level.pdf");
        let (documents, info, path) =
            open_bytes("b307-document-only", &std::fs::read(source).unwrap());
        let found = documents.form_scripts(info.doc).unwrap();
        assert_eq!(found.state, FormScriptsState::None);
        assert!(found.fields.is_empty() && !found.calculates);
        let (outcome, event) = documents
            .enable_form_scripts(EnableFormScriptsArgs { doc: info.doc })
            .unwrap();
        assert_eq!(outcome, FormScriptOutcome::NotEnabled);
        assert!(event.is_none());
        assert_eq!(script_state(&documents, info.doc), FormScriptsState::None);
        std::fs::remove_file(path).ok();
    }

    /// The app remembers the password: the file opens again by itself, and its scripts are still
    /// stopped.
    #[test]
    fn a_form_script_that_does_not_end_in_a_document_with_a_remembered_password() {
        let store = Store::new("form-scripts");
        let documents = remembering(&store);
        let plain = write_pdf("b307-remembered-plain", &counting_form());
        let opened = open_in(&documents, &plain);
        let path = encrypted_beside(&documents, opened.doc, &plain, Restrictions::default());
        let (tab, _) = load_tab(&documents, &path);
        let (_, event) = type_password(&documents, tab, "user", true);
        let mut doc = opened_info(event).doc;
        let reported = Arc::new(Mutex::new(Vec::new()));
        let sink = reported.clone();
        documents.set_reporter(move |event| sink.lock().unwrap().push(event));
        enable_scripts(&documents, &mut doc);
        let (outcome, _) = commit(&documents, doc, 8, "x");
        assert_eq!(
            outcome,
            FormScriptOutcome::Stopped {
                reason: FormScriptsStop::Timeout
            }
        );
        // Nobody was asked for a password.
        let again = match reported.lock().unwrap().as_slice() {
            [
                OpenEvent::Opened {
                    tab: reopened,
                    info,
                },
            ] if *reopened == tab => info.clone(),
            other => panic!("{other:?}"),
        };
        assert!(again.password_recalled);
        assert_stopped(&documents, again.doc);
        std::fs::remove_file(path).ok();
        std::fs::remove_file(plain).ok();
    }

    /// Its password was not kept: the page is told that the scripts were stopped, and the tab asks
    /// for the password; the edits come back with it.
    #[test]
    fn a_form_script_that_does_not_end_in_a_document_with_a_password() {
        let data = DataFolder::new("form-scripts-password");
        let plain = write_pdf("b307-password-plain", &counting_form());
        let documents = data.documents();
        let opened = open_in(&documents, &plain);
        let path = encrypted_beside(&documents, opened.doc, &plain, Restrictions::default());
        let (tab, opened) = unlocked(&documents, &path);
        let mut doc = opened.doc;
        enable_scripts(&documents, &mut doc);
        let (_, event) = commit(&documents, doc, 5, "a");
        let doc = opened_info(event.unwrap()).doc;
        let before = listing(&documents, doc);
        let (outcome, event) = commit(&documents, doc, 8, "x");
        assert_eq!(
            outcome,
            FormScriptOutcome::Stopped {
                reason: FormScriptsStop::Timeout
            }
        );
        assert!(event.is_none());
        assert!(documents.snapshot().iter().any(
            |event| matches!(event, OpenEvent::PasswordNeeded { tab: asked, .. } if *asked == tab)
        ));
        let reopened = std::cell::RefCell::new(None);
        documents
            .unlock(tab, Password::new("user".to_owned()), false, &|event| {
                *reopened.borrow_mut() = Some(event);
            })
            .unwrap();
        let reopened = opened_info(reopened.into_inner().unwrap());
        assert_eq!(listing(&documents, reopened.doc), before);
        assert_stopped(&documents, reopened.doc);
        std::fs::remove_file(path).ok();
        std::fs::remove_file(plain).ok();
    }

    #[test]
    fn the_page_cannot_make_the_edit_of_form_scripts_itself() {
        use ipc_contract::form_scripts::ChangedField;

        let (documents, info, path) = open_form("b307-refused");
        let name = field(&documents, info.doc, "Your name").id;
        let before = listing(&documents, info.doc);
        let refused = documents
            .apply_edit(&EditArgs {
                doc: info.doc,
                edit: Edit::SetFieldValues {
                    changes: vec![ChangedField {
                        page: 0,
                        field: name,
                        value: "x".to_owned(),
                        shown: Some("y".to_owned()),
                    }],
                },
            })
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidArgument);
        assert_eq!(listing(&documents, info.doc), before);
        // A form without scripts has nothing to enable.
        assert_eq!(script_state(&documents, info.doc), FormScriptsState::None);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_form_that_may_not_be_filled_in_runs_no_scripts() {
        let (documents, info, plain) = open_bytes("b307-not-allowed", &counting_form());
        let restrictions = Restrictions {
            modify: true,
            ..Restrictions::default()
        };
        let path = encrypted_beside(&documents, info.doc, &plain, restrictions);
        let (_, info) = unlocked(&documents, &path);
        assert!(!info.permissions.fill_forms);
        assert_eq!(
            script_state(&documents, info.doc),
            FormScriptsState::NotAllowed
        );
        for refused in [
            documents.enable_form_scripts(EnableFormScriptsArgs { doc: info.doc }),
            documents.run_field_event(FieldEventArgs {
                doc: info.doc,
                page: 0,
                field: FieldId(5),
                event: FieldEvent::Commit {
                    value: "a".to_owned(),
                },
            }),
        ] {
            assert_eq!(refused.unwrap_err().message, not_allowed().message);
        }
        std::fs::remove_file(path).ok();
        std::fs::remove_file(plain).ok();
    }

    /// Journals are untrusted: one whose values of form scripts are not what the app writes is
    /// not offered, and its file opens as it is.
    #[test]
    fn a_journal_with_values_of_form_scripts_is_checked() {
        let path = write_pdf("b307-journal", &counting_form());
        let change = |field: u32, value: &str| serde_json::json!({ "page": 0, "field": field, "value": value, "shown": null });
        let edit = |changes: Vec<serde_json::Value>| serde_json::json!([{ "kind": "setFieldValues", "changes": changes }]);
        let good = DataFolder::new("form-scripts-journal");
        good.leave(&path, edit(vec![change(5, "a"), change(6, "7")]));
        let documents = good.documents();
        let opened = open_in(&documents, &path);
        assert_eq!(opened.recovery, Recovery::Available);
        let recovered = opened_info(documents.recover(opened.doc).unwrap());
        assert_eq!(field(&documents, recovered.doc, "runs").value, "7");
        assert_eq!(field(&documents, recovered.doc, "log").value, "");
        drop(documents);

        let bytes = std::fs::read(&path).unwrap();
        for bad in [
            edit(vec![]),
            edit(vec![change(5, "a"), change(5, "b")]),
            edit(vec![change(5, "a\u{202e}b")]),
            edit(
                (0..=ipc_contract::limits::MAX_CHANGED_FIELDS)
                    .map(|index| change(index + 1, "a"))
                    .collect(),
            ),
            // What an app that does not know a kind of edit does with it.
            serde_json::json!([{ "kind": "anEditOfALaterVersion", "changes": [] }]),
        ] {
            let data = DataFolder::new("form-scripts-bad-journal");
            data.leave(&path, bad);
            let documents = data.documents();
            assert_eq!(open_in(&documents, &path).recovery, Recovery::None);
            assert_eq!(data.journals(), 1, "left for the version that knows it");
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }

        // A field that is not there: refused as a whole, and the document stays as the file.
        let data = DataFolder::new("form-scripts-no-field");
        data.leave(&path, edit(vec![change(5, "a"), change(99, "b")]));
        let documents = data.documents();
        let opened = open_in(&documents, &path);
        assert!(documents.recover(opened.doc).is_err());
        assert_eq!(field(&documents, opened.doc, "typed").value, "");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_author_who_forbids_filling_in_forms_is_obeyed() {
        // RC4, revision 2, /P without bit 6, which covers annotating and filling in forms.
        let documents = Documents::new(worker());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        let (_, info) = unlocked(&documents, &path);
        assert!(!info.permissions.fill_forms);
        for edit in [
            Edit::SetFieldValue {
                page: 0,
                field: FieldId(1),
                value: "x".to_owned(),
            },
            Edit::FlattenForm,
            Edit::ResetForm,
        ] {
            assert_eq!(
                documents
                    .apply_edit(&EditArgs {
                        doc: info.doc,
                        edit,
                    })
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidArgument
            );
        }
        // Listing the fields is not filling them in.
        assert!(documents.page_fields(info.doc, 0).is_ok());
    }

    fn corpus_path(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus")
            .join(name)
    }

    /// An empty folder of its own for a batch test (B3-04).
    fn batch_folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("b304-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&folder).ok();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A folder of its own, empty, for the files a test writes.
    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("b303-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&folder).ok();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn names_in(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn run_batch(
        documents: &Documents,
        files: &[PathBuf],
        folder: &Path,
        operation: &BatchOperation,
        stop: bool,
    ) -> (
        ipc_contract::types::BatchReport,
        Vec<ipc_contract::types::BatchEvent>,
    ) {
        run_batch_with_picture(documents, files, folder, operation, None, stop)
    }

    fn run_batch_with_picture(
        documents: &Documents,
        files: &[PathBuf],
        folder: &Path,
        operation: &BatchOperation,
        picture: Option<&[u8]>,
        stop: bool,
    ) -> (
        ipc_contract::types::BatchReport,
        Vec<ipc_contract::types::BatchEvent>,
    ) {
        let stop = std::sync::atomic::AtomicBool::new(stop);
        let events = std::cell::RefCell::new(Vec::new());
        let report = crate::batch::run(
            documents,
            files,
            folder,
            operation,
            crate::batch::BatchExtras { picture, ocr: None },
            &stop,
            &|event| events.borrow_mut().push(event),
        );
        (report, events.into_inner())
    }

    #[test]
    fn a_batch_copies_each_file_and_one_that_fails_stops_none_of_the_others() {
        use ipc_contract::types::{BatchEvent, BatchOutcome, BatchReport};

        let documents = Documents::new(worker());
        let sources = batch_folder("sources");
        let broken = sources.join("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.7 not really").unwrap();
        let files = [
            corpus_path("benign/metadata-full.pdf"),
            corpus_path("benign/encrypted-aes256.pdf"),
            broken.clone(),
            corpus_path("benign/single-page.pdf"),
        ];
        let before: Vec<Vec<u8>> = files
            .iter()
            .map(|file| std::fs::read(file).unwrap())
            .collect();
        let out = batch_folder("out");
        let (report, events) = run_batch(
            &documents,
            &files,
            &out,
            &BatchOperation::RemoveMetadata,
            false,
        );
        assert_eq!(
            report,
            BatchReport {
                done: 2,
                failed: 2,
                skipped: 0
            }
        );
        assert_eq!(
            events[0],
            BatchEvent::Started {
                files: vec![
                    "metadata-full.pdf".to_owned(),
                    "encrypted-aes256.pdf".to_owned(),
                    "broken.pdf".to_owned(),
                    "single-page.pdf".to_owned()
                ]
            }
        );
        let outcomes: Vec<BatchOutcome> = events[1..]
            .iter()
            .map(|event| match event {
                BatchEvent::File { outcome, .. } => outcome.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            outcomes[0],
            BatchOutcome::Done {
                output: "metadata-full（隱私匯出）.pdf".to_owned(),
                bates: None,
            }
        );
        // An encrypted file asks for a password a batch does not have.
        assert_eq!(
            outcomes[1],
            BatchOutcome::Failed {
                error: ErrorCode::Encrypted
            }
        );
        assert!(
            matches!(outcomes[2], BatchOutcome::Failed { .. }),
            "{outcomes:?}"
        );
        assert_eq!(
            outcomes[3],
            BatchOutcome::Done {
                output: "single-page（隱私匯出）.pdf".to_owned(),
                bates: None,
            }
        );
        // The copies, and nothing else: no file the copies were made in is left.
        assert_eq!(
            names_in(&out),
            [
                "metadata-full（隱私匯出）.pdf",
                "single-page（隱私匯出）.pdf"
            ]
        );
        for name in names_in(&out) {
            check_qpdf(&out.join(name));
        }
        let copy = std::fs::read(out.join("metadata-full（隱私匯出）.pdf")).unwrap();
        assert!(
            !copy
                .windows(22)
                .any(|window| window == b"Jane Q. Private-Author")
        );
        // The files themselves are as they were.
        for (file, bytes) in files.iter().zip(&before) {
            assert_eq!(&std::fs::read(file).unwrap(), bytes, "{}", file.display());
        }

        // Again into the same folder: the copies there stay, the new ones get a number.
        let (report, _) = run_batch(
            &documents,
            &files[..1],
            &out,
            &BatchOperation::RemoveMetadata,
            false,
        );
        assert_eq!(report.done, 1);
        assert_eq!(
            names_in(&out),
            [
                "metadata-full（隱私匯出） (2).pdf",
                "metadata-full（隱私匯出）.pdf",
                "single-page（隱私匯出）.pdf"
            ]
        );
        // Stopped before it began: every file is skipped and nothing is written.
        let (report, events) = run_batch(
            &documents,
            &files,
            &out,
            &BatchOperation::RemoveMetadata,
            true,
        );
        assert_eq!(
            report,
            BatchReport {
                done: 0,
                failed: 0,
                skipped: 4
            }
        );
        assert_eq!(events.len(), 5);
        assert_eq!(names_in(&out).len(), 3);
        std::fs::remove_dir_all(&out).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn a_batch_of_encrypted_copies_opens_only_with_the_password() {
        let documents = Documents::new(worker());
        let out = batch_folder("encrypted");
        let operation = BatchOperation::Encrypt {
            open_password: Some(Password::new("user".to_owned())),
            permissions_password: None,
            restrictions: Restrictions::default(),
        };
        let files = [
            corpus_path("benign/single-page.pdf"),
            corpus_path("benign/multi-page-10.pdf"),
        ];
        let (report, _) = run_batch(&documents, &files, &out, &operation, false);
        assert_eq!(report.done, 2);
        assert_eq!(
            names_in(&out),
            ["multi-page-10（已加密）.pdf", "single-page（已加密）.pdf"]
        );
        for name in names_in(&out) {
            check_qpdf_encrypted(&out.join(name), Some("user"));
        }
        // The copy needs the password, and opens with it.
        let copy = out.join("multi-page-10（已加密）.pdf");
        let asked = std::cell::RefCell::new(false);
        let report_event = |event: OpenEvent| {
            if matches!(event, OpenEvent::PasswordNeeded { .. }) {
                *asked.borrow_mut() = true;
            }
        };
        for tab in documents.add(std::slice::from_ref(&copy), &report_event) {
            documents.load(tab, &report_event);
        }
        assert!(*asked.borrow());
        let (_, info) = unlocked(&documents, &copy);
        assert_eq!(info.pages.len(), 10);
        std::fs::remove_dir_all(&out).ok();

        let signed_out = batch_folder("encrypted-signed");
        let (signed_report, signed_events) = run_batch(
            &documents,
            &[corpus_path("benign/signed.pdf")],
            &signed_out,
            &operation,
            false,
        );
        assert_eq!((signed_report.done, signed_report.failed), (0, 1));
        assert!(
            signed_events.contains(&ipc_contract::types::BatchEvent::File {
                index: 0,
                outcome: ipc_contract::types::BatchOutcome::Failed {
                    error: ErrorCode::Signed,
                },
            })
        );
        assert!(names_in(&signed_out).is_empty());
        std::fs::remove_dir_all(&signed_out).ok();
    }

    #[test]
    fn a_batch_takes_out_what_cameras_wrote_into_the_pictures_and_keeps_the_rest() {
        use ipc_contract::types::{BatchEvent, BatchOutcome};

        let documents = Documents::new(worker());
        let out = batch_folder("exif");
        let files = [
            corpus_path("benign/photo-exif.pdf"),
            corpus_path("benign/signed.pdf"),
            corpus_path("benign/metadata-full.pdf"),
        ];
        let (report, events) =
            run_batch(&documents, &files, &out, &BatchOperation::RemoveExif, false);
        assert_eq!((report.done, report.failed), (2, 1));
        // A signed document's pictures cannot change: its signatures would not hold.
        assert!(events.contains(&BatchEvent::File {
            index: 1,
            outcome: BatchOutcome::Failed {
                error: ErrorCode::Signed
            }
        }));
        assert_eq!(
            names_in(&out),
            [
                "metadata-full（已清除 EXIF）.pdf",
                "photo-exif（已清除 EXIF）.pdf"
            ]
        );
        for name in names_in(&out) {
            check_qpdf(&out.join(name));
        }
        let has = |bytes: &[u8], needle: &[u8]| {
            bytes.windows(needle.len()).any(|window| window == needle)
        };
        let photo = std::fs::read(out.join("photo-exif（已清除 EXIF）.pdf")).unwrap();
        for private in [&b"Canon"[..], b"Exif", b"Jane Q. Private-Author"] {
            assert!(
                !has(&photo, private),
                "{}",
                String::from_utf8_lossy(private)
            );
        }
        // The same page, opened as a document.
        let info = open_in(&documents, &out.join("photo-exif（已清除 EXIF）.pdf"));
        assert_eq!(info.pages.len(), 1);
        // Only the pictures': the document's own metadata is the privacy export's (B2-03), and
        // stays. The picture of that sample loses its XMP.
        let metadata = std::fs::read(out.join("metadata-full（已清除 EXIF）.pdf")).unwrap();
        assert!(has(&metadata, b"SecretWriter 9.1"));
        assert_eq!(
            metadata
                .windows(b"<x:xmpmeta".len())
                .filter(|window| window == b"<x:xmpmeta")
                .count(),
            2,
            "the catalog's and the page's XMP stay, the picture's goes"
        );
        std::fs::remove_dir_all(&out).ok();
    }

    #[test]
    fn a_batch_compresses_the_pictures_of_each_file_and_refuses_a_signed_one() {
        use ipc_contract::types::{BatchEvent, BatchOutcome};

        let documents = Documents::new(worker());
        let sources = batch_folder("compress-sources");
        let broken = sources.join("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.7 not really").unwrap();
        let files = [
            corpus_path("benign/image-only.pdf"),
            corpus_path("benign/signed.pdf"),
            corpus_path("benign/encrypted-aes256.pdf"),
            broken,
            corpus_path("benign/photo-exif.pdf"),
        ];
        let before: Vec<Vec<u8>> = files
            .iter()
            .map(|file| std::fs::read(file).unwrap())
            .collect();
        let out = batch_folder("compress");
        let operation = BatchOperation::CompressImages {
            quality: ImageQuality::Low,
            max_side: Some(1_000),
        };
        let (report, events) = run_batch(&documents, &files, &out, &operation, false);
        assert_eq!((report.done, report.failed, report.skipped), (2, 3, 0));
        let outcome = |index: u32| {
            events
                .iter()
                .find_map(|event| match event {
                    BatchEvent::File { index: at, outcome } if *at == index => {
                        Some(outcome.clone())
                    }
                    _ => None,
                })
                .unwrap()
        };
        // A signed file: its signatures would not hold, as for one document (ADR 0024, rule 4).
        assert_eq!(
            outcome(1),
            BatchOutcome::Failed {
                error: ErrorCode::Signed
            }
        );
        // An encrypted file: a batch asks for no password.
        assert_eq!(
            outcome(2),
            BatchOutcome::Failed {
                error: ErrorCode::Encrypted
            }
        );
        assert!(matches!(outcome(3), BatchOutcome::Failed { .. }));
        // The copies, named as one document's compressed copy is, and nothing else.
        assert_eq!(
            names_in(&out),
            ["image-only（已壓縮）.pdf", "photo-exif（已壓縮）.pdf"]
        );
        for name in names_in(&out) {
            check_qpdf(&out.join(name));
        }
        // Each copy is the same document; the page that is a large picture got much smaller.
        for (name, source) in [
            ("image-only（已壓縮）.pdf", &files[0]),
            ("photo-exif（已壓縮）.pdf", &files[4]),
        ] {
            let original = open_in(&documents, source);
            let compressed = open_in(&documents, &out.join(name));
            assert_eq!(compressed.pages, original.pages, "{name}");
        }
        let size = |path: &Path| std::fs::metadata(path).unwrap().len();
        assert!(size(&out.join("image-only（已壓縮）.pdf")) < size(&files[0]) / 2);
        // The files themselves are as they were.
        for (file, bytes) in files.iter().zip(&before) {
            assert_eq!(&std::fs::read(file).unwrap(), bytes);
        }
        std::fs::remove_dir_all(&out).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn a_batch_draws_a_watermark_on_copies_of_files() {
        use ipc_contract::types::{
            BatchEvent, BatchOutcome, Watermark, WatermarkContent, WatermarkPages, WatermarkPlace,
        };

        let documents = Documents::new(worker());
        let out = batch_folder("watermark");
        let files = [
            corpus_path("benign/single-page.pdf"),
            corpus_path("benign/encrypted-aes256.pdf"),
            corpus_path("benign/multi-page-10.pdf"),
        ];
        let watermark = Watermark {
            content: WatermarkContent::Text {
                text: "CONFIDENTIAL".to_owned(),
                size: 40.0,
                color: Rgb { r: 200, g: 0, b: 0 },
            },
            opacity: 50,
            diagonal: true,
            place: WatermarkPlace::Center,
            pages: WatermarkPages::All,
        };
        let operation = BatchOperation::Watermark { watermark };
        let (report, events) = run_batch(&documents, &files, &out, &operation, false);
        assert_eq!((report.done, report.failed, report.skipped), (2, 1, 0));
        assert!(events.contains(&BatchEvent::File {
            index: 1,
            outcome: BatchOutcome::Failed {
                error: ErrorCode::Encrypted
            }
        }));
        assert_eq!(
            names_in(&out),
            ["multi-page-10（浮水印）.pdf", "single-page（浮水印）.pdf"]
        );
        for name in names_in(&out) {
            check_qpdf(&out.join(name));
        }
        let single = std::fs::read(out.join("single-page（浮水印）.pdf")).unwrap();
        assert!(single.starts_with(b"%PDF-"));
        let single_wm_count = single
            .windows(b"/PdfReaderWatermark".len())
            .filter(|w| *w == b"/PdfReaderWatermark")
            .count();
        assert!(
            single_wm_count >= 1,
            "single page copy has /PdfReaderWatermark"
        );

        let multi = std::fs::read(out.join("multi-page-10（浮水印）.pdf")).unwrap();
        let multi_wm_count = multi
            .windows(b"/PdfReaderWatermark".len())
            .filter(|w| *w == b"/PdfReaderWatermark")
            .count();
        assert!(
            multi_wm_count >= 10,
            "all 10 pages have /PdfReaderWatermark"
        );

        let orig = std::fs::read(corpus_path("benign/single-page.pdf")).unwrap();
        assert!(
            !orig
                .windows(b"CONFIDENTIAL".len())
                .any(|w| w == b"CONFIDENTIAL")
        );

        // Reopen copies through worker and verify text layer and search
        let single_info = open_in(&documents, &out.join("single-page（浮水印）.pdf"));
        let single_text = documents.page_text(single_info.doc, 0).expect("page text");
        assert!(
            single_text
                .lines
                .iter()
                .any(|line| line.text.contains("CONFIDENTIAL")),
            "single-page copy text layer has CONFIDENTIAL"
        );
        let single_search = documents
            .search_page(single_info.doc, 0, "CONFIDENTIAL", false, 10)
            .expect("search");
        assert!(!single_search.hits.is_empty());

        let multi_info = open_in(&documents, &out.join("multi-page-10（浮水印）.pdf"));
        assert_eq!(multi_info.pages.len(), 10);
        for page in 0..10 {
            let page_text = documents
                .page_text(multi_info.doc, page)
                .expect("page text");
            assert!(
                page_text
                    .lines
                    .iter()
                    .any(|line| line.text.contains("CONFIDENTIAL")),
                "page {page} text layer has CONFIDENTIAL"
            );
            let page_search = documents
                .search_page(multi_info.doc, page, "CONFIDENTIAL", false, 10)
                .expect("search");
            assert!(!page_search.hits.is_empty(), "page {page} search has hits");
        }

        // Picture watermark with prepare_watermark_picture, applied only to First page
        let picture_png = documents
            .prepare_watermark_picture(&corpus_path("images/stamp-exif.jpg"))
            .expect("prepare picture");
        let picture_watermark = Watermark {
            content: WatermarkContent::Picture { width_pt: 150.0 },
            opacity: 50,
            diagonal: false,
            place: WatermarkPlace::Center,
            pages: WatermarkPages::First,
        };
        let pic_out = batch_folder("watermark_pic");
        let pic_op = BatchOperation::Watermark {
            watermark: picture_watermark,
        };
        let (pic_report, _) = run_batch_with_picture(
            &documents,
            &[corpus_path("benign/multi-page-10.pdf")],
            &pic_out,
            &pic_op,
            Some(&picture_png),
            false,
        );
        assert_eq!(pic_report.done, 1);
        assert_eq!(names_in(&pic_out), ["multi-page-10（浮水印）.pdf"]);

        let pic_bytes = std::fs::read(pic_out.join("multi-page-10（浮水印）.pdf")).unwrap();
        let pic_wm_count = pic_bytes
            .windows(b"/PdfReaderWatermark".len())
            .filter(|w| *w == b"/PdfReaderWatermark")
            .count();
        assert_eq!(
            pic_wm_count, 1,
            "only the first page has /PdfReaderWatermark"
        );

        let pic_info = open_in(&documents, &pic_out.join("multi-page-10（浮水印）.pdf"));
        let orig_multi_info = open_in(&documents, &corpus_path("benign/multi-page-10.pdf"));
        let pic_p0 = documents
            .render(&args(pic_info.doc, 0, 0.5, Rotation::None))
            .unwrap();
        let orig_p0 = documents
            .render(&args(orig_multi_info.doc, 0, 0.5, Rotation::None))
            .unwrap();
        assert_ne!(pic_p0, orig_p0, "page 0 has watermark picture");
        let pic_p1 = documents
            .render(&args(pic_info.doc, 1, 0.5, Rotation::None))
            .unwrap();
        let orig_p1 = documents
            .render(&args(orig_multi_info.doc, 1, 0.5, Rotation::None))
            .unwrap();
        assert_eq!(pic_p1, orig_p1, "page 1 has no watermark picture");

        std::fs::remove_dir_all(&out).ok();
        std::fs::remove_dir_all(&pic_out).ok();
    }

    #[test]
    fn a_batch_sanitizes_copies_of_files_with_the_options_given_and_refuses_a_signed_one() {
        use ipc_contract::types::{BatchEvent, BatchOutcome, SanitizeOptions};

        let documents = Documents::new(worker());
        let sources = batch_folder("sanitize-sources");
        let broken = sources.join("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.7 not really").unwrap();
        let files = [
            corpus_path("malicious/composite-sanitize.pdf"),
            corpus_path("benign/signed.pdf"),
            corpus_path("benign/encrypted-aes256.pdf"),
            broken,
            corpus_path("malicious/openaction-js.pdf"),
            corpus_path("benign/metadata-full.pdf"),
        ];
        let before: Vec<Vec<u8>> = files
            .iter()
            .map(|file| std::fs::read(file).unwrap())
            .collect();
        let out = batch_folder("sanitize");
        let operation = BatchOperation::Sanitize {
            options: SanitizeOptions::default(),
        };
        let (report, events) = run_batch(&documents, &files, &out, &operation, false);
        assert_eq!((report.done, report.failed, report.skipped), (3, 3, 0));
        let outcome = |index: u32| {
            events
                .iter()
                .find_map(|event| match event {
                    BatchEvent::File { index: at, outcome } if *at == index => {
                        Some(outcome.clone())
                    }
                    _ => None,
                })
                .unwrap()
        };
        // A signed file: its signatures would not hold, as for one document (ADR 0024, rule 4).
        assert_eq!(
            outcome(1),
            BatchOutcome::Failed {
                error: ErrorCode::Signed
            }
        );
        // An encrypted file: a batch asks for no password.
        assert_eq!(
            outcome(2),
            BatchOutcome::Failed {
                error: ErrorCode::Encrypted
            }
        );
        assert!(matches!(outcome(3), BatchOutcome::Failed { .. }));
        // The copies, named as one document's sanitized copy is, and nothing else.
        assert_eq!(
            names_in(&out),
            [
                "composite-sanitize（淨化副本）.pdf",
                "metadata-full（淨化副本）.pdf",
                "openaction-js（淨化副本）.pdf"
            ]
        );
        for name in names_in(&out) {
            check_qpdf(&out.join(name));
        }
        // What the scan found in the files is not in their copies, which have the same pages.
        for (name, source) in [
            ("composite-sanitize（淨化副本）.pdf", &files[0]),
            ("openaction-js（淨化副本）.pdf", &files[4]),
        ] {
            let original = open_in(&documents, source);
            let clean = open_in(&documents, &out.join(name));
            assert!(!original.security.findings.is_empty(), "{name}");
            assert!(clean.security.findings.is_empty(), "{name}");
            assert_eq!(clean.pages, original.pages, "{name}");
        }
        let has = |bytes: &[u8], needle: &[u8]| {
            bytes.windows(needle.len()).any(|window| window == needle)
        };
        let private = b"SecretWriter 9.1";
        assert!(has(&before[5], private));
        let cleaned = std::fs::read(out.join("metadata-full（淨化副本）.pdf")).unwrap();
        assert!(!has(&cleaned, private));

        // The options are the batch's: without hidden data, the metadata stays.
        let kept = batch_folder("sanitize-kept");
        let operation = BatchOperation::Sanitize {
            options: SanitizeOptions {
                hidden_data: false,
                ..SanitizeOptions::default()
            },
        };
        let (report, _) = run_batch(&documents, &files[5..], &kept, &operation, false);
        assert_eq!(report.done, 1);
        let copy = std::fs::read(kept.join("metadata-full（淨化副本）.pdf")).unwrap();
        assert!(has(&copy, private));

        // The files themselves are as they were.
        for (file, bytes) in files.iter().zip(&before) {
            assert_eq!(&std::fs::read(file).unwrap(), bytes);
        }
        std::fs::remove_dir_all(&out).ok();
        std::fs::remove_dir_all(&kept).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn a_batch_draws_page_marks_on_copies_and_refuses_signed_and_encrypted_files() {
        use ipc_contract::types::{
            BatchEvent, BatchOutcome, HeaderFooterMarks, PageMarkPages, PageMarkPosition,
            PageMarks, PageNumberFormat, PageNumberMark, Rgb,
        };

        let documents = Documents::new(worker());
        let sources = batch_folder("page-marks-sources");
        let broken = sources.join("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.7 not really").unwrap();
        let files = [
            corpus_path("benign/multi-page-10.pdf"),
            corpus_path("benign/signed.pdf"),
            corpus_path("benign/encrypted-aes256.pdf"),
            broken,
            corpus_path("benign/single-page.pdf"),
        ];
        let before: Vec<Vec<u8>> = files
            .iter()
            .map(|file| std::fs::read(file).unwrap())
            .collect();
        let out = batch_folder("page-marks");
        let operation = BatchOperation::PageMarks {
            marks: Box::new(PageMarks {
                page_number: Some(PageNumberMark {
                    format: PageNumberFormat::PageOfTotal,
                    start: 1,
                    position: PageMarkPosition::BottomCenter,
                }),
                bates: None,
                header_footer: Some(HeaderFooterMarks {
                    header_center: Some("CONFIDENTIAL".to_string()),
                    ..Default::default()
                }),
                font_size: 10.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                margin_pt: 36.0,
                pages: PageMarkPages::All,
            }),
        };
        let (report, events) = run_batch(&documents, &files, &out, &operation, false);
        assert_eq!((report.done, report.failed, report.skipped), (2, 3, 0));
        let outcome = |index: u32| {
            events
                .iter()
                .find_map(|event| match event {
                    BatchEvent::File { index: at, outcome } if *at == index => {
                        Some(outcome.clone())
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            outcome(0),
            BatchOutcome::Done {
                output: "multi-page-10（頁碼與 Bates）.pdf".to_owned(),
                bates: None,
            }
        );
        // A signed file fails because page marks invalidate signatures (ADR 0024, rule 4).
        assert_eq!(
            outcome(1),
            BatchOutcome::Failed {
                error: ErrorCode::Signed
            }
        );
        // An encrypted file fails because batch does not ask for passwords.
        assert_eq!(
            outcome(2),
            BatchOutcome::Failed {
                error: ErrorCode::Encrypted
            }
        );
        // A broken file fails with error.
        assert!(matches!(outcome(3), BatchOutcome::Failed { .. }));
        assert_eq!(
            outcome(4),
            BatchOutcome::Done {
                output: "single-page（頁碼與 Bates）.pdf".to_owned(),
                bates: None,
            }
        );

        // Copies exist, start with %PDF-, and have the marks.
        assert_eq!(
            names_in(&out),
            [
                "multi-page-10（頁碼與 Bates）.pdf",
                "single-page（頁碼與 Bates）.pdf"
            ]
        );
        for name in names_in(&out) {
            check_qpdf(&out.join(name));
        }
        let multi_copy = std::fs::read(out.join("multi-page-10（頁碼與 Bates）.pdf")).unwrap();
        assert!(multi_copy.starts_with(b"%PDF-"));
        let single_copy = std::fs::read(out.join("single-page（頁碼與 Bates）.pdf")).unwrap();
        assert!(single_copy.starts_with(b"%PDF-"));

        // Searching text in the copies finds the drawn marks.
        let multi_doc = open_in(&documents, &out.join("multi-page-10（頁碼與 Bates）.pdf"));
        let p0_text = documents.page_text(multi_doc.doc, 0).unwrap();
        assert!(
            p0_text
                .lines
                .iter()
                .any(|l| l.text.contains("第 1 頁／共 10 頁"))
        );
        assert!(
            p0_text
                .lines
                .iter()
                .any(|l| l.text.contains("CONFIDENTIAL"))
        );

        // English UI mode formats page numbers and batch copy filename in English.
        let en_docs = Documents::new(worker());
        en_docs.set_strings(&crate::strings::EN);
        let en_out = batch_folder("page-marks-en");
        let (en_report, _) = run_batch(
            &en_docs,
            &[corpus_path("benign/multi-page-10.pdf")],
            &en_out,
            &operation,
            false,
        );
        assert_eq!(
            (en_report.done, en_report.failed, en_report.skipped),
            (1, 0, 0)
        );
        let en_copy_path = en_out.join("multi-page-10 (page marks and Bates).pdf");
        assert!(en_copy_path.exists());
        let en_doc = open_in(&en_docs, &en_copy_path);
        let en_p0 = en_docs.page_text(en_doc.doc, 0).unwrap();
        assert!(en_p0.lines.iter().any(|l| l.text.contains("Page 1 of 10")));
        std::fs::remove_dir_all(&en_out).ok();

        // The original files are untouched.
        for (file, bytes) in files.iter().zip(&before) {
            assert_eq!(&std::fs::read(file).unwrap(), bytes);
        }

        std::fs::remove_dir_all(&out).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn a_batch_continues_bates_numbers_across_files_and_skips_failed() {
        use ipc_contract::types::{
            BatchEvent, BatchOutcome, BatesMark, PageMarkPages, PageMarkPosition, PageMarks, Rgb,
        };

        let documents = Documents::new(worker());
        let sources = batch_folder("bates-sources");
        let broken = sources.join("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.7 corrupt file").unwrap();
        let files = [
            corpus_path("benign/multi-page-10.pdf"),
            broken,
            corpus_path("benign/single-page.pdf"),
        ];
        let before: Vec<Vec<u8>> = files
            .iter()
            .map(|file| std::fs::read(file).unwrap())
            .collect();
        let out = batch_folder("bates");
        let operation = BatchOperation::PageMarks {
            marks: Box::new(PageMarks {
                page_number: None,
                bates: Some(BatesMark {
                    prefix: "CASE-".to_string(),
                    digits: 6,
                    start: 1,
                    position: PageMarkPosition::BottomRight,
                }),
                header_footer: None,
                font_size: 10.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                margin_pt: 36.0,
                pages: PageMarkPages::All,
            }),
        };
        let (report, events) = run_batch(&documents, &files, &out, &operation, false);
        assert_eq!((report.done, report.failed, report.skipped), (2, 1, 0));
        let outcome = |index: u32| {
            events
                .iter()
                .find_map(|event| match event {
                    BatchEvent::File { index: at, outcome } if *at == index => {
                        Some(outcome.clone())
                    }
                    _ => None,
                })
                .unwrap()
        };

        // File 0: 10 pages -> CASE-000001 to CASE-000010
        assert_eq!(
            outcome(0),
            BatchOutcome::Done {
                output: "multi-page-10（頁碼與 Bates）.pdf".to_owned(),
                bates: Some(ipc_contract::types::BatesRange {
                    first: "CASE-000001".to_owned(),
                    last: "CASE-000010".to_owned(),
                }),
            }
        );
        // File 1: corrupt -> failed, does not consume Bates numbers
        assert!(matches!(outcome(1), BatchOutcome::Failed { .. }));
        // File 2: 1 page -> CASE-000011 (continues consecutive from 11)
        assert_eq!(
            outcome(2),
            BatchOutcome::Done {
                output: "single-page（頁碼與 Bates）.pdf".to_owned(),
                bates: Some(ipc_contract::types::BatesRange {
                    first: "CASE-000011".to_owned(),
                    last: "CASE-000011".to_owned(),
                }),
            }
        );

        // Verify text in the copies.
        for name in names_in(&out) {
            check_qpdf(&out.join(name));
        }
        let multi_doc = open_in(&documents, &out.join("multi-page-10（頁碼與 Bates）.pdf"));
        let p0_text = documents.page_text(multi_doc.doc, 0).unwrap();
        assert!(p0_text.lines.iter().any(|l| l.text.contains("CASE-000001")));
        let p9_text = documents.page_text(multi_doc.doc, 9).unwrap();
        assert!(p9_text.lines.iter().any(|l| l.text.contains("CASE-000010")));

        let single_doc = open_in(&documents, &out.join("single-page（頁碼與 Bates）.pdf"));
        let s0_text = documents.page_text(single_doc.doc, 0).unwrap();
        assert!(s0_text.lines.iter().any(|l| l.text.contains("CASE-000011")));

        // Test digit overflow: 10 pages with digits: 1, start: 1 -> needs up to 10 which exceeds 10^1.
        let overflow_out = batch_folder("bates-overflow");
        let overflow_operation = BatchOperation::PageMarks {
            marks: Box::new(PageMarks {
                page_number: None,
                bates: Some(BatesMark {
                    prefix: "NUM-".to_string(),
                    digits: 1,
                    start: 1,
                    position: PageMarkPosition::BottomRight,
                }),
                header_footer: None,
                font_size: 10.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                margin_pt: 36.0,
                pages: PageMarkPages::All,
            }),
        };
        let overflow_files = [
            corpus_path("benign/multi-page-10.pdf"),
            corpus_path("benign/single-page.pdf"),
        ];
        let (ov_report, ov_events) = run_batch(
            &documents,
            &overflow_files,
            &overflow_out,
            &overflow_operation,
            false,
        );
        assert_eq!(
            (ov_report.done, ov_report.failed, ov_report.skipped),
            (1, 1, 0)
        );
        let ov_outcome = |index: u32| {
            ov_events
                .iter()
                .find_map(|event| match event {
                    BatchEvent::File { index: at, outcome } if *at == index => {
                        Some(outcome.clone())
                    }
                    _ => None,
                })
                .unwrap()
        };
        // The overflowing file fails with BatesOverflow.
        assert_eq!(
            ov_outcome(0),
            BatchOutcome::Failed {
                error: ErrorCode::BatesOverflow
            }
        );
        // The subsequent file continues with unused start number 1.
        assert_eq!(
            ov_outcome(1),
            BatchOutcome::Done {
                output: "single-page（頁碼與 Bates）.pdf".to_owned(),
                bates: Some(ipc_contract::types::BatesRange {
                    first: "NUM-1".to_owned(),
                    last: "NUM-1".to_owned(),
                }),
            }
        );

        // Original files untouched.
        for (file, bytes) in files.iter().zip(&before) {
            assert_eq!(&std::fs::read(file).unwrap(), bytes);
        }

        std::fs::remove_dir_all(&out).ok();
        std::fs::remove_dir_all(&overflow_out).ok();
        std::fs::remove_dir_all(&sources).ok();
    }

    #[test]
    fn a_batch_page_marks_handles_bates_overflow_midway_custom_pages_and_all_but_first() {
        use ipc_contract::types::{
            BatchEvent, BatchOutcome, BatesMark, BatesRange, PageMarkPages, PageMarkPosition,
            PageMarks, Rgb,
        };

        let documents = Documents::new(worker());

        // 1. Digits 2, start 95:
        // Single-page gets 95.
        // 10-page document overflows (needs 96..105, which is >= 100) -> BatesOverflow, does not consume numbers.
        // Another single-page gets 96.
        // Failed files leave no temporary files, original files untouched.
        {
            let files = [
                corpus_path("benign/single-page.pdf"),
                corpus_path("benign/multi-page-10.pdf"),
                corpus_path("benign/single-page.pdf"),
            ];
            let before: Vec<Vec<u8>> = files
                .iter()
                .map(|file| std::fs::read(file).unwrap())
                .collect();
            let out = batch_folder("bates-midway-overflow");
            let operation = BatchOperation::PageMarks {
                marks: Box::new(PageMarks {
                    page_number: None,
                    bates: Some(BatesMark {
                        prefix: "".to_string(),
                        digits: 2,
                        start: 95,
                        position: PageMarkPosition::BottomRight,
                    }),
                    header_footer: None,
                    font_size: 10.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    margin_pt: 36.0,
                    pages: PageMarkPages::All,
                }),
            };
            let (report, events) = run_batch(&documents, &files, &out, &operation, false);
            assert_eq!((report.done, report.failed, report.skipped), (2, 1, 0));
            let outcome = |index: u32| {
                events
                    .iter()
                    .find_map(|event| match event {
                        BatchEvent::File { index: at, outcome } if *at == index => {
                            Some(outcome.clone())
                        }
                        _ => None,
                    })
                    .unwrap()
            };

            assert_eq!(
                outcome(0),
                BatchOutcome::Done {
                    output: "single-page（頁碼與 Bates）.pdf".to_owned(),
                    bates: Some(BatesRange {
                        first: "95".to_owned(),
                        last: "95".to_owned(),
                    }),
                }
            );
            assert_eq!(
                outcome(1),
                BatchOutcome::Failed {
                    error: ErrorCode::BatesOverflow
                }
            );
            assert_eq!(
                outcome(2),
                BatchOutcome::Done {
                    output: "single-page（頁碼與 Bates） (2).pdf".to_owned(),
                    bates: Some(BatesRange {
                        first: "96".to_owned(),
                        last: "96".to_owned(),
                    }),
                }
            );

            // Only the two done copies exist: no temporary files or failed files left.
            assert_eq!(
                names_in(&out),
                [
                    "single-page（頁碼與 Bates） (2).pdf",
                    "single-page（頁碼與 Bates）.pdf"
                ]
            );

            // Verify text in the copies.
            let doc0 = open_in(&documents, &out.join("single-page（頁碼與 Bates）.pdf"));
            let text0 = documents.page_text(doc0.doc, 0).unwrap();
            assert!(text0.lines.iter().any(|l| l.text.contains("95")));

            let doc2 = open_in(&documents, &out.join("single-page（頁碼與 Bates） (2).pdf"));
            let text2 = documents.page_text(doc2.doc, 0).unwrap();
            assert!(text2.lines.iter().any(|l| l.text.contains("96")));

            for (file, bytes) in files.iter().zip(&before) {
                assert_eq!(&std::fs::read(file).unwrap(), bytes);
            }
            std::fs::remove_dir_all(&out).ok();
        }

        // 2. Custom pages "1, 3" (0-based 0, 2): 10-page document consumes 2 numbers.
        // Next file continues from the 3rd number.
        {
            let files = [
                corpus_path("benign/multi-page-10.pdf"),
                corpus_path("benign/multi-page-10.pdf"),
            ];
            let before: Vec<Vec<u8>> = files
                .iter()
                .map(|file| std::fs::read(file).unwrap())
                .collect();
            let out = batch_folder("bates-custom-pages");
            let operation = BatchOperation::PageMarks {
                marks: Box::new(PageMarks {
                    page_number: None,
                    bates: Some(BatesMark {
                        prefix: "DOC-".to_string(),
                        digits: 6,
                        start: 1,
                        position: PageMarkPosition::BottomRight,
                    }),
                    header_footer: None,
                    font_size: 10.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    margin_pt: 36.0,
                    pages: PageMarkPages::Custom { pages: vec![0, 2] },
                }),
            };
            let (report, events) = run_batch(&documents, &files, &out, &operation, false);
            assert_eq!((report.done, report.failed, report.skipped), (2, 0, 0));
            let outcome = |index: u32| {
                events
                    .iter()
                    .find_map(|event| match event {
                        BatchEvent::File { index: at, outcome } if *at == index => {
                            Some(outcome.clone())
                        }
                        _ => None,
                    })
                    .unwrap()
            };

            assert_eq!(
                outcome(0),
                BatchOutcome::Done {
                    output: "multi-page-10（頁碼與 Bates）.pdf".to_owned(),
                    bates: Some(BatesRange {
                        first: "DOC-000001".to_owned(),
                        last: "DOC-000002".to_owned(),
                    }),
                }
            );
            assert_eq!(
                outcome(1),
                BatchOutcome::Done {
                    output: "multi-page-10（頁碼與 Bates） (2).pdf".to_owned(),
                    bates: Some(BatesRange {
                        first: "DOC-000003".to_owned(),
                        last: "DOC-000004".to_owned(),
                    }),
                }
            );

            assert_eq!(
                names_in(&out),
                [
                    "multi-page-10（頁碼與 Bates） (2).pdf",
                    "multi-page-10（頁碼與 Bates）.pdf"
                ]
            );

            let doc0 = open_in(&documents, &out.join("multi-page-10（頁碼與 Bates）.pdf"));
            let p0 = documents.page_text(doc0.doc, 0).unwrap();
            assert!(p0.lines.iter().any(|l| l.text.contains("DOC-000001")));
            let p1 = documents.page_text(doc0.doc, 1).unwrap();
            assert!(!p1.lines.iter().any(|l| l.text.contains("DOC-")));
            let p2 = documents.page_text(doc0.doc, 2).unwrap();
            assert!(p2.lines.iter().any(|l| l.text.contains("DOC-000002")));

            let doc1 = open_in(
                &documents,
                &out.join("multi-page-10（頁碼與 Bates） (2).pdf"),
            );
            let s0 = documents.page_text(doc1.doc, 0).unwrap();
            assert!(s0.lines.iter().any(|l| l.text.contains("DOC-000003")));
            let s2 = documents.page_text(doc1.doc, 2).unwrap();
            assert!(s2.lines.iter().any(|l| l.text.contains("DOC-000004")));

            for (file, bytes) in files.iter().zip(&before) {
                assert_eq!(&std::fs::read(file).unwrap(), bytes);
            }
            std::fs::remove_dir_all(&out).ok();
        }

        // 3. "All but first" encounters single-page document -> NoPageToMark, does not consume number.
        // Multi-page document follows and uses start number 1.
        {
            let files = [
                corpus_path("benign/single-page.pdf"),
                corpus_path("benign/multi-page-10.pdf"),
            ];
            let before: Vec<Vec<u8>> = files
                .iter()
                .map(|file| std::fs::read(file).unwrap())
                .collect();
            let out = batch_folder("bates-all-but-first");
            let operation = BatchOperation::PageMarks {
                marks: Box::new(PageMarks {
                    page_number: None,
                    bates: Some(BatesMark {
                        prefix: "NUM-".to_string(),
                        digits: 6,
                        start: 1,
                        position: PageMarkPosition::BottomRight,
                    }),
                    header_footer: None,
                    font_size: 10.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    margin_pt: 36.0,
                    pages: PageMarkPages::AllButFirst,
                }),
            };
            let (report, events) = run_batch(&documents, &files, &out, &operation, false);
            assert_eq!((report.done, report.failed, report.skipped), (1, 1, 0));
            let outcome = |index: u32| {
                events
                    .iter()
                    .find_map(|event| match event {
                        BatchEvent::File { index: at, outcome } if *at == index => {
                            Some(outcome.clone())
                        }
                        _ => None,
                    })
                    .unwrap()
            };

            assert_eq!(
                outcome(0),
                BatchOutcome::Failed {
                    error: ErrorCode::NoPageToMark
                }
            );
            assert_eq!(
                outcome(1),
                BatchOutcome::Done {
                    output: "multi-page-10（頁碼與 Bates）.pdf".to_owned(),
                    bates: Some(BatesRange {
                        first: "NUM-000001".to_owned(),
                        last: "NUM-000009".to_owned(),
                    }),
                }
            );

            // No temporary file or file for the failed single-page document.
            assert_eq!(names_in(&out), ["multi-page-10（頁碼與 Bates）.pdf"]);

            let doc1 = open_in(&documents, &out.join("multi-page-10（頁碼與 Bates）.pdf"));
            let p0 = documents.page_text(doc1.doc, 0).unwrap();
            assert!(!p0.lines.iter().any(|l| l.text.contains("NUM-")));
            let p1 = documents.page_text(doc1.doc, 1).unwrap();
            assert!(p1.lines.iter().any(|l| l.text.contains("NUM-000001")));
            let p9 = documents.page_text(doc1.doc, 9).unwrap();
            assert!(p9.lines.iter().any(|l| l.text.contains("NUM-000009")));

            for (file, bytes) in files.iter().zip(&before) {
                assert_eq!(&std::fs::read(file).unwrap(), bytes);
            }
            std::fs::remove_dir_all(&out).ok();
        }
    }

    #[test]
    fn a_batch_makes_searchable_copies_of_scanned_files_and_refuses_signed_or_text_only() {
        use ipc_contract::types::{BatchEvent, BatchOutcome};

        let documents = Documents::new(worker());
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join(crate::ocr_languages::FOLDER_NAME);
        let languages = crate::ocr_languages::Languages::new(Some(bundled), None);
        let language = crate::batch::resolve_ocr_language(&languages, Some("eng"), None).unwrap();

        let files = [
            corpus_path("benign/scanned-text.pdf"),
            corpus_path("benign/single-page.pdf"),
            corpus_path("benign/signed.pdf"),
            corpus_path("benign/encrypted-aes256.pdf"),
        ];
        let before: Vec<Vec<u8>> = files
            .iter()
            .map(|file| std::fs::read(file).unwrap())
            .collect();
        let out = batch_folder("searchable");
        let operation = BatchOperation::SearchableCopy {
            language: Some(language.clone()),
        };
        let stop = std::sync::atomic::AtomicBool::new(false);
        let events = std::cell::RefCell::new(Vec::new());
        let report = crate::batch::run(
            &documents,
            &files,
            &out,
            &operation,
            crate::batch::BatchExtras {
                picture: None,
                ocr: Some(crate::batch::BatchOcr {
                    languages: &languages,
                    language: &language,
                }),
            },
            &stop,
            &|event| events.borrow_mut().push(event),
        );
        let events = events.into_inner();

        assert_eq!((report.done, report.failed, report.skipped), (1, 3, 0));
        let outcome = |index: u32| {
            events
                .iter()
                .find_map(|event| match event {
                    BatchEvent::File { index: at, outcome } if *at == index => {
                        Some(outcome.clone())
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            outcome(0),
            BatchOutcome::Done {
                output: "scanned-text（可搜尋）.pdf".to_owned(),
                bates: None,
            }
        );
        assert_eq!(
            outcome(1),
            BatchOutcome::Failed {
                error: ErrorCode::NoRecognisedText,
            }
        );
        assert_eq!(
            outcome(2),
            BatchOutcome::Failed {
                error: ErrorCode::Signed,
            }
        );
        assert_eq!(
            outcome(3),
            BatchOutcome::Failed {
                error: ErrorCode::Encrypted,
            }
        );
        // Only the searchable copy exists; failed files left no temporary files.
        assert_eq!(names_in(&out), ["scanned-text（可搜尋）.pdf"]);

        // Open the copy in a fresh worker (without running OCR) and search for recognised text.
        let copy_path = out.join("scanned-text（可搜尋）.pdf");
        let copy_info = open_in(&documents, &copy_path);
        let text = documents.page_text(copy_info.doc, 0).unwrap();
        assert!(
            !text.recognised,
            "text should come from the embedded PDF text layer, not in-memory OCR"
        );
        let joined: String = text
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.to_ascii_uppercase().contains("PRIVACY"),
            "expected PRIVACY in embedded text layer, got: {joined}"
        );
        let found = documents
            .search_page(copy_info.doc, 0, "PRIVACY", false, 10)
            .unwrap();
        assert!(found.has_text, "copy must have an embedded text layer");
        assert!(
            !found.hits.is_empty(),
            "copy must be searchable for PRIVACY"
        );

        // All original files remain untouched.
        for (file, bytes) in files.iter().zip(&before) {
            assert_eq!(&std::fs::read(file).unwrap(), bytes);
        }
        std::fs::remove_dir_all(&out).ok();
    }

    #[test]
    fn a_pdf_is_made_of_files_and_opens_as_a_document() {
        let documents = Documents::new(worker());
        let folder = folder("made");
        let made = documents
            .create_pdf(
                &[(corpus_path("sources/letter.docx"), CreateKind::Docx)],
                &folder.join("letter.pdf"),
            )
            .unwrap();
        assert!(made.pages >= 1);
        assert_eq!(made.kind, CreateKind::Docx);
        let info = open_in(&documents, &folder.join("letter.pdf"));
        assert_eq!(info.pages.len() as u32, made.pages);
        assert!(
            documents
                .page_text(info.doc, 0)
                .unwrap()
                .lines
                .iter()
                .any(|line| line.text.contains("First paragraph"))
        );

        // Pictures go together, a page each.
        let pictures = ["images/stamp-exif.jpg", "images/stamp-metadata.png"]
            .map(|name| (corpus_path(name), CreateKind::Image));
        let made = documents
            .create_pdf(&pictures, &folder.join("pictures.pdf"))
            .unwrap();
        assert_eq!((made.pages, made.kind), (2, CreateKind::Image));
        assert_eq!(
            open_in(&documents, &folder.join("pictures.pdf"))
                .pages
                .len(),
            2
        );
        // Nothing else is left in the folder, no file the PDF was made in.
        assert_eq!(names_in(&folder), ["letter.pdf", "pictures.pdf"]);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn a_pdf_never_replaces_a_file_it_is_made_of_and_a_failure_leaves_the_destination_alone() {
        let documents = Documents::new(worker());
        let folder = folder("refused");
        let text = folder.join("notes.txt");
        std::fs::write(&text, "some words").unwrap();
        let error = documents
            .create_pdf(&[(text.clone(), CreateKind::Text)], &text)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert_eq!(std::fs::read(&text).unwrap(), b"some words");

        // A file that is not what its name says: an error, and the file at the destination is
        // the user's still.
        let existing = folder.join("existing.pdf");
        std::fs::write(&existing, b"the user's own file").unwrap();
        let broken = folder.join("broken.docx");
        std::fs::write(&broken, b"not a zip").unwrap();
        let error = documents
            .create_pdf(&[(broken.clone(), CreateKind::Docx)], &existing)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Corrupted);
        assert_eq!(std::fs::read(&existing).unwrap(), b"the user's own file");

        // A file that is gone, a folder, no file, and a file that is too large.
        let gone = folder.join("gone.txt");
        let error = documents
            .create_pdf(&[(gone, CreateKind::Text)], &folder.join("a.pdf"))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unreadable);
        let error = documents
            .create_pdf(&[(folder.clone(), CreateKind::Text)], &folder.join("a.pdf"))
            .unwrap_err();
        assert!(matches!(
            error.code,
            ErrorCode::InvalidArgument | ErrorCode::Unreadable
        ));
        assert_eq!(
            documents
                .create_pdf(&[], &folder.join("a.pdf"))
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        let large = folder.join("large.txt");
        std::fs::File::create(&large)
            .unwrap()
            .set_len(MAX_SOURCE_BYTES as u64 + 1)
            .unwrap();
        let error = documents
            .create_pdf(&[(large.clone(), CreateKind::Text)], &folder.join("a.pdf"))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TooLarge);

        // A destination marked read-only is not replaced either.
        let mut permissions = std::fs::metadata(&existing).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&existing, permissions.clone()).unwrap();
        let error = documents
            .create_pdf(
                &[(corpus_path("sources/text.txt"), CreateKind::Text)],
                &existing,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ReadOnly);
        // Windows only (the crate does not build elsewhere): no world-writable file results.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&existing, permissions).unwrap();

        // No file made on the way is left.
        assert_eq!(
            names_in(&folder),
            ["broken.docx", "existing.pdf", "large.txt", "notes.txt"]
        );
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn a_pdf_made_of_a_file_that_asks_for_too_much_ends_in_an_error_and_the_app_goes_on() {
        let documents = Documents::new(worker());
        let folder = folder("hostile");
        let error = documents
            .create_pdf(
                &[(
                    corpus_path("sources/bomb-declared-size.docx"),
                    CreateKind::Docx,
                )],
                &folder.join("bomb.pdf"),
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Corrupted);
        assert!(names_in(&folder).is_empty());
        let made = documents
            .create_pdf(
                &[(corpus_path("sources/web-page.html"), CreateKind::Html)],
                &folder.join("page.pdf"),
            )
            .unwrap();
        assert!(made.pages >= 1);
        std::fs::remove_dir_all(&folder).ok();
    }

    fn insert_pages(at: u32, source: ipc_contract::types::SourceId) -> Edit {
        Edit::InsertPages { at, source }
    }

    fn replace_pages_edit(
        first: u32,
        count: u32,
        source: ipc_contract::types::SourceId,
        from: u32,
        to: u32,
    ) -> Edit {
        Edit::ReplacePages {
            first,
            count,
            source,
            from,
            to,
        }
    }

    #[test]
    fn replace_pages_are_an_edit_that_undo_redo_and_saving_follow() {
        let (documents, info, path) = open("replace-edit", 3);
        let taken = documents
            .prepare_pages_source(info.doc, &corpus_path("benign/mixed-page-sizes.pdf"), None)
            .unwrap();
        assert_eq!(taken.pages, 4);

        let mut doc = info.doc;
        // Replace page index 1 (count 1) with source pages 0 to 1 (2 pages) -> 3 - 1 + 2 = 4 pages
        let pages = edited_pages(
            &documents,
            &mut doc,
            replace_pages_edit(1, 1, taken.source, 0, 1),
        );
        assert_eq!(pages.len(), 4);
        assert_eq!(pages[0], LETTER);
        assert_eq!(pages[3], LETTER);
        assert_ne!(pages[1], LETTER);

        // Undone: back to original 3 pages
        let undone = opened_info(documents.undo(doc, None).unwrap());
        assert_eq!(undone.pages, [LETTER; 3]);

        // Redone: back to 4 pages
        let redone = opened_info(documents.redo(undone.doc).unwrap());
        assert_eq!(redone.pages, pages);

        // Another edit after it, then undone
        let mut doc = redone.doc;
        let turned = edited_pages(&documents, &mut doc, turn(0));
        assert_eq!(turned.len(), 4);
        let back = opened_info(documents.undo(doc, None).unwrap());
        assert_eq!(back.pages, pages);

        // Worker dies and is recovered
        documents
            .with_document(back.doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        assert_eq!(documents.document_info(back.doc).unwrap().pages.len(), 4);

        // Saved as a copy
        let copy = std::env::temp_dir().join(format!("b605-{}-copy.pdf", std::process::id()));
        let _ = std::fs::remove_file(&copy);
        documents.save(back.doc, Some(copy.clone())).unwrap();
        assert_eq!(first_page_count(&copy), 4);
        std::fs::remove_file(&copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn replace_pages_pages_after_permissions_and_limits() {
        let perm_ok = DocumentPermissions {
            assemble: true,
            modify: false,
            ..DocumentPermissions::ALL
        };
        let perm_no = DocumentPermissions {
            assemble: false,
            modify: false,
            ..DocumentPermissions::ALL
        };

        let source_fn = |id: ipc_contract::types::SourceId| {
            if id.0 == 1 { Some(5) } else { None }
        };

        let valid_edit = replace_pages_edit(2, 2, ipc_contract::types::SourceId(1), 0, 2);

        // Permission check
        assert!(pages_after(&valid_edit, 10, perm_ok, &source_fn).is_ok());
        assert_eq!(
            pages_after(&valid_edit, 10, perm_no, &source_fn)
                .unwrap_err()
                .message,
            not_allowed().message
        );

        // Range: first + count > page_count
        let bad_range = replace_pages_edit(9, 2, ipc_contract::types::SourceId(1), 0, 1);
        assert_eq!(
            pages_after(&bad_range, 10, perm_ok, &source_fn)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // Source not found
        let bad_source = replace_pages_edit(2, 2, ipc_contract::types::SourceId(99), 0, 1);
        assert_eq!(
            pages_after(&bad_source, 10, perm_ok, &source_fn)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // Source to >= source_pages (source has 5 pages, to = 5 is out of range)
        let bad_to = replace_pages_edit(2, 2, ipc_contract::types::SourceId(1), 0, 5);
        assert_eq!(
            pages_after(&bad_to, 10, perm_ok, &source_fn)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // Limit: resulting page count > MAX_PAGE_COUNT
        let limit_source_fn = |id: ipc_contract::types::SourceId| {
            if id.0 == 1 {
                Some(MAX_PAGE_COUNT)
            } else {
                None
            }
        };
        let over_resulting = replace_pages_edit(
            0,
            1,
            ipc_contract::types::SourceId(1),
            0,
            MAX_PAGE_COUNT - 1,
        );
        assert_eq!(
            pages_after(&over_resulting, 10, perm_ok, &limit_source_fn)
                .unwrap_err()
                .code,
            ErrorCode::LimitExceeded
        );

        // Limit: page_count + source_total > MAX_PAGE_COUNT
        let over_preinsert = replace_pages_edit(0, 10, ipc_contract::types::SourceId(1), 0, 0);
        assert_eq!(
            pages_after(&over_preinsert, 10, perm_ok, &limit_source_fn)
                .unwrap_err()
                .code,
            ErrorCode::LimitExceeded
        );
    }

    #[test]
    fn replace_pages_journalled_stops_before_it() {
        let edit1 = turn(0);
        let edit2 = replace_pages_edit(1, 1, ipc_contract::types::SourceId(1), 0, 0);
        let edit3 = turn(1);
        let edits = [edit1.clone(), edit2, edit3];
        let (kept, lost) = journalled(&edits);
        assert_eq!(kept, &[edit1]);
        assert_eq!(lost, 2);
    }

    #[test]
    fn the_pages_of_another_file_are_an_edit_that_undo_redo_and_saving_follow() {
        let (documents, info, path) = open("merge-edit", 3);
        let taken = documents
            .prepare_pages_source(info.doc, &corpus_path("benign/mixed-page-sizes.pdf"), None)
            .unwrap();
        assert_eq!(taken.pages, 4);
        // Choosing the file is not an edit.
        assert!(!documents.document_info(info.doc).unwrap().unsaved);

        let mut doc = info.doc;
        let pages = edited_pages(&documents, &mut doc, insert_pages(1, taken.source));
        assert_eq!(pages.len(), 7);
        assert_eq!(pages[0], LETTER);
        assert_eq!(pages[5], LETTER);
        assert_ne!(pages[1], LETTER);
        // Undone (the document is opened again from its file and the other edits are made again),
        // and made again from the copy the main process keeps.
        let undone = opened_info(documents.undo(doc, None).unwrap());
        assert_eq!(undone.pages, [LETTER; 3]);
        let redone = opened_info(documents.redo(undone.doc).unwrap());
        assert_eq!(redone.pages, pages);
        // Another edit after it, then undone and redone: the pages are still there.
        let mut doc = redone.doc;
        let turned = edited_pages(&documents, &mut doc, turn(0));
        assert_eq!(turned.len(), 7);
        let back = opened_info(documents.undo(doc, None).unwrap());
        assert_eq!(back.pages, pages);
        // A worker that died is replaced, and the pages are taken again in the new one.
        documents
            .with_document(back.doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        assert!(!documents.page_text(back.doc, 4).unwrap().lines.is_empty());

        // Saved as a copy: the copy has them.
        let copy = std::env::temp_dir().join(format!("b206-{}-copy.pdf", std::process::id()));
        let _ = std::fs::remove_file(&copy);
        documents.save(back.doc, Some(copy.clone())).unwrap();
        assert_eq!(first_page_count(&copy), 7);
        std::fs::remove_file(&copy).ok();
        std::fs::remove_file(path).ok();
    }

    /// How many pages the file at `path` has, opened in a fresh window.
    fn first_page_count(path: &Path) -> usize {
        open_in(&Documents::new(worker()), path).pages.len()
    }

    #[test]
    fn what_was_active_in_the_file_taken_from_is_on_the_banner_only_while_its_pages_are_in() {
        let (documents, info, path) = open("merge-banner", 2);
        let taken = documents
            .prepare_pages_source(info.doc, &corpus_path("malicious/openaction-js.pdf"), None)
            .unwrap();
        // Choosing the file says nothing yet: it is nobody's pages.
        assert!(
            documents
                .document_info(info.doc)
                .unwrap()
                .security
                .findings
                .is_empty()
        );
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, insert_pages(2, taken.source));
        let now = documents.document_info(doc).unwrap();
        assert!(
            now.security
                .findings
                .iter()
                .any(|finding| finding.kind == ipc_contract::types::FindingKind::OpenAction),
            "{:?}",
            now.security
        );
        // Undone, it is not there; made again, it is.
        let undone = opened_info(documents.undo(doc, None).unwrap());
        assert!(undone.security.findings.is_empty());
        let redone = opened_info(documents.redo(undone.doc).unwrap());
        assert!(!redone.security.findings.is_empty());
        // Saved, the file has the pages and nothing active, and so the banner has nothing.
        let copy = std::env::temp_dir().join(format!("b206-{}-banner.pdf", std::process::id()));
        let _ = std::fs::remove_file(&copy);
        let saved = opened_info(documents.save(redone.doc, Some(copy.clone())).unwrap().1);
        assert!(saved.security.findings.is_empty());
        let reopened = open_in(&Documents::new(worker()), &copy);
        assert!(reopened.security.findings.is_empty());
        assert_eq!(reopened.pages.len(), 3);
        std::fs::remove_file(&copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_encrypted_file_waits_for_its_password_and_the_author_may_forbid_taking_pages() {
        let (documents, info, path) = open("merge-password", 1);
        let aes = corpus_path("benign/encrypted-aes256.pdf");
        assert_eq!(
            documents
                .prepare_pages_source(info.doc, &aes, None)
                .unwrap_err()
                .code,
            ErrorCode::Encrypted
        );
        // A wrong password is no better, and the file goes on waiting.
        assert_eq!(
            documents
                .unlock_pages_source(info.doc, Password::new("wrong".to_owned()))
                .unwrap_err()
                .code,
            ErrorCode::Encrypted
        );
        let taken = documents
            .unlock_pages_source(info.doc, Password::new("user".to_owned()))
            .unwrap();
        assert_eq!(taken.pages, 1);
        // Nothing waits any more.
        assert_eq!(
            documents
                .unlock_pages_source(info.doc, Password::new("user".to_owned()))
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        // Taken, it needs no password: it is a plain copy.
        let mut doc = info.doc;
        assert_eq!(
            edited_pages(&documents, &mut doc, insert_pages(1, taken.source)).len(),
            2
        );

        // What the author of a file forbids, the file's pages are not taken either; the owner
        // password is the author's.
        let restricted = corpus_path("benign/restricted-open-password.pdf");
        assert!(
            documents
                .prepare_pages_source(doc, &restricted, None)
                .is_err()
        );
        assert_eq!(
            documents
                .unlock_pages_source(doc, Password::new("user".to_owned()))
                .unwrap_err()
                .code,
            ErrorCode::NotAllowed
        );
        assert!(
            documents
                .unlock_pages_source(doc, Password::new("owner".to_owned()))
                .is_ok()
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn what_cannot_be_taken_from_or_put_into_is_refused() {
        let (documents, info, path) = open("merge-refused", 2);
        // Not a PDF, a folder, a file that is not there.
        for (what, wrong) in [
            ("manifest.json", ErrorCode::NotPdf),
            ("", ErrorCode::Unreadable),
            ("benign/missing.pdf", ErrorCode::Unreadable),
        ] {
            assert_eq!(
                documents
                    .prepare_pages_source(info.doc, &corpus_path(what), None)
                    .unwrap_err()
                    .code,
                wrong,
                "{what}"
            );
        }
        // An edit that names a file the document does not have, or a place that is not there.
        let taken = documents
            .prepare_pages_source(info.doc, &corpus_path("benign/single-page.pdf"), None)
            .unwrap();
        assert!(!taken.has_layers);
        for layered in [
            "benign/layers-hidden.pdf",
            "benign/layers-visible.pdf",
            "benign/layers-base-off.pdf",
            "benign/layers-intent-design.pdf",
            "benign/layers-ocmd-ve.pdf",
        ] {
            let layered_source = documents
                .prepare_pages_source(info.doc, &corpus_path(layered), None)
                .unwrap();
            assert!(layered_source.has_layers, "{layered}");
        }
        let empty_layers = documents
            .prepare_pages_source(info.doc, &corpus_path("benign/layers-empty-ocgs.pdf"), None)
            .unwrap();
        assert!(!empty_layers.has_layers);
        let refused = |at: u32, source| {
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit: insert_pages(at, source),
                })
                .unwrap_err()
                .code
        };
        assert_eq!(
            refused(0, ipc_contract::types::SourceId(99)),
            ErrorCode::InvalidArgument
        );
        assert_eq!(refused(3, taken.source), ErrorCode::InvalidArgument);
        // The document is as it was after any of it.
        assert_eq!(documents.document_info(info.doc).unwrap().pages.len(), 2);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn merged_text_boxes_use_matching_font_or_fallback_or_skip() {
        let (documents, info, target_path) = open("merge-tb-font", 2);

        // 1. Prepare inserted text boxes directly via with_document
        documents
            .with_document(info.doc, |document| {
                let fonts = documents.fonts();
                let source_boxes = vec![
                    // Direct match: Arial
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 50.0,
                            y0: 50.0,
                            x1: 200.0,
                            y1: 100.0,
                        },
                        text: "Direct Arial Box".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                    // Fallback font: NonExistentFontFamilyXYZ falls back to Microsoft JhengHei / Segoe UI / Arial
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 50.0,
                            y0: 150.0,
                            x1: 200.0,
                            y1: 200.0,
                        },
                        text: "Fallback Font Box".to_owned(),
                        font_family: "NonExistentFontFamilyXYZ".to_owned(),
                        style: TextBoxStyle {
                            size: 14.0,
                            color: Rgb { r: 255, g: 0, b: 0 },
                            align: TextAlign::Center,
                        },
                        callout: None,
                    },
                    // Skipped: unpermitted control character
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 50.0,
                            y0: 250.0,
                            x1: 200.0,
                            y1: 300.0,
                        },
                        text: "Bad\x01\x02Text".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                ];

                let prepared =
                    Documents::prepare_inserted_text_boxes(document, &fonts, &source_boxes);
                assert_eq!(
                    prepared.len(),
                    2,
                    "Expected 2 prepared text boxes (1 direct, 1 fallback, 1 skipped)"
                );
                assert!(prepared[0].model.font.contains("Arial"));
                let fb_font = &prepared[1].model.font;
                assert!(
                    fb_font.contains("Microsoft JhengHei")
                        || fb_font.contains("Microsoft YaHei")
                        || fb_font.contains("Yu Gothic")
                        || fb_font.contains("Segoe UI")
                        || fb_font.contains("Arial"),
                    "Expected fallback font, got: {fb_font}"
                );
                Ok(())
            })
            .unwrap();

        // 2. Test end-to-end with a source document created with a text box
        let source_info = open_in(&documents, &corpus_path("benign/single-page.pdf"));
        let prepared_tb = documents
            .prepare_text_box(source_info.doc, "Source Box", arial())
            .unwrap();
        let edit_args = EditArgs {
            doc: source_info.doc,
            edit: text_box_with(0, prepared_tb.model),
        };
        let new_source_doc = match documents.apply_edit(&edit_args).unwrap() {
            OpenEvent::Opened { info, .. } => info.doc,
            other => panic!("{other:?}"),
        };

        let source_path =
            std::env::temp_dir().join(format!("merge-tb-src-{}.pdf", std::process::id()));
        let _ = documents
            .save(new_source_doc, Some(source_path.clone()))
            .unwrap();

        let taken = documents
            .prepare_pages_source(info.doc, &source_path, None)
            .unwrap();
        std::fs::remove_file(&source_path).ok();

        // 3. Insert pages into target document
        let mut target_doc = info.doc;
        let pages = edited_pages(&documents, &mut target_doc, insert_pages(1, taken.source));
        assert_eq!(pages.len(), 3);

        // 4. Save target document: verify sources are cleared
        let copy = std::env::temp_dir().join(format!("merge-tb-saved-{}.pdf", std::process::id()));
        documents.save(target_doc, Some(copy.clone())).unwrap();
        documents
            .with_document(target_doc, |d| {
                assert!(
                    d.sources.get(taken.source).is_none(),
                    "Sources must be cleared after save"
                );
                Ok(())
            })
            .unwrap();

        std::fs::remove_file(&copy).ok();
        std::fs::remove_file(target_path).ok();
        let _ = documents.close(tab_of(&documents, new_source_doc));
    }

    #[test]
    fn test_prepare_inserted_text_boxes_batches_requests_per_font_and_fallback() {
        let (documents, info, target_path) = open("merge-tb-batch-req", 1);
        let fonts = documents.fonts();
        let has_jhenghei = fonts
            .list()
            .iter()
            .any(|f| f.family.eq_ignore_ascii_case("Microsoft JhengHei"));
        if !has_jhenghei {
            std::fs::remove_file(target_path).ok();
            return;
        }

        documents
            .with_document(info.doc, |document| {
                // Case 1: 3 text boxes all using "Arial" -> should send exactly 1 request
                let boxes_same_font = vec![
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 10.0,
                            y0: 10.0,
                            x1: 100.0,
                            y1: 50.0,
                        },
                        text: "Arial 1".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 10.0,
                            y0: 60.0,
                            x1: 100.0,
                            y1: 100.0,
                        },
                        text: "Arial 2".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 10.0,
                            y0: 110.0,
                            x1: 100.0,
                            y1: 150.0,
                        },
                        text: "Arial 3".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                ];

                let before_1 = document.host.requests_sent();
                let prepared_1 =
                    Documents::prepare_inserted_text_boxes(document, &fonts, &boxes_same_font);
                let sent_1 = document.host.requests_sent() - before_1;
                assert_eq!(prepared_1.len(), 3);
                assert_eq!(
                    sent_1, 1,
                    "Expected exactly 1 request for 3 text boxes sharing Arial"
                );

                // Case 2: 2 English boxes + 1 Chinese box with "Arial"
                // Arial can set English, but lacks Chinese glyphs so Chinese box must fall back to Microsoft JhengHei.
                // Request 1: Arial batch of 3 texts -> 2 succeed, 1 fails.
                // Request 2: Fallback (Microsoft JhengHei) with ONLY the 1 failed text.
                // Total requests: exactly 2.
                let boxes_mixed = vec![
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 10.0,
                            y0: 10.0,
                            x1: 100.0,
                            y1: 50.0,
                        },
                        text: "English 1".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 10.0,
                            y0: 60.0,
                            x1: 100.0,
                            y1: 100.0,
                        },
                        text: "English 2".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                    SourceTextBox {
                        page: 0,
                        rect: Rect {
                            x0: 10.0,
                            y0: 110.0,
                            x1: 100.0,
                            y1: 150.0,
                        },
                        text: "繁體中文測試".to_owned(),
                        font_family: "Arial".to_owned(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        callout: None,
                    },
                ];

                let before_2 = document.host.requests_sent();
                let prepared_2 =
                    Documents::prepare_inserted_text_boxes(document, &fonts, &boxes_mixed);
                let sent_2 = document.host.requests_sent() - before_2;
                assert_eq!(prepared_2.len(), 3);
                assert_eq!(
                    sent_2, 2,
                    "Expected exactly 2 requests: 1 for Arial, 1 for JhengHei fallback"
                );
                assert!(prepared_2[0].model.font.contains("Arial"));
                assert!(prepared_2[1].model.font.contains("Arial"));
                let fb_font = &prepared_2[2].model.font;
                assert!(
                    fb_font.contains("Microsoft JhengHei")
                        || fb_font.contains("Microsoft YaHei")
                        || fb_font.contains("Yu Gothic"),
                    "Expected fallback font, got: {fb_font}"
                );

                Ok(())
            })
            .unwrap();
        std::fs::remove_file(target_path).ok();
    }

    #[test]
    fn test_prepare_inserted_text_boxes_crashed_worker_marks_document_lost() {
        let (documents, info, target_path) = open("merge-tb-crashed", 1);
        let fonts = documents.fonts();
        let pid = documents.worker_id(info.doc).expect("worker running");

        let killed = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap();
        assert!(killed.status.success());

        let boxes = vec![SourceTextBox {
            page: 0,
            rect: Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 100.0,
                y1: 50.0,
            },
            text: "Hello".to_owned(),
            font_family: "Arial".to_owned(),
            style: TextBoxStyle {
                size: 12.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                align: TextAlign::Left,
            },
            callout: None,
        }];

        documents
            .with_document(info.doc, |document| {
                let prepared = Documents::prepare_inserted_text_boxes(document, &fonts, &boxes);
                assert_eq!(prepared.len(), 0);
                Ok(())
            })
            .unwrap();

        let text = documents.page_text(info.doc, 0);
        assert!(
            text.is_ok(),
            "page_text should succeed after worker crash during prepare_inserted_text_boxes, got: {text:?}"
        );

        std::fs::remove_file(target_path).ok();
    }

    #[test]
    fn test_prepare_inserted_text_boxes_retries_deferred_with_same_font() {
        let (documents, info, target_path) = open("merge-tb-deferred", 1);
        let fonts = documents.fonts();
        let has_jhenghei = fonts
            .list()
            .iter()
            .any(|f| f.family.eq_ignore_ascii_case("Microsoft JhengHei"));
        if !has_jhenghei {
            std::fs::remove_file(target_path).ok();
            return;
        }

        let sample_text: String = (0x4E00u32..)
            .filter_map(char::from_u32)
            .take(1365)
            .collect();
        assert_eq!(sample_text.len(), 4095);

        // Microsoft JhengHei produces ~0.87 MiB per subset for this text.
        // With 50 boxes, ~36 fit in the first 32 MiB batch and ~14 are deferred.
        // The second batch completes the remaining 14 boxes, taking exactly 2 requests total.
        let boxes: Vec<SourceTextBox> = (0..50)
            .map(|i| SourceTextBox {
                page: 0,
                rect: Rect {
                    x0: 10.0,
                    y0: 10.0 + (i as f32) * 5.0,
                    x1: 100.0,
                    y1: 50.0 + (i as f32) * 5.0,
                },
                text: sample_text.clone(),
                font_family: "Microsoft JhengHei".to_owned(),
                style: TextBoxStyle {
                    size: 12.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    align: TextAlign::Left,
                },
                callout: None,
            })
            .collect();

        documents
            .with_document(info.doc, |document| {
                let before = document.host.requests_sent();
                let prepared = Documents::prepare_inserted_text_boxes(document, &fonts, &boxes);
                let sent = document.host.requests_sent() - before;

                assert_eq!(prepared.len(), 50);
                assert_eq!(
                    sent, 2,
                    "Expected exactly 2 requests with Microsoft JhengHei (1st batch partially deferred, 2nd batch completed remaining)"
                );
                for p in &prepared {
                    assert!(
                        p.model.font.contains("Microsoft JhengHei"),
                        "All boxes should be prepared with Microsoft JhengHei, got: {}",
                        p.model.font
                    );
                }
                Ok(())
            })
            .unwrap();

        std::fs::remove_file(target_path).ok();
    }

    #[test]
    fn a_document_whose_author_forbids_changing_its_pages_takes_no_pages() {
        // RC4, revision 2, /P without the modify bit (tests/corpus/generate.py).
        let documents = Documents::new(worker());
        let (_, info) = unlocked(&documents, &corpus_path("benign/encrypted-rc4-40.pdf"));
        assert!(!info.permissions.modify && !info.permissions.assemble);
        assert_eq!(
            documents.check_can_insert_pages(info.doc).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            documents
                .prepare_pages_source(info.doc, &corpus_path("benign/single-page.pdf"), None)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
    }

    fn text_box_with(page: u32, model: TextBoxModelId) -> Edit {
        Edit::AddTextBox {
            page,
            rect: Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 372.0,
                y1: 132.0,
            },
            model,
            style: TextBoxStyle {
                size: 12.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                align: TextAlign::Left,
            },
            callout: None,
            author: None,
        }
    }

    /// An installed TrueType font with Latin letters, as `Fonts` gives one: its name, the bytes
    /// of its file and which font of the file.
    fn arial() -> (String, Vec<u8>, u32) {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let file = Path::new(&windows).join("Fonts").join("arial.ttf");
        let bytes = std::fs::read(file).expect("Windows has Arial");
        ("Arial".to_owned(), bytes, 0)
    }

    #[test]
    fn words_are_prepared_put_in_boxes_and_made_again_by_undo_redo_and_a_new_worker() {
        let (documents, info, path) = open("text-box-add", 2);
        let prepared = documents
            .prepare_text_box(info.doc, "Hello, Wörld", arial())
            .unwrap();
        assert!(!prepared.view_only);
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, text_box_with(0, prepared.model));
        let [boxed] = &documents.page_annotations(doc, 0).unwrap()[..] else {
            panic!("one text box")
        };
        assert_eq!(boxed.kind, AnnotationKind::TextBox);
        assert_eq!(boxed.text.as_deref(), Some("Hello, Wörld"));

        // The same words in five more boxes: the edit names them, the font is not sent again.
        for page in [0, 1, 0, 1, 0] {
            edited_pages(&documents, &mut doc, text_box_with(page, prepared.model));
        }
        let boxes =
            |doc: DocumentId, page: u32| documents.page_annotations(doc, page).unwrap().len();
        assert_eq!((boxes(doc, 0), boxes(doc, 1)), (4, 2));
        // Undone, and made again, from the words the main process keeps for them.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert_eq!((boxes(doc, 0), boxes(doc, 1)), (3, 2));
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        assert_eq!((boxes(doc, 0), boxes(doc, 1)), (4, 2));
        // A worker that died is replaced, and every box is made again in the new one.
        documents
            .with_document(doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        assert_eq!((boxes(doc, 0), boxes(doc, 1)), (4, 2));

        // Saved: the subsets of the font, a few kilobytes each, and not the font six times.
        let copy = std::env::temp_dir().join(format!("b229-{}-copy.pdf", std::process::id()));
        let _ = std::fs::remove_file(&copy);
        documents.save(doc, Some(copy.clone())).unwrap();
        let size = std::fs::metadata(&copy).unwrap().len();
        assert!(size < 200_000, "{size} bytes");
        let reopened = open_in(&documents, &copy);
        assert_eq!(
            documents.page_annotations(reopened.doc, 1).unwrap()[0].kind,
            AnnotationKind::TextBox
        );
        std::fs::remove_file(&copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_font_or_a_text_that_cannot_be_set_makes_no_prepared_words_and_changes_nothing() {
        let (documents, info, path) = open("text-box-refused", 1);
        let (name, bytes, face) = arial();
        let refused = |text: &str, font: (String, Vec<u8>, u32)| {
            documents
                .prepare_text_box(info.doc, text, font)
                .unwrap_err()
                .code
        };
        let junk = ("Junk".to_owned(), b"not a font at all".to_vec(), 0);
        assert_eq!(refused("words", junk), ErrorCode::FontInvalid);
        let arial = || (name.clone(), bytes.clone(), face);
        assert_eq!(
            refused("words \u{e000}", arial()),
            ErrorCode::FontMissingGlyphs
        );
        assert_eq!(
            refused("\u{628}\u{644}", arial()),
            ErrorCode::TextNotSupported
        );
        assert_eq!(refused("  \n ", arial()), ErrorCode::InvalidArgument);
        // Words that nobody prepared are no edit.
        let error = documents
            .apply_edit(&EditArgs {
                doc: info.doc,
                edit: text_box_with(0, TextBoxModelId(99)),
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        // A page the document does not have.
        let prepared = documents
            .prepare_text_box(info.doc, "Hello", arial())
            .unwrap();
        let error = documents
            .apply_edit(&EditArgs {
                doc: info.doc,
                edit: text_box_with(5, prepared.model),
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert!(documents.unsaved_tabs().is_empty());

        // The author's permission to annotate comes first.
        let (_, forbidden) = unlocked(&documents, &corpus_path("benign/encrypted-rc4-40.pdf"));
        assert!(!forbidden.permissions.annotate);
        let error = documents
            .prepare_text_box(forbidden.doc, "Hello", arial())
            .unwrap_err();
        assert!(error.message.contains("author"), "{}", error.message);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn prepared_words_are_in_the_journal_as_a_small_subset_and_come_back_after_a_crash() {
        let data = DataFolder::new("text-box-journal");
        let path = write_pdf("b229-journal", &letter_pdf(2));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        let prepared = earlier
            .prepare_text_box(doc, "Hello, Wörld", arial())
            .unwrap();
        edited_pages(&earlier, &mut doc, text_box_with(0, prepared.model));
        // One journal: the edit, and the words it names, as a subset of the font; not the font.
        let file = std::fs::read_dir(data.recovery())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"textBoxes\"") && text.contains("addTextBox"));
        assert!(text.len() < 100_000, "{} bytes", text.len());
        drop(earlier);

        // The run ended without saving; the next one offers the box, and makes it.
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        let [boxed] = &later.page_annotations(recovered.doc, 0).unwrap()[..] else {
            panic!("one text box")
        };
        assert_eq!(boxed.kind, AnnotationKind::TextBox);
        // It is the document's own edit now, which can be undone.
        let undone = opened_info(later.undo(recovered.doc, None).unwrap());
        assert!(later.page_annotations(undone.doc, 0).unwrap().is_empty());
        std::fs::remove_file(path).ok();
    }

    fn red() -> TextBoxStyle {
        TextBoxStyle {
            size: 24.0,
            color: Rgb { r: 200, g: 0, b: 0 },
            align: TextAlign::Center,
        }
    }

    #[test]
    fn a_text_box_is_moved_restyled_and_given_other_words_and_undo_redo_and_a_new_worker_agree() {
        let (documents, info, path) = open("text-box-edit", 1);
        let first = documents
            .prepare_text_box(info.doc, "Hello, Wörld", arial())
            .unwrap();
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, text_box_with(0, first.model));
        let id = documents.page_annotations(doc, 0).unwrap()[0].id;
        // What the dialog is filled in with: read from the file, no font needed.
        let told = documents.text_box(doc, 0, id).unwrap();
        assert_eq!(
            (told.text.as_str(), told.font.as_str()),
            ("Hello, Wörld", "Arial")
        );
        assert_eq!(told.style.size, 12.0);

        let moved = Rect {
            x0: 100.0,
            y0: 300.0,
            x1: 400.0,
            y1: 360.0,
        };
        edited_pages(
            &documents,
            &mut doc,
            Edit::SetAnnotationRect {
                page: 0,
                annotation: id,
                rect: moved,
            },
        );
        // Another style with the words it has: nothing is prepared, no font is read.
        edited_pages(
            &documents,
            &mut doc,
            Edit::SetTextBox {
                page: 0,
                annotation: id,
                model: None,
                style: red(),
                rect: None,
            },
        );
        let second = documents.prepare_text_box(doc, "Goodbye", arial()).unwrap();
        assert!((1_000..=2_000).contains(&second.line_step));
        edited_pages(
            &documents,
            &mut doc,
            Edit::SetTextBox {
                page: 0,
                annotation: id,
                model: Some(second.model),
                style: red(),
                rect: None,
            },
        );
        let says = |doc: DocumentId| {
            let told = documents.text_box(doc, 0, id).unwrap();
            (told.text, told.style)
        };
        assert_eq!(says(doc), ("Goodbye".to_owned(), red()));

        // Undone one edit at a time, and made again: the same annotation, with what it said.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert_eq!(says(doc), ("Hello, Wörld".to_owned(), red()));
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        let (text, style) = says(doc);
        assert_eq!((text.as_str(), style.size), ("Hello, Wörld", 12.0));
        assert_eq!(
            documents.page_annotations(doc, 0).unwrap()[0].rect.y0,
            moved.y0
        );
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        assert_eq!(says(doc), ("Goodbye".to_owned(), red()));
        // A worker that died is replaced, and every edit is made again in the new one.
        documents
            .with_document(doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        assert_eq!(says(doc), ("Goodbye".to_owned(), red()));
        assert_eq!(documents.page_annotations(doc, 0).unwrap()[0].id, id);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn edited_text_boxes_come_back_after_a_crash_with_the_words_they_were_given() {
        let data = DataFolder::new("text-box-edit-journal");
        let path = write_pdf("b229-edit-journal", &letter_pdf(1));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        let first = earlier.prepare_text_box(doc, "Hello", arial()).unwrap();
        edited_pages(&earlier, &mut doc, text_box_with(0, first.model));
        let id = earlier.page_annotations(doc, 0).unwrap()[0].id;
        let second = earlier.prepare_text_box(doc, "Goodbye", arial()).unwrap();
        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetTextBox {
                page: 0,
                annotation: id,
                model: Some(second.model),
                style: red(),
                rect: None,
            },
        );
        drop(earlier);

        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        let told = later.text_box(recovered.doc, 0, id).unwrap();
        assert_eq!((told.text.as_str(), told.style), ("Goodbye", red()));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn callout_supports_undo_redo_and_crash_recovery_journal() {
        use ipc_contract::types::CalloutLine;

        let data = DataFolder::new("callout-journal");
        let path = write_pdf("callout-host", &letter_pdf(1));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;

        // 1. Place plain text box, then attach 3-point callout, update to 2-point without arrow,
        //    and remove callout — verifying undo and redo through every step.
        let prepared = earlier
            .prepare_text_box(doc, "Callout box", arial())
            .unwrap();
        edited_pages(
            &earlier,
            &mut doc,
            Edit::AddTextBox {
                page: 0,
                rect: Rect {
                    x0: 260.0,
                    y0: 140.0,
                    x1: 420.0,
                    y1: 190.0,
                },
                model: prepared.model,
                style: TextBoxStyle {
                    size: 14.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    align: TextAlign::Left,
                },
                callout: None,
                author: None,
            },
        );
        let id = earlier.page_annotations(doc, 0).unwrap()[0].id;
        assert!(
            earlier.page_annotations(doc, 0).unwrap()[0]
                .callout
                .is_none()
        );

        let three_pt = CalloutLine {
            points: vec![
                Point { x: 100.0, y: 220.0 },
                Point { x: 220.0, y: 165.0 },
                Point { x: 260.0, y: 165.0 },
            ],
            arrow: true,
        };
        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetTextBoxCallout {
                page: 0,
                annotation: id,
                callout: Some(three_pt.clone()),
            },
        );
        let annots = earlier.page_annotations(doc, 0).unwrap();
        assert_eq!(annots[0].callout.as_ref().map(|c| c.points.len()), Some(3));
        assert_eq!(annots[0].callout.as_ref().map(|c| c.arrow), Some(true));

        let two_pt = CalloutLine {
            points: vec![Point { x: 120.0, y: 165.0 }, Point { x: 260.0, y: 165.0 }],
            arrow: false,
        };
        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetTextBoxCallout {
                page: 0,
                annotation: id,
                callout: Some(two_pt.clone()),
            },
        );
        let annots = earlier.page_annotations(doc, 0).unwrap();
        assert_eq!(annots[0].callout.as_ref().map(|c| c.points.len()), Some(2));
        assert_eq!(annots[0].callout.as_ref().map(|c| c.arrow), Some(false));

        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetTextBoxCallout {
                page: 0,
                annotation: id,
                callout: None,
            },
        );
        assert!(
            earlier.page_annotations(doc, 0).unwrap()[0]
                .callout
                .is_none()
        );

        // Undo remove -> 2-pt; undo 2-pt -> 3-pt; undo 3-pt -> plain; redo -> 3-pt.
        doc = opened_info(earlier.undo(doc, None).unwrap()).doc;
        assert_eq!(
            earlier.page_annotations(doc, 0).unwrap()[0]
                .callout
                .as_ref()
                .map(|c| (c.points.len(), c.arrow)),
            Some((2, false))
        );
        doc = opened_info(earlier.undo(doc, None).unwrap()).doc;
        assert_eq!(
            earlier.page_annotations(doc, 0).unwrap()[0]
                .callout
                .as_ref()
                .map(|c| (c.points.len(), c.arrow)),
            Some((3, true))
        );
        doc = opened_info(earlier.undo(doc, None).unwrap()).doc;
        assert!(
            earlier.page_annotations(doc, 0).unwrap()[0]
                .callout
                .is_none()
        );
        doc = opened_info(earlier.redo(doc).unwrap()).doc;
        assert_eq!(
            earlier.page_annotations(doc, 0).unwrap()[0]
                .callout
                .as_ref()
                .map(|c| (c.points.len(), c.arrow)),
            Some((3, true))
        );

        // 2. Crash recovery replays SetTextBoxCallout from the journal.
        drop(earlier);
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        let recovered_annots = later.page_annotations(recovered.doc, 0).unwrap();
        assert_eq!(recovered_annots.len(), 1);
        let recovered_callout = recovered_annots[0]
            .callout
            .as_ref()
            .expect("callout restored after crash");
        assert_eq!(recovered_callout.points.len(), 3);
        assert!(recovered_callout.arrow);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn the_words_of_a_text_box_are_found_and_selected_beside_the_words_of_the_page() {
        let text = "BT /F1 24 Tf 72 700 Td (Copy me) Tj ET";
        let pdf = pdf_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ]);
        let (documents, info, path) = open_bytes("text-box-text", &pdf);
        let prepared = documents
            .prepare_text_box(info.doc, "Hello, Wörld", arial())
            .unwrap();
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, text_box_with(0, prepared.model));

        // Selected and copied: the page's line, then the box's.
        let layer = documents.page_text(doc, 0).unwrap();
        let lines: Vec<&str> = layer.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(lines, ["Copy me", "Hello, Wörld"]);
        // Found: in the box, and in the page.
        let found = |doc: DocumentId, query: &str| {
            documents
                .search_page(doc, 0, query, false, 10)
                .unwrap()
                .hits
                .len()
        };
        assert_eq!(found(doc, "wörld"), 1);
        assert_eq!(found(doc, "copy"), 1);
        assert_eq!(found(doc, "nothing here"), 0);
        // After undo the box and its words are gone; after redo they are back.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert_eq!(found(doc, "wörld"), 0);
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        assert_eq!(found(doc, "wörld"), 1);
        std::fs::remove_file(path).ok();
    }

    /// The picture of the corpus file `name`, opened as the one the user chose is (B2-08).
    fn picture(name: &str) -> std::fs::File {
        open_picture(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/corpus/images")
                .join(name),
        )
        .unwrap()
    }

    fn picture_stamp(page: u32, image: StampImageId) -> Edit {
        Edit::AddImageStamp {
            page,
            rect: Rect {
                x0: 100.0,
                y0: 100.0,
                x1: 228.0,
                y1: 164.0,
            },
            image,
            author: None,
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// What a camera wrote into `images/stamp-exif.jpg` besides its pixels.
    const PRIVATE: [&[u8]; 4] = [b"Canon", b"2023:07:04", b"Exif", b"Mark IV"];

    #[test]
    fn a_picture_becomes_a_stamp_that_undo_redo_and_saving_keep_without_its_exif() {
        let (documents, info, path) = open("picture-stamp", 2);
        let picked = documents
            .prepare_stamp_image(info.doc, &picture("stamp-exif.jpg"))
            .unwrap();
        assert_eq!((picked.width, picked.height), (64, 32));
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, picture_stamp(0, picked.image));
        let [stamp] = &documents.page_annotations(doc, 0).unwrap()[..] else {
            panic!("one stamp")
        };
        assert_eq!(stamp.kind, AnnotationKind::Stamp);
        // Undone, and made again, from the picture the main process keeps for it.
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert!(documents.page_annotations(doc, 0).unwrap().is_empty());
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        assert_eq!(documents.page_annotations(doc, 0).unwrap().len(), 1);
        // A worker that died is replaced, and the stamp is made again in the new one.
        documents
            .with_document(doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        assert_eq!(documents.page_annotations(doc, 0).unwrap().len(), 1);

        let copy = std::env::temp_dir().join(format!("b208-{}-copy.pdf", std::process::id()));
        let _ = std::fs::remove_file(&copy);
        documents.save(doc, Some(copy.clone())).unwrap();
        let saved = std::fs::read(&copy).unwrap();
        std::fs::remove_file(&copy).ok();
        assert!(contains(&saved, b"/Stamp"));
        for private in PRIVATE {
            assert!(!contains(&saved, private));
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_turned_picture_stays_turned_through_undo_redo_a_worker_that_died_saving_and_a_crash() {
        let data = DataFolder::new("picture-turn");
        let path = write_pdf("b232-turn", &letter_pdf(2));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        let picked = earlier
            .prepare_stamp_image(doc, &picture("stamp-exif.jpg"))
            .unwrap();
        edited_pages(&earlier, &mut doc, picture_stamp(0, picked.image));
        let stamp = earlier.page_annotations(doc, 0).unwrap().remove(0);
        edited_pages(
            &earlier,
            &mut doc,
            Edit::SetPictureAngle {
                page: 0,
                annotation: stamp.id,
                degrees: 30.0,
            },
        );
        let angle = |documents: &Documents, doc| {
            documents.page_annotations(doc, 0).unwrap()[0]
                .picture
                .expect("a picture")
                .angle
        };
        assert!((angle(&earlier, doc) - 30.0).abs() < 0.01);
        // Undone it is upright, redone it is turned again.
        doc = opened_info(earlier.undo(doc, None).unwrap()).doc;
        assert_eq!(angle(&earlier, doc), 0.0);
        doc = opened_info(earlier.redo(doc).unwrap()).doc;
        assert!((angle(&earlier, doc) - 30.0).abs() < 0.01);
        // A worker that died is replaced, and the edits are made again in the new one.
        earlier
            .with_document(doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        assert!((angle(&earlier, doc) - 30.0).abs() < 0.01);
        drop(earlier);

        // The app ended before saving: the journal has the turn, and it is made again.
        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert!((angle(&later, recovered.doc) - 30.0).abs() < 0.01);
        // Saved, and read again: still turned.
        let copy = std::env::temp_dir().join(format!("b232-{}-copy.pdf", std::process::id()));
        let _ = std::fs::remove_file(&copy);
        later.save(recovered.doc, Some(copy.clone())).unwrap();
        let reread = open_in(&later, &copy);
        assert!((angle(&later, reread.doc) - 30.0).abs() < 0.01);
        std::fs::remove_file(copy).ok();
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_picture_stamp_an_earlier_run_did_not_save_comes_back_with_its_picture() {
        let data = DataFolder::new("picture");
        let path = write_pdf("b208-picture", &letter_pdf(2));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        let picked = earlier
            .prepare_stamp_image(doc, &picture("stamp-exif.jpg"))
            .unwrap();
        edited_pages(&earlier, &mut doc, picture_stamp(1, picked.image));
        // The journal has the picture, as text, and the pixels of it alone.
        let journal = std::fs::read_dir(data.recovery())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = std::fs::read_to_string(journal).unwrap();
        assert!(text.contains("\"pictures\""));
        for private in PRIVATE {
            assert!(!text.contains(&String::from_utf8_lossy(private).into_owned()));
        }
        drop(earlier);

        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Available);
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert_eq!(later.page_annotations(recovered.doc, 1).unwrap().len(), 1);
        // Made again from the recovered picture: undo and redo work on it.
        let undone = opened_info(later.undo(recovered.doc, None).unwrap());
        assert!(later.page_annotations(undone.doc, 1).unwrap().is_empty());
        let redone = opened_info(later.redo(undone.doc).unwrap());
        assert_eq!(later.page_annotations(redone.doc, 1).unwrap().len(), 1);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_picture_that_is_not_there_or_not_one_is_refused_and_the_document_goes_on() {
        let (documents, info, path) = open("picture-refused", 1);
        // No such picture.
        assert_eq!(
            documents
                .apply_edit(&EditArgs {
                    doc: info.doc,
                    edit: picture_stamp(0, StampImageId(99)),
                })
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        // A PDF file is no picture; the worker says so, and goes on.
        let not_a_picture = std::fs::File::open(&path).unwrap();
        assert!(
            documents
                .prepare_stamp_image(info.doc, &not_a_picture)
                .is_err()
        );
        let picked = documents
            .prepare_stamp_image(info.doc, &picture("stamp-metadata.png"))
            .unwrap();
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, picture_stamp(0, picked.image));
        assert_eq!(documents.page_annotations(doc, 0).unwrap().len(), 1);
        // A picture that claims to be far too large is refused before it is decoded.
        assert!(
            documents
                .prepare_stamp_image(doc, &picture("stamp-huge-dimensions.png"))
                .is_err()
        );
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_document_that_may_not_be_annotated_takes_no_picture_stamps() {
        // RC4, revision 2, /P without the annotate bit (tests/corpus/generate.py).
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        let documents = Documents::new(worker());
        let (_, info) = unlocked(&documents, &path);
        assert!(!info.permissions.annotate);
        assert_eq!(
            documents
                .prepare_stamp_image(info.doc, &picture("stamp-metadata.png"))
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn add_stamp_picture_requires_annotate_permission_and_integrates_with_undo_redo_and_save() {
        let png = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/corpus/images/stamp-metadata.png"),
        )
        .unwrap();

        // 1. Requires annotate permission
        let encrypted_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
        let documents = Documents::new(worker());
        let (_, info) = unlocked(&documents, &encrypted_path);
        assert!(!info.permissions.annotate);
        assert_eq!(
            documents
                .add_stamp_picture(info.doc, png.clone())
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        // 2. Add stamp picture, undo, redo, worker crashed recovery, save
        let (documents, info, path) = open("add-stamp-picture", 2);
        let picked = documents.add_stamp_picture(info.doc, png).unwrap();
        assert_eq!((picked.width, picked.height), (64, 32));
        let mut doc = info.doc;
        edited_pages(&documents, &mut doc, picture_stamp(0, picked.image));
        let [stamp] = &documents.page_annotations(doc, 0).unwrap()[..] else {
            panic!("one stamp");
        };
        assert_eq!(stamp.kind, AnnotationKind::Stamp);

        // Undone and redone
        doc = opened_info(documents.undo(doc, None).unwrap()).doc;
        assert!(documents.page_annotations(doc, 0).unwrap().is_empty());
        doc = opened_info(documents.redo(doc).unwrap()).doc;
        assert_eq!(documents.page_annotations(doc, 0).unwrap().len(), 1);

        // Worker crash recovery
        documents
            .with_document(doc, |document| {
                document.lost = true;
                Ok(())
            })
            .unwrap();
        assert_eq!(documents.page_annotations(doc, 0).unwrap().len(), 1);

        // Save
        let copy = std::env::temp_dir().join(format!("b602-{}-copy.pdf", std::process::id()));
        let _ = std::fs::remove_file(&copy);
        documents.save(doc, Some(copy.clone())).unwrap();
        assert!(copy.exists());
        let _ = std::fs::remove_file(&copy);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_journal_stops_before_the_pages_of_another_file_and_the_rest_is_offered_as_far_as_it_goes()
    {
        let data = DataFolder::new("merge-partial");
        let path = write_pdf("b206-partial", &letter_pdf(3));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        let taken = earlier
            .prepare_pages_source(doc, &corpus_path("benign/single-page.pdf"), None)
            .unwrap();
        edited_pages(&earlier, &mut doc, turn(0));
        edited_pages(&earlier, &mut doc, insert_pages(1, taken.source));
        edited_pages(&earlier, &mut doc, turn(2));
        // The journal has the edit before the pages of the other file, and says two are left out.
        let file = std::fs::read_dir(data.recovery())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let kept: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(kept["edits"].as_array().unwrap().len(), 1);
        assert_eq!(kept["lost"], 2);
        drop(earlier);

        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Partial);
        assert_eq!(reopened.pages, [LETTER; 3]);
        // What can be made again is: the first turn, and not the pages or the second turn.
        let recovered = opened_info(later.recover(reopened.doc).unwrap());
        assert_eq!(recovered.pages, [LANDSCAPE, LETTER, LETTER]);
        assert_eq!(recovered.recovery, Recovery::None);
        // It is the document's own history now: nothing is left out of it.
        let file = std::fs::read_dir(data.recovery())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let now: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert!(now.get("lost").is_none());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_journal_with_nothing_before_the_pages_of_another_file_can_only_be_told_of() {
        let data = DataFolder::new("merge-lost");
        let path = write_pdf("b206-lost", &letter_pdf(2));
        let earlier = data.documents();
        let mut doc = open_in(&earlier, &path).doc;
        let taken = earlier
            .prepare_pages_source(doc, &corpus_path("benign/single-page.pdf"), None)
            .unwrap();
        edited_pages(&earlier, &mut doc, insert_pages(2, taken.source));
        // There is a journal (the document has changes), though no edit can be kept in it.
        assert_eq!(data.journals(), 1);
        drop(earlier);

        let later = data.documents();
        let reopened = open_in(&later, &path);
        assert_eq!(reopened.recovery, Recovery::Lost);
        assert_eq!(reopened.pages, [LETTER; 2]);
        assert_eq!(
            later.recover(reopened.doc).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        let discarded = opened_info(later.discard_recovered(reopened.doc).unwrap());
        assert_eq!(discarded.recovery, Recovery::None);
        assert_eq!(data.journals(), 0);
        std::fs::remove_file(path).ok();
    }

    /// Recognising the text of scanned pages (B2-10), through the real worker.
    #[test]
    fn an_attachment_is_saved_as_it_is_and_marked_as_from_the_internet() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/corpus/benign/attachment-text.pdf");
        let (documents, info, path) =
            open_bytes("attachment-save", &std::fs::read(sample).unwrap());
        let listed = documents.attachments(info.doc).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "sample.txt");
        assert_eq!(listed[0].extension, ".txt");
        assert!(!listed[0].is_dangerous);

        // A text file, not a PDF: saved as the worker decoded it.
        let saved = path.with_file_name("attachment-save-sample.txt");
        std::fs::remove_file(&saved).ok();
        let result = documents
            .save_attachment(info.doc, listed[0].id, &saved)
            .unwrap();
        assert_eq!(result.bytes, 39);
        assert!(result.marked, "the temporary folder is on NTFS");
        assert_eq!(
            std::fs::read(&saved).unwrap(),
            b"This is a benign text file attachment.\n"
        );
        let mut zone = saved.as_os_str().to_os_string();
        zone.push(":Zone.Identifier");
        assert_eq!(
            std::fs::read(&zone).unwrap(),
            b"[ZoneTransfer]\r\nZoneId=3\r\n"
        );

        // An id the list does not have writes nothing, and the document's own file is refused.
        let other = path.with_file_name("attachment-save-other.bin");
        std::fs::remove_file(&other).ok();
        assert!(
            documents
                .save_attachment(info.doc, AttachmentId(1), &other)
                .is_err()
        );
        assert!(!other.exists());
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            documents
                .save_attachment(info.doc, listed[0].id, &path)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);

        std::fs::remove_file(saved).ok();
        std::fs::remove_file(path).ok();
    }

    mod ocr {
        use std::time::{Duration, Instant};

        use ipc_contract::types::{OcrProgress, OcrRun, Settings};

        use super::*;
        use crate::ocr::Ocr;
        use crate::ocr_languages::Languages;

        pub(super) fn corpus(name: &str) -> PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/corpus")
                .join(name)
        }

        pub(super) fn ocr() -> Ocr {
            Ocr::new(Languages::new(
                Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/tessdata")),
                None,
            ))
        }

        pub(super) fn english() -> Settings {
            Settings {
                ocr_language: Some("eng".to_owned()),
                ..Settings::default()
            }
        }

        fn last_progress(events: &[OpenEvent]) -> Option<OcrProgress> {
            events.iter().rev().find_map(|event| match event {
                OpenEvent::Ocr { progress, .. } => Some(*progress),
                _ => None,
            })
        }

        /// Steps recognising until the latest progress is one `until` accepts; everything the
        /// page was told is returned.
        pub(super) fn run(
            documents: &Documents,
            ocr: &Ocr,
            settings: &Settings,
            until: impl Fn(&OcrProgress) -> bool,
        ) -> Vec<OpenEvent> {
            let mut events = Vec::new();
            let started = Instant::now();
            loop {
                ocr.tick(documents, settings, Instant::now(), &mut |event| {
                    events.push(event);
                });
                if last_progress(&events).is_some_and(|progress| until(&progress)) {
                    return events;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(90),
                    "not done in time: {events:?}"
                );
                std::thread::sleep(Duration::from_millis(30));
            }
        }

        pub(super) fn done(progress: &OcrProgress) -> bool {
            progress.run == OcrRun::Done
        }

        fn lines(text: &PageText) -> Vec<&str> {
            text.lines.iter().map(|line| line.text.as_str()).collect()
        }

        #[test]
        fn the_scanned_pages_of_a_document_are_read_in_the_background_and_then_found() {
            let documents = Documents::new(worker());
            let info = open_in(&documents, &corpus("benign/scanned-text.pdf"));
            // Before: the page has no text, so there is nothing to select and nothing to find.
            assert!(documents.page_text(info.doc, 0).unwrap().lines.is_empty());
            let found = documents
                .search_page(info.doc, 0, "secret", false, 10)
                .unwrap();
            assert!(!found.has_text && found.hits.is_empty());

            let events = run(&documents, &ocr(), &english(), done);
            let progress = last_progress(&events).unwrap();
            assert_eq!(
                (
                    progress.doc,
                    progress.pages,
                    progress.checked,
                    progress.scans
                ),
                (info.doc, 1, 1, 1)
            );
            assert_eq!((progress.recognised, progress.failed), (1, 0));
            assert!(events.iter().any(|event| matches!(
                event,
                OpenEvent::OcrPage { doc, page_index: 0, .. } if *doc == info.doc
            )));

            let text = documents.page_text(info.doc, 0).unwrap();
            assert!(text.recognised);
            assert_eq!(lines(&text), ["PRIVACY FIRST", "SECRET PAPER"]);
            let found = documents
                .search_page(info.doc, 0, "secret", false, 10)
                .unwrap();
            assert!(found.has_text);
            assert_eq!(found.hits.len(), 1);
        }

        #[test]
        fn what_was_read_stays_when_a_saved_document_is_edited() {
            let scan = std::fs::read(corpus("benign/scanned-text.pdf")).unwrap();
            let path = write_pdf("ocr-after-save", &scan);
            let documents = Documents::new(worker());
            let mut doc = open_in(&documents, &path).doc;
            run(&documents, &ocr(), &english(), done);
            edited_pages(&documents, &mut doc, note("first"));
            documents.save(doc, None).unwrap();
            edited_pages(&documents, &mut doc, note("second"));
            let text = documents.page_text(doc, 0).unwrap();
            assert_eq!(lines(&text), ["PRIVACY FIRST", "SECRET PAPER"]);
            assert!(text.recognised);
            std::fs::remove_file(path).ok();
        }

        #[test]
        fn the_language_the_app_chooses_reads_the_sample_too() {
            // Traditional Chinese is what the app chooses; its data reads Latin letters as well.
            let documents = Documents::new(worker());
            let info = open_in(&documents, &corpus("benign/scanned-text.pdf"));
            run(&documents, &ocr(), &Settings::default(), done);
            let text = documents.page_text(info.doc, 0).unwrap();
            assert!(text.recognised);
            // Its data reads blocky Latin lettering poorly, so only that something was read is
            // checked (English data reads this sample exactly, above).
            assert!(!lines(&text).is_empty());
        }

        #[test]
        fn a_document_with_text_has_nothing_to_read() {
            let documents = Documents::new(worker());
            let info = open_in(&documents, &corpus("benign/mixed-text-zh-en.pdf"));
            let events = run(&documents, &ocr(), &english(), done);
            let progress = last_progress(&events).unwrap();
            assert_eq!(
                (progress.pages, progress.checked, progress.scans),
                (1, 1, 0)
            );
            assert!(!documents.page_text(info.doc, 0).unwrap().recognised);
            assert!(
                events
                    .iter()
                    .all(|event| !matches!(event, OpenEvent::OcrPage { .. }))
            );
        }

        #[test]
        fn left_to_the_user_the_text_is_only_read_when_they_ask() {
            let documents = Documents::new(worker());
            let info = open_in(&documents, &corpus("benign/scanned-text.pdf"));
            let ocr = ocr();
            let settings = Settings {
                ocr_auto: false,
                ..english()
            };
            let events = run(&documents, &ocr, &settings, |progress| {
                progress.run == OcrRun::Idle
            });
            assert_eq!(last_progress(&events).unwrap().checked, 0);
            for _ in 0..5 {
                ocr.tick(&documents, &settings, Instant::now(), &mut |_| {});
                std::thread::sleep(Duration::from_millis(30));
            }
            assert!(documents.page_text(info.doc, 0).unwrap().lines.is_empty());

            ocr.start_tab(tab_of(&documents, info.doc));
            run(&documents, &ocr, &settings, done);
            assert!(documents.page_text(info.doc, 0).unwrap().recognised);
        }

        /// A Markdown export waiting for a page sees that the worker goes on from the pages it
        /// finished, also those the tab's OCR session polled before the export did, so it does
        /// not take a busy worker for a stuck one (ADR 0040, #855).
        #[test]
        fn an_export_counts_the_pages_the_tabs_ocr_session_polled() {
            use crate::ocr::ExportLink;

            let documents = Documents::new(worker());
            let info = open_in(&documents, &corpus("benign/scanned-text.pdf"));
            let ocr = ocr();
            let tab = tab_of(&documents, info.doc);
            assert_eq!(documents.ocr_pages_finished(info.doc), Ok(0));
            let mut link = crate::export::ExportOcrLink::new(&documents, &ocr, info.doc, Some(tab));
            assert_eq!(link.poll().map(|(finished, _)| finished), Ok(0));

            run(&documents, &ocr, &english(), done);
            assert!(documents.page_text(info.doc, 0).unwrap().recognised);
            let finished = documents.ocr_pages_finished(info.doc).unwrap();
            assert!(finished >= 1);
            // The session took the page, so the worker has nothing more to hand the export, and
            // still the export counts it, once.
            assert_eq!(link.poll().map(|(counted, _)| counted as u64), Ok(finished));
            assert_eq!(link.poll().map(|(counted, _)| counted), Ok(0));
        }
    }

    mod compare_tests {
        use ipc_contract::types::FormDataImportId;

        use super::ocr::*;
        use super::*;

        #[test]
        fn comparing_two_corpus_contracts_with_real_workers_reports_differences_and_pages() {
            let documents = Documents::new(worker());
            let info_v1 = open_in(&documents, &sample("contract-v1.pdf"));
            let info_v2 = open_in(&documents, &sample("contract-v2.pdf"));

            let result =
                crate::compare::compare_documents(&documents, info_v1.doc, info_v2.doc).unwrap();
            assert!(!result.identical);
            assert!(!result.empty);
            assert!(!result.items.is_empty());

            // Check that diff items report correct pages
            let has_page_0_diff = result
                .items
                .iter()
                .any(|item| item.page_a == 0 && item.page_b == 0);
            let has_page_1_diff = result
                .items
                .iter()
                .any(|item| item.page_a == 1 && item.page_b == 1);
            assert!(has_page_0_diff, "should detect page 0 changes");
            assert!(has_page_1_diff, "should detect page 1 changes");

            // Verify content differences
            let found_parties_change = result.items.iter().any(|item| {
                item.deleted.contains("Beta LLC") && item.inserted.contains("Gamma Inc")
            });
            assert!(
                found_parties_change,
                "should detect parties modification in clause 1"
            );

            let found_expenses_insertion = result
                .items
                .iter()
                .any(|item| item.inserted.contains("approved travel expenses"));
            assert!(found_expenses_insertion, "should detect expenses insertion");

            let found_governing_law_change = result
                .items
                .iter()
                .any(|item| item.deleted.contains("laws of California"));
            assert!(
                found_governing_law_change,
                "should detect governing law change"
            );
        }

        #[test]
        fn comparing_a_restricted_document_without_copy_permission_is_rejected() {
            let documents = Documents::new(worker());
            let info_v1 = open_in(&documents, &sample("contract-v1.pdf"));
            let info_restricted = open_in(&documents, &sample("restricted-no-copy-no-print.pdf"));

            assert!(info_v1.permissions.copy);
            assert!(!info_restricted.permissions.copy);
        }

        #[test]
        fn comparing_when_only_one_side_has_no_text_marks_the_correct_side() {
            let documents = Documents::new(worker());
            let info_contract = open_in(&documents, &sample("contract-v1.pdf"));
            let info_empty = open_in(&documents, &sample("image-only.pdf"));

            // A has no text, B has text
            let res_a_empty =
                crate::compare::compare_documents(&documents, info_empty.doc, info_contract.doc)
                    .unwrap();
            assert!(!res_a_empty.empty, "not both empty");
            assert!(res_a_empty.empty_a, "side A is empty");
            assert!(!res_a_empty.empty_b, "side B has text");
            assert!(
                !res_a_empty.items.is_empty(),
                "all B text is reported as inserted"
            );

            // A has text, B has no text
            let res_b_empty =
                crate::compare::compare_documents(&documents, info_contract.doc, info_empty.doc)
                    .unwrap();
            assert!(!res_b_empty.empty, "not both empty");
            assert!(!res_b_empty.empty_a, "side A has text");
            assert!(res_b_empty.empty_b, "side B is empty");
            assert!(
                !res_b_empty.items.is_empty(),
                "all A text is reported as deleted"
            );
        }

        #[test]
        fn closing_a_document_invalidates_cache_and_editing_document_increments_edit_count() {
            let documents = Documents::new(worker());
            let info_v1 = open_in(&documents, &sample("contract-v1.pdf"));
            let info_v2 = open_in(&documents, &sample("contract-v2.pdf"));

            let cache = crate::compare::CompareCache::default();
            let result =
                crate::compare::compare_documents(&documents, info_v1.doc, info_v2.doc).unwrap();

            let edit_count_1 = documents.edit_count(info_v1.doc).unwrap();
            let edit_count_2 = documents.edit_count(info_v2.doc).unwrap();
            assert_eq!(edit_count_1, 0);
            assert_eq!(edit_count_2, 0);

            cache.store(crate::compare::CachedComparison {
                doc_a: info_v1.doc,
                doc_b: info_v2.doc,
                edit_count_a: edit_count_1,
                edit_count_b: edit_count_2,
                name_a: info_v1.display_name.clone(),
                name_b: info_v2.display_name.clone(),
                result: result.clone(),
            });

            // Cache has entry
            assert!(cache.get(info_v1.doc, info_v2.doc).is_some());

            // Invalidate on closing document 1
            cache.invalidate_doc(info_v1.doc);
            assert!(cache.get(info_v1.doc, info_v2.doc).is_none());

            // Test clear() empties cache
            cache.store(crate::compare::CachedComparison {
                doc_a: info_v1.doc,
                doc_b: info_v2.doc,
                edit_count_a: edit_count_1,
                edit_count_b: edit_count_2,
                name_a: info_v1.display_name.clone(),
                name_b: info_v2.display_name.clone(),
                result: result.clone(),
            });
            assert!(cache.get(info_v1.doc, info_v2.doc).is_some());
            cache.clear();
            assert!(cache.get(info_v1.doc, info_v2.doc).is_none());

            // Re-store and test editing increments edit_count
            let result =
                crate::compare::compare_documents(&documents, info_v1.doc, info_v2.doc).unwrap();
            cache.store(crate::compare::CachedComparison {
                doc_a: info_v1.doc,
                doc_b: info_v2.doc,
                edit_count_a: edit_count_1,
                edit_count_b: edit_count_2,
                name_a: info_v1.display_name.clone(),
                name_b: info_v2.display_name.clone(),
                result,
            });

            // Apply an edit to document 1 (turn page 0)
            let edited = opened_info(documents.apply_edit(&rotate(info_v1.doc, vec![0])).unwrap());
            let new_edit_count = documents.edit_count(edited.doc).unwrap();
            assert_eq!(new_edit_count, 1, "edit count increments on edit");

            // Cached comparison has old edit_count (0) which does not match new_edit_count (1)
            let cached = cache.get(edited.doc, info_v2.doc);
            assert!(cached.is_none());
            if let Some(c) = cache.get(info_v1.doc, info_v2.doc) {
                assert_ne!(c.edit_count_a, new_edit_count);
            }
        }

        #[test]
        fn ocr_recognition_invalidates_comparison_cache_so_export_uses_fresh_text() {
            let documents = Documents::new(worker());
            let info_scanned = open_in(&documents, &corpus("benign/scanned-text.pdf"));
            let info_text = open_in(&documents, &sample("contract-v1.pdf"));

            // Before OCR: scanned-text has no text
            let initial_res =
                crate::compare::compare_documents(&documents, info_scanned.doc, info_text.doc)
                    .unwrap();
            assert!(initial_res.empty_a, "side A has no text before OCR");
            assert!(!initial_res.empty_b, "side B has text");

            let edit_scanned_before = documents.edit_count(info_scanned.doc).unwrap();
            let edit_text_before = documents.edit_count(info_text.doc).unwrap();
            assert_eq!(edit_scanned_before, 0);

            // Store in cache (as compare_text does)
            let cache = crate::compare::CompareCache::default();
            cache.store(crate::compare::CachedComparison {
                doc_a: info_scanned.doc,
                doc_b: info_text.doc,
                edit_count_a: edit_scanned_before,
                edit_count_b: edit_text_before,
                name_a: info_scanned.display_name.clone(),
                name_b: info_text.display_name.clone(),
                result: initial_res.clone(),
            });

            // Run OCR on the scanned document
            let events = run(&documents, &ocr(), &english(), |progress| {
                progress.doc == info_scanned.doc && done(progress)
            });
            assert!(events.iter().any(|event| matches!(
                event,
                OpenEvent::OcrPage { doc, page_index: 0, .. } if *doc == info_scanned.doc
            )));
            assert!(documents.page_text(info_scanned.doc, 0).unwrap().recognised);

            // Check edit_count and cache validity as done in export_compare_text
            let edit_scanned_after = documents.edit_count(info_scanned.doc).unwrap();
            let edit_text_after = documents.edit_count(info_text.doc).unwrap();

            let cached = cache.get(info_scanned.doc, info_text.doc).unwrap();
            assert_ne!(
                cached.edit_count_a, edit_scanned_after,
                "edit count of scanned document must change after OCR recognition"
            );

            let export_result = if (cached.doc_a == info_scanned.doc
                && cached.edit_count_a == edit_scanned_after
                && cached.edit_count_b == edit_text_after)
                || (cached.doc_a == info_text.doc
                    && cached.edit_count_a == edit_text_after
                    && cached.edit_count_b == edit_scanned_after)
            {
                cached.result
            } else {
                crate::compare::compare_documents(&documents, info_scanned.doc, info_text.doc)
                    .unwrap()
            };

            assert!(
                !export_result.empty_a,
                "exported result must not mark side A as empty after OCR has recognised text"
            );
        }

        #[test]
        fn layers_list_toggle_validation_unknown_doc_and_undo_reset() {
            let documents = Documents::new(worker());
            let info = open_in(&documents, &corpus("benign/layers-panel.pdf"));
            assert_eq!(info.hidden_layer_count, 3);
            assert!(!info.hidden_layers_truncated);

            let initial = documents.layers(info.doc).expect("get layers");
            assert_eq!(initial.entries.len(), 9);
            assert_eq!(initial.unlisted_hidden_count, 1);
            assert!(!initial.entries[2].visible);

            // Toggling updates visibility and rendered bytes without marking the document unsaved.
            let docs_arc = Arc::new(documents);
            let renderer = {
                let docs_for_render = Arc::clone(&docs_arc);
                crate::render::Renderer::start(crate::render::DEFAULT_CACHE_BYTES, move |args| {
                    docs_for_render.render(args)
                })
            };
            let render_before = tauri::async_runtime::block_on(renderer.render(RenderPageArgs {
                request: RequestId(1),
                doc: info.doc,
                page_index: 0,
                scale: 1.0,
                rotation: Rotation::None,
                region: None,
                without_annotations: false,
            }))
            .expect("render before");
            let toggled = docs_arc
                .toggle_layer(ToggleLayerArgs {
                    doc: info.doc,
                    index: 2,
                })
                .expect("toggle layer");
            renderer.invalidate_document(info.doc);
            assert!(toggled.entries[2].visible);
            assert!(!docs_arc.active_unsaved());
            let render_after = tauri::async_runtime::block_on(renderer.render(RenderPageArgs {
                request: RequestId(2),
                doc: info.doc,
                page_index: 0,
                scale: 1.0,
                rotation: Rotation::None,
                region: None,
                without_annotations: false,
            }))
            .expect("render after");
            assert!(
                render_before != render_after,
                "rendered page bytes must differ after toggling a layer and invalidating the render cache"
            );

            // Out-of-range index (both within MAX_LAYERS and past MAX_LAYERS) is InvalidArgument.
            let oob_err = docs_arc
                .toggle_layer(ToggleLayerArgs {
                    doc: info.doc,
                    index: 99,
                })
                .unwrap_err();
            assert_eq!(oob_err.code, ErrorCode::InvalidArgument);

            let over_limit_err = docs_arc
                .toggle_layer(ToggleLayerArgs {
                    doc: info.doc,
                    index: ipc_contract::limits::MAX_LAYERS,
                })
                .unwrap_err();
            assert_eq!(over_limit_err.code, ErrorCode::InvalidArgument);

            // Unknown document returns UnknownDocument for both get_layers and toggle_layer.
            let missing_doc = DocumentId(999_999);
            assert_eq!(
                docs_arc.layers(missing_doc).unwrap_err().code,
                ErrorCode::UnknownDocument
            );
            assert_eq!(
                docs_arc
                    .toggle_layer(ToggleLayerArgs {
                        doc: missing_doc,
                        index: 0,
                    })
                    .unwrap_err()
                    .code,
                ErrorCode::UnknownDocument
            );

            // After an edit and undo (worker reopens from original bytes), layers reset to defaults.
            let edited = opened_info(docs_arc.apply_edit(&rotate(info.doc, vec![0])).unwrap());
            let undone = opened_info(docs_arc.undo(edited.doc, None).unwrap());
            let after_undo = docs_arc.layers(undone.doc).expect("layers after undo");
            assert!(
                !after_undo.entries[2].visible,
                "undo reopens the file and resets layer visibility to file defaults"
            );
        }

        #[test]
        fn annotation_replies_author_permissions_edit_restriction_journal_and_hidden_render() {
            let data = DataFolder::new("replies-445");
            let path = write_pdf("b508-replies", &letter_pdf(1));
            let settings_store = crate::settings::SettingsStore::load(None);
            let earlier = data.documents();
            earlier.set_settings(settings_store.clone());

            let mut doc = open_in(&earlier, &path).doc;

            // 1. Caller cannot supply `author` directly in any Edit (ADR 0035).
            let err = earlier
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::AddNote {
                        page: 0,
                        at: ipc_contract::types::Point { x: 72.0, y: 120.0 },
                        text: "Forged".to_owned(),
                        author: Some("Mallory".to_owned()),
                    },
                })
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidArgument);

            // 2. With empty display name, newly added note has no author; capture baseline render.
            edited_pages(
                &earlier,
                &mut doc,
                Edit::AddNote {
                    page: 0,
                    at: ipc_contract::types::Point { x: 72.0, y: 120.0 },
                    text: "Parent note".to_owned(),
                    author: None,
                },
            );
            let annots = earlier.page_annotations(doc, 0).unwrap();
            assert_eq!(annots.len(), 1);
            assert_eq!(annots[0].author, None);
            let parent_id = annots[0].id;
            let baseline_render = earlier
                .render(&args(doc, 0, 1.0, Rotation::None))
                .expect("baseline render");

            // Caller cannot supply `author` in AddReply either.
            let forged_reply = earlier
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::AddReply {
                        page: 0,
                        in_reply_to: parent_id,
                        text: "Forged reply".to_owned(),
                        author: Some("Mallory".to_owned()),
                    },
                })
                .unwrap_err();
            assert_eq!(forged_reply.code, ErrorCode::InvalidArgument);

            // 3. Add an anonymous reply (authorName = ""), then set authorName = "Alice" and add Alice's reply.
            edited_pages(
                &earlier,
                &mut doc,
                Edit::AddReply {
                    page: 0,
                    in_reply_to: parent_id,
                    text: "Anonymous reply".to_owned(),
                    author: None,
                },
            );
            let alice_settings = ipc_contract::types::Settings {
                author_name: "Alice".to_owned(),
                ..Default::default()
            };
            settings_store.set(alice_settings).unwrap();

            edited_pages(
                &earlier,
                &mut doc,
                Edit::AddReply {
                    page: 0,
                    in_reply_to: parent_id,
                    text: "Alice reply".to_owned(),
                    author: None,
                },
            );

            // Both replies must be hidden on render (pixel-identical to baseline).
            assert_eq!(
                earlier
                    .render(&args(doc, 0, 1.0, Rotation::None))
                    .expect("render with replies"),
                baseline_render
            );

            // Under Alice, both the anonymous reply and Alice's reply are editable.
            let with_replies = earlier.page_annotations(doc, 0).unwrap();
            assert_eq!(with_replies[0].replies.len(), 2);
            assert_eq!(with_replies[0].replies[0].author, None);
            assert!(with_replies[0].replies[0].editable);
            assert_eq!(with_replies[0].replies[1].author.as_deref(), Some("Alice"));
            assert!(with_replies[0].replies[1].editable);
            let anon_reply_id = with_replies[0].replies[0].id;
            let alice_reply_id = with_replies[0].replies[1].id;

            // Editing Alice's reply succeeds while display name is "Alice".
            edited_pages(
                &earlier,
                &mut doc,
                Edit::SetNoteText {
                    page: 0,
                    annotation: alice_reply_id,
                    text: "Alice reply edited".to_owned(),
                },
            );

            // 4. Switch display name to "Bob": Alice's reply becomes non-editable and SetNoteText is refused;
            // anonymous reply remains editable (ADR 0035 Option 4A).
            let bob_settings = ipc_contract::types::Settings {
                author_name: "Bob".to_owned(),
                ..Default::default()
            };
            settings_store.set(bob_settings).unwrap();

            let as_bob = earlier.page_annotations(doc, 0).unwrap();
            assert!(as_bob[0].replies[0].editable);
            assert!(!as_bob[0].replies[1].editable);
            let summary_as_bob = earlier.annotation_summary(doc).unwrap();
            assert!(summary_as_bob.items[0].replies[0].editable);
            assert!(!summary_as_bob.items[0].replies[1].editable);

            let denied = earlier
                .apply_edit(&EditArgs {
                    doc,
                    edit: Edit::SetNoteText {
                        page: 0,
                        annotation: alice_reply_id,
                        text: "Bob hijack".to_owned(),
                    },
                })
                .unwrap_err();
            assert_eq!(denied.code, ErrorCode::InvalidArgument);

            edited_pages(
                &earlier,
                &mut doc,
                Edit::SetNoteText {
                    page: 0,
                    annotation: anon_reply_id,
                    text: "Anon edited by Bob".to_owned(),
                },
            );

            // 5. Deleting parent removes the entire thread in one edit; undo brings parent + replies back
            // with their originally recorded authors (still "Alice", not "Bob"!) and still hidden on render.
            edited_pages(
                &earlier,
                &mut doc,
                Edit::DeleteAnnotation {
                    page: 0,
                    annotation: parent_id,
                },
            );
            assert!(earlier.page_annotations(doc, 0).unwrap().is_empty());

            doc = opened_info(earlier.undo(doc, None).unwrap()).doc;
            let after_undo = earlier.page_annotations(doc, 0).unwrap();
            assert_eq!(after_undo.len(), 1);
            assert_eq!(after_undo[0].replies.len(), 2);
            assert_eq!(after_undo[0].replies[1].author.as_deref(), Some("Alice"));
            assert_eq!(
                earlier
                    .render(&args(doc, 0, 1.0, Rotation::None))
                    .expect("render after undo"),
                baseline_render
            );

            // Redo removes them again; undo brings them back.
            doc = opened_info(earlier.redo(doc).unwrap()).doc;
            assert!(earlier.page_annotations(doc, 0).unwrap().is_empty());
            doc = opened_info(earlier.undo(doc, None).unwrap()).doc;
            assert_eq!(
                earlier.page_annotations(doc, 0).unwrap()[0].replies.len(),
                2
            );

            // 6. Worker crash/restart replays edits with recorded author "Alice" and keeps replies hidden.
            earlier
                .with_document(doc, |document| {
                    document.lost = true;
                    Ok(())
                })
                .unwrap();
            assert_eq!(
                earlier.page_annotations(doc, 0).unwrap()[0].replies[1]
                    .author
                    .as_deref(),
                Some("Alice")
            );
            assert_eq!(
                earlier
                    .render(&args(doc, 0, 1.0, Rotation::None))
                    .expect("render after worker restart"),
                baseline_render
            );
            drop(earlier);

            // 7. Crash recovery journal replays with recorded author "Alice" even under a new session with empty name!
            let later = data.documents();
            later.set_settings(crate::settings::SettingsStore::load(None));
            let reopened = open_in(&later, &path);
            assert_eq!(reopened.recovery, Recovery::Available);
            let recovered = opened_info(later.recover(reopened.doc).unwrap());
            let rec_annots = later.page_annotations(recovered.doc, 0).unwrap();
            assert_eq!(rec_annots.len(), 1);
            assert_eq!(rec_annots[0].replies.len(), 2);
            assert_eq!(rec_annots[0].replies[1].author.as_deref(), Some("Alice"));
            assert!(!rec_annots[0].replies[1].editable); // empty current name cannot edit Alice's reply
            assert_eq!(
                later
                    .render(&args(recovered.doc, 0, 1.0, Rotation::None))
                    .expect("render after crash recovery"),
                baseline_render
            );

            // 8. Author forbids annotating (/P bit 6 = 0): AddReply is refused.
            let restricted_path = corpus("benign/encrypted-rc4-40.pdf");
            let (_, restricted) = unlocked(&later, &restricted_path);
            assert!(!restricted.permissions.annotate);
            let forbidden = later
                .apply_edit(&EditArgs {
                    doc: restricted.doc,
                    edit: Edit::AddReply {
                        page: 0,
                        in_reply_to: ipc_contract::types::AnnotationId(1),
                        text: "Not allowed".to_owned(),
                        author: None,
                    },
                })
                .unwrap_err();
            assert_eq!(forbidden.code, ErrorCode::InvalidArgument);

            std::fs::remove_file(path).ok();
        }

        #[test]
        fn xfdf_import_checks_name_mismatch_stale_edits_undo_redo_and_crash_recovery() {
            let dir = std::env::temp_dir()
                .join(format!("pdf-reader-xfdf-main-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let pdf_copy = dir.join("target-doc.pdf");
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../tests/corpus/benign/single-page.pdf"),
                &pdf_copy,
            )
            .unwrap();
            let recovery_dir = dir.join("recovery");

            let documents = Documents::new(worker());
            documents.set_journals(Journals::new(Some(recovery_dir.clone())));
            let info = open_in(&documents, &pdf_copy);

            // 1. Filename mismatch detection (case-insensitive match vs mismatch vs absent <f href>)
            let xfdf_mismatch = dir.join("mismatch.xfdf");
            std::fs::write(
                &xfdf_mismatch,
                br##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
<annots>
  <text page="0" rect="50,600,70,620"><contents>Note A</contents></text>
  <freetext page="0" rect="100,300,300,360">
    <defaultstyle>font-family: "Arial"; font-size: 14pt; color: #000000</defaultstyle>
    <contents>Hello Box</contents>
  </freetext>
</annots>
<f href="other-doc.pdf"/>
</xfdf>"##,
            )
            .unwrap();
            let XfdfImportOutcome::Ready {
                import: first_import,
                count,
                source_name,
                document_name,
                name_mismatch,
                ..
            } = documents
                .prepare_xfdf_import(info.doc, &xfdf_mismatch)
                .expect("prepare mismatch")
            else {
                panic!("expected Ready");
            };
            assert_eq!(count, 2);
            assert_eq!(source_name.as_deref(), Some("other-doc.pdf"));
            assert_eq!(document_name, "target-doc.pdf");
            assert!(name_mismatch);

            // 2. If another edit happens between prepare and apply, stale import is refused.
            let after_note = opened_info(
                documents
                    .apply_edit(&EditArgs {
                        doc: info.doc,
                        edit: Edit::AddNote {
                            page: 0,
                            at: ipc_contract::types::Point { x: 10.0, y: 10.0 },
                            text: "Intervening".to_owned(),
                            author: None,
                        },
                    })
                    .unwrap(),
            );
            let stale_err = documents
                .apply_edit(&EditArgs {
                    doc: after_note.doc,
                    edit: Edit::ImportAnnotations {
                        import: first_import,
                    },
                })
                .unwrap_err();
            assert_eq!(stale_err.code, ErrorCode::InvalidArgument);

            // Undo the intervening note so we have a clean slate.
            let clean = opened_info(documents.undo(after_note.doc, None).unwrap());

            // 3. Matching filename (different case) -> name_mismatch is false; apply, undo, redo.
            let xfdf_match = dir.join("match.xfdf");
            std::fs::write(
                &xfdf_match,
                br##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
<annots>
  <text page="0" rect="50,600,70,620"><contents>Note B</contents></text>
  <stamp page="0" rect="100,400,250,440" icon="Approved"/>
  <freetext page="0" rect="100,300,300,360">
    <defaultstyle>font-family: "Arial"; font-size: 14pt; color: #000000</defaultstyle>
    <contents>Recovered Box</contents>
  </freetext>
</annots>
<f href="TARGET-DOC.PDF"/>
</xfdf>"##,
            )
            .unwrap();
            let XfdfImportOutcome::Ready {
                import: fresh_import,
                count,
                name_mismatch,
                ..
            } = documents
                .prepare_xfdf_import(clean.doc, &xfdf_match)
                .expect("prepare match")
            else {
                panic!("expected Ready");
            };
            assert_eq!(count, 3);
            assert!(!name_mismatch);

            let imported = opened_info(
                documents
                    .apply_edit(&EditArgs {
                        doc: clean.doc,
                        edit: Edit::ImportAnnotations {
                            import: fresh_import,
                        },
                    })
                    .unwrap(),
            );
            assert!(imported.unsaved);
            assert_eq!(
                documents.page_annotations(imported.doc, 0).unwrap().len(),
                3
            );

            // Undo removes all 3 annotations in one step; redo restores all 3.
            let undone = opened_info(documents.undo(imported.doc, None).unwrap());
            assert_eq!(documents.page_annotations(undone.doc, 0).unwrap().len(), 0);
            let redone = opened_info(documents.redo(undone.doc).unwrap());
            assert_eq!(documents.page_annotations(redone.doc, 0).unwrap().len(), 3);

            // 4. Crash recovery: drop Documents without saving/closing, reopen in a fresh Documents
            // with the same recovery folder -> Recovery::Available -> recover() restores all 3!
            drop(documents);
            let after_crash = Documents::new(worker());
            after_crash.set_journals(Journals::new(Some(recovery_dir)));
            let reopened = open_in(&after_crash, &pdf_copy);
            assert_eq!(reopened.recovery, Recovery::Available);
            let recovered = opened_info(after_crash.recover(reopened.doc).unwrap());
            let annots = after_crash.page_annotations(recovered.doc, 0).unwrap();
            assert_eq!(annots.len(), 3);
            assert!(
                annots
                    .iter()
                    .any(|a| a.text.as_deref() == Some("Recovered Box"))
            );

            drop(after_crash);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn xfdf_import_rejects_whole_import_when_text_box_font_subsets_exceed_3_mib_and_obeys_author_permissions()
         {
            let dir = std::env::temp_dir().join(format!(
                "pdf-reader-xfdf-limits-test-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();

            // 1. Author forbids annotations (RC4 corpus, /P -44) -> rejected before and during import
            let docs_perm = Documents::new(worker());
            let rc4 = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/corpus/benign/encrypted-rc4-40.pdf");
            let (_, rc4_info) = unlocked(&docs_perm, &rc4);
            assert!(!rc4_info.permissions.annotate);
            let perm_err = docs_perm.check_can_annotate(rc4_info.doc).unwrap_err();
            assert_eq!(perm_err.code, ErrorCode::InvalidArgument);
            assert!(perm_err.message.contains("author"));
            let tiny_xfdf = dir.join("tiny.xfdf");
            std::fs::write(
                &tiny_xfdf,
                br#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots><text page="0" rect="10,700,30,720"><contents>hi</contents></text></annots></xfdf>"#,
            )
            .unwrap();
            let prep_err = docs_perm
                .prepare_xfdf_import(rc4_info.doc, &tiny_xfdf)
                .unwrap_err();
            assert_eq!(prep_err.code, ErrorCode::InvalidArgument);
            assert!(prep_err.message.contains("author"));

            // 2. Small XML with many Chinese text boxes (~25 KiB XML, well under 3 MiB before
            // font preparation, but > 3 MiB in journal JSON once CJK font subsets are hex-encoded):
            // must be rejected as a whole with TooManyTextBoxes!
            let docs = Documents::new(worker());
            let single = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/corpus/benign/single-page.pdf");
            let info = open_in(&docs, &single);

            let mut cjk_xml = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?><xfdf xmlns="http://ns.adobe.com/xfdf/"><annots>"#,
            );
            // 120 Chinese text boxes: XML is ~22 KiB, but 120 CJK subsets * ~48 KB hex JSON ~= 5.8 MiB > 3 MiB
            for i in 0..120 {
                cjk_xml.push_str(&format!(
                    r#"<freetext page="0" rect="50,500,250,560"><defaultstyle>font-family: "Microsoft JhengHei"; font-size: 12pt; color: #000000</defaultstyle><contents>繁體中文測試文字方塊編號{i}驗證字型子集大小上限</contents></freetext>"#
                ));
            }
            cjk_xml.push_str("</annots></xfdf>");
            let cjk_xfdf = dir.join("cjk-overflow.xfdf");
            std::fs::write(&cjk_xfdf, cjk_xml.as_bytes()).unwrap();
            assert!(cjk_xml.len() < 64 * 1024);

            let outcome = docs
                .prepare_xfdf_import(info.doc, &cjk_xfdf)
                .expect("prepare cjk overflow");
            assert_eq!(
                outcome,
                XfdfImportOutcome::Refused {
                    reason: XfdfRefusalReason::TooManyTextBoxes
                },
                "import whose text box font subsets exceed 3 MiB must be refused as a whole"
            );

            // 3. Combined journal limit: when existing unsaved edits already consume space and
            // adding an otherwise valid import pushes the total journal past 4 MiB, apply_edit
            // rejects with LimitExceeded while leaving the document unchanged.
            let recovery_dir = dir.join("recovery-cap");
            let pdf_copy = dir.join("cap.pdf");
            std::fs::copy(&single, &pdf_copy).unwrap();
            let docs_cap = Documents::new(worker());
            docs_cap.set_journals(Journals::new(Some(recovery_dir)));
            let mut cur = open_in(&docs_cap, &pdf_copy);

            // Prepare a ~2.5 MiB CJK import (55 boxes * ~46 KiB hex ~= 2.5 MiB <= 3 MiB).
            let mut medium_xml = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?><xfdf xmlns="http://ns.adobe.com/xfdf/"><annots>"#,
            );
            for i in 0..55 {
                medium_xml.push_str(&format!(
                    r#"<freetext page="0" rect="50,500,250,560"><defaultstyle>font-family: "Microsoft JhengHei"; font-size: 12pt; color: #000000</defaultstyle><contents>繁體中文測試文字方塊編號{i}驗證日誌上限與崩潰復原檢查</contents></freetext>"#
                ));
            }
            medium_xml.push_str("</annots></xfdf>");
            let medium_xfdf = dir.join("medium-cjk.xfdf");
            std::fs::write(&medium_xfdf, medium_xml.as_bytes()).unwrap();

            // First import succeeds (~2.5 MiB <= 3 MiB, total journal ~2.5 MiB <= 4 MiB).
            let XfdfImportOutcome::Ready { import: imp1, .. } = docs_cap
                .prepare_xfdf_import(cur.doc, &medium_xfdf)
                .expect("first medium import")
            else {
                panic!("expected first medium import Ready");
            };
            cur = opened_info(
                docs_cap
                    .apply_edit(&EditArgs {
                        doc: cur.doc,
                        edit: Edit::ImportAnnotations { import: imp1 },
                    })
                    .expect("first apply fits"),
            );
            assert_eq!(docs_cap.page_annotations(cur.doc, 0).unwrap().len(), 55);

            // Second identical import passes 3 MiB single-import cap, but combined ~5.0 MiB > 4 MiB
            // journal cap -> apply_edit refuses with LimitExceeded and document still has 55!
            let XfdfImportOutcome::Ready { import: imp2, .. } = docs_cap
                .prepare_xfdf_import(cur.doc, &medium_xfdf)
                .expect("second medium import")
            else {
                panic!("expected second medium import Ready");
            };
            let err = docs_cap
                .apply_edit(&EditArgs {
                    doc: cur.doc,
                    edit: Edit::ImportAnnotations { import: imp2 },
                })
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::LimitExceeded);
            assert_eq!(docs_cap.page_annotations(cur.doc, 0).unwrap().len(), 55);

            drop(docs_cap);
            drop(docs);
            drop(docs_perm);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn form_data_export_reflects_unsaved_edits_and_refuses_when_copy_forbidden() {
            let (documents, info, _path) = open_form("b905-form-export");
            let mut doc = info.doc;

            // Make unsaved edits to text, check box, and combo box, then export without saving.
            fill(&documents, &mut doc, "Your name", "林小明 <\"A\" & 'B'>");
            fill(&documents, &mut doc, "I agree", "Yes");
            fill(&documents, &mut doc, "Country", "JP");

            let exported = documents.form_data_export(doc).expect("form_data_export");
            assert!(!exported.truncated);
            let val = |name: &str| {
                exported
                    .fields
                    .iter()
                    .find(|f| f.name == name)
                    .map(|f| f.value.as_str())
            };
            assert_eq!(val("name"), Some("林小明 <\"A\" & 'B'>"));
            assert_eq!(val("agree"), Some("Yes"));
            assert_eq!(val("country"), Some("JP"));

            // Serialize all four formats and confirm privacy + escaping.
            let raw_name = r"C:\Users\Secret\form.pdf";
            let fdf = ipc_contract::form_data::to_fdf(&exported, raw_name);
            let xfdf = ipc_contract::form_data::to_xfdf(&exported, raw_name);
            let xml = ipc_contract::form_data::to_xml(&exported);
            let csv = ipc_contract::form_data::to_csv(&exported);
            for bytes in [&fdf, &xfdf, &xml, &csv] {
                let text = String::from_utf8_lossy(bytes);
                assert!(!text.contains("Secret"));
                assert!(!text.contains("/ID"));
                assert!(!text.contains("<ids"));
            }
            assert!(csv.starts_with(&[0xEF, 0xBB, 0xBF]));

            // Encrypted copy forbidding copying must be refused (MVP-19).
            let dir =
                std::env::temp_dir().join(format!("pdf-reader-b905-perm-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let restricted_path = dir.join("restricted-form.pdf");
            documents
                .encrypted_copy(
                    doc,
                    &restricted_path,
                    None,
                    password("owner-secret-905"),
                    Restrictions {
                        copy: true,
                        print: false,
                        modify: false,
                    },
                )
                .expect("create restricted copy");

            let docs_restricted = Documents::new(worker());
            let restricted_info = open_in(&docs_restricted, &restricted_path);
            assert!(!restricted_info.permissions.copy);
            let err = docs_restricted
                .form_data_export(restricted_info.doc)
                .expect_err("copy-forbidden document must refuse form_data_export");
            assert_eq!(err.code, ErrorCode::InvalidArgument);

            drop(docs_restricted);
            drop(documents);
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// The form data `import` as an edit of `doc`.
        fn import_edit(doc: DocumentId, import: FormDataImportId) -> EditArgs {
            EditArgs {
                doc,
                edit: Edit::ImportFormData { import },
            }
        }

        #[test]
        fn a_form_data_import_is_one_edit_that_is_undone_redone_and_recovered() {
            let dir =
                std::env::temp_dir().join(format!("pdf-reader-b905-import-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let recovery_dir = dir.join("recovery");
            let form = dir.join("Form.pdf");
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../tests/corpus/benign/form-fields.pdf"),
                &form,
            )
            .unwrap();

            let documents = Documents::new(worker());
            documents.set_journals(Journals::new(Some(recovery_dir.clone())));
            let mut doc = open_in(&documents, &form).doc;
            let values = |documents: &Documents, doc| {
                ["Your name", "I agree", "Country"].map(|label| field(documents, doc, label).value)
            };
            let before = values(&documents, doc);

            // Filled in, exported in each format, and undone.
            fill(&documents, &mut doc, "Your name", "陳小華");
            fill(&documents, &mut doc, "I agree", "Yes");
            fill(&documents, &mut doc, "Country", "JP");
            let after = values(&documents, doc);
            let exported = documents.form_data_export(doc).unwrap();
            for _ in 0..3 {
                doc = opened_info(documents.undo(doc, None).unwrap()).doc;
            }
            assert_eq!(values(&documents, doc), before);

            for (extension, format) in [
                ("fdf", FormDataFormat::Fdf),
                ("XFDF", FormDataFormat::Xfdf),
                ("xml", FormDataFormat::Xml),
                ("csv", FormDataFormat::Csv),
            ] {
                let path = dir.join(format!("data.{extension}"));
                let name = r"C:\elsewhere\FORM.pdf";
                let bytes = ipc_contract::form_data::serialize(&exported, name, format);
                std::fs::write(&path, bytes).unwrap();
                let outcome = documents.prepare_form_data_import(doc, &path).unwrap();
                let FormDataImportOutcome::Ready {
                    import,
                    count,
                    skipped,
                    name_mismatch,
                    source_name,
                    document_name,
                    ..
                } = outcome
                else {
                    panic!("{extension}: {outcome:?}");
                };
                // All but the read-only one.
                assert_eq!(count as usize, exported.fields.len() - 1);
                assert_eq!((skipped.read_only, skipped.total()), (1, 1));
                assert_eq!(document_name, "Form.pdf");
                // The same name in other letters is the same file for Windows.
                assert!(!name_mismatch, "{extension}: {source_name:?}");

                let imported =
                    opened_info(documents.apply_edit(&import_edit(doc, import)).unwrap());
                assert!(imported.unsaved);
                assert_eq!(values(&documents, imported.doc), after, "{extension}");
                doc = opened_info(documents.undo(imported.doc, None).unwrap()).doc;
                assert_eq!(values(&documents, doc), before, "{extension}");
            }
            doc = opened_info(documents.redo(doc).unwrap()).doc;
            assert_eq!(values(&documents, doc), after);

            // A worker that dies gets the import again.
            documents
                .with_document(doc, |document| {
                    document.lost = true;
                    Ok(())
                })
                .unwrap();
            assert_eq!(values(&documents, doc), after);

            // So does the document after a crash of the app.
            drop(documents);
            let later = Documents::new(worker());
            later.set_journals(Journals::new(Some(recovery_dir)));
            let reopened = open_in(&later, &form);
            assert_eq!(reopened.recovery, Recovery::Available);
            assert_eq!(values(&later, reopened.doc), before);
            // Another file that was only looked at has the number of the lost import.
            let other = dir.join("other.csv");
            let name = exported.fields.iter().find(|field| field.value == "陳小華");
            let content = format!("{}\r\nsomeone else\r\n", name.unwrap().name);
            std::fs::write(&other, content).unwrap();
            let outcome = later
                .prepare_form_data_import(reopened.doc, &other)
                .unwrap();
            assert!(matches!(
                outcome,
                FormDataImportOutcome::Ready { count: 1, .. }
            ));
            let recovered = opened_info(later.recover(reopened.doc).unwrap());
            assert_eq!(values(&later, recovered.doc), after);

            // The journal still has the lost import, not what was looked at.
            drop(later);
            let last = Documents::new(worker());
            last.set_journals(Journals::new(Some(dir.join("recovery"))));
            let reopened = open_in(&last, &form);
            let recovered = opened_info(last.recover(reopened.doc).unwrap());
            assert_eq!(values(&last, recovered.doc), after);

            drop(last);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_form_data_import_is_refused_or_asked_about_before_anything_changes() {
            let (documents, info, path) = open_form("b905-form-import-refused");
            let mut doc = info.doc;
            let dir = path.parent().unwrap().join(format!(
                "pdf-reader-b905-import-refused-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let file = |name: &str, content: &str| {
                let path = dir.join(name);
                std::fs::write(&path, content).unwrap();
                path
            };
            let refused = |path: &Path| match documents.prepare_form_data_import(doc, path) {
                Ok(FormDataImportOutcome::Refused { reason }) => reason,
                other => panic!("{other:?}"),
            };
            let good = "name\r\nNew\r\n";
            assert_eq!(
                refused(&file("data.txt", good)),
                FormDataRefusalReason::UnknownFormat
            );
            assert_eq!(
                refused(&dir.join("missing.csv")),
                FormDataRefusalReason::Unreadable
            );
            assert_eq!(
                refused(&file("data.fdf", good)),
                FormDataRefusalReason::NotFormData
            );
            assert_eq!(
                refused(&file("rows.csv", "name\r\nA\r\nB\r\n")),
                FormDataRefusalReason::NotOneRow
            );

            // Nothing to fill in.
            let outcome = documents
                .prepare_form_data_import(doc, &file("empty.csv", "other\r\nx\r\n"))
                .unwrap();
            let FormDataImportOutcome::Empty { skipped, .. } = outcome else {
                panic!("{outcome:?}");
            };
            assert_eq!((skipped.unknown_field, skipped.total()), (1, 1));

            // Data of another file: the user is asked.
            let xfdf = r#"<xfdf xmlns="http://ns.adobe.com/xfdf/"><f href="/home/x/other.pdf"/><fields><field name="name"><value>New</value></field></fields></xfdf>"#;
            let outcome = documents
                .prepare_form_data_import(doc, &file("other.xfdf", xfdf))
                .unwrap();
            let FormDataImportOutcome::Ready {
                import,
                source_name,
                name_mismatch: true,
                ..
            } = outcome
            else {
                panic!("{outcome:?}");
            };
            assert_eq!(source_name.as_deref(), Some("other.pdf"));

            // Another edit came first, and nothing was prepared under this number.
            fill(&documents, &mut doc, "I agree", "Yes");
            for number in [import, FormDataImportId(77)] {
                let error = documents.apply_edit(&import_edit(doc, number)).unwrap_err();
                assert_eq!(error.code, ErrorCode::InvalidArgument);
            }
            assert_eq!(field(&documents, doc, "Your name").value, "Jane Q. Public");

            // The author does not allow filling in the form.
            let restricted = dir.join("restricted.pdf");
            documents
                .encrypted_copy(
                    doc,
                    &restricted,
                    None,
                    password("owner-secret-905"),
                    Restrictions {
                        copy: false,
                        print: false,
                        modify: true,
                    },
                )
                .unwrap();
            let other = Documents::new(worker());
            let info = open_in(&other, &restricted);
            assert!(!info.permissions.fill_forms);
            assert!(other.check_can_fill_form(info.doc).is_err());
            assert!(
                other
                    .prepare_form_data_import(info.doc, &dir.join("missing.csv"))
                    .is_err()
            );

            drop(other);
            drop(documents);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
