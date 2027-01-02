//! Tauri commands for opening and closing documents (docs/architecture/ipc-contract.md).
//! Paths never cross into the WebView: the dialog runs here, and results arrive as
//! [`OpenEvent`]s carrying only a `TabId`, a `DocumentId` and a file name.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ipc_contract::limits::{MAX_BATCH_FILES, MAX_CREATE_SOURCES};
use ipc_contract::types::{
    AccessibilityReport, AddSignatureImageArgs, AnnotationId, AnnotationSummary,
    AnnotationSummaryFormat, AnnotationSummaryOutcome, AttachmentId, AttachmentInfo, BatchArgs,
    BatchEvent, BatchOperation, BatchReport, CaptureProtection, CompareExportFormat,
    CompareTextArgs, CompareTextResult, CompressArgs, CompressResult, CreateKind, CreateResult,
    DecryptArgs, DocumentFonts, DocumentId, DocumentInfo, DocumentProperties, EditArgs,
    EncryptArgs, ErrorCode, ExplorerCreateStatus, ExportAnnotationSummaryArgs, ExportArgs,
    ExportCompareTextArgs, ExportCompareTextOutcome, ExportDone, ExportEvent, ExportFormDataArgs,
    ExportFormat, ExportXfdfArgs, FileRecordingArgs, FindPersonalDataQuery, FontImport, FontInfo,
    FormDataExportOutcome, FormDataImportOutcome, FormField, ImportFormDataArgs, ImportXfdfArgs,
    IndexSearchArgs, IndexSearchEvent, IpcError, LanguageImport, LayersResult, LinkArgs,
    LinkPreview, MarkCheck, MergeAddOutcome, MergeProgressEvent, MergeRemoveArgs, MergeResult,
    MergeRunArgs, MergeUnlockArgs, OcrArgs, OcrFocusArgs, OcrLanguages, OpenEvent, OpenIndexedArgs,
    OutlineLinkArgs, OutlineResult, PageAnnotation, PageLink, PageMarksCopyArgs, PageText,
    PagesSource, Password, PersonalDataMatches, PrepareSignatureStampArgs, PrepareTextBoxArgs,
    PreparedTextBox, RecentFile, RecentId, RedactionSummary, RememberedPasswords,
    RemoteAddressArgs, RemoveFontArgs, RemoveLanguageArgs, RenderPageArgs, RequestId, Rotation,
    SanitizeArgs, SanitizeResult, SaveAttachmentResult, SaveResult, ScanCreateResult, ScanEvent,
    ScanListResult, ScanPageMoveArgs, ScanPageRemoveArgs, ScanPageRotateArgs, ScanStartArgs,
    SearchArgs, SearchEvent, SearchableCopyArgs, SearchableCopyResult, SensitiveArgs,
    SensitiveFile, SensitiveId, Settings, SignArgs, SignCheck, SignResult, SignatureImage,
    SignatureImageArgs, SignatureReport, SigningFile, SigningFileKey, SigningKey, SigningStoreKey,
    SpeakArgs, SpeechEvent, SpeechVoice, StampImageInfo, StoreCertificate, TabId, TextBoxInfo,
    TextIndexStatus, ToggleLayerArgs, UndoArgs, UnlockArgs, UnlockOutcome, UnlockSourceArgs,
    UpdateCheck, WatermarkContent, XfdfImportOutcome, XfdfOutcome,
};
use ipc_contract::validate::{Validate, check_clipboard_text, check_page_index};
use tauri::ipc::{Channel, Response};
use tauri::{AppHandle, DragDropEvent, Manager, WebviewWindow, Window, WindowEvent};

use crate::background;
use crate::batch::{self, Batches};
use crate::capture::{self, CaptureGuard};
use crate::clipboard;
use crate::compare;
use crate::create_pdf;
use crate::documents::{self, Documents};
use crate::events::OpenEvents;
use crate::explorer_create::{ExplorerCreate, ReadyBatch};
use crate::export::{self, Exports, ImageKind};
use crate::file_dialog;
use crate::font_jobs::FontJobs;
use crate::merge_pdfs::{self, MergeManager};
use crate::ocr::Ocr;
use crate::recent::RecentFiles;
use crate::render::Renderer;
use crate::scan::ScanManager;
use crate::search::{self, Searches};
use crate::sensitive::SensitiveFiles;
use crate::settings::SettingsStore;
use crate::signature_images::SignatureImages;
use crate::signing::{self, ChosenCertificate, ListedCertificates, Signer};
use crate::speech::SpeechService;
use crate::text_index::{self, IndexFacts, Source as _, TextIndex};
use crate::xfdf;

/// Registers the frontend's channel for [`OpenEvent`]s.
#[tauri::command]
pub async fn subscribe_open_events(
    app: AppHandle,
    on_event: Channel<OpenEvent>,
) -> Result<(), IpcError> {
    blocking(move || {
        let documents = app.state::<Documents>();
        let ocr = app.state::<Arc<Ocr>>();
        let capture = app.state::<CaptureGuard>().state();
        let explorer_create = app.state::<ExplorerCreate>().snapshot();
        app.state::<OpenEvents>().subscribe(on_event, || {
            let mut events = Vec::new();
            if capture != CaptureProtection::Off {
                events.push(OpenEvent::CaptureProtection { state: capture });
            }
            events.extend(documents.snapshot());
            events.extend(ocr.snapshot());
            if let Some(event) = explorer_create {
                events.push(event);
            }
            events
        });
        Ok(())
    })
    .await
}

/// Set while the open dialog is showing.
static DIALOG_SHOWING: AtomicBool = AtomicBool::new(false);

/// Shows the system's open dialog (PDF files only; several can be picked; nothing is added to
/// the recent items of Windows, #86). Returns false if the user cancelled, or if a dialog is
/// already showing; otherwise every file gets a tab and the outcomes arrive on the open-events
/// channel.
#[tauri::command]
pub async fn open_document_dialog(app: AppHandle, window: WebviewWindow) -> Result<bool, IpcError> {
    // The dialog is modal to the window, but the page could still ask twice.
    if DIALOG_SHOWING.swap(true, Ordering::SeqCst) {
        return Ok(false);
    }
    struct Showing;
    impl Drop for Showing {
        fn drop(&mut self) {
            DIALOG_SHOWING.store(false, Ordering::SeqCst);
        }
    }
    let _showing = Showing;

    let Some(files) = crate::file_dialog::pick_pdfs(&window).await? else {
        return Ok(false);
    };
    open_paths(&app, files);
    Ok(true)
}

/// Opens the file of a tab that failed to open again (after `workerCrashed`, `workerTimeout` or
/// `unreadable`), in the same tab. The outcome arrives on the open-events channel.
#[tauri::command]
pub async fn retry_open(app: AppHandle, tab: TabId) -> Result<(), IpcError> {
    blocking(move || {
        let result = app
            .state::<Documents>()
            .retry(tab, &|event| report(&app, event));
        after_tabs_changed(&app);
        result
    })
    .await
}

/// Tries a password on a tab whose file is encrypted (MVP-16). It goes to that tab's worker
/// only and is wiped afterwards; whether it opened the file arrives on the open channel. With
/// `remember` it is also remembered once it has opened the file (B2-25, ADR 0017), and the answer
/// says why it was not, if it was not.
#[tauri::command]
pub async fn unlock_tab(app: AppHandle, args: UnlockArgs) -> Result<UnlockOutcome, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let UnlockArgs {
        tab,
        password,
        remember,
    } = args;
    blocking(move || {
        let result = app
            .state::<Documents>()
            .unlock(tab, password, remember, &|event| report(&app, event));
        after_tabs_changed(&app);
        result
    })
    .await
}

/// Forgets the password the app remembers for the file of a tab (B2-25, ADR 0017). The document
/// stays open; its new state arrives on the open-events channel.
#[tauri::command]
pub async fn forget_password(app: AppHandle, tab: TabId) -> Result<(), IpcError> {
    blocking(move || {
        let event = app.state::<Documents>().forget_password(tab)?;
        app.state::<OpenEvents>().send(event);
        Ok(())
    })
    .await
}

/// Forgets every password the app remembers (B2-25, ADR 0017); answers how many there were.
#[tauri::command]
pub async fn forget_all_passwords(app: AppHandle) -> Result<u32, IpcError> {
    blocking(move || app.state::<Documents>().forget_all_passwords()).await
}

/// How many passwords the app remembers, and the most it will (B2-25, ADR 0017).
#[tauri::command]
pub async fn get_remembered_passwords(app: AppHandle) -> Result<RememberedPasswords, IpcError> {
    blocking(move || app.state::<Documents>().remembered_passwords()).await
}

/// Asks for the PDF file whose pages go into `doc` (B2-06, docs/architecture/merge.md) in the
/// system's open dialog, and makes a clean copy of it, which the document keeps. The path stays
/// in the main process: the file is opened here, read-only, and `doc`'s worker, which scans it
/// and writes the copy, gets that handle. `null` when the user closes the dialog; an encrypted
/// file answers `encrypted`, and `unlock_pages_source` gives the password.
#[tauri::command]
pub async fn pick_pages_source(
    app: AppHandle,
    window: WebviewWindow,
    doc: DocumentId,
) -> Result<Option<PagesSource>, IpcError> {
    // The user is not asked for a file the author does not let the document take pages from.
    app.state::<Documents>().check_can_insert_pages(doc)?;
    let Some(path) = file_dialog::pick_pages_source(&window).await? else {
        return Ok(None);
    };
    blocking(move || {
        app.state::<Documents>()
            .prepare_pages_source(doc, &path, None)
            .map(Some)
    })
    .await
}

/// Tries a password on the encrypted file `pick_pages_source` just could not open (B2-06). It
/// goes to the document's worker only and is wiped afterwards. A wrong one answers `encrypted`
/// again, and the file waits for another.
#[tauri::command]
pub async fn unlock_pages_source(
    app: AppHandle,
    args: UnlockSourceArgs,
) -> Result<PagesSource, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let UnlockSourceArgs { doc, password } = args;
    blocking(move || app.state::<Documents>().unlock_pages_source(doc, password)).await
}

/// Closes a tab (MVP-14): its document's worker ends and its path is forgotten.
#[tauri::command]
pub async fn close_tab(app: AppHandle, tab: TabId) -> Result<(), IpcError> {
    blocking(move || {
        let doc = app.state::<Documents>().doc_of(tab);
        let result = app.state::<Documents>().close(tab);
        if let Some(doc) = doc {
            app.state::<compare::CompareCache>().invalidate_doc(doc);
        }
        after_tabs_changed(&app);
        result
    })
    .await
}

/// The tab the window shows (`None` when there is none), for the window title (MVP-14). The
/// title uses the file name the main process has for that tab.
#[tauri::command]
pub async fn set_active_tab(app: AppHandle, tab: Option<TabId>) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<Documents>().set_active(tab);
        show_active_in_title(&app);
        Ok(())
    })
    .await
}

/// The recently opened files (#73): file names and ids; the paths stay in the main process.
#[tauri::command]
pub async fn get_recent_files(app: AppHandle) -> Result<Vec<RecentFile>, IpcError> {
    blocking(move || checked(app.state::<RecentFiles>().list())).await
}

/// Opens a recently opened file in a new tab, by its id. A file that is gone is taken off the
/// list and reported as `unreadable`; otherwise the outcome arrives on the open-events channel.
#[tauri::command]
pub async fn open_recent_file(app: AppHandle, id: RecentId) -> Result<(), IpcError> {
    blocking(move || {
        let recent = app.state::<RecentFiles>();
        let path = recent.path(id).ok_or_else(unknown_recent_file)?;
        if !path.is_file() {
            let _ = recent.remove(id);
            return Err(IpcError {
                code: ErrorCode::Unreadable,
                message: "the file is no longer there".to_owned(),
            });
        }
        open_paths(&app, vec![path]);
        Ok(())
    })
    .await
}

/// Takes a file off the recent files list and returns the list.
#[tauri::command]
pub async fn remove_recent_file(app: AppHandle, id: RecentId) -> Result<Vec<RecentFile>, IpcError> {
    blocking(move || {
        let list = app
            .state::<RecentFiles>()
            .remove(id)
            .map_err(|_| unknown_recent_file())?;
        checked(list)
    })
    .await
}

/// Empties the recent files list; the files the user asked not to record stay unrecorded.
#[tauri::command]
pub async fn clear_recent_files(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<RecentFiles>().clear();
        // With them, the unsaved changes earlier runs left (B2-13): they name the files too.
        app.state::<Documents>().clear_unused_journals();
        // And the text index (B3-21, ADR 0026), which has the files' text: a larger trace still.
        app.state::<Arc<TextIndex>>().clear();
        Ok(())
    })
    .await
}

/// Whether the file of an open document may be on the recent files list ("不記錄此檔案").
#[tauri::command]
pub async fn get_file_recording(app: AppHandle, doc: DocumentId) -> Result<bool, IpcError> {
    blocking(move || {
        let path = document_path(&app, doc)?;
        Ok(app.state::<RecentFiles>().is_recorded(&path))
    })
    .await
}

/// Sets whether the file of an open document may be on the recent files list. Not recording it
/// takes it off the list; the choice is kept as a salted hash, not as the path.
#[tauri::command]
pub async fn set_file_recording(app: AppHandle, args: FileRecordingArgs) -> Result<(), IpcError> {
    blocking(move || {
        let path = document_path(&app, args.doc)?;
        let list = app.state::<SettingsStore>().get().record_recent_files;
        app.state::<RecentFiles>()
            .set_recorded(&path, args.record, list)
            .map_err(|_| IpcError {
                code: ErrorCode::Internal,
                message: "no randomness for the list of files not to record".to_owned(),
            })?;
        // The text index follows (B3-21): a file not to record leaves it at once.
        match app.state::<Documents>().tab_of(args.doc) {
            Some(tab) if args.record => app
                .state::<Arc<TextIndex>>()
                .consider(&IndexSource(app.clone()), tab),
            _ => app.state::<Arc<TextIndex>>().forget(&path),
        }
        Ok(())
    })
    .await
}

/// Forgets which files the user asked not to record (the settings page, B2-12).
#[tauri::command]
pub async fn clear_recent_exclusions(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<RecentFiles>().forget_exclusions();
        Ok(())
    })
    .await
}

/// What writing the sensitive mark into an open document's file, or taking it out, would do
/// (B3-05, ADR 0010): asked before the user confirms.
#[tauri::command]
pub async fn check_sensitive_mark(app: AppHandle, doc: DocumentId) -> Result<MarkCheck, IpcError> {
    blocking(move || app.state::<Documents>().mark_check(doc)).await
}

/// Writes the sensitive mark into an open document's file, or takes it out (B3-05, ADR 0004, ADR
/// 0010), once the user confirmed: appended to the file. The list of files marked on this
/// computer follows; a marked file leaves the recent files list, and one no longer marked goes
/// on it like a file that opens. The tab's new state arrives on the open-events channel.
#[tauri::command]
pub async fn set_sensitive(app: AppHandle, args: SensitiveArgs) -> Result<(), IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let SensitiveArgs {
            doc,
            sensitive,
            password,
        } = args;
        let (identifier, event) = app
            .state::<Documents>()
            .set_sensitive(doc, sensitive, password)?;
        let list = app.state::<SensitiveFiles>();
        match (&event, sensitive) {
            (OpenEvent::Opened { info, .. }, true) => list.add(identifier, &info.display_name),
            _ => list.remove_identifier(&identifier),
        }
        report(&app, event);
        after_tabs_changed(&app);
        Ok(())
    })
    .await
}

/// The files marked as sensitive on this computer (B3-05), most recently marked first: their
/// names, and whether each is open in a tab.
#[tauri::command]
pub async fn get_sensitive_files(app: AppHandle) -> Result<Vec<SensitiveFile>, IpcError> {
    blocking(move || sensitive_files(&app)).await
}

/// Takes a file off the list of files marked as sensitive on this computer (B3-05) and returns
/// the list. The file stays marked: the mark is in the file.
#[tauri::command]
pub async fn remove_sensitive_file(
    app: AppHandle,
    id: SensitiveId,
) -> Result<Vec<SensitiveFile>, IpcError> {
    blocking(move || {
        app.state::<SensitiveFiles>()
            .remove(id)
            .map_err(|_| IpcError {
                code: ErrorCode::InvalidArgument,
                message: "no such file on the list".to_owned(),
            })?;
        sensitive_files(&app)
    })
    .await
}

fn sensitive_files(app: &AppHandle) -> Result<Vec<SensitiveFile>, IpcError> {
    let open = app.state::<Documents>().open_identifiers();
    let list: Vec<SensitiveFile> = app
        .state::<SensitiveFiles>()
        .list()
        .into_iter()
        .map(|file| SensitiveFile {
            id: file.id,
            open: open.contains(&file.identifier),
            display_name: file.name,
        })
        .collect();
    list.validate().map_err(|error| IpcError {
        code: ErrorCode::Internal,
        message: format!("invalid list of sensitive files: {error}"),
    })?;
    Ok(list)
}

/// Puts text the page copied from a sensitive document on the clipboard (B3-05, ADR 0004), with
/// the formats that keep it out of Windows' clipboard history and cloud clipboard. The text is the
/// page's to copy anyway (`navigator.clipboard` writes it for any other document): nothing is
/// read from the clipboard, and nothing else is written.
#[tauri::command]
pub async fn copy_protected_text(window: WebviewWindow, text: String) -> Result<(), IpcError> {
    check_clipboard_text(&text).map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let owner = window
        .hwnd()
        .map_err(|_| IpcError {
            code: ErrorCode::Internal,
            message: "the window has no handle".to_owned(),
        })?
        .0 as isize;
    blocking(move || clipboard::write_protected(owner as _, &text)).await
}

/// The user's settings (B2-12).
#[tauri::command]
pub async fn get_settings(app: AppHandle) -> Result<Settings, IpcError> {
    blocking(move || Ok(app.state::<SettingsStore>().get())).await
}

/// Replaces the user's settings (B2-12). They apply at once; an error only says they could not
/// be saved for the next run. Turning off the recent files list also empties it.
#[tauri::command]
pub async fn set_settings(app: AppHandle, settings: Settings) -> Result<(), IpcError> {
    settings.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let record_recent_files = settings.record_recent_files;
        let index = settings.text_index && record_recent_files;
        let was_indexing = IndexSource(app.clone()).enabled();
        let saved = app.state::<SettingsStore>().set(settings);
        if !record_recent_files {
            app.state::<RecentFiles>().clear();
            app.state::<Documents>().clear_unused_journals();
        }
        // The text index (B3-21, ADR 0026): turned off, it is deleted at once; turned on, the
        // documents that are open go in.
        let text_index = app.state::<Arc<TextIndex>>();
        if !index {
            text_index.clear();
        } else if !was_indexing {
            text_index.consider_all(&IndexSource(app.clone()));
        }
        saved.map_err(|_| IpcError {
            code: ErrorCode::Unreadable,
            message: "the settings could not be saved".to_owned(),
        })
    })
    .await
}

/// The languages that scanned pages can be recognised in (B2-10, ADR 0015): those that came with
/// the app and the ones the user imported.
#[tauri::command]
pub async fn get_ocr_languages(app: AppHandle) -> Result<OcrLanguages, IpcError> {
    blocking(move || Ok(app.state::<Arc<Ocr>>().languages().list())).await
}

/// The fonts installed in Windows, for the text boxes (B2-27, ADR 0018): ids and names, never a
/// path. Read again every time, so that a font installed a moment ago is in the list.
#[tauri::command]
pub async fn get_fonts(app: AppHandle) -> Result<Vec<FontInfo>, IpcError> {
    blocking(move || Ok(app.state::<crate::fonts::Fonts>().list())).await
}

/// Makes the words a user typed, in a font from `get_fonts`, into what a text box of `doc` is made
/// of (B2-29, ADR 0018, docs/architecture/text-box-engine.md). The font is read here, by its id:
/// the page never gets a path, and the worker, which reads the font file's bytes (they are not
/// trusted), keeps only a small subset of it. The answer names the words for `Edit::AddTextBox`,
/// and says whether the font may only be viewed and printed. A font that cannot be used, or has no
/// glyph for a character, is refused with a code that says why.
#[tauri::command]
pub async fn prepare_text_box(
    app: AppHandle,
    args: PrepareTextBoxArgs,
) -> Result<PreparedTextBox, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let (name, file) = app
            .state::<crate::fonts::Fonts>()
            .file(args.font)
            .map_err(|error| IpcError {
                code: ErrorCode::FontUnavailable,
                message: format!("the font cannot be read: {error:?}"),
            })?;
        app.state::<Documents>().prepare_text_box(
            args.doc,
            &args.text,
            (name, file.bytes, file.face),
        )
    })
    .await
}

/// What text box `annotation` of page `page_index` of `doc` says of itself (B2-29): its words,
/// its font's name, its style and whether the words fit, to fill in the dialog that changes it.
/// Read from the file by the document's worker; the font is not needed.
#[tauri::command]
pub async fn get_text_box(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
    annotation: AnnotationId,
) -> Result<TextBoxInfo, IpcError> {
    blocking(move || {
        app.state::<Documents>()
            .text_box(doc, page_index, annotation)
    })
    .await
}

/// Set while the font dialog is showing.
static FONT_DIALOG_SHOWING: AtomicBool = AtomicBool::new(false);

/// Asks for a `.ttf` or `.ttc` file in a dialog of the main process (the path stays here) and
/// imports it as a font (B2-32, ADR 0018): its name, size and format are checked, TrueType outlines
/// and metrics are verified by the worker, and a file that fails is refused with the reason.
/// Nothing is downloaded.
#[tauri::command]
pub async fn import_font(app: AppHandle, window: WebviewWindow) -> Result<FontImport, IpcError> {
    if FONT_DIALOG_SHOWING.swap(true, Ordering::SeqCst) {
        return Ok(FontImport::Cancelled);
    }
    struct Showing;
    impl Drop for Showing {
        fn drop(&mut self) {
            FONT_DIALOG_SHOWING.store(false, Ordering::SeqCst);
        }
    }
    let _showing = Showing;
    let Some(file) = file_dialog::pick_font(&window).await? else {
        return Ok(FontImport::Cancelled);
    };
    blocking(move || {
        let fonts = app.state::<crate::fonts::Fonts>();
        let documents = app.state::<Documents>();
        Ok(match fonts.import(&file, &documents) {
            Ok(fonts) => FontImport::Imported { fonts },
            Err(reason) => FontImport::Refused { reason },
        })
    })
    .await
}

/// Removes a font the user imported (B2-32); installed Windows fonts stay. Returns
/// the fonts there are now.
#[tauri::command]
pub async fn remove_font(app: AppHandle, args: RemoveFontArgs) -> Result<Vec<FontInfo>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let fonts = app.state::<crate::fonts::Fonts>();
        fonts.remove(args.id).map_err(|_| IpcError {
            code: ErrorCode::InvalidArgument,
            message: "font could not be removed".to_owned(),
        })
    })
    .await
}

/// Removes all fonts the user imported (B2-32); installed Windows fonts stay. Returns
/// the fonts there are now.
#[tauri::command]
pub async fn remove_all_fonts(app: AppHandle) -> Result<Vec<FontInfo>, IpcError> {
    blocking(move || {
        let fonts = app.state::<crate::fonts::Fonts>();
        fonts.remove_all().map_err(|_| IpcError {
            code: ErrorCode::Internal,
            message: "imported fonts could not be removed".to_owned(),
        })
    })
    .await
}

/// Set while the language dialog is showing.
static LANGUAGE_DIALOG_SHOWING: AtomicBool = AtomicBool::new(false);

/// Asks for a `.traineddata` file in a dialog of the main process (the path stays here) and
/// imports it as a language (B2-10): its name, size and format are checked, and a file that fails
/// is refused with the reason. Nothing is downloaded.
#[tauri::command]
pub async fn import_ocr_language(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<LanguageImport, IpcError> {
    if LANGUAGE_DIALOG_SHOWING.swap(true, Ordering::SeqCst) {
        return Ok(LanguageImport::Cancelled);
    }
    struct Showing;
    impl Drop for Showing {
        fn drop(&mut self) {
            LANGUAGE_DIALOG_SHOWING.store(false, Ordering::SeqCst);
        }
    }
    let _showing = Showing;
    let Some(file) = file_dialog::pick_language_data(&window).await? else {
        return Ok(LanguageImport::Cancelled);
    };
    blocking(move || {
        let ocr = app.state::<Arc<Ocr>>();
        Ok(match ocr.languages().import(&file) {
            Ok(()) => LanguageImport::Imported {
                languages: ocr.languages().list(),
            },
            Err(reason) => LanguageImport::Refused { reason },
        })
    })
    .await
}

/// Removes a language the user imported (B2-10); the ones that came with the app stay. Returns
/// the languages there are now.
#[tauri::command]
pub async fn remove_ocr_language(
    app: AppHandle,
    args: RemoveLanguageArgs,
) -> Result<OcrLanguages, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let ocr = app.state::<Arc<Ocr>>();
        ocr.languages().remove(&args.code);
        Ok(ocr.languages().list())
    })
    .await
}

/// The tab that shows `doc`, if it is open (B2-10).
fn tab_of(app: &AppHandle, doc: DocumentId) -> Result<TabId, IpcError> {
    app.state::<Documents>().tab_of(doc).ok_or(IpcError {
        code: ErrorCode::UnknownDocument,
        message: "no such open document".to_owned(),
    })
}

/// Recognises the text of the scanned pages of an open document now, whatever the settings say
/// about doing it on its own (B2-10). Its progress arrives on the open-events channel.
#[tauri::command]
pub async fn start_ocr(app: AppHandle, args: OcrArgs) -> Result<(), IpcError> {
    blocking(move || {
        let tab = tab_of(&app, args.doc)?;
        app.state::<Arc<Ocr>>().start_tab(tab);
        Ok(())
    })
    .await
}

/// Stops recognising the text of an open document's pages; what was read stays (B2-10).
#[tauri::command]
pub async fn stop_ocr(app: AppHandle, args: OcrArgs) -> Result<(), IpcError> {
    blocking(move || {
        let tab = tab_of(&app, args.doc)?;
        app.state::<Arc<Ocr>>().stop_tab(tab);
        Ok(())
    })
    .await
}

/// The page of an open document that the user looks at, which is recognised first (B2-10).
#[tauri::command]
pub async fn set_ocr_focus(app: AppHandle, args: OcrFocusArgs) -> Result<(), IpcError> {
    blocking(move || {
        let documents = app.state::<Documents>();
        let pages = documents.page_count(args.doc).ok_or(IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
        check_page_index(args.page_index, pages).map_err(|error| IpcError {
            code: ErrorCode::InvalidArgument,
            message: error.to_string(),
        })?;
        let tab = tab_of(&app, args.doc)?;
        app.state::<Arc<Ocr>>().set_focus(tab, args.page_index);
        Ok(())
    })
    .await
}

fn document_path(app: &AppHandle, doc: DocumentId) -> Result<PathBuf, IpcError> {
    app.state::<Documents>()
        .document_path(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })
}

fn unknown_recent_file() -> IpcError {
    IpcError {
        code: ErrorCode::InvalidArgument,
        message: "no such recent file".to_owned(),
    }
}

/// The list as the frontend may see it: file names only, at most `MAX_RECENT_FILES`.
fn checked(list: Vec<RecentFile>) -> Result<Vec<RecentFile>, IpcError> {
    list.validate().map_err(|error| IpcError {
        code: ErrorCode::Internal,
        message: format!("invalid recent files list: {error}"),
    })?;
    Ok(list)
}

/// Opens the page of Windows Settings where PDF Reader can be made the default PDF app
/// (REL-03). The address is fixed; this command takes no arguments.
#[tauri::command]
pub async fn open_default_apps_settings(app: AppHandle) -> Result<(), IpcError> {
    crate::opener::open(&app, crate::opener::DEFAULT_APPS_SETTINGS.to_owned()).await
}

/// Asks GitHub whether a newer release exists (#64, ADR 0009): the app's one network request,
/// sent only when the user presses 「檢查更新」. It takes nothing from the page.
#[tauri::command]
pub async fn check_for_updates(app: AppHandle) -> Result<UpdateCheck, IpcError> {
    let current = app.package_info().version.to_string();
    blocking(move || crate::update_check::check(&current)).await
}

/// What the link confirmation shows about the releases page (#64): a fixed address.
#[tauri::command]
pub fn describe_releases_page() -> Result<LinkPreview, IpcError> {
    crate::links::preview(crate::update_check::RELEASES_PAGE)
}

/// Opens the releases page once the user confirmed it (#64), as any web link is opened. The
/// address is fixed; this command takes no arguments.
#[tauri::command]
pub async fn open_releases_page(app: AppHandle) -> Result<(), IpcError> {
    let preview = crate::links::preview(crate::update_check::RELEASES_PAGE)?;
    crate::opener::open(&app, preview.opens).await
}

/// Renders a page. The answer is raw bytes (an `ArrayBuffer` in the page) in the layout of
/// `ipc_contract::raster`; see docs/architecture/ipc-contract.md.
#[tauri::command]
pub async fn render_page(app: AppHandle, args: RenderPageArgs) -> Result<Response, IpcError> {
    let bytes = app.state::<Renderer>().render(args).await?;
    Ok(Response::new(Vec::clone(&bytes)))
}

/// The document's outline (MVP-09): cleaned titles, targets checked against the page count.
#[tauri::command]
pub async fn get_outline(app: AppHandle, doc: DocumentId) -> Result<OutlineResult, IpcError> {
    blocking(move || app.state::<Documents>().outline(doc)).await
}

/// The document's layers and unlisted hidden layer count (B5-05, Issue #442).
#[tauri::command]
pub async fn get_layers(app: AppHandle, doc: DocumentId) -> Result<LayersResult, IpcError> {
    blocking(move || app.state::<Documents>().layers(doc)).await
}

/// Toggles one layer entry's view-only visibility in the worker, invalidates cached renders for
/// the document, and returns the updated layer list (B5-05, Issue #442).
#[tauri::command]
pub async fn toggle_layer(app: AppHandle, args: ToggleLayerArgs) -> Result<LayersResult, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let doc = args.doc;
    let app_for_worker = app.clone();
    let layers = blocking(move || app_for_worker.state::<Documents>().toggle_layer(args)).await?;
    app.state::<Renderer>().invalidate_document(doc);
    app.state::<compare::CompareCache>().invalidate_doc(doc);
    Ok(layers)
}

/// The attachments of an open document (B3-20, ADR 0025).
#[tauri::command]
pub async fn get_attachments(
    app: AppHandle,
    doc: DocumentId,
) -> Result<Vec<AttachmentInfo>, IpcError> {
    blocking(move || app.state::<Documents>().attachments(doc)).await
}

/// Returns the basic properties, security summary, and metadata for `doc` (B5-04).
#[tauri::command]
pub async fn get_document_properties(
    app: AppHandle,
    doc: DocumentId,
) -> Result<DocumentProperties, IpcError> {
    blocking(move || app.state::<Documents>().document_properties(doc)).await
}

/// Returns the fonts used in `doc` (B5-04).
#[tauri::command]
pub async fn get_document_fonts(
    app: AppHandle,
    doc: DocumentId,
    request: RequestId,
) -> Result<DocumentFonts, IpcError> {
    let cancel = app.state::<FontJobs>().start(request);
    let app_clone = app.clone();
    let result = blocking(move || {
        if cancel.load(Ordering::SeqCst) {
            return Err(font_cancelled());
        }
        let fonts = app_clone.state::<Documents>().document_fonts(doc)?;
        if cancel.load(Ordering::SeqCst) {
            return Err(font_cancelled());
        }
        Ok(fonts)
    })
    .await;
    app.state::<FontJobs>().finish(request);
    result
}

fn font_cancelled() -> IpcError {
    IpcError {
        code: ErrorCode::Cancelled,
        message: "cancelled".to_owned(),
    }
}

/// Asks where to save attachment `attachment` of `doc`, suggesting its cleaned name, then writes
/// it there marked as from the internet (B3-20, ADR 0025). `None`: the user cancelled. The page
/// asks first for a dangerous type; the app never opens an attachment.
#[tauri::command]
pub async fn save_attachment(
    app: AppHandle,
    window: WebviewWindow,
    doc: DocumentId,
    attachment: AttachmentId,
) -> Result<Option<SaveAttachmentResult>, IpcError> {
    let attachments = blocking({
        let app = app.clone();
        move || app.state::<Documents>().attachments(doc)
    })
    .await?;
    let found = attachments
        .into_iter()
        .find(|listed| listed.id == attachment)
        .ok_or_else(|| IpcError {
            code: ErrorCode::InvalidArgument,
            message: "the document has no such attachment".to_owned(),
        })?;
    let extension = found.extension.strip_prefix('.').map(str::to_owned);
    let Some(destination) =
        file_dialog::save_attachment_file(&window, found.name, extension).await?
    else {
        return Ok(None);
    };
    blocking(move || {
        app.state::<Documents>()
            .save_attachment(doc, attachment, &destination)
    })
    .await
    .map(Some)
}

/// One page's text for selecting and copying (MVP-15): its lines and where their characters
/// are on the page.
#[tauri::command]
pub async fn get_page_text(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<PageText, IpcError> {
    blocking(move || app.state::<Documents>().page_text(doc, page_index)).await
}

/// The annotations of one page (B2-07): highlighter marks, notes and the document's own, each by
/// its number, to select, change or remove with `apply_edit`.
#[tauri::command]
pub async fn get_page_annotations(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<Vec<PageAnnotation>, IpcError> {
    blocking(move || app.state::<Documents>().page_annotations(doc, page_index)).await
}

/// The lines of text of one page that "edit text" lists, or why none of the page can be edited
/// (B7-13, Issue #750, ADR 0036).
#[tauri::command]
pub async fn get_editable_lines(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<ipc_contract::types::EditableLinesPage, IpcError> {
    blocking(move || app.state::<Documents>().editable_lines(doc, page_index)).await
}

/// Gets the new words of a line ready to put in its place (B7-13, Issue #750, ADR 0036,
/// docs/architecture/edit-page-text.md): in the line's own font when it can set them and the
/// user chose no font; else in an installed font, the one the user chose or the closest to the
/// line's (its family first, then by what it is like), read here by its id (the page never gets
/// a path) and cut to the words by the worker (ADR 0018). The answer names the prepared words for
/// `Edit::EditTextLine`, the font, whether it stands in for the line's own, and how long the
/// words come out.
#[tauri::command]
pub async fn prepare_text_line(
    app: AppHandle,
    args: ipc_contract::types::PrepareTextLineArgs,
) -> Result<ipc_contract::types::PreparedTextLine, IpcError> {
    use crate::text_lines;
    use ipc_contract::types::PreparedTextLine;

    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let documents = app.state::<Documents>();
        let check = documents.check_editable_line(
            args.doc,
            args.page,
            args.line,
            &args.expected,
            &args.text,
        )?;
        if args.font.is_none() && check.original {
            return Ok(PreparedTextLine {
                model: None,
                font_name: text_lines::shown_name(&check.font.name).to_owned(),
                substituted: false,
                view_only: false,
                width: check.width.unwrap_or(0.0),
            });
        }
        let fonts = app.state::<crate::fonts::Fonts>();
        let installed = fonts.list();
        let candidates = match args.font {
            Some(id) => {
                let same = installed
                    .iter()
                    .find(|info| info.id == id)
                    .is_some_and(|info| text_lines::is_own_family(&check.font, info));
                vec![(id, same)]
            }
            None => text_lines::candidates(&check.font, &args.text, &installed),
        };
        let mut refused = None;
        for (id, same) in candidates {
            let (name, file) = match fonts.file(id) {
                Ok(found) => found,
                Err(error) => {
                    refused = Some(IpcError {
                        code: ErrorCode::FontUnavailable,
                        message: format!("the font cannot be read: {error:?}"),
                    });
                    continue;
                }
            };
            match documents.prepare_line_font(
                args.doc,
                &args.text,
                (name.clone(), file.bytes, file.face),
            ) {
                Ok(prepared) => {
                    return Ok(PreparedTextLine {
                        model: Some(prepared.model),
                        font_name: name,
                        substituted: !same,
                        view_only: prepared.view_only,
                        width: text_lines::width(prepared.advance, check.size),
                    });
                }
                Err(error) if text_lines::is_font_refusal(error.code) => refused = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(refused.unwrap_or(IpcError {
            code: ErrorCode::FontUnavailable,
            message: "no installed font is close to the line's".to_owned(),
        }))
    })
    .await
}

/// Editable `3 Tr` invisible OCR words of one page, or why the page cannot be corrected in place
/// (B7-12, Issue #749, ADR 0036).
#[tauri::command]
pub async fn get_recognised_words(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<ipc_contract::types::RecognisedWordsPage, IpcError> {
    blocking(move || app.state::<Documents>().recognised_words(doc, page_index)).await
}

/// The summary of the annotations of open document `doc` (B4-06), listed in reading order.
/// Unlike `export_annotation_summary`, this does not refuse when the author forbids copying:
/// the annotations are already shown on the page; copying is prevented in the UI.
#[tauri::command]
pub async fn get_annotation_summary(
    app: AppHandle,
    doc: DocumentId,
) -> Result<AnnotationSummary, IpcError> {
    if app.state::<Documents>().document_info(doc).is_none() {
        return Err(IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        });
    }
    blocking(move || app.state::<Documents>().annotation_summary(doc)).await
}

/// The form fields of one page (B2-09): where they are, what they hold and what can be put in
/// them. They are filled in with `apply_edit`.
#[tauri::command]
pub async fn get_page_fields(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<Vec<FormField>, IpcError> {
    blocking(move || app.state::<Documents>().page_fields(doc, page_index)).await
}

/// The editable form fields of one page and their current properties, including hidden fields and
/// unsigned signature fields, or why form fields cannot be edited (B7-05, #687, ADR 0030).
/// Read-only; never modifies the document.
#[tauri::command]
pub async fn get_page_field_properties(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<ipc_contract::types::PageFieldProperties, IpcError> {
    blocking(move || {
        app.state::<Documents>()
            .page_field_properties(doc, page_index)
    })
    .await
}

/// Suggests form fields for one page from its lines, boxes and words (B9-09, #929), or says why
/// none can be. Read-only: accepted suggestions come back as one `Edit::AddFields`.
#[tauri::command]
pub async fn detect_form_fields(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<ipc_contract::form_detection::FieldDetection, IpcError> {
    blocking(move || app.state::<Documents>().detect_form_fields(doc, page_index)).await
}

/// The digital signatures of an open document (B2-14, ADR 0014), verified offline by the
/// document's own worker: whether each holds, whether the file changed after it, and who signed.
/// Nothing is fetched from anywhere.
#[tauri::command]
pub async fn get_signatures(app: AppHandle, doc: DocumentId) -> Result<SignatureReport, IpcError> {
    blocking(move || app.state::<Documents>().signatures(doc)).await
}

/// What applying the redaction marks of an open document would do besides removing what their
/// areas reach (B2-19, ADR 0016): how many marks on how many pages, and how many other annotations
/// and form fields would be deleted with them. The confirmation says it before anything goes.
#[tauri::command]
pub async fn get_redaction_summary(
    app: AppHandle,
    doc: DocumentId,
) -> Result<RedactionSummary, IpcError> {
    blocking(move || app.state::<Documents>().redaction_summary(doc)).await
}

/// Runs the ten read-only accessibility checks on an open document (B8-04, Issue #834).
/// Returns only statuses, counts, and bounded 0-based page numbers — never document text.
#[tauri::command]
pub async fn check_accessibility(
    app: AppHandle,
    doc: DocumentId,
) -> Result<AccessibilityReport, IpcError> {
    blocking(move || app.state::<Documents>().check_accessibility(doc)).await
}

/// Finds personal data matching `query` in `doc` (Issue #302).
#[tauri::command]
pub async fn find_personal_data(
    app: AppHandle,
    doc: DocumentId,
    query: FindPersonalDataQuery,
) -> Result<PersonalDataMatches, IpcError> {
    blocking(move || app.state::<Documents>().find_personal_data(doc, query)).await
}

/// The links of one page (MVP-12): where they are and where they point. Opening a web link
/// takes the link's id, never a URI from the frontend.
#[tauri::command]
pub async fn get_page_links(
    app: AppHandle,
    doc: DocumentId,
    page_index: u32,
) -> Result<Vec<PageLink>, IpcError> {
    blocking(move || app.state::<Documents>().page_links(doc, page_index)).await
}

/// What the confirmation shows about a web link (MVP-12). `args` names the link; the URI
/// comes from the worker and is checked here.
#[tauri::command]
pub async fn describe_link(app: AppHandle, args: LinkArgs) -> Result<LinkPreview, IpcError> {
    blocking(move || app.state::<Documents>().link_preview(args)).await
}

/// Opens a web link after the user confirmed it (MVP-12): only a link the worker reports, only
/// `http`, `https` or `mailto`, and only as the checked ASCII form, never a string from the
/// frontend.
#[tauri::command]
pub async fn open_link(app: AppHandle, args: LinkArgs) -> Result<(), IpcError> {
    let preview = {
        let app = app.clone();
        blocking(move || app.state::<Documents>().link_preview(args)).await?
    };
    crate::opener::open(&app, preview.opens).await
}

/// What the confirmation shows about the web link of an outline item (#49), named by its
/// position in the outline.
#[tauri::command]
pub async fn describe_outline_link(
    app: AppHandle,
    args: OutlineLinkArgs,
) -> Result<LinkPreview, IpcError> {
    blocking(move || app.state::<Documents>().outline_link_preview(args)).await
}

/// Opens the web link of an outline item after the user confirmed it (#49), with the same
/// checks as `open_link`.
#[tauri::command]
pub async fn open_outline_link(app: AppHandle, args: OutlineLinkArgs) -> Result<(), IpcError> {
    let preview = {
        let app = app.clone();
        blocking(move || app.state::<Documents>().outline_link_preview(args)).await?
    };
    crate::opener::open(&app, preview.opens).await
}

/// What the confirmation shows about the web address of a remote reference (B3-08, ADR 0022),
/// named by its place in the document's security report.
#[tauri::command]
pub async fn describe_remote_address(
    app: AppHandle,
    args: RemoteAddressArgs,
) -> Result<LinkPreview, IpcError> {
    blocking(move || app.state::<Documents>().remote_address_preview(args)).await
}

/// Hands the web address of a remote reference to the browser after the user confirmed it
/// (B3-08, ADR 0022), with the same checks as `open_link`. The app itself never loads it.
#[tauri::command]
pub async fn open_remote_address(app: AppHandle, args: RemoteAddressArgs) -> Result<(), IpcError> {
    let preview = {
        let app = app.clone();
        blocking(move || app.state::<Documents>().remote_address_preview(args)).await?
    };
    crate::opener::open(&app, preview.opens).await
}

/// Searches the document (MVP-10); hits, progress and a final `done` arrive on `on_event`.
#[tauri::command]
pub async fn search(
    app: AppHandle,
    args: SearchArgs,
    on_event: Channel<SearchEvent>,
) -> Result<(), IpcError> {
    blocking(move || search::run(&app, args, on_event)).await
}

/// Searches the text index for the documents that have some words (B3-21, ADR 0026): each that
/// has them arrives on `on_event` with its file name, its pages with hits and a little text
/// around the first hit of each, never its path; then `done`. `cancel(args.request)` stops it.
#[tauri::command]
pub async fn search_text_index(
    app: AppHandle,
    args: IndexSearchArgs,
    on_event: Channel<IndexSearchEvent>,
) -> Result<(), IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let searches = app.state::<Searches>();
        let stop = searches.start(args.request);
        let result = app.state::<Arc<TextIndex>>().search(
            &IndexSource(app.clone()),
            &args,
            &stop,
            &mut |event| on_event.send(event).is_ok(),
        );
        searches.finish(args.request);
        result
    })
    .await
}

/// Opens the document of a result of the last search of the text index (B3-21) in a new tab,
/// and answers which, for the page to go to the page of the hit once it is open. A file that is
/// gone, or has changed since its text was taken, leaves the index and answers `unreadable`.
#[tauri::command]
pub async fn open_indexed_document(
    app: AppHandle,
    args: OpenIndexedArgs,
) -> Result<TabId, IpcError> {
    blocking(move || {
        if !IndexSource(app.clone()).enabled() {
            return Err(IpcError {
                code: ErrorCode::InvalidArgument,
                message: "the text index is off".to_owned(),
            });
        }
        let path = app.state::<Arc<TextIndex>>().file_of(args.entry)?;
        open_paths(&app, vec![path])
            .first()
            .copied()
            .ok_or_else(|| IpcError {
                code: ErrorCode::InvalidArgument,
                message: "no tab can be added".to_owned(),
            })
    })
    .await
}

/// How many documents the text index has, and how much room it takes (B3-21), for the settings.
#[tauri::command]
pub async fn get_text_index_status(app: AppHandle) -> Result<TextIndexStatus, IpcError> {
    blocking(move || Ok(app.state::<Arc<TextIndex>>().status())).await
}

/// Deletes the text index (B3-21): its key first. Documents opened from now on go in again while
/// it is on.
#[tauri::command]
pub async fn clear_text_index(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<Arc<TextIndex>>().clear();
        Ok(())
    })
    .await
}

/// The app as the text index sees it (B3-21).
pub struct IndexSource(pub AppHandle);

impl text_index::Source for IndexSource {
    fn enabled(&self) -> bool {
        self.0.try_state::<SettingsStore>().is_some_and(|settings| {
            let settings = settings.get();
            settings.text_index && settings.record_recent_files
        })
    }

    fn recorded(&self, path: &Path) -> bool {
        self.0
            .try_state::<RecentFiles>()
            .is_some_and(|recent| recent.is_recorded(path))
    }

    fn tabs(&self) -> Vec<TabId> {
        crate::ocr::Tabs::tabs(&*self.0.state::<Documents>())
    }

    fn facts(&self, tab: TabId) -> Option<IndexFacts> {
        self.0.state::<Documents>().index_facts(tab)
    }

    fn ocr_busy(&self, tab: TabId) -> bool {
        self.0.state::<Arc<Ocr>>().is_reading(tab)
    }

    fn page_text(&self, doc: DocumentId, page_index: u32) -> Result<String, IpcError> {
        let handle = self.0.clone();
        let text = tauri::async_runtime::block_on(
            self.0
                .state::<Renderer>()
                .in_background(move || handle.state::<Documents>().page_text(doc, page_index)),
        )
        .ok_or_else(|| IpcError {
            code: ErrorCode::Cancelled,
            message: "cancelled".to_owned(),
        })??;
        let lines: Vec<&str> = text.lines.iter().map(|line| line.text.as_str()).collect();
        Ok(lines.join("\n"))
    }
}

/// Exports pages of an open document as text, Markdown, Word, image or PDF files (B2-04). The WebView says what to
/// export; the main process asks where, in the system's dialogs, and writes the files. Returns
/// `None` if the user cancelled a dialog, otherwise what the export has to tell (for Markdown,
/// how many scans had nothing recognised, ADR 0040); progress arrives on `on_event`;
/// `cancel(args.request)` stops it.
#[tauri::command]
pub async fn export_pages(
    app: AppHandle,
    window: WebviewWindow,
    args: ExportArgs,
    on_event: Channel<ExportEvent>,
) -> Result<Option<ExportDone>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let info = app
        .state::<Documents>()
        .document_info(args.doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    // Exporting copies the content: the author's permission to copy covers it (MVP-19).
    if !info.permissions.copy {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "the document's author does not allow copying its content".to_owned(),
        });
    }
    let page_count = u32::try_from(info.pages.len()).unwrap_or(u32::MAX);
    if args.pages.iter().any(|page| *page >= page_count) {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "no such page".to_owned(),
        });
    }
    // The copy of an encrypted document could not be encrypted again (B2-06).
    if info.encrypted
        && matches!(
            args.format,
            ExportFormat::Pdf
                | ExportFormat::PdfEvery { .. }
                | ExportFormat::PdfByBookmark
                | ExportFormat::PdfBySize { .. }
        )
    {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "an encrypted document cannot be split".to_owned(),
        });
    }
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let stem = export::stem(&info.display_name);
    let ExportArgs {
        request,
        doc,
        pages,
        format,
    } = args;
    match format {
        ExportFormat::Text => {
            let destination = loop {
                let Some(path) =
                    file_dialog::save_text_file(&window, format!("{stem}.txt")).await?
                else {
                    return Ok(None);
                };
                if !app.state::<Documents>().is_document_file(doc, &path) {
                    break path;
                }
                tell_same_file(&window).await;
            };
            blocking(move || {
                export::write_text(&app, request, doc, &pages, &destination, &on_event)
            })
            .await?;
        }
        ExportFormat::Markdown { recognise } => {
            let destination = loop {
                let Some(path) =
                    file_dialog::save_markdown_file(&window, format!("{stem}.md")).await?
                else {
                    return Ok(None);
                };
                if !app.state::<Documents>().is_document_file(doc, &path) {
                    break path;
                }
                tell_same_file(&window).await;
            };
            let scans_not_recognised = blocking(move || {
                export::write_markdown(
                    &app,
                    request,
                    doc,
                    &pages,
                    recognise,
                    &destination,
                    &on_event,
                )
            })
            .await?;
            return Ok(Some(ExportDone {
                scans_not_recognised,
                ..ExportDone::default()
            }));
        }
        ExportFormat::Docx { keep_layout } => {
            let destination = loop {
                let Some(path) =
                    file_dialog::save_docx_file(&window, format!("{stem}.docx")).await?
                else {
                    return Ok(None);
                };
                if !app.state::<Documents>().is_document_file(doc, &path) {
                    break path;
                }
                tell_same_file(&window).await;
            };
            blocking(move || {
                export::write_docx(
                    &app,
                    request,
                    doc,
                    &pages,
                    keep_layout,
                    &destination,
                    &on_event,
                )
            })
            .await?;
        }
        ExportFormat::Png { dpi } | ExportFormat::Jpg { dpi } => {
            let kind = if matches!(format, ExportFormat::Png { .. }) {
                ImageKind::Png
            } else {
                ImageKind::Jpeg
            };
            let Some(folder) =
                file_dialog::pick_folder(&window, ui_strings.export_images_dialog_title).await?
            else {
                return Ok(None);
            };
            let targets = export::image_targets(&folder, &stem, &pages, kind);
            let existing = targets.iter().filter(|target| target.exists()).count();
            if existing > 0 && !confirm_overwrite(&window, existing).await {
                return Ok(None);
            }
            blocking(move || {
                export::write_images(&app, request, doc, &pages, dpi, kind, &targets, &on_event)
            })
            .await?;
        }
        ExportFormat::Pdf => {
            let destination = loop {
                let name = ui_strings.split_file_name(&stem, &pages);
                let Some(path) = file_dialog::split_pdf_file(&window, name).await? else {
                    return Ok(None);
                };
                if !app.state::<Documents>().is_document_file(doc, &path) {
                    break path;
                }
                tell_same_file(&window).await;
            };
            let files = vec![export::SplitFile {
                path: destination,
                pages,
            }];
            blocking(move || export::write_pdfs(&app, request, doc, &files, &on_event)).await?;
        }
        ExportFormat::PdfEvery { count } => {
            let Some(folder) =
                file_dialog::pick_folder(&window, ui_strings.split_folder_dialog_title).await?
            else {
                return Ok(None);
            };
            let files = export::split_targets(&folder, &stem, &pages, count as usize, ui_strings);
            let documents = app.state::<Documents>();
            if files
                .iter()
                .any(|file| documents.is_document_file(doc, &file.path))
            {
                tell_same_file(&window).await;
                return Ok(None);
            }
            let existing = files.iter().filter(|file| file.path.exists()).count();
            if existing > 0 && !confirm_overwrite(&window, existing).await {
                return Ok(None);
            }
            blocking(move || export::write_pdfs(&app, request, doc, &files, &on_event)).await?;
        }
        ExportFormat::PdfByBookmark => {
            // Read again here: the page's list of the bookmarks may be older than the last edit.
            let worker_app = app.clone();
            let outline = blocking(move || worker_app.state::<Documents>().outline(doc)).await?;
            let parts = export::parts_to_write(&outline, page_count)?;
            let split_files = u32::try_from(parts.len()).unwrap_or(u32::MAX);
            let Some(folder) =
                file_dialog::pick_folder(&window, ui_strings.split_folder_dialog_title).await?
            else {
                return Ok(None);
            };
            let files = export::bookmark_targets(&folder, &stem, parts, ui_strings);
            let taken: Vec<PathBuf> = files
                .iter()
                .filter(|file| file.path.exists())
                .map(|file| file.path.clone())
                .collect();
            if !may_replace(&app, &window, doc, &taken).await {
                return Ok(None);
            }
            blocking(move || export::write_pdfs(&app, request, doc, &files, &on_event)).await?;
            return Ok(Some(ExportDone {
                split_files,
                ..ExportDone::default()
            }));
        }
        ExportFormat::PdfBySize { max_bytes } => {
            let Some(folder) =
                file_dialog::pick_folder(&window, ui_strings.split_folder_dialog_title).await?
            else {
                return Ok(None);
            };
            let taken = {
                let (folder, stem) = (folder.clone(), stem.clone());
                blocking(move || {
                    export::files_a_split_by_size_may_replace(&folder, &stem, page_count)
                })
                .await?
            };
            if !may_replace(&app, &window, doc, &taken).await {
                return Ok(None);
            }
            let done = blocking(move || {
                export::write_pdfs_by_size(
                    &app, request, doc, page_count, max_bytes, &folder, &stem, &on_event,
                )
            })
            .await?;
            return Ok(Some(done));
        }
    }
    Ok(Some(ExportDone::default()))
}

/// Whether a split may write over `taken`, files that are there already (B11-01): never over the
/// document's own, which it says, and over others only if the user agrees.
async fn may_replace(
    app: &AppHandle,
    window: &WebviewWindow,
    doc: DocumentId,
    taken: &[PathBuf],
) -> bool {
    let documents = app.state::<Documents>();
    if taken
        .iter()
        .any(|path| documents.is_document_file(doc, path))
    {
        tell_same_file(window).await;
        return false;
    }
    taken.is_empty() || confirm_overwrite(window, taken.len()).await
}

/// Says, in a native message box, that the pages cannot replace the document's own file.
async fn tell_same_file(window: &WebviewWindow) {
    let ui_strings = *window
        .app_handle()
        .state::<&'static crate::strings::Strings>();
    rfd::AsyncMessageDialog::new()
        .set_level(rfd::MessageLevel::Info)
        .set_title(ui_strings.split_same_file_title)
        .set_description(ui_strings.split_same_file_message)
        .set_buttons(rfd::MessageButtons::Ok)
        .set_parent(window)
        .show()
        .await;
}

/// Writes a summary of the annotations of document `doc` (B3-18,
/// docs/architecture/annotation-summary.md) where the user says in the system's save dialog,
/// never over the document's own file. The summary lists the text the marks cover, so the
/// author's permission to copy covers it (MVP-19). The main process makes the file from what the
/// worker found: no text of the document passes through the page.
#[tauri::command]
pub async fn export_annotation_summary(
    app: AppHandle,
    window: WebviewWindow,
    args: ExportAnnotationSummaryArgs,
) -> Result<AnnotationSummaryOutcome, IpcError> {
    let ExportAnnotationSummaryArgs {
        doc,
        format,
        include_name,
    } = args;
    let info = copy_allowed(&app, doc)?;
    let worker_app = app.clone();
    let summary = blocking(move || worker_app.state::<Documents>().annotation_summary(doc)).await?;
    if summary.items.is_empty() && !summary.truncated {
        return Ok(AnnotationSummaryOutcome::Empty);
    }
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let markdown = format == AnnotationSummaryFormat::Markdown;
    let content = export::annotation_summary_file(
        &summary,
        markdown,
        include_name.then_some(info.display_name.as_str()),
        ui_strings,
    );
    let name = ui_strings.annotation_summary_file_name(&export::stem(&info.display_name), markdown);
    let destination = loop {
        let Some(path) =
            file_dialog::save_annotation_summary_file(&window, name.clone(), markdown).await?
        else {
            return Ok(AnnotationSummaryOutcome::Cancelled);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        tell_same_file(&window).await;
    };
    blocking(move || export::write_annotation_summary(&destination, &content)).await?;
    Ok(AnnotationSummaryOutcome::Written {
        count: u32::try_from(summary.items.len()).unwrap_or(u32::MAX),
        truncated: summary.truncated,
    })
}

/// Exports all supported annotations of `doc` as an ISO 19444-1 XFDF file (B5-09),
/// where the user chooses in the system save dialog, never over the document's own file.
///
/// Disabled when the document author forbids copying content (MVP-19).
#[tauri::command]
pub async fn export_annotations_xfdf(
    app: AppHandle,
    window: WebviewWindow,
    args: ExportXfdfArgs,
) -> Result<XfdfOutcome, IpcError> {
    let ExportXfdfArgs { doc } = args;
    let info = copy_allowed(&app, doc)?;
    let worker_app = app.clone();
    let exported = blocking(move || worker_app.state::<Documents>().annotation_export(doc)).await?;

    if exported.items.is_empty() {
        return Ok(XfdfOutcome::Empty {
            skipped: exported.skipped,
        });
    }

    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let xml_content = xfdf::file(&exported, &info.display_name);
    let default_name = ui_strings.xfdf_file_name(&export::stem(&info.display_name));

    let destination = loop {
        let Some(path) = file_dialog::save_xfdf_file(&window, default_name.clone()).await? else {
            return Ok(XfdfOutcome::Cancelled);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        tell_same_file(&window).await;
    };

    blocking(move || export::write_xfdf(&destination, &xml_content)).await?;
    Ok(XfdfOutcome::Written {
        count: u32::try_from(exported.items.len()).unwrap_or(u32::MAX),
        skipped: exported.skipped,
        truncated: exported.truncated,
    })
}

/// Exports all listed non-password form field values of `doc` as FDF, XFDF, XML, or CSV
/// (B9-05, #905, ADR 0042), where the user chooses in the system save dialog, never over the
/// document's own file.
///
/// Disabled when the document author forbids copying content (MVP-19).
#[tauri::command]
pub async fn export_form_data(
    app: AppHandle,
    window: WebviewWindow,
    args: ExportFormDataArgs,
) -> Result<FormDataExportOutcome, IpcError> {
    let ExportFormDataArgs { doc } = args;
    let info = copy_allowed(&app, doc)?;
    let worker_app = app.clone();
    let exported = blocking(move || worker_app.state::<Documents>().form_data_export(doc)).await?;

    if exported.fields.is_empty() {
        return Ok(FormDataExportOutcome::Empty {
            several_choices: exported.several_choices,
        });
    }

    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let default_name = ui_strings.form_data_file_name(&export::stem(&info.display_name));

    let (destination, format) = loop {
        let Some((path, format)) =
            file_dialog::save_form_data_file(&window, default_name.clone()).await?
        else {
            return Ok(FormDataExportOutcome::Cancelled);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break (path, format);
        }
        tell_same_file(&window).await;
    };

    let bytes = ipc_contract::form_data::serialize(&exported, &info.display_name, format);
    blocking(move || export::write_form_data(&destination, &bytes)).await?;
    Ok(FormDataExportOutcome::Written {
        count: u32::try_from(exported.fields.len()).unwrap_or(u32::MAX),
        truncated: exported.truncated,
        several_choices: exported.several_choices,
    })
}

/// Lets the user choose an XFDF file in the system's open dialog, reads it with a size check on
/// the open handle, parses it in the document's sandboxed worker, prepares any text box fonts,
/// and returns only an opaque import id and summary counts (B5-10, #447, ADR 0033).
///
/// Refused before showing the dialog when the document author forbids annotations (MVP-19).
#[tauri::command]
pub async fn pick_xfdf_import(
    app: AppHandle,
    window: WebviewWindow,
    args: ImportXfdfArgs,
) -> Result<XfdfImportOutcome, IpcError> {
    let ImportXfdfArgs { doc } = args;
    app.state::<Documents>().check_can_annotate(doc)?;
    let Some(path) = file_dialog::pick_xfdf_file(&window).await? else {
        return Ok(XfdfImportOutcome::Cancelled);
    };
    let worker_app = app.clone();
    blocking(move || {
        worker_app
            .state::<Documents>()
            .prepare_xfdf_import(doc, &path)
    })
    .await
}

/// Lets the user choose an FDF, XFDF, XML or CSV file in the system's open dialog, reads it with a
/// size check on the open handle, has the document's sandboxed worker parse it and check its values
/// against the form, and returns only an opaque import id and counts (B9-05, #905, ADR 0042). The
/// document changes only when that id comes back in an `ImportFormData` edit.
///
/// Refused before showing the dialog when the document author forbids filling in the form (MVP-19).
#[tauri::command]
pub async fn pick_form_data_import(
    app: AppHandle,
    window: WebviewWindow,
    args: ImportFormDataArgs,
) -> Result<FormDataImportOutcome, IpcError> {
    let ImportFormDataArgs { doc } = args;
    app.state::<Documents>().check_can_fill_form(doc)?;
    let Some(path) = file_dialog::pick_form_data_file(&window).await? else {
        return Ok(FormDataImportOutcome::Cancelled);
    };
    let worker_app = app.clone();
    blocking(move || {
        worker_app
            .state::<Documents>()
            .prepare_form_data_import(doc, &path)
    })
    .await
}

/// The open document `doc`, if its author allows copying its content (MVP-19).
fn copy_allowed(app: &AppHandle, doc: DocumentId) -> Result<DocumentInfo, IpcError> {
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if !info.permissions.copy {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "the document's author does not allow copying its content".to_owned(),
        });
    }
    Ok(info)
}

/// Compares the text of two open documents `args.doc_a` and `args.doc_b` (B3-24, E9,
/// docs/architecture/compare.md). Both documents must allow copying (MVP-19).
#[tauri::command]
pub async fn compare_text(
    app: AppHandle,
    args: CompareTextArgs,
) -> Result<CompareTextResult, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let CompareTextArgs { doc_a, doc_b } = args;
    let info_a = copy_allowed(&app, doc_a)?;
    let info_b = copy_allowed(&app, doc_b)?;

    let worker_app = app.clone();
    let (edit_a, edit_b, result) = blocking(move || {
        let documents = worker_app.state::<Documents>();
        let edit_a = documents.edit_count(doc_a).unwrap_or(0);
        let edit_b = documents.edit_count(doc_b).unwrap_or(0);
        let result = compare::compare_documents(&documents, doc_a, doc_b)?;
        Ok::<_, IpcError>((edit_a, edit_b, result))
    })
    .await?;

    app.state::<compare::CompareCache>()
        .store(compare::CachedComparison {
            doc_a,
            doc_b,
            edit_count_a: edit_a,
            edit_count_b: edit_b,
            name_a: info_a.display_name,
            name_b: info_b.display_name,
            result: result.clone(),
        });

    Ok(result)
}

/// Exports the comparison of two open documents `args.doc_a` and `args.doc_b` (B3-24, E9,
/// docs/architecture/compare.md) as a UTF-8 file where the user says in the system's save dialog.
/// Never over either document's own file.
#[tauri::command]
pub async fn export_compare_text(
    app: AppHandle,
    window: WebviewWindow,
    args: ExportCompareTextArgs,
) -> Result<ExportCompareTextOutcome, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let ExportCompareTextArgs {
        doc_a,
        doc_b,
        format,
    } = args;
    let info_a = copy_allowed(&app, doc_a)?;
    let info_b = copy_allowed(&app, doc_b)?;

    let worker_app = app.clone();
    let name_a = info_a.display_name.clone();
    let name_b = info_b.display_name.clone();
    let (result, name_a, name_b) = blocking(move || {
        let documents = worker_app.state::<Documents>();
        let edit_a = documents.edit_count(doc_a).unwrap_or(0);
        let edit_b = documents.edit_count(doc_b).unwrap_or(0);
        let cache = worker_app.state::<compare::CompareCache>();
        if let Some(cached) = cache.get(doc_a, doc_b)
            && ((cached.doc_a == doc_a
                && cached.edit_count_a == edit_a
                && cached.edit_count_b == edit_b)
                || (cached.doc_a == doc_b
                    && cached.edit_count_a == edit_b
                    && cached.edit_count_b == edit_a))
        {
            return Ok::<_, IpcError>((cached.result, cached.name_a, cached.name_b));
        }
        let res = compare::compare_documents(&documents, doc_a, doc_b)?;
        cache.store(compare::CachedComparison {
            doc_a,
            doc_b,
            edit_count_a: edit_a,
            edit_count_b: edit_b,
            name_a: name_a.clone(),
            name_b: name_b.clone(),
            result: res.clone(),
        });
        Ok((res, name_a, name_b))
    })
    .await?;

    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let markdown = format == CompareExportFormat::Markdown;
    let content = export::compare_text_file(&result, markdown, &name_a, &name_b, ui_strings);
    let stem_a = export::stem(&name_a);
    let stem_b = export::stem(&name_b);
    let file_name = ui_strings.compare_file_name(&stem_a, &stem_b, markdown);

    let destination = loop {
        let Some(path) =
            file_dialog::save_compare_text_file(&window, file_name.clone(), markdown).await?
        else {
            return Ok(ExportCompareTextOutcome::Cancelled);
        };
        let docs = app.state::<Documents>();
        if !docs.is_document_file(doc_a, &path) && !docs.is_document_file(doc_b, &path) {
            break path;
        }
        tell_same_file(&window).await;
    };

    blocking(move || export::write_compare_text(&destination, &content)).await?;
    Ok(ExportCompareTextOutcome::Written {
        count: u32::try_from(result.items.len()).unwrap_or(u32::MAX),
        truncated: result.truncated,
    })
}

/// Writes a copy of the document without its metadata (B2-03, docs/architecture/privacy-export.md)
/// where the user says in the system's save dialog, never over the document's own file. `false`
/// when the user closes the dialog. The document itself does not change.
#[tauri::command]
pub async fn privacy_export(
    app: AppHandle,
    window: WebviewWindow,
    doc: DocumentId,
) -> Result<bool, IpcError> {
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if info.encrypted {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "an encrypted document has no privacy export".to_owned(),
        });
    }
    let file_name = ui_strings.privacy_export_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::privacy_export_file(&window, file_name.clone()).await? else {
            return Ok(false);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.privacy_export_same_file_title)
            .set_description(ui_strings.privacy_export_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    blocking(move || app.state::<Documents>().privacy_export(doc, &destination)).await?;
    Ok(true)
}

/// Writes a sanitized copy of the document without active content or hidden data (B3-15)
/// where the user says in the system's save dialog, never over the document's own file.
/// `None` when the user closes the dialog; else what was done. The document itself does not change.
#[tauri::command]
pub async fn sanitize_copy(
    app: AppHandle,
    window: WebviewWindow,
    args: SanitizeArgs,
) -> Result<Option<SanitizeResult>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let doc = args.doc;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if info.encrypted {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "an encrypted document has no sanitized copy".to_owned(),
        });
    }
    let file_name = ui_strings.sanitized_copy_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::sanitized_copy_file(&window, file_name.clone()).await? else {
            return Ok(None);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.sanitized_copy_same_file_title)
            .set_description(ui_strings.sanitized_copy_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    let result = blocking(move || {
        app.state::<Documents>()
            .sanitize_copy(doc, &destination, args.options)
    })
    .await?;
    Ok(Some(result))
}

/// Writes a copy of the document with page marks (page numbers, Bates numbers, headers and
/// footers) (B3-16, docs/architecture/page-marks.md) where the user says in the system's save
/// dialog, never over the document's own file. `false` when the user closes the dialog; `true`
/// when saved. The document itself does not change.
#[tauri::command]
pub async fn page_marks_copy(
    app: AppHandle,
    window: WebviewWindow,
    args: PageMarksCopyArgs,
) -> Result<bool, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let doc = args.doc;
    let marks = args.marks;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if info.encrypted {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "an encrypted document has no page marks copy".to_owned(),
        });
    }
    let file_name = ui_strings.page_marks_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::page_marks_file(&window, file_name.clone()).await? else {
            return Ok(false);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.page_marks_same_file_title)
            .set_description(ui_strings.page_marks_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    blocking(move || {
        app.state::<Documents>()
            .page_marks_copy(doc, &destination, marks)
    })
    .await?;
    Ok(true)
}

/// Writes a copy of the document whose pictures are encoded again, smaller (B3-01,
/// docs/architecture/compress-images.md) where the user says in the system's save dialog, never
/// over the document's own file. `None` when the user closes the dialog; else what was done. The
/// document itself does not change.
#[tauri::command]
pub async fn compress_images(
    app: AppHandle,
    window: WebviewWindow,
    args: CompressArgs,
) -> Result<Option<CompressResult>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let doc = args.doc;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if info.encrypted {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "an encrypted document has no compressed copy".to_owned(),
        });
    }
    let file_name = ui_strings.compressed_copy_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::compressed_copy_file(&window, file_name.clone()).await?
        else {
            return Ok(None);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.compressed_copy_same_file_title)
            .set_description(ui_strings.compressed_copy_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    let result = blocking(move || {
        app.state::<Documents>()
            .compress_copy(doc, &destination, args.quality, args.max_side)
    })
    .await?;
    Ok(Some(result))
}

/// Writes a copy of the document with invisible OCR text layers on scanned pages (B4-08, Issue
/// #416, ADR 0028) where the user says in the system's save dialog, never over the document's own
/// file. `None` when the user closes the dialog; else what was done. The document itself does not
/// change, and the copy is neither opened nor added to recent files.
#[tauri::command]
pub async fn searchable_copy(
    app: AppHandle,
    window: WebviewWindow,
    args: SearchableCopyArgs,
) -> Result<Option<SearchableCopyResult>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let doc = args.doc;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if info.encrypted {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "an encrypted document has no searchable copy".to_owned(),
        });
    }
    let file_name = ui_strings.searchable_copy_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::searchable_copy_file(&window, file_name.clone()).await?
        else {
            return Ok(None);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.searchable_copy_same_file_title)
            .set_description(ui_strings.searchable_copy_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    let result =
        blocking(move || app.state::<Documents>().searchable_copy(doc, &destination)).await?;
    Ok(Some(result))
}

/// Whether the document can be signed (B3-06, ADR 0020, docs/architecture/signing.md): asked
/// when the signing dialog opens.
#[tauri::command]
pub async fn check_signing(app: AppHandle, doc: DocumentId) -> Result<SignCheck, IpcError> {
    blocking(move || app.state::<Documents>().sign_check(doc)).await
}

/// Asks for the certificate file to sign with (B3-06, ADR 0020): one PKCS #12 file (`.pfx`,
/// `.p12`) in the system's open dialog. The main process reads it and keeps it, in memory, until
/// another is chosen; the page gets a number and the file's name, never its path. `None` when the
/// user closes the dialog.
#[tauri::command]
pub async fn choose_signing_file(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Option<SigningFile>, IpcError> {
    let Some(path) = file_dialog::pick_certificate(&window).await? else {
        return Ok(None);
    };
    blocking(move || {
        let bytes = signing::read_certificate_file(&path)?;
        let file = app.state::<ChosenCertificate>().choose(bytes);
        Ok(Some(SigningFile {
            file,
            name: documents::display_name(&path),
        }))
    })
    .await
}

/// The certificates of the user's own store that can be chosen to sign with (B3-06, ADR 0020):
/// those with a private key, in the user's key store or on a smart card, with why each cannot
/// sign if it cannot. Only the store is read: no key is opened, no card is touched, and nothing
/// is asked. Their numbers replace those of the list before.
#[tauri::command]
pub async fn list_signing_certificates(app: AppHandle) -> Result<Vec<StoreCertificate>, IpcError> {
    let last_fingerprint = app.state::<SettingsStore>().last_signing_certificate();
    let found =
        blocking(move || Ok(signing::store_certificates(last_fingerprint.as_deref()))).await?;
    let numbers = app.state::<ListedCertificates>().list(
        found
            .iter()
            .map(|certificate| certificate.encoded.clone())
            .collect(),
    );
    let certificates: Vec<StoreCertificate> = found
        .into_iter()
        .zip(numbers)
        .map(|(found, certificate)| StoreCertificate {
            certificate,
            subject: found.subject,
            issuer: found.issuer,
            expires: found.expires,
            problem: found.problem,
            last_used: found.last_used,
        })
        .collect();
    certificates.validate().map_err(|error| IpcError {
        code: ErrorCode::Internal,
        message: error.to_string(),
    })?;
    Ok(certificates)
}

/// Whether a signing certificate from this computer's store is remembered (B9-04, ADR 0020):
/// answers only yes or no, never the fingerprint or any certificate details.
#[tauri::command]
pub async fn has_last_signing_certificate(app: AppHandle) -> Result<bool, IpcError> {
    blocking(move || {
        Ok(app
            .state::<SettingsStore>()
            .last_signing_certificate()
            .is_some())
    })
    .await
}

/// Forgets the signing certificate remembered from this computer's store (B9-04, ADR 0020).
#[tauri::command]
pub async fn forget_signing_certificate(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<SettingsStore>()
            .set_last_signing_certificate(None)
            .map_err(|_| IpcError {
                code: ErrorCode::Unreadable,
                message: "the settings could not be saved".to_owned(),
            })
    })
    .await
}

/// Signs the document's file (B3-06, ADR 0020, docs/architecture/signing.md) and writes the
/// signed copy where the user says in the system's save dialog, never over the document's own
/// file; the copy then opens in a tab of its own. With the certificate file chosen last, the
/// password goes to Windows once, to import it, and is wiped; the private key stays in this
/// process, in memory, and goes when the copy is written. With a certificate of the user's store,
/// its key stays where Windows keeps it (on a smart card, too), and Windows or the card asks for
/// its PIN. The certificate is checked before the user is asked where: a wrong password, an
/// expired certificate or one not for signing answers at once. `None` when the user closes the
/// dialog.
#[tauri::command]
pub async fn sign_document(
    app: AppHandle,
    window: WebviewWindow,
    args: SignArgs,
) -> Result<Option<SignResult>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let SignArgs {
        doc,
        key,
        place,
        reason,
        utc_offset_minutes,
        certify,
    } = args;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if let Some(id) = place.and_then(|chosen| chosen.signature_image()) {
        // Fail before prompting PIN or file dialog if the selected image is gone (#744).
        drop(signing::load_signature_picture(
            &app.state::<SignatureImages>(),
            id,
        )?);
    }
    let (signer, store_fingerprint) = match key {
        SigningKey::File(SigningFileKey { file, password }) => {
            let pfx = app
                .state::<ChosenCertificate>()
                .get(file)
                .ok_or_else(|| IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the certificate file is not the one chosen last".to_owned(),
                })?;
            let signer = blocking(move || {
                let signer = Signer::from_pfx(&pfx, password.as_str());
                drop(password);
                signer.map_err(IpcError::from)
            })
            .await?;
            (signer, None)
        }
        SigningKey::Store(SigningStoreKey { certificate }) => {
            let encoded = app
                .state::<ListedCertificates>()
                .get(certificate)
                .ok_or_else(|| IpcError {
                    code: ErrorCode::InvalidArgument,
                    message: "the certificate is not one listed last".to_owned(),
                })?;
            let fingerprint = signing::certificate_fingerprint(&encoded);
            // A window handle is only a number to another thread; the window outlives signing.
            let owner = window
                .hwnd()
                .map_err(|_| IpcError {
                    code: ErrorCode::Internal,
                    message: "the window has no handle".to_owned(),
                })?
                .0 as isize;
            let signer =
                blocking(move || Signer::from_store(&encoded, owner).map_err(IpcError::from))
                    .await?;
            (signer, Some(fingerprint))
        }
    };
    let unix_seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok());
    let Some(time) = unix_seconds.and_then(|now| signing::local_time(now, utc_offset_minutes))
    else {
        return Err(IpcError {
            code: ErrorCode::Internal,
            message: "the computer's clock cannot be read".to_owned(),
        });
    };
    let signer_name = ipc_contract::text::clean_display_text(
        &signer.signer_name(),
        ipc_contract::limits::MAX_SIGNATURE_TEXT_BYTES as usize,
    );
    if signer_name.trim().is_empty() {
        return Err(signing::SigningError::Unreadable.into());
    }
    let file_name = ui_strings.signed_copy_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::signed_copy_file(&window, file_name.clone()).await? else {
            return Ok(None);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.signed_copy_same_file_title)
            .set_description(ui_strings.signed_copy_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    let lines = if place.is_some() {
        ui_strings.signature_lines(&signer_name, &time, reason.as_deref())
    } else {
        Vec::new()
    };
    let signature = signing::build_new_signature(
        place,
        signer_name,
        reason,
        time,
        lines,
        certify,
        &app.state::<SignatureImages>(),
    )?;
    let name = documents::display_name(&destination);
    {
        let (app, destination) = (app.clone(), destination.clone());
        let now = unix_seconds.unwrap_or_default();
        blocking(move || {
            app.state::<Documents>()
                .sign_copy(doc, &destination, &signer, signature, now)
        })
        .await?;
    }
    signing::remember_signed_certificate(&app.state::<SettingsStore>(), store_fingerprint, true);
    open_paths(&app, vec![destination]);
    Ok(Some(SignResult { name }))
}

/// Writes a copy of the document encrypted with AES-256 (B2-15, docs/architecture/encrypt-copy.md)
/// where the user says in the system's save dialog, never over the document's own file. `false`
/// when the user closes the dialog. The document itself does not change. The passwords of `args`
/// are used once and not kept; the copy's permissions password is made up here when the user gave
/// none (only the open password was asked for), and thrown away.
#[tauri::command]
pub async fn encrypt_copy(
    app: AppHandle,
    window: WebviewWindow,
    args: EncryptArgs,
) -> Result<bool, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let doc = args.doc;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if info.encrypted {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "an encrypted document has no encrypted copy".to_owned(),
        });
    }
    let file_name = ui_strings.encrypted_copy_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::encrypted_copy_file(&window, file_name.clone()).await? else {
            return Ok(false);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.encrypted_copy_same_file_title)
            .set_description(ui_strings.encrypted_copy_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    blocking(move || {
        let owner_password = match args.permissions_password {
            Some(password) => password,
            None => unguessable_password()?,
        };
        app.state::<Documents>().encrypted_copy(
            doc,
            &destination,
            args.open_password,
            owner_password,
            args.restrictions,
        )
    })
    .await?;
    Ok(true)
}

/// Writes a copy of an encrypted document without its password or restrictions (B6-01,
/// docs/architecture/decrypt-copy.md) where the user says in the system's save dialog, never over
/// the document's own file. `false` when the user closes the dialog. The document itself does not
/// change. The password of `args` is used once and not kept.
#[tauri::command]
pub async fn decrypt_copy(
    app: AppHandle,
    window: WebviewWindow,
    args: DecryptArgs,
) -> Result<bool, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let doc = args.doc;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let info = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?;
    if !info.encrypted {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "only an encrypted document has a copy without its password".to_owned(),
        });
    }
    let file_name = ui_strings.decrypted_copy_file_name(&export::stem(&info.display_name));
    let destination = loop {
        let Some(path) = file_dialog::decrypted_copy_file(&window, file_name.clone()).await? else {
            return Ok(false);
        };
        if !app.state::<Documents>().is_document_file(doc, &path) {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.decrypted_copy_same_file_title)
            .set_description(ui_strings.decrypted_copy_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };
    blocking(move || {
        app.state::<Documents>()
            .decrypted_copy(doc, &destination, args.password)
    })
    .await?;
    Ok(true)
}

/// Does `args.operation` to PDF files the user picks (B3-04, ADR 0005,
/// docs/architecture/batch.md): the system's open dialog for the files (several), then a folder
/// for the copies. The files are done one after the other, each in a worker of its own, and each
/// gets a copy in that folder; no file is changed or replaced, and one that fails does not stop
/// the others. Progress arrives on `on_event`, by file name; `cancel` stops the batch before its
/// next file. `None` when the user closes either dialog. The passwords of an encrypted copy go to
/// each file's worker and are dropped with `args` when the batch ends.
#[tauri::command]
pub async fn run_batch(
    app: AppHandle,
    window: WebviewWindow,
    args: BatchArgs,
    on_event: Channel<BatchEvent>,
) -> Result<Option<BatchReport>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let ocr_language = match &args.operation {
        BatchOperation::SearchableCopy { language } => {
            let ocr = app.state::<Arc<Ocr>>();
            let configured = app.state::<SettingsStore>().get().ocr_language;
            Some(batch::resolve_ocr_language(
                ocr.languages(),
                language.as_deref(),
                configured.as_deref(),
            )?)
        }
        _ => None,
    };
    let picture = match &args.operation {
        BatchOperation::Watermark { watermark } => match &watermark.content {
            WatermarkContent::Picture { .. } => {
                let Some(path) = file_dialog::pick_watermark_image(&window).await? else {
                    return Ok(None);
                };
                let docs_app = app.clone();
                let png = blocking(move || {
                    docs_app
                        .state::<Documents>()
                        .prepare_watermark_picture(&path)
                })
                .await?;
                Some(png)
            }
            WatermarkContent::Text { .. } => None,
        },
        _ => None,
    };
    let Some(files) = file_dialog::pick_batch_files(&window).await? else {
        return Ok(None);
    };
    if files.len() > MAX_BATCH_FILES as usize {
        return Err(IpcError {
            code: ErrorCode::LimitExceeded,
            message: format!("more than {MAX_BATCH_FILES} files"),
        });
    }
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let Some(folder) =
        file_dialog::pick_folder(&window, ui_strings.batch_folder_dialog_title).await?
    else {
        return Ok(None);
    };
    let report = blocking(move || {
        let batches = app.state::<Batches>();
        let running = batches.start(args.request);
        // For the notification area icon and the report, if the window is closed meanwhile.
        let record = RefCell::new(background::Record::default());
        let ocr_state = app.state::<Arc<Ocr>>();
        let batch_ocr = ocr_language.as_deref().map(|language| batch::BatchOcr {
            languages: ocr_state.languages(),
            language,
        });
        let report = batch::run(
            &app.state::<Documents>(),
            &files,
            &folder,
            &args.operation,
            batch::BatchExtras {
                picture: picture.as_deref(),
                ocr: batch_ocr,
            },
            running.stop(),
            &|event| {
                record.borrow_mut().hear(&event);
                background::progress(&app, &record);
                let _ = on_event.send(event);
            },
        );
        drop(running);
        background::batch_ended(
            &app,
            background::Ended {
                operation: ui_strings.batch_operation_name(&args.operation),
                folder,
                record: record.into_inner(),
                report,
                strings: ui_strings,
            },
        );
        Ok(report)
    })
    .await?;
    Ok(Some(report))
}

/// A password nobody knows, not even the user: 128 random bits as hex text. The permissions
/// password of a copy that only has an open password (the PDF standard has the field either way).
pub(crate) fn unguessable_password() -> Result<Password, IpcError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| IpcError {
        code: ErrorCode::Internal,
        message: "no random bytes for a password".to_owned(),
    })?;
    Ok(Password::new(
        bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
    ))
}

/// Held while a PDF is being made of files (B3-03 / B5-13), so only one creation runs at a time.
/// The in-app `create_pdf` command uses `try_lock` (returning `Ok(None)` immediately if busy),
/// while Explorer-initiated batches wait in turn with `lock().await`.
static CREATE_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Saves and opens a PDF made from already-validated `sources` (shared between `create_pdf` and
/// Explorer's `--create-pdf-from`, B3-03 / B5-13). Caller must hold [`CREATE_LOCK`].
async fn create_pdf_from_sources(
    app: &AppHandle,
    window: &WebviewWindow,
    sources: Vec<(PathBuf, CreateKind)>,
) -> Result<Option<CreateResult>, IpcError> {
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let file_name =
        ui_strings.created_pdf_file_name(&export::stem(&documents::display_name(&sources[0].0)));
    let destination = loop {
        let Some(path) = file_dialog::save_created_pdf_file(window, file_name.clone()).await?
        else {
            return Ok(None);
        };
        if !sources
            .iter()
            .any(|(source, _)| documents::same_file(source, &path))
        {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.create_pdf_same_file_title)
            .set_description(ui_strings.create_pdf_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(window)
            .show()
            .await;
    };
    let created = {
        let (app, destination) = (app.clone(), destination.clone());
        blocking(move || app.state::<Documents>().create_pdf(&sources, &destination)).await?
    };
    open_paths(app, vec![destination]);
    Ok(Some(created))
}

/// Runs one settled batch of images from Explorer's context menu (`--create-pdf-from`, B5-13, #450)
/// through the shared PDF creation flow, showing native notices for over-limit or skipped files
/// before the save dialog.
pub async fn create_pdf_from_explorer(
    app: &AppHandle,
    batch: ReadyBatch,
    on_status: impl Fn(ExplorerCreateStatus),
) -> ExplorerCreateStatus {
    let _guard = CREATE_LOCK.lock().await;
    background::show_window(app);
    let Some(window) = app.get_webview_window("main") else {
        return ExplorerCreateStatus::Idle;
    };
    let ui_strings = *app.state::<&'static crate::strings::Strings>();

    if batch.too_many {
        on_status(ExplorerCreateStatus::Idle);
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(ui_strings.explorer_create_too_many_title)
            .set_description(ui_strings.explorer_create_too_many_message(MAX_CREATE_SOURCES))
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
        return ExplorerCreateStatus::Idle;
    }

    if batch.files.is_empty() {
        on_status(ExplorerCreateStatus::Idle);
        if batch.skipped > 0 {
            rfd::AsyncMessageDialog::new()
                .set_level(rfd::MessageLevel::Info)
                .set_title(ui_strings.explorer_create_all_skipped_title)
                .set_description(ui_strings.explorer_create_all_skipped_message(batch.skipped))
                .set_buttons(rfd::MessageButtons::Ok)
                .set_parent(&window)
                .show()
                .await;
        }
        return ExplorerCreateStatus::Idle;
    }

    let count = u32::try_from(batch.files.len()).unwrap_or(u32::MAX);
    let skipped = u32::try_from(batch.skipped).unwrap_or(u32::MAX);
    on_status(ExplorerCreateStatus::Creating { count, skipped });

    if batch.skipped > 0 {
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.explorer_create_skipped_title)
            .set_description(
                ui_strings.explorer_create_skipped_message(batch.skipped, batch.files.len()),
            )
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    }

    let sources = match create_pdf::sources_of(batch.files) {
        Ok(sources) => sources,
        Err(error) => return ExplorerCreateStatus::Failed { code: error.code },
    };

    match create_pdf_from_sources(app, &window, sources).await {
        Ok(Some(created)) => ExplorerCreateStatus::Done {
            pages: created.pages,
            skipped,
        },
        Ok(None) => ExplorerCreateStatus::Idle,
        Err(error) => ExplorerCreateStatus::Failed { code: error.code },
    }
}

/// Makes a PDF of files the user picks (B3-03, docs/architecture/create-pdf.md): the system's open
/// dialog for the files (pictures, a web page, a text, a book, an XPS file, an SVG picture or an
/// Office file; several pictures can go together, any other kind alone), then the save dialog for
/// the PDF, never over one of the files. A sandboxed worker reads the files and makes the PDF; it
/// then opens in a tab. Paths stay in the main process. `None` when the user closes either dialog,
/// or when a PDF is already being made.
#[tauri::command]
pub async fn create_pdf(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Option<CreateResult>, IpcError> {
    let Ok(_guard) = CREATE_LOCK.try_lock() else {
        return Ok(None);
    };

    let Some(picked) = file_dialog::pick_sources(&window).await? else {
        return Ok(None);
    };
    let sources = create_pdf::sources_of(picked)?;
    create_pdf_from_sources(&app, &window, sources).await
}

/// Starts a multi-file PDF merge session with a dedicated sandboxed worker (B5-03, ADR 0032).
#[tauri::command]
pub async fn start_merge_pdfs(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        let worker = app.state::<Documents>().worker_path();
        app.state::<MergeManager>().start(worker)
    })
    .await
}

/// Shows the system multi-select PDF open dialog and prepares each chosen file in the merge
/// worker (B5-03, ADR 0032). Paths stay in the main process; `None` if the dialog was cancelled.
#[tauri::command]
pub async fn add_merge_sources(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Option<MergeAddOutcome>, IpcError> {
    let Some(paths) = file_dialog::pick_merge_sources(&window).await? else {
        return Ok(None);
    };
    if paths.is_empty() {
        return Ok(None);
    }
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    blocking(move || {
        let documents = app.state::<Documents>();
        app.state::<MergeManager>()
            .add_paths(
                paths,
                &|path| documents.has_unsaved_for_path(path),
                ui_strings.untitled_bookmark,
            )
            .map(Some)
    })
    .await
}

/// Supplies a password for the pending encrypted merge source (`Some`), or skips it (`None`),
/// and continues preparing any remaining queued files (B5-03, ADR 0032).
#[tauri::command]
pub async fn unlock_merge_source(
    app: AppHandle,
    args: MergeUnlockArgs,
) -> Result<MergeAddOutcome, IpcError> {
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    blocking(move || {
        let documents = app.state::<Documents>();
        app.state::<MergeManager>().unlock(
            args,
            &|path| documents.has_unsaved_for_path(path),
            ui_strings.untitled_bookmark,
        )
    })
    .await
}

/// Removes one source from the active merge session and drops its copy from the worker (B5-03).
#[tauri::command]
pub async fn remove_merge_source(app: AppHandle, args: MergeRemoveArgs) -> Result<(), IpcError> {
    blocking(move || app.state::<MergeManager>().remove(args)).await
}

/// Shows the Save dialog (refusing any source file), appends each source in order with progress
/// updates, writes the merged PDF cleanly, opens it in a new tab, and verifies the sensitive
/// document identifier when requested (B5-03, ADR 0032). Returns `None` if Save was cancelled.
#[tauri::command]
pub async fn run_merge_pdfs(
    app: AppHandle,
    window: WebviewWindow,
    args: MergeRunArgs,
    on_progress: Channel<MergeProgressEvent>,
) -> Result<Option<MergeResult>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let plan = {
        let app = app.clone();
        let args = args.clone();
        blocking(move || app.state::<MergeManager>().plan_save(&args)).await?
    };

    let suggested = ui_strings.merged_pdf_file_name(&plan.first_stem);
    let destination = loop {
        let Some(path) = file_dialog::save_merged_pdf_file(&window, suggested.clone()).await?
        else {
            return Ok(None);
        };
        if !plan
            .source_paths
            .iter()
            .any(|source| documents::same_file(source, &path))
        {
            break path;
        }
        rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title(ui_strings.merge_same_file_title)
            .set_description(ui_strings.merge_same_file_message)
            .set_buttons(rfd::MessageButtons::Ok)
            .set_parent(&window)
            .show()
            .await;
    };

    let written = {
        let app = app.clone();
        let destination = destination.clone();
        blocking(move || {
            let fonts = app.state::<Documents>().fonts();
            app.state::<MergeManager>().run(
                &args,
                &destination,
                &fonts,
                ui_strings.untitled_bookmark,
                &|event| {
                    let _ = on_progress.send(event);
                },
            )
        })
        .await?
    };

    // Open the merged file in a new tab and, when marked sensitive, verify that the new tab's
    // worker reads back the exact identifier generated by the main process (ADR 0032).
    let sensitive_mark_failed = {
        let app = app.clone();
        let destination = destination.clone();
        let expected_id = written.expected_identifier;
        blocking(move || {
            let tabs = app
                .state::<Documents>()
                .add(std::slice::from_ref(&destination), &|event| {
                    report(&app, event)
                });
            let mut actual_id = None;
            if let Some(&tab) = tabs.first() {
                app.state::<Documents>()
                    .load(tab, &|event| report(&app, event));
                after_tabs_changed(&app);
                actual_id = app.state::<Documents>().tab_identifier(tab);
            }
            if let Some(expected) = expected_id {
                let name = documents::display_name(&destination);
                let ok = merge_pdfs::verify_and_record_sensitive(
                    actual_id,
                    expected,
                    &app.state::<SensitiveFiles>(),
                    &name,
                );
                Ok(!ok)
            } else {
                Ok(false)
            }
        })
        .await?
    };

    Ok(Some(MergeResult {
        pages: written.pages,
        sensitive_mark_failed,
    }))
}

/// Cancels an in-progress merge between sources, or closes the active merge session and ends its
/// dedicated worker (B5-03, ADR 0032).
#[tauri::command]
pub async fn cancel_merge_pdfs(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<MergeManager>().cancel();
        Ok(())
    })
    .await
}

/// Lists available WIA 2.0 scanners and their capabilities (B7-07, #689, ADR 0031).
#[tauri::command]
pub async fn scan_list_devices(app: AppHandle) -> Result<ScanListResult, IpcError> {
    blocking(move || Ok(app.state::<ScanManager>().list_devices())).await
}

/// Starts scanning from a WIA scanner and streams progress, worker-decoded thumbnails, and errors
/// on `on_event` (B7-07, #689, ADR 0031). Never takes file paths.
#[tauri::command]
pub async fn scan_start(
    app: AppHandle,
    args: ScanStartArgs,
    on_event: Channel<ScanEvent>,
) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<ScanManager>().start_scan(args, &|event| {
            let _ = on_event.send(event);
        })
    })
    .await
}

/// Cancels an active scan immediately without waiting for hardware `Download()` to finish
/// (B7-07, #689, ADR 0031). Already-scanned pages remain in the session.
#[tauri::command]
pub async fn scan_cancel(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<ScanManager>().cancel_scan();
        Ok(())
    })
    .await
}

/// Removes one scanned page from the active scan session and frees its memory (B7-07, #689).
#[tauri::command]
pub async fn scan_remove_page(app: AppHandle, args: ScanPageRemoveArgs) -> Result<(), IpcError> {
    blocking(move || app.state::<ScanManager>().remove_page(args)).await
}

/// Rotates one scanned page in the active scan session and returns its new rotation (B7-07, #689).
#[tauri::command]
pub async fn scan_rotate_page(
    app: AppHandle,
    args: ScanPageRotateArgs,
) -> Result<Rotation, IpcError> {
    blocking(move || app.state::<ScanManager>().rotate_page(args)).await
}

/// Moves one scanned page to `args.to_index` in the active scan session (B7-07, #689).
#[tauri::command]
pub async fn scan_move_page(app: AppHandle, args: ScanPageMoveArgs) -> Result<(), IpcError> {
    blocking(move || app.state::<ScanManager>().move_page(args)).await
}

/// Shows the system Save dialog, writes the assembled scanned PDF through the dedicated sandboxed
/// scan worker, opens the new PDF in a tab, and closes the scan session (B7-07, #689, ADR 0031).
/// Returns `None` if the user cancels the Save dialog (keeping scanned pages in the session).
#[tauri::command]
pub async fn scan_create_pdf(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Option<ScanCreateResult>, IpcError> {
    let has_pages = {
        let app = app.clone();
        blocking(move || app.state::<ScanManager>().has_pages()).await?
    };
    if !has_pages {
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "no scanned pages".to_owned(),
        });
    }
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let Some(destination) =
        file_dialog::save_scanned_pdf_file(&window, ui_strings.scan_default_file_name.to_owned())
            .await?
    else {
        return Ok(None);
    };
    let created = {
        let (app, destination) = (app.clone(), destination.clone());
        blocking(move || app.state::<ScanManager>().create_pdf(&destination)).await?
    };
    open_paths(&app, vec![destination]);
    Ok(Some(created))
}

/// Assembles all scanned pages via the dedicated sandboxed scan worker and registers the clean PDF
/// as a pages source of `doc`, returning a `SourceId` for `Edit::InsertPages` (B7-07, #689,
/// ADR 0031). Never takes file paths. If the assembled PDF exceeds `MAX_SOURCE_BYTES` or `doc`'s
/// kept sources exceed `MAX_SOURCES_BYTES`, returns an error while keeping the scanned pages in
/// the session so the user can remove some and try again.
#[tauri::command]
pub async fn scan_prepare_insert(app: AppHandle, doc: DocumentId) -> Result<PagesSource, IpcError> {
    blocking(move || {
        app.state::<ScanManager>()
            .prepare_insert_into(&app.state::<Documents>(), doc)
    })
    .await
}

/// Cancels any active scan, discards all scanned pages, and terminates the dedicated scan worker
/// (B7-07, #689, ADR 0031).
#[tauri::command]
pub async fn scan_close_session(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<ScanManager>().close_session();
        Ok(())
    })
    .await
}

/// Asks for a picture (PNG or JPEG) in the system's open dialog and makes it into what a stamp
/// of `doc` is made of (B2-08, docs/architecture/annotations.md). The path stays in the main
/// process: the file is opened here, read-only, and the document's worker, which keeps only its
/// pixels, gets that handle. `None` when the user closes the dialog.
#[tauri::command]
pub async fn pick_stamp_image(
    app: AppHandle,
    window: WebviewWindow,
    doc: DocumentId,
) -> Result<Option<StampImageInfo>, IpcError> {
    let Some(path) = file_dialog::pick_image(&window).await? else {
        return Ok(None);
    };
    blocking(move || {
        let file = crate::documents::open_picture(&path)?;
        app.state::<Documents>()
            .prepare_stamp_image(doc, &file)
            .map(Some)
    })
    .await
}

/// Lists the saved signature images on this computer (B6-02).
#[tauri::command]
pub async fn get_signature_images(app: AppHandle) -> Result<Vec<SignatureImage>, IpcError> {
    blocking(move || app.state::<SignatureImages>().list()).await
}

/// The PNG bytes of a saved signature image for preview (B6-02).
#[tauri::command]
pub async fn get_signature_image_png(
    app: AppHandle,
    args: SignatureImageArgs,
) -> Result<Vec<u8>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || app.state::<SignatureImages>().get_png(args.id)).await
}

/// Adds a drawn or typed signature image PNG, encrypted with DPAPI (B6-02).
#[tauri::command]
pub async fn add_signature_image(
    app: AppHandle,
    args: AddSignatureImageArgs,
) -> Result<Vec<SignatureImage>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || app.state::<SignatureImages>().add(&args.png)).await
}

/// Asks for a picture in the open dialog, decodes it in a worker to keep pixels alone,
/// and saves it encrypted with DPAPI (B6-02).
#[tauri::command]
pub async fn import_signature_image(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Option<Vec<SignatureImage>>, IpcError> {
    let Some(path) = file_dialog::pick_image(&window).await? else {
        return Ok(None);
    };
    blocking(move || {
        let png = app.state::<Documents>().prepare_watermark_picture(&path)?;
        let list = app.state::<SignatureImages>().add(&png)?;
        Ok(Some(list))
    })
    .await
}

/// Deletes a saved signature image by its id (B6-02).
#[tauri::command]
pub async fn remove_signature_image(
    app: AppHandle,
    args: SignatureImageArgs,
) -> Result<Vec<SignatureImage>, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || app.state::<SignatureImages>().remove(args.id)).await
}

/// Deletes all saved signature images and their folder (B6-02).
#[tauri::command]
pub async fn remove_all_signature_images(app: AppHandle) -> Result<Vec<SignatureImage>, IpcError> {
    blocking(move || app.state::<SignatureImages>().remove_all()).await
}

/// Prepares a saved signature image as a stamp for `doc` (B6-02).
#[tauri::command]
pub async fn prepare_signature_stamp(
    app: AppHandle,
    args: PrepareSignatureStampArgs,
) -> Result<StampImageInfo, IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    blocking(move || {
        let plain = app.state::<SignatureImages>().get_png_zeroizing(args.id)?;
        app.state::<Documents>()
            .add_stamp_picture(args.doc, plain.to_vec())
    })
    .await
}

/// Asks, in a native message box, whether exported files may replace `count` existing ones.
async fn confirm_overwrite(window: &WebviewWindow, count: usize) -> bool {
    let ui_strings = *window
        .app_handle()
        .state::<&'static crate::strings::Strings>();
    let answer = rfd::AsyncMessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title(ui_strings.overwrite_title)
        .set_description(ui_strings.overwrite_message(count))
        .set_buttons(rfd::MessageButtons::YesNo)
        .set_parent(window)
        .show()
        .await;
    answer == rfd::MessageDialogResult::Yes
}

/// Applies an edit to an open document (B2-02, ADR 0013). The document gets a new id; the tab's
/// new state arrives on the open-events channel. Only saving writes the file.
#[tauri::command]
pub async fn apply_edit(app: AppHandle, args: EditArgs) -> Result<(), IpcError> {
    blocking(move || {
        let event = app.state::<Documents>().apply_edit(&args)?;
        app.state::<OpenEvents>().send(event);
        after_tabs_changed(&app);
        Ok(())
    })
    .await
}

/// Undoes the last edit of an open document (B2-05, ADR 0013). As with `apply_edit`, the tab's
/// new state (a new `DocumentId`) arrives on the open-events channel.
#[tauri::command]
pub async fn undo_edit(app: AppHandle, args: UndoArgs) -> Result<(), IpcError> {
    args.validate().map_err(|error| IpcError {
        code: ErrorCode::InvalidArgument,
        message: error.to_string(),
    })?;
    let UndoArgs { doc, password } = args;
    blocking(move || {
        let event = app.state::<Documents>().undo(doc, password)?;
        app.state::<OpenEvents>().send(event);
        after_tabs_changed(&app);
        Ok(())
    })
    .await
}

/// Makes the last undone edit of an open document again (B2-05).
#[tauri::command]
pub async fn redo_edit(app: AppHandle, doc: DocumentId) -> Result<(), IpcError> {
    blocking(move || {
        let event = app.state::<Documents>().redo(doc)?;
        app.state::<OpenEvents>().send(event);
        after_tabs_changed(&app);
        Ok(())
    })
    .await
}

/// Makes the edits an earlier run left for an open document's file again (B2-13, crash
/// recovery). As with `apply_edit`, the tab's new state arrives on the open-events channel.
#[tauri::command]
pub async fn recover_edits(app: AppHandle, doc: DocumentId) -> Result<(), IpcError> {
    blocking(move || {
        let event = app.state::<Documents>().recover(doc)?;
        app.state::<OpenEvents>().send(event);
        after_tabs_changed(&app);
        Ok(())
    })
    .await
}

/// Discards the edits an earlier run left for an open document's file (B2-13): their journal is
/// deleted. The tab's new state arrives on the open-events channel.
#[tauri::command]
pub async fn discard_recovered_edits(app: AppHandle, doc: DocumentId) -> Result<(), IpcError> {
    blocking(move || {
        let event = app.state::<Documents>().discard_recovered(doc)?;
        app.state::<OpenEvents>().send(event);
        Ok(())
    })
    .await
}

/// Writes an open document, with its edits, to its own file (B2-02, ADR 0013). The tab's new
/// state arrives on the open-events channel.
#[tauri::command]
pub async fn save_document(app: AppHandle, doc: DocumentId) -> Result<SaveResult, IpcError> {
    blocking(move || {
        let (result, event) = app.state::<Documents>().save(doc, None)?;
        // The file changed: what the text index had of it goes at once, and is taken again
        // (B3-21, ADR 0026).
        if let OpenEvent::Opened { tab, .. } = &event {
            app.state::<Arc<TextIndex>>()
                .consider(&IndexSource(app.clone()), *tab);
        }
        app.state::<OpenEvents>().send(event);
        show_active_in_title(&app);
        Ok(result)
    })
    .await
}

/// Writes an open document to another file, which the user picks in the system's save dialog
/// (B2-02): `None` if they closed the dialog. The tab then stands for the new file, which goes
/// on the recent files list like any file that opens (#73).
#[tauri::command]
pub async fn save_document_as(
    app: AppHandle,
    window: WebviewWindow,
    doc: DocumentId,
) -> Result<Option<SaveResult>, IpcError> {
    let name = app
        .state::<Documents>()
        .document_info(doc)
        .ok_or_else(|| IpcError {
            code: ErrorCode::UnknownDocument,
            message: "no such open document".to_owned(),
        })?
        .display_name;
    let Some(destination) = file_dialog::save_pdf_file(&window, name).await? else {
        return Ok(None);
    };
    blocking(move || {
        let (result, event) = app.state::<Documents>().save(doc, Some(destination))?;
        report(&app, event);
        show_active_in_title(&app);
        Ok(Some(result))
    })
    .await
}

/// Closes the window once the user was asked about unsaved changes (B2-02): with some left, only
/// if they chose to `discard` them. The page may not have known of them when it asked to close
/// (a value it was still sending, #153): then the window stays open and the page is asked to ask.
#[tauri::command]
pub async fn close_window(
    app: AppHandle,
    window: WebviewWindow,
    discard: bool,
) -> Result<(), IpcError> {
    // The page answered (see `close_if_unanswered`).
    CLOSE_ANSWERED.store(true, Ordering::SeqCst);
    let documents = app.state::<Documents>();
    let unsaved = documents.unsaved_tabs();
    if !discard && !unsaved.is_empty() {
        app.state::<OpenEvents>()
            .send(OpenEvent::CloseRequested { tabs: unsaved });
        return Err(IpcError {
            code: ErrorCode::InvalidArgument,
            message: "documents have unsaved changes".to_owned(),
        });
    }
    // While a batch runs, the window is only hidden, and closes when the batch is done (B3-04,
    // ADR 0005): the changes are kept until then, for the user may show it again.
    if background::hide_while_batching(&app, discard) {
        return Ok(());
    }
    // The changes are discarded: nothing is left to recover them from (B2-13).
    documents.discard_unsaved();
    app.state::<SpeechService>().stop();
    // Unlike `close`, `destroy` does not ask again (see `on_window_event`).
    window.destroy().map_err(|_| IpcError {
        code: ErrorCode::Internal,
        message: "the window could not be closed".to_owned(),
    })
}

/// Lists the offline speech voices installed on Windows (B6-14, #599).
#[tauri::command]
pub async fn get_speech_voices(app: AppHandle) -> Result<Vec<SpeechVoice>, IpcError> {
    blocking(move || app.state::<SpeechService>().list_voices()).await
}

/// Synthesizes plain text using an installed offline Windows voice and plays it from memory,
/// streaming word boundaries, completion, and errors on `on_event` (B6-14, #599).
#[tauri::command]
pub async fn speak_text(
    app: AppHandle,
    args: SpeakArgs,
    on_event: Channel<SpeechEvent>,
) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<SpeechService>().speak(
            args,
            Arc::new(move |event| {
                let _ = on_event.send(event);
            }),
        )
    })
    .await
}

/// Pauses active read-aloud playback (B6-14, #599).
#[tauri::command]
pub async fn pause_speech(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || app.state::<SpeechService>().pause()).await
}

/// Resumes paused read-aloud playback (B6-14, #599).
#[tauri::command]
pub async fn resume_speech(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || app.state::<SpeechService>().resume()).await
}

/// Stops active read-aloud playback (B6-14, #599).
#[tauri::command]
pub async fn stop_speech(app: AppHandle) -> Result<(), IpcError> {
    blocking(move || {
        app.state::<SpeechService>().stop();
        Ok(())
    })
    .await
}

/// Sets whether `window` is full-screen (B4-03). Returns the resulting state.
#[tauri::command]
pub async fn set_fullscreen(window: WebviewWindow, on: bool) -> Result<bool, IpcError> {
    window.set_fullscreen(on).map_err(|e| IpcError {
        code: ErrorCode::Internal,
        message: format!("could not set fullscreen: {e}"),
    })?;
    window.is_fullscreen().map_err(|e| IpcError {
        code: ErrorCode::Internal,
        message: format!("could not query fullscreen: {e}"),
    })
}

/// Cancels a queued `render_page` request (it then fails with `cancelled`), a running search or a
/// running export.
#[tauri::command]
pub async fn cancel(app: AppHandle, request: RequestId) -> Result<(), IpcError> {
    app.state::<Renderer>().cancel(request);
    app.state::<Searches>().cancel(request);
    app.state::<Exports>().cancel(request);
    app.state::<Batches>().cancel(request);
    app.state::<FontJobs>().cancel(request);
    Ok(())
}

/// How long the page has to answer a request to close the window that names no unsaved tab. A page
/// that has none to ask about answers at once (it calls `close_window`), so this only matters for
/// one that does not answer at all: the window must still close.
const CLOSE_ANSWER: Duration = Duration::from_secs(5);

/// Whether the page has called `close_window` since the window was last asked to close with no tab
/// known to have unsaved changes.
static CLOSE_ANSWERED: AtomicBool = AtomicBool::new(false);

/// Closes `window` if, after `CLOSE_ANSWER`, the page has not answered (called `close_window`) and
/// no tab has unsaved changes: it is not answering (#153). A page that answered and was then
/// asked to wait, by a question the user has not answered, keeps the window.
fn close_if_unanswered(window: Window) {
    std::thread::spawn(move || {
        std::thread::sleep(CLOSE_ANSWER);
        if !CLOSE_ANSWERED.load(Ordering::SeqCst)
            && window
                .app_handle()
                .state::<Documents>()
                .unsaved_tabs()
                .is_empty()
            && !background::hide_while_batching(window.app_handle(), false)
        {
            // `destroy`, not `close`: `close` would ask again (see `on_window_event`).
            let _ = window.destroy();
        }
    });
}

/// Drag and drop onto the window: every dropped file gets a tab and is opened off the main
/// thread in a worker of its own (via [`open_paths`]). Files that are not PDFs or are
/// directories fail in the worker or in the pre-check and show an error in their tab; files
/// beyond `MAX_TABS` are ignored and reported as `TabLimit`.
pub fn on_window_event(window: &Window, event: &WindowEvent) {
    let app = window.app_handle();
    if matches!(event, WindowEvent::Destroyed) {
        app.state::<SpeechService>().stop();
        app.state::<MergeManager>().cancel();
        app.state::<ScanManager>().close_session();
        return;
    }
    if let WindowEvent::CloseRequested { api, .. } = event {
        // The page asks what to do about unsaved changes (B2-02), then calls `close_window`. It
        // is asked even when no tab is known to have any: a value still being typed in a field is
        // a change only the page knows of (#153), and it sends it first. Without a page
        // listening, nobody could ask, and the window would never close.
        let events = app.state::<OpenEvents>();
        if events.has_receiver() {
            let unsaved = app.state::<Documents>().unsaved_tabs();
            let none_known = unsaved.is_empty();
            if none_known {
                // Before the page can answer.
                CLOSE_ANSWERED.store(false, Ordering::SeqCst);
            }
            api.prevent_close();
            events.send(OpenEvent::CloseRequested { tabs: unsaved });
            if none_known {
                close_if_unanswered(window.clone());
            }
        }
        return;
    }
    let WindowEvent::DragDrop(drag) = event else {
        return;
    };
    let events = app.state::<OpenEvents>();
    match drag {
        DragDropEvent::Enter { .. } => events.send(OpenEvent::DragHover { active: true }),
        DragDropEvent::Leave => events.send(OpenEvent::DragHover { active: false }),
        DragDropEvent::Drop { paths, .. } => {
            events.send(OpenEvent::DragHover { active: false });
            open_paths(app, paths.clone());
        }
        _ => {}
    }
}

/// Gives each of `paths` a tab and opens them off the main thread, each in a worker of its own
/// (MVP-14, ADR 0012). The outcomes arrive on the open-events channel.
pub fn open_paths(app: &AppHandle, paths: Vec<PathBuf>) -> Vec<TabId> {
    if paths.is_empty() {
        return Vec::new();
    }
    let tabs = app
        .state::<Documents>()
        .add(&paths, &|event| report(app, event));
    for &tab in &tabs {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            app.state::<Documents>()
                .load(tab, &|event| report(&app, event));
            after_tabs_changed(&app);
        });
    }
    tabs
}

/// Sends an open outcome to the frontend. A file that opened goes first on the recent files
/// list (#73), unless the user asked not to record it, or not to record any file (B2-12). A file
/// marked as sensitive (B3-05) is never on it, and the list of marked files gets its name as it
/// is now (it may have been renamed). The window is kept out of screen captures before the
/// frontend hears of a sensitive document (B3-13).
fn report(app: &AppHandle, event: OpenEvent) {
    guard_captures(app);
    let recording = app
        .try_state::<SettingsStore>()
        .is_some_and(|settings| settings.get().record_recent_files);
    if let OpenEvent::Opened { tab, info } = &event
        && let (Some(path), Some(recent)) = (
            app.state::<Documents>().tab_path(*tab),
            app.try_state::<RecentFiles>(),
        )
    {
        if info.sensitive {
            recent.forget(&path);
            if let (Some(identifier), Some(list)) = (
                app.state::<Documents>().tab_identifier(*tab),
                app.try_state::<SensitiveFiles>(),
            ) {
                list.rename(&identifier, &info.display_name);
            }
        } else if recording {
            recent.record(&path);
        }
    }
    // The text index follows what the file is now (B3-21, ADR 0026): a sensitive one, or one that
    // needed a password, leaves it at once; another goes in.
    if let OpenEvent::Opened { tab, .. } = &event
        && let Some(index) = app.try_state::<Arc<TextIndex>>()
    {
        index.consider(&IndexSource(app.clone()), *tab);
    }
    app.state::<OpenEvents>().send(event);
}

/// Puts the file name of the tab the window shows in the window title (REL-03, MVP-14). The name
/// has no directory components (`DocumentInfo::display_name`).
fn show_active_in_title(app: &AppHandle) {
    let ui_strings = *app.state::<&'static crate::strings::Strings>();
    let documents = app.state::<Documents>();
    let title = ui_strings.window_title(
        documents.active_name().as_deref(),
        documents.active_unsaved(),
    );
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_title(&title);
    }
}

/// After a tab opened, failed or closed: frees cached pages and queued renders of documents
/// that are no longer open, and keeps the window title and its capture protection in step.
fn after_tabs_changed(app: &AppHandle) {
    let open = app.state::<Documents>().open_documents();
    app.state::<Renderer>().retain_documents(&open);
    show_active_in_title(app);
    guard_captures(app);
}

/// Keeps the window out of screen captures while a tab shows a sensitive document, and lets it
/// back in once none does (B3-13, ADR 0023); the frontend hears when that changes.
fn guard_captures(app: &AppHandle) {
    let window = app.get_webview_window("main");
    let changed = app.state::<CaptureGuard>().update(
        || !app.state::<Documents>().open_identifiers().is_empty(),
        window.as_ref().map(|window| window as &dyn capture::Window),
    );
    if let Some(state) = changed {
        app.state::<OpenEvents>()
            .send(OpenEvent::CaptureProtection { state });
    }
}

/// Runs `work` on the blocking pool: worker requests can take seconds.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| {
            Err(IpcError {
                code: ErrorCode::Internal,
                message: "background task failed".to_owned(),
            })
        })
}
