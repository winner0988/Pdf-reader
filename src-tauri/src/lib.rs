//! Tauri main process: owns file access and coordinates the `pdf_worker` process (ADR 0008).

#[cfg(not(windows))]
compile_error!(
    "PDF Reader supports Windows only for now (ADR 0007): the worker sandbox is Windows-specific."
);

mod app_icon;
mod attachments;
mod background;
mod batch;
mod capture;
mod cli;
mod clipboard;
mod commands;
mod compare;
mod create_pdf;
mod credentials;
mod documents;
mod drives;
mod events;
mod explorer_create;
mod export;
mod file_dialog;
mod font_jobs;
mod fonts;
mod history;
mod imports;
mod index_crypto;
mod language;
mod links;
mod local_data;
mod merge_pdfs;
mod navigation;
mod ocr;
mod ocr_languages;
mod opener;
mod pictures;
mod portable;
mod recent;
mod recovery;
mod render;
mod saving;
mod search;
mod sensitive;
mod settings;
pub mod signature_images;
mod signing;
mod sources;
mod speech;
mod strings;
mod text_boxes;
mod text_index;
mod text_lines;
mod update_check;
pub mod xfdf;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauri::{AppHandle, Manager};

use crate::background::Background;
use crate::batch::Batches;
use crate::documents::Documents;
use crate::events::OpenEvents;
use crate::explorer_create::ExplorerCreate;
use crate::export::Exports;
use crate::font_jobs::FontJobs;
use crate::ocr::Ocr;
use crate::ocr_languages::Languages;
use crate::recent::RecentFiles;
use crate::recovery::Journals;
use crate::render::{DEFAULT_CACHE_BYTES, Renderer};
use crate::search::Searches;
use crate::sensitive::SensitiveFiles;
use crate::settings::SettingsStore;
use crate::text_index::TextIndex;

fn pre_setup_data_dir() -> Option<PathBuf> {
    #[cfg(feature = "portable")]
    {
        portable::data_dir()
    }
    #[cfg(not(feature = "portable"))]
    std::env::var_os("PDF_READER_DATA_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|root| PathBuf::from(root).join("io.github.winner0988.pdfreader"))
        })
}

pub fn run() {
    let worker =
        worker_host::bundled_worker_path().unwrap_or_else(|_| worker_host::WORKER_FILE_NAME.into());
    #[cfg(feature = "portable")]
    let Some(portable_sandbox) = portable::preflight(&worker) else {
        return;
    };

    // The installer does not install WebView2 (REL-02: webviewInstallMode is "skip"). Without it
    // Tauri cannot create the window and the app would end without a word, so say what is missing.
    if tauri::webview_version().is_err() {
        let store =
            SettingsStore::load(pre_setup_data_dir().map(|dir| dir.join(settings::FILE_NAME)));
        let (effective_lang, _) = language::resolve_language(store.get().language);
        let ui_strings = strings::for_language(effective_lang);
        let (title, message) = if cfg!(feature = "portable") {
            (
                ui_strings.portable_webview2_missing_title,
                ui_strings.portable_webview2_missing_message,
            )
        } else {
            (
                ui_strings.webview2_missing_title,
                ui_strings.webview2_missing_message,
            )
        };
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(title)
            .set_description(message)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
        return;
    }

    #[cfg(debug_assertions)]
    if !worker.is_file() {
        eprintln!(
            "{} is missing next to the app; run `cargo build -p pdf_worker` before `pnpm tauri dev`",
            worker_host::WORKER_FILE_NAME
        );
    }
    let launch = cli::parse(std::env::args_os());

    #[cfg(feature = "portable")]
    let documents = Documents::new(worker).with_worker_sandbox(portable_sandbox);
    #[cfg(not(feature = "portable"))]
    let documents = Documents::new(worker);

    tauri::Builder::default()
        // First, so that a second launch ends before anything else starts: it hands its files to
        // this window (each gets a tab, or images after `--create-pdf-from` enter the collector)
        // and exits (MVP-14, B5-13, ADR 0012). Paths stay in the main processes; relative ones are
        // taken from the second launch's working directory.
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let launch =
                cli::parse(argv.into_iter().map(OsString::from)).resolve_relative(Path::new(&cwd));
            commands::open_paths(app, launch.documents);
            app.state::<ExplorerCreate>().enqueue(launch.create_from);
            show_window(app);
        }))
        .manage(documents)
        .manage(OpenEvents::default())
        .manage(ExplorerCreate::new())
        .manage(capture::CaptureGuard::default())
        .manage(Searches::default())
        .manage(Exports::default())
        .manage(Batches::default())
        .manage(FontJobs::default())
        .manage(Background::default())
        .manage(app_icon::AppIcon::default())
        .manage(signing::ChosenCertificate::default())
        .manage(signing::ListedCertificates::default())
        .manage(compare::CompareCache::default())
        .manage(merge_pdfs::MergeManager::default())
        .manage(speech::SpeechService::new_winrt())
        .invoke_handler(tauri::generate_handler![
            commands::subscribe_open_events,
            commands::open_document_dialog,
            commands::retry_open,
            commands::unlock_tab,
            commands::forget_password,
            commands::forget_all_passwords,
            commands::get_remembered_passwords,
            commands::pick_pages_source,
            commands::unlock_pages_source,
            commands::close_tab,
            commands::set_active_tab,
            commands::render_page,
            commands::cancel,
            commands::get_outline,
            commands::get_layers,
            commands::toggle_layer,
            commands::get_attachments,
            commands::save_attachment,
            commands::get_document_properties,
            commands::get_document_fonts,
            commands::get_page_links,
            commands::get_page_annotations,
            commands::get_recognised_words,
            commands::get_editable_lines,
            commands::prepare_text_line,
            commands::get_annotation_summary,
            commands::get_page_fields,
            commands::get_signatures,
            commands::get_redaction_summary,
            commands::check_accessibility,
            commands::find_personal_data,
            commands::get_page_text,
            commands::describe_link,
            commands::open_link,
            commands::describe_outline_link,
            commands::open_outline_link,
            commands::describe_remote_address,
            commands::open_remote_address,
            commands::search,
            commands::search_text_index,
            commands::open_indexed_document,
            commands::get_text_index_status,
            commands::clear_text_index,
            commands::open_default_apps_settings,
            commands::check_for_updates,
            commands::describe_releases_page,
            commands::open_releases_page,
            commands::get_recent_files,
            commands::open_recent_file,
            commands::remove_recent_file,
            commands::clear_recent_files,
            commands::get_file_recording,
            commands::set_file_recording,
            commands::get_settings,
            commands::set_settings,
            commands::clear_recent_exclusions,
            commands::check_sensitive_mark,
            commands::set_sensitive,
            commands::get_sensitive_files,
            commands::remove_sensitive_file,
            commands::copy_protected_text,
            commands::export_pages,
            commands::export_annotation_summary,
            commands::export_annotations_xfdf,
            commands::pick_xfdf_import,
            commands::compare_text,
            commands::export_compare_text,
            commands::apply_edit,
            commands::undo_edit,
            commands::redo_edit,
            commands::recover_edits,
            commands::discard_recovered_edits,
            commands::save_document,
            commands::save_document_as,
            commands::close_window,
            commands::set_fullscreen,
            commands::privacy_export,
            commands::page_marks_copy,
            commands::sanitize_copy,
            commands::encrypt_copy,
            commands::decrypt_copy,
            commands::compress_images,
            commands::searchable_copy,
            commands::check_signing,
            commands::choose_signing_file,
            commands::list_signing_certificates,
            commands::sign_document,
            commands::get_ocr_languages,
            commands::get_fonts,
            commands::prepare_text_box,
            commands::get_text_box,
            commands::import_font,
            commands::remove_font,
            commands::remove_all_fonts,
            commands::import_ocr_language,
            commands::remove_ocr_language,
            commands::start_ocr,
            commands::stop_ocr,
            commands::set_ocr_focus,
            commands::pick_stamp_image,
            commands::get_signature_images,
            commands::get_signature_image_png,
            commands::add_signature_image,
            commands::import_signature_image,
            commands::remove_signature_image,
            commands::remove_all_signature_images,
            commands::prepare_signature_stamp,
            commands::run_batch,
            commands::create_pdf,
            commands::start_merge_pdfs,
            commands::add_merge_sources,
            commands::unlock_merge_source,
            commands::remove_merge_source,
            commands::run_merge_pdfs,
            commands::cancel_merge_pdfs,
            commands::get_speech_voices,
            commands::speak_text,
            commands::pause_speech,
            commands::resume_speech,
            commands::stop_speech,
        ])
        .on_window_event(commands::on_window_event)
        .setup(move |app| {
            let data = data_dir(app.app_handle());
            let settings_store = SettingsStore::load(
                data.as_ref().map(|dir| dir.join(settings::FILE_NAME)),
            );
            let (effective_lang, sys_lang) =
                language::resolve_language(settings_store.get().language);
            let ui_strings = strings::for_language(effective_lang);
            app.state::<Documents>().set_strings(ui_strings);
            app.manage(ui_strings);
            let init_script = format!(
                r#"window.__PDF_READER_LANGUAGE__ = "{effective_lang}"; window.__PDF_READER_SYSTEM_LANGUAGE__ = "{sys_lang}";"#
            );

            let window_config = app
                .config()
                .app
                .windows
                .first()
                .expect("tauri.conf.json must declare the main window");
            let builder = tauri::WebviewWindowBuilder::from_config(app.handle(), window_config)?
                .initialization_script(&init_script)
                .on_navigation(move |url| navigation::check_navigation(url, cfg!(debug_assertions)))
                .on_download(move |_webview, _event| false);
            #[cfg(feature = "portable")]
            let builder = builder
                .data_directory(
                    data.as_ref()
                        .expect("portable preflight checks data dir")
                        .clone(),
                )
                .incognito(true);
            builder.build()?;
            // The window's icon is the one that stands out against Windows' taskbar (UX-04).
            app_icon::follow_windows_mode(app.handle());
            app.manage(settings_store);
            app.manage(Arc::new(Ocr::new(Languages::with_language(
                bundled_languages(app.app_handle()),
                data.as_ref()
                    .map(|dir| dir.join(ocr_languages::FOLDER_NAME)),
                effective_lang,
            ))));
            let fonts = fonts::Fonts::new(data.as_ref().map(|dir| dir.join(fonts::FOLDER_NAME)));
            app.state::<Documents>().set_fonts(fonts.clone());
            app.manage(fonts);
            let signatures = signature_images::SignatureImages::new(
                (!cfg!(feature = "portable"))
                    .then(|| {
                        data.as_ref()
                            .map(|dir| dir.join(signature_images::FOLDER_NAME))
                    })
                    .flatten(),
            );
            app.manage(signatures);
            app.manage(RecentFiles::new(
                data.as_ref().map(|dir| dir.join(recent::FILE_NAME)),
            ));
            app.manage(SensitiveFiles::new(
                data.as_ref().map(|dir| dir.join(sensitive::FILE_NAME)),
            ));
            // The text of the documents opened before, for searching them all (B3-21, ADR 0026).
            // Off, nothing of it stays: an index left from before it was turned off goes now.
            let text_index = Arc::new(TextIndex::new(
                (!cfg!(feature = "portable"))
                    .then(|| data.as_ref().map(|dir| dir.join(text_index::FOLDER_NAME)))
                    .flatten(),
            ));
            let settings = app.state::<SettingsStore>().get();
            if !(settings.text_index && settings.record_recent_files) {
                text_index.clear();
            }
            app.manage(Arc::clone(&text_index));
            app.state::<Documents>().set_journals(Journals::new(
                data.map(|dir| dir.join(recovery::FOLDER_NAME)),
            ));
            let reporter = app.app_handle().clone();
            app.state::<Documents>()
                .set_reporter(move |event| reporter.state::<OpenEvents>().send(event));
            // The passwords the user asks to remember (B2-25, ADR 0017) are kept by Windows.
            if !cfg!(feature = "portable") {
                app.state::<Documents>()
                    .set_credentials(credentials::Credentials::app());
            }
            let handle = app.app_handle().clone();
            app.manage(Renderer::start(DEFAULT_CACHE_BYTES, move |args| {
                handle.state::<Documents>().render(args)
            }));
            // Recognising the text of scanned pages (B2-10) goes on in the background.
            let (tabs, settings, events) = (
                OcrTabs(app.app_handle().clone()),
                app.app_handle().clone(),
                app.app_handle().clone(),
            );
            Ocr::start(
                Arc::clone(&app.state::<Arc<Ocr>>()),
                tabs,
                move || settings.state::<SettingsStore>().get(),
                move |event| events.state::<OpenEvents>().send(event),
            );
            text_index.start(commands::IndexSource(app.app_handle().clone()));
            app.state::<ExplorerCreate>()
                .start(app.app_handle().clone());
            commands::open_paths(app.app_handle(), launch.documents);
            app.state::<ExplorerCreate>().enqueue(launch.create_from);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the Tauri application")
        .run(|app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                app_handle.state::<Documents>().stop_all();
                #[cfg(feature = "portable")]
                portable::cleanup();
            }
        });
}

/// Where the app keeps its own data, such as the recent files list (#73), the settings (B2-12)
/// and the crash recovery journals (B2-13): the folder
/// `PDF_READER_DATA_DIR` names if it is an absolute path (the E2E tests give every run its own),
/// otherwise the app's local data folder, which does not roam with the Windows profile.
fn data_dir(app: &AppHandle) -> Option<PathBuf> {
    #[cfg(feature = "portable")]
    {
        let _ = app;
        portable::data_dir()
    }
    #[cfg(not(feature = "portable"))]
    std::env::var_os("PDF_READER_DATA_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| app.path().app_local_data_dir().ok())
}

/// The folder of the language data that came with the app (B2-10): `tessdata` in the app's
/// resource folder, which on Windows is where the installer puts it, next to the program. A
/// development build finds it next to the program too (the build copies it there), and in the
/// source folder.
fn bundled_languages(app: &AppHandle) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(resources) = app.path().resource_dir() {
        candidates.push(resources.join(ocr_languages::FOLDER_NAME));
    }
    if let Ok(program) = std::env::current_exe()
        && let Some(folder) = program.parent()
    {
        candidates.push(folder.join(ocr_languages::FOLDER_NAME));
    }
    #[cfg(debug_assertions)]
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join(ocr_languages::FOLDER_NAME),
    );
    candidates.into_iter().find(|folder| folder.is_dir())
}

/// The app's documents, as the thread that recognises text steps over them.
struct OcrTabs(AppHandle);

impl ocr::Tabs for OcrTabs {
    fn tabs(&self) -> Vec<ipc_contract::types::TabId> {
        self.0.state::<Documents>().tabs()
    }

    fn with_link(
        &self,
        tab: ipc_contract::types::TabId,
        step: &mut dyn FnMut(&mut dyn ocr::OcrLink),
    ) -> bool {
        self.0.state::<Documents>().with_link(tab, step)
    }
}

/// Brings the window to the front, e.g. after a second launch handed it a file: shown again too,
/// when it was hidden while a batch goes on (B3-04).
fn show_window(app: &AppHandle) {
    background::show_window(app);
}
