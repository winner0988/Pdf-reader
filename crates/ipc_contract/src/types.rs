//! Values visible to the frontend. Serialized as camelCase JSON over Tauri IPC and mirrored in
//! TypeScript by [`crate::typescript`]. Nothing in this module may carry a file path.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ts_rs::TS;
use zeroize::Zeroize;

/// Opaque handle for an open document, assigned by the main process. Never a path. It stands for
/// the document's content: every edit gives the document a new id (B2-02), so pages, text and
/// links fetched for an earlier id are never mistaken for the current ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct DocumentId(pub u32);

/// One tab of the window (MVP-14, ADR 0012): a file from the moment it starts opening until the
/// tab is closed, whether it opened or failed. Assigned by the main process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
pub struct TabId(pub u32);

/// An entry of the recently opened files (#73), valid while the app runs. The main process keeps
/// the entry's path; the frontend only ever gets this id and the file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct RecentId(pub u32);

/// A password the user typed to open an encrypted document (MVP-16, docs/architecture/encryption.md).
/// It lives only while the document is being opened: it is never stored or logged (`Debug` does
/// not show it), and its memory is wiped when it is dropped.
#[derive(Clone, PartialEq, Eq, TS)]
pub struct Password(String);

impl Password {
    pub fn new(password: String) -> Self {
        Self(password)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(..)")
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// A plain string on the wire.
impl Serialize for Password {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Password {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Password)
    }
}

/// Arguments of `unlock_tab`: the password for a tab that asked for one. Any other field is
/// rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnlockArgs {
    pub tab: TabId,
    pub password: Password,
    /// Remember the password for this file, once it has opened it (B2-25, ADR 0017). Off unless
    /// the user ticks the box; only offered when the tab's `PasswordNeeded` said `canRemember`.
    pub remember: bool,
}

/// Why a password the user asked to remember was not remembered (B2-25, ADR 0017). The document
/// is open all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum NotRemembered {
    /// The file does not say how its password is checked (it is not the standard security
    /// handler), so there is nothing to look it up by.
    NoKey,
    /// The app remembers as many passwords as it will (`RememberedPasswords::limit`): the user
    /// has to forget some first.
    Full,
    /// The password is empty or longer than a credential holds.
    Unsuitable,
    /// Windows' Credential Manager would not take it (switched off, or forbidden by a policy).
    Unavailable,
}

/// What `unlock_tab` answers, once the tab has the outcome (it arrives on the open channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct UnlockOutcome {
    /// Set when the user asked to remember the password and it was not.
    pub not_remembered: Option<NotRemembered>,
}

/// How many passwords the app remembers (B2-25, ADR 0017): there is no list, because an entry
/// has nothing but a key to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RememberedPasswords {
    pub count: u32,
    /// The most it will remember; one more is refused, never swapped for another.
    pub limit: u32,
}

/// What the reader of an encrypted copy is not allowed to do (B2-15, docs/architecture/encrypt-copy.md),
/// as far as readers that honour the restrictions go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restrictions {
    /// No printing at all.
    pub print: bool,
    /// No copying of text or images out of the document. Reading it aloud stays allowed.
    pub copy: bool,
    /// No changes: not to its pages, its annotations or its form.
    pub modify: bool,
}

impl Restrictions {
    /// Whether any is asked for.
    pub fn any(&self) -> bool {
        self.print || self.copy || self.modify
    }
}

/// Arguments of `encrypt_copy` (B2-15): the open document is written, encrypted with AES-256, to a
/// file the user chooses next. The passwords are never stored or logged (see [`Password`]). Any
/// other field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EncryptArgs {
    pub doc: DocumentId,
    /// Opens the copy; without one anyone can.
    pub open_password: Option<Password>,
    /// Lifts the restrictions, and changes the copy's security. Needed when a restriction is
    /// asked for, and then not the open password: those who know that one could lift them.
    pub permissions_password: Option<Password>,
    pub restrictions: Restrictions,
}

/// Arguments of `decrypt_copy` (B6-01): the open document is written, without encryption or
/// restrictions, to a file the user chooses next. The password is never stored or logged (see
/// [`Password`]). Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecryptArgs {
    pub doc: DocumentId,
    pub password: Password,
}

/// What a batch does to each of its files (B3-04, ADR 0005, docs/architecture/batch.md): a copy of
/// each is written to the folder the user chooses; no file is changed. An operation with fields
/// has those only: any other field is rejected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum BatchOperation {
    /// The privacy export (B2-03): a copy without the document's metadata.
    RemoveMetadata,
    /// The encrypted copy (B2-15), with the same passwords and restrictions for every file, and
    /// the same rules as `EncryptArgs`. The passwords go to each file's worker once and are then
    /// dropped: no report, event or record has them.
    #[serde(rename_all = "camelCase")]
    Encrypt {
        open_password: Option<Password>,
        permissions_password: Option<Password>,
        restrictions: Restrictions,
    },
    /// A copy whose pictures carry nothing but themselves: what a camera or a program wrote into
    /// them (EXIF with the camera, the time and the place, XMP, IPTC, comments, thumbnails) is
    /// taken out without encoding them again, so they look the same.
    RemoveExif,
    /// A copy with a watermark on its pages (B3-04, docs/architecture/watermark.md): words or a
    /// picture, at an opacity, level or along the diagonal, in the middle, top or bottom, on all
    /// pages, the first or all but the first.
    #[serde(rename_all = "camelCase")]
    Watermark { watermark: Watermark },
    /// A copy whose pictures are encoded again at `quality` and shrunk to `max_side` pixels on
    /// their longer side (B3-01, B3-19, docs/architecture/compress-images.md): the same request
    /// and the same rules as `compress_images` for one document.
    #[serde(rename_all = "camelCase")]
    CompressImages {
        quality: ImageQuality,
        max_side: Option<u32>,
    },
    /// A copy without active content or hidden data (B3-15, B3-19, docs/architecture/sanitize.md):
    /// the same request and the same options and rules as `sanitize_copy` for one document.
    #[serde(rename_all = "camelCase")]
    Sanitize { options: SanitizeOptions },
    /// A copy with page marks (page numbers, Bates numbers, headers and footers) (B3-16, B3-19,
    /// docs/architecture/page-marks.md): the same request and the same rules as `page_marks_copy`
    /// for one document; Bates numbers continue across files (ADR 0024).
    #[serde(rename_all = "camelCase")]
    PageMarks { marks: Box<PageMarks> },
    /// A copy with invisible OCR text layers written on scanned pages (B4-08, B8-03, Issue #833,
    /// ADR 0024, ADR 0028): the same OCR requests and `SearchableCopy` as one document, using
    /// `language` (or the configured/automatic language when `None`).
    #[serde(rename_all = "camelCase")]
    SearchableCopy { language: Option<String> },
}

/// Arguments of `run_batch` (B3-04): what to do, never to which files or where; the main process
/// asks the user in the system's dialogs. Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BatchArgs {
    /// Stops the batch with `cancel`, before its next file.
    pub request: RequestId,
    pub operation: BatchOperation,
}

/// The first and last Bates numbers of a copy in a batch, formatted as they appear on the pages (ADR 0024).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BatesRange {
    pub first: String,
    pub last: String,
}

/// How one file of a batch went (B3-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BatchOutcome {
    /// Its copy is the file `output`, by name, in the folder the user chose; `bates` is its number
    /// range when Bates numbers were drawn, else `None` (ADR 0024).
    #[serde(rename_all = "camelCase")]
    Done {
        output: String,
        bates: Option<BatesRange>,
    },
    /// No copy was made, because of `error`; nothing was left behind.
    #[serde(rename_all = "camelCase")]
    Failed { error: ErrorCode },
    /// The batch was stopped before this file.
    Skipped,
}

/// Progress of `run_batch` on its channel (B3-04).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BatchEvent {
    /// The files, by name, in the order they are done.
    Started { files: Vec<String> },
    /// File `index` of them is done, one way or another.
    File { index: u32, outcome: BatchOutcome },
}

/// What `run_batch` did (B3-04): how many copies were made, how many files failed, and how many
/// were not done because the batch was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct BatchReport {
    pub done: u32,
    pub failed: u32,
    pub skipped: u32,
}

/// Arguments of `unlock_pages_source` (B2-06): the password of the encrypted file the user just
/// chose to take pages from. Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnlockSourceArgs {
    pub doc: DocumentId,
    pub password: Password,
}

/// A file the user chose to take pages from (B2-06), as the main process keeps it for an open
/// document: a clean copy of it, named by `source` in `Edit::InsertPages`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct SourceId(pub u32);

/// One source PDF held in the dedicated merge worker during a multi-file merge (B5-03, ADR 0032).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct MergeSourceId(pub u32);

/// One prepared source PDF in the multi-file merge list (B5-03, ADR 0032): no paths, only
/// display name, page count, outline stats, and warning flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MergeSourceItem {
    pub id: MergeSourceId,
    /// File name for display only (never a path).
    pub display_name: String,
    /// Default bookmark title (file stem, cleaned).
    pub default_title: String,
    pub pages: u32,
    pub outline_items: u32,
    pub outline_max_depth: u16,
    pub outline_truncated: bool,
    pub encrypted: bool,
    pub signed: bool,
    pub sensitive: bool,
    pub has_layers: bool,
    /// True when the file is currently open in a tab with unsaved changes.
    pub has_unsaved_changes: bool,
}

/// A file that could not be added to the multi-file merge list (B5-03, ADR 0032).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MergeSkippedSource {
    /// File name for display only (never a path).
    pub display_name: String,
    pub code: ErrorCode,
}

/// An encrypted source waiting for its password before being added to the merge list (B5-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MergePasswordPrompt {
    /// File name for display only (never a path).
    pub display_name: String,
    /// True when the previous password attempt was wrong.
    pub wrong_password: bool,
}

/// Outcome of adding files or unlocking a pending encrypted source for merge (B5-03, ADR 0032).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MergeAddOutcome {
    pub added: Vec<MergeSourceItem>,
    pub skipped: Vec<MergeSkippedSource>,
    pub needs_password: Option<MergePasswordPrompt>,
}

/// Arguments of `unlock_merge_source` (B5-03, ADR 0032): `None` skips the pending encrypted file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeUnlockArgs {
    pub password: Option<Password>,
}

/// Arguments of `remove_merge_source` (B5-03, ADR 0032).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeRemoveArgs {
    pub source: MergeSourceId,
}

/// One source in the order chosen for merging, with its bookmark title (B5-03, ADR 0032).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeSourceOrder {
    pub source: MergeSourceId,
    pub title: String,
}

/// Arguments of `run_merge_pdfs` (B5-03, ADR 0032).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeRunArgs {
    pub sources: Vec<MergeSourceOrder>,
    pub include_source_bookmark: bool,
    pub mark_sensitive: bool,
}

/// Progress updates sent on the `run_merge_pdfs` channel (B5-03, ADR 0032).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MergeProgressEvent {
    Appending { current: u32, total: u32 },
    Writing,
}

/// Outcome of `run_merge_pdfs` when the merged file was written (B5-03, ADR 0032).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MergeResult {
    pub pages: u32,
    /// True when the user asked to mark the merged file as sensitive, but reading the new file
    /// back did not find the expected identifier: the file was NOT added to `sensitive.json`.
    pub sensitive_mark_failed: bool,
}

/// What `pick_pages_source` tells of the file the user chose (B2-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PagesSource {
    pub source: SourceId,
    /// How many pages it has: all of them are inserted.
    pub pages: u32,
    /// Whether the source file defines any layers (`/OCProperties /OCGs`) (#703).
    pub has_layers: bool,
}

/// Arguments of `undo_edit` (B2-05). A document opened with a password is opened again to undo
/// an edit, so its password is asked for again and sent here (#94); it is not kept. Any other
/// field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UndoArgs {
    pub doc: DocumentId,
    pub password: Option<Password>,
}

/// A recently opened file as the frontend sees it (#73): no path, only the file name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RecentFile {
    pub id: RecentId,
    /// File name for display only (no directory components).
    pub display_name: String,
}

/// Which colours the app uses (B2-12): the system's light or dark mode, or always one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

/// Which language the app's interface uses (ADR 0029, #683): the system's language, or a chosen one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub enum LanguagePreference {
    #[default]
    #[serde(rename = "system")]
    #[ts(rename = "system")]
    System,
    #[serde(rename = "zh-TW")]
    #[ts(rename = "zh-TW")]
    ZhTw,
    #[serde(rename = "en")]
    #[ts(rename = "en")]
    En,
}

fn default_speech_rate() -> f64 {
    1.0
}

/// The user's settings (B2-12), kept by the main process in the app's local data folder. The
/// frontend reads them and sends the whole set back; any other field is rejected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub theme: ThemePreference,
    /// Added with the English interface (ADR 0029, #683): which language the interface uses.
    #[serde(default)]
    pub language: LanguagePreference,
    /// Whether files that open go on the recent files list (#73).
    pub record_recent_files: bool,
    /// Whether the text of scanned pages is recognised by itself when a document opens (B2-10,
    /// ADR 0015); if not, only when the user asks for it.
    pub ocr_auto: bool,
    /// The language scanned pages are recognised in: the code of an installed one, or none to
    /// let the app choose by the language of its interface.
    pub ocr_language: Option<String>,
    /// Whether the text of the files that open is kept, encrypted, in a text index on this
    /// computer, to find which document has some words (B3-21, ADR 0026). Off unless the user
    /// turns it on; only while the recent files list is kept too.
    pub text_index: bool,
    /// Preferred installed offline voice id for read aloud (B6-14, #599); `None` uses Windows'
    /// default voice. If a saved id is no longer installed, the UI falls back to the default.
    #[serde(default)]
    pub speech_voice_id: Option<String>,
    /// Preferred speaking rate for read aloud (B6-14, #599): `0.5`–`6.0`, default `1.0`.
    #[serde(default = "default_speech_rate")]
    pub speech_rate: f64,
    /// Optional display name written into `/T` of newly created annotations and replies
    /// (B5-08, ADR 0035). Empty string means no author is written.
    #[serde(default)]
    pub author_name: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            language: LanguagePreference::System,
            record_recent_files: true,
            ocr_auto: true,
            ocr_language: None,
            text_index: false,
            speech_voice_id: None,
            speech_rate: default_speech_rate(),
            author_name: String::new(),
        }
    }
}

/// An offline speech voice installed on Windows (B6-14, #599).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SpeechVoice {
    /// Opaque identifier from Windows (`VoiceInformation.Id`), validated against the installed
    /// list before use and never treated as a file path or registry location.
    pub id: String,
    pub name: String,
    pub language: String,
    pub is_default: bool,
}

/// Arguments of `speak_text` (B6-14, #599): plain text synthesized with an installed offline
/// Windows voice. Any other field is rejected. `Debug` omits `text` so logs never record document
/// content.
#[derive(Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpeakArgs {
    /// Plain text to read aloud (never SSML). At most `LIMITS.maxSpeechTextBytes` UTF-8 bytes.
    pub text: String,
    /// Opaque voice id from `get_speech_voices`, or `None` for the system default voice.
    pub voice_id: Option<String>,
    /// Speaking rate (`LIMITS.minSpeechRate`..=`LIMITS.maxSpeechRate`, `1.0` = normal).
    pub rate: f64,
}

impl std::fmt::Debug for SpeakArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeakArgs")
            .field("text_bytes", &self.text.len())
            .field("voice_id", &self.voice_id)
            .field("rate", &self.rate)
            .finish()
    }
}

/// Events sent on the channel of `speak_text` (B6-14, #599).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SpeechEvent {
    /// Word boundary reached during playback. Offsets are in UTF-16 code units of the input text.
    #[serde(rename_all = "camelCase")]
    Word { utf16_start: u32, utf16_len: u32 },
    /// Playback of the utterance finished normally.
    Finished,
    /// Playback failed; carries only an error code, never spoken text.
    #[serde(rename_all = "camelCase")]
    Error { code: ErrorCode },
}

/// A language that scanned pages can be recognised in (B2-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OcrLanguage {
    /// What its data file is called, without `.traineddata`: `eng`, `chi_tra`...
    pub code: String,
    /// It came with the app; the others were imported by the user and can be removed.
    pub bundled: bool,
    /// How big its data is, in bytes.
    pub bytes: u64,
}

/// The languages installed for recognising text (B2-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OcrLanguages {
    /// Those that came with the app first, then the imported ones; each in order of its code.
    pub languages: Vec<OcrLanguage>,
    /// The language `Settings::ocr_language: None` stands for. None when none is installed.
    pub automatic: Option<String>,
}

/// Why importing a language was refused (B2-10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum LanguageRefusal {
    /// The file could not be read.
    Unreadable,
    /// It is larger than `LIMITS.maxLanguageDataBytes`.
    TooLarge,
    /// It is not the language data of Tesseract's LSTM engine.
    NotLanguageData,
    /// It carries Tesseract settings the app does not accept.
    UnsupportedSetting,
    /// Its name is not a code the app can use: a letter, then letters, digits, `_` or `-`.
    BadName,
    /// A language that came with the app has that code.
    NameTaken,
    /// `LIMITS.maxImportedLanguages` languages are imported already.
    TooMany,
}

/// What `import_ocr_language` came to (B2-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LanguageImport {
    /// The language is installed; these are all there are now.
    Imported {
        languages: OcrLanguages,
    },
    /// The user closed the dialog.
    Cancelled,
    Refused {
        reason: LanguageRefusal,
    },
}

/// How recognising the text of a document's scanned pages is going (B2-10, ADR 0015).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum OcrRun {
    /// Not started: the document opened while recognising is left to the user, or it is not
    /// this document's turn yet.
    Idle,
    Running,
    /// Every page was looked at and every scanned page read.
    Done,
    /// The user stopped it.
    Stopped,
    /// No language is installed that the settings name or the app can choose.
    NoLanguage,
    /// The engine could not go on (its language data was refused, or its worker was lost).
    Failed,
}

/// The state of recognising a tab's scanned pages: pages are looked at one after another, the
/// scanned ones are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OcrProgress {
    /// The document the numbers are about: the tab's current one.
    pub doc: DocumentId,
    pub run: OcrRun,
    /// How many pages the document has.
    pub pages: u32,
    /// Pages looked at so far, to tell whether they are scans.
    pub checked: u32,
    /// Scanned pages found among them.
    pub scans: u32,
    /// Scanned pages whose text was recognised.
    pub recognised: u32,
    /// Scanned pages that could not be read, or took too long.
    pub failed: u32,
}

/// `start_ocr` and `stop_ocr` (B2-10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OcrArgs {
    pub doc: DocumentId,
}

/// `set_ocr_focus` (B2-10): the page the user is looking at, which is recognised first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OcrFocusArgs {
    pub doc: DocumentId,
    pub page_index: u32,
}

/// `remove_ocr_language` (B2-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoveLanguageArgs {
    pub code: String,
}

/// What an export writes (B2-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExportFormat {
    /// The pages' text, one UTF-8 `.txt` file.
    Text,
    /// One PNG file per page at `dpi` dots per inch: 72, 150 or 300.
    Png { dpi: u32 },
    /// One JPEG file per page at `dpi` dots per inch, as for PNG (#111).
    Jpg { dpi: u32 },
    /// One PDF file of the pages (in the order they have in the document): a document of their
    /// own (B2-06).
    Pdf,
    /// PDF files of `count` pages each (the last one of what is left), one after the other in a
    /// folder: the pages split into pieces (B2-06).
    PdfEvery { count: u32 },
    /// One Word document (`.docx`) of the pages (B3-02, ADR 0041, #877): their text, with the
    /// font, size, weight, slant and colour of each run, and their pictures. When `keep_layout`
    /// is true, the worker reconstructs editable Word paragraphs (alignment, indents, spacing,
    /// horizontal rules) and bordered or borderless tables on a best-effort basis, falling back
    /// to plain paragraphs when uncertain or over limits; when false, only plain paragraphs and
    /// inline pictures are written in MuPDF's reading order.
    #[serde(rename_all = "camelCase")]
    Docx { keep_layout: bool },
    /// One Markdown file (`.md`) of the pages (ADR 0040, #855): headings, paragraphs and bulleted
    /// lists in the order MuPDF reads them; every character of the document is escaped, so it
    /// reads as text only. With `recognise`, the scans among the pages that have not been
    /// recognised yet are recognised first (OCR, ADR 0015), whatever the OCR setting says, and
    /// their text is written; without it, a scan is a line saying no text was recognised in it.
    Markdown { recognise: bool },
}

/// Arguments of `export_pages` (B2-04): what to export, never where; the main process asks the
/// user. Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportArgs {
    /// Stops the export with `cancel`.
    pub request: RequestId,
    pub doc: DocumentId,
    /// Zero-based, in the order they are exported; at most `MAX_EXPORT_PAGES`, no repeats.
    pub pages: Vec<u32>,
    pub format: ExportFormat,
}

/// What `export_pages` did, once its files are written (B2-04); `null` instead when the user
/// closed the system's dialog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExportDone {
    /// Pages of a Markdown export that are scans in which no text was recognised (ADR 0040,
    /// #855): the file has a line saying so for each. Always 0 for the other formats.
    pub scans_not_recognised: u32,
}

/// Progress of `export_pages` on its channel (B2-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExportEvent {
    #[serde(rename_all = "camelCase")]
    Progress { pages_done: u32, total: u32 },
}

/// The two endpoints of a line or arrow annotation in page space (B4-05).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LineEnds {
    pub from: Point,
    pub to: Point,
}

/// A callout leader line attached to a text box (`FreeText` with `/IT /FreeTextCallout`, B7-10):
/// 2 points (`[tip, anchor]`) or 3 points (`[tip, knee, anchor]`) in page space, with an optional
/// open arrowhead (`/LE /OpenArrow` vs `/LE /None`) at `points[0]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalloutLine {
    /// 2 points (`[tip, anchor]`) or 3 points (`[tip, knee, anchor]`) in page space.
    pub points: Vec<Point>,
    /// Whether an open arrowhead (`/LE /OpenArrow`) is drawn at `points[0]`.
    pub arrow: bool,
}

/// A geometric shape annotation on a page (B4-05, B7-10): rectangle, ellipse, line/arrow,
/// polygon, or polyline.
///
/// Serialized with a `kind` tag in JSON (for the frontend), but externally tagged in binary
/// formats: postcard, used between the main process and the worker, cannot decode internally
/// tagged enums. See [`shape_serde`].
#[derive(Debug, Clone, PartialEq, TS)]
#[ts(tag = "kind", rename_all = "camelCase")]
pub enum Shape {
    /// A rectangle (`Square` annotation) bounded by `rect` in page space.
    Rectangle { rect: Rect, cloudy: bool },
    /// An ellipse / circle (`Circle` annotation) bounded by `rect` in page space.
    Ellipse { rect: Rect },
    /// A straight line or arrow (`Line` annotation) from `from` to `to` in page space.
    Line { from: Point, to: Point, arrow: bool },
    /// A closed polygon (`Polygon` annotation) with `vertices` in page space (B7-10).
    Polygon { vertices: Vec<Point>, cloudy: bool },
    /// An open polyline (`PolyLine` annotation) with `vertices` in page space (B7-10).
    PolyLine { vertices: Vec<Point> },
}

mod shape_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{Point, Rect, Shape};

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase")]
    enum Tagged {
        Rectangle {
            rect: Rect,
            #[serde(default)]
            cloudy: bool,
        },
        Ellipse {
            rect: Rect,
        },
        Line {
            from: Point,
            to: Point,
            arrow: bool,
        },
        Polygon {
            vertices: Vec<Point>,
            #[serde(default)]
            cloudy: bool,
        },
        PolyLine {
            vertices: Vec<Point>,
        },
    }

    #[derive(Serialize, Deserialize)]
    enum Compact {
        Rectangle { rect: Rect, cloudy: bool },
        Ellipse { rect: Rect },
        Line { from: Point, to: Point, arrow: bool },
        Polygon { vertices: Vec<Point>, cloudy: bool },
        PolyLine { vertices: Vec<Point> },
    }

    macro_rules! convert {
        ($from:ident => $to:ident) => {
            impl From<$from> for $to {
                fn from(shape: $from) -> Self {
                    match shape {
                        $from::Rectangle { rect, cloudy } => $to::Rectangle { rect, cloudy },
                        $from::Ellipse { rect } => $to::Ellipse { rect },
                        $from::Line { from, to, arrow } => $to::Line { from, to, arrow },
                        $from::Polygon { vertices, cloudy } => $to::Polygon { vertices, cloudy },
                        $from::PolyLine { vertices } => $to::PolyLine { vertices },
                    }
                }
            }
        };
    }
    convert!(Shape => Tagged);
    convert!(Shape => Compact);
    convert!(Tagged => Shape);
    convert!(Compact => Shape);

    impl Serialize for Shape {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                Tagged::from(self.clone()).serialize(serializer)
            } else {
                Compact::from(self.clone()).serialize(serializer)
            }
        }
    }

    impl<'de> Deserialize<'de> for Shape {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                Tagged::deserialize(deserializer).map(Into::into)
            } else {
                Compact::deserialize(deserializer).map(Into::into)
            }
        }
    }
}

/// A change to an open document (ADR 0013), applied in its worker. Pages are 0-based and are
/// those of the document as it is before the edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Edit {
    /// Turns `pages` (no repeats) clockwise by `by`, on top of their current rotation.
    RotatePages { pages: Vec<u32>, by: Rotation },
    /// Removes `pages` (no repeats); at least one page must remain (B2-05).
    DeletePages { pages: Vec<u32> },
    /// Moves `pages` (no repeats) to just before page `before` (the page count: to the end),
    /// together and in their current order; the other pages keep theirs (B2-05).
    MovePages { pages: Vec<u32>, before: u32 },
    /// Inserts a blank page at index `at` (the page count: after the last page), upright and the
    /// size page `like` is shown at (B2-05).
    InsertBlankPage { at: u32, like: u32 },
    /// Puts all the pages of the file `source` (what `pick_pages_source` made of the file the user
    /// chose) into the document from index `at` on, in their order (B2-06). Only what is on the
    /// pages comes along (docs/architecture/merge.md).
    InsertPages { at: u32, source: SourceId },
    /// Marks text with a text markup in `color`: a `Highlight`, `Underline`, `StrikeOut`, or
    /// `Squiggly` annotation on each page of `marks`, over its quads (B2-07, B4-04). One edit
    /// however many pages the text spans, so that one undo takes it all back.
    #[serde(rename_all = "camelCase")]
    AddHighlight {
        #[serde(default)]
        mark_kind: TextMarkKind,
        marks: Vec<HighlightMark>,
        color: HighlightColor,
        /// Optional author display name filled by the main process from settings (B5-08, ADR 0035).
        /// Never sent by the frontend (`apply_edit` refuses it if present).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Puts a note (a `Text` annotation) saying `text` at `at` on page `page` (B2-07).
    AddNote {
        page: u32,
        at: Point,
        text: String,
        /// Optional author display name filled by the main process from settings (B5-08, ADR 0035).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Adds a reply (`Text` annotation with `/IRT` pointing to `in_reply_to`, without `/Popup`)
    /// on page `page` (B5-08, ADR 0035).
    #[serde(rename_all = "camelCase")]
    AddReply {
        page: u32,
        in_reply_to: AnnotationId,
        text: String,
        /// Optional author display name filled by the main process from settings (B5-08, ADR 0035).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Removes annotation `annotation` of page `page`: one the app added, or one the document
    /// had (B2-07).
    DeleteAnnotation { page: u32, annotation: AnnotationId },
    /// Gives the highlighter annotation `annotation` of page `page` another color (B2-07).
    SetHighlightColor {
        page: u32,
        annotation: AnnotationId,
        color: HighlightColor,
    },
    /// Replaces what the note `annotation` of page `page` says (B2-07).
    SetNoteText {
        page: u32,
        annotation: AnnotationId,
        text: String,
    },
    /// Draws with the pen on page `page` (B2-08): an `Ink` annotation of `strokes` (each a
    /// line through its points, in page space), in `color` and `width`. One edit however many
    /// strokes, so that one undo takes the whole drawing back.
    AddInk {
        page: u32,
        strokes: Vec<Vec<Point>>,
        color: InkColor,
        width: InkWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Puts a standard stamp (a `Stamp` annotation) over `rect` on page `page` (B2-08).
    AddStamp {
        page: u32,
        rect: Rect,
        stamp: StampName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Puts a fill-and-sign symbol (`Check`, `Cross`, or `Dot`) as a `Stamp` annotation over
    /// `rect` on page `page` (B9-01, #901).
    #[serde(rename_all = "camelCase")]
    AddSymbol {
        page: u32,
        rect: Rect,
        symbol: SymbolKind,
        color: InkColor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Puts a picture of the user's own over `rect` on page `page` as a stamp (B2-08). `image` is
    /// what `pick_stamp_image` made of the picture's file: only its pixels, kept by the main
    /// process for the document as long as an edit uses them.
    AddImageStamp {
        page: u32,
        rect: Rect,
        image: StampImageId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Puts a text box over `rect` on page `page` (B2-28, ADR 0018): a `FreeText` annotation
    /// saying the words of `model` (what `prepare_text_box` made of them and their font), set in
    /// the size, colour and alignment of `style`. Lines are broken at `\n` and where the box is
    /// not wide enough. The words and the font are checked when they are prepared (see the
    /// `font…` and `textNotSupported` error codes), so this edit does not need the font again.
    /// When `callout` is given (B7-10), attaches a callout leader line (`/IT /FreeTextCallout`).
    AddTextBox {
        page: u32,
        rect: Rect,
        model: TextBoxModelId,
        style: TextBoxStyle,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        callout: Option<CalloutLine>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Gives the text box `annotation` of page `page` another `style`, and other words if `model`
    /// is given (what `prepare_text_box` made of them and their font); without it, the words and
    /// the font it has stay, and the font is not needed (B2-29). When `rect` is given (B7-08), the
    /// box is also moved/resized to `rect` in the same edit; without it, the box stays where it is.
    SetTextBox {
        page: u32,
        annotation: AnnotationId,
        model: Option<TextBoxModelId>,
        style: TextBoxStyle,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        rect: Option<Rect>,
    },
    /// Adds, updates, or removes the callout leader line of text box `annotation` on page `page`
    /// (`Some` attaches `/IT /FreeTextCallout` with `/CL`, `/LE`, `/RD`; `None` reverts to a plain
    /// `/IT /FreeTextTypeWriter` text box) (B7-10).
    #[serde(rename_all = "camelCase")]
    SetTextBoxCallout {
        page: u32,
        annotation: AnnotationId,
        callout: Option<CalloutLine>,
    },
    /// Moves and resizes the drawing or stamp `annotation` of page `page` to `rect`, which is a
    /// rectangle as `PageAnnotation::rect` lists it (B2-08). A drawing keeps the thickness of
    /// its line: its points are placed in the new rectangle.
    SetAnnotationRect {
        page: u32,
        annotation: AnnotationId,
        rect: Rect,
    },
    /// Turns the picture stamp `annotation` of page `page` to `degrees` clockwise from upright
    /// (B3-01), about its centre; its size does not change, and `PageAnnotation::rect` becomes
    /// the box that holds the turned picture. Only a picture of the user's own can be turned
    /// (`PageAnnotation::picture` says which).
    SetPictureAngle {
        page: u32,
        annotation: AnnotationId,
        degrees: f32,
    },
    /// Draws a geometric shape (rectangle, ellipse, line, arrow, polygon, or polyline) on page
    /// `page` (B4-05, B7-10).
    #[serde(rename_all = "camelCase")]
    AddShape {
        page: u32,
        shape: Shape,
        color: InkColor,
        width: InkWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        author: Option<String>,
    },
    /// Moves and resizes the line or arrow `annotation` of page `page` to connect `from` and `to` (B4-05).
    #[serde(rename_all = "camelCase")]
    SetLineEnds {
        page: u32,
        annotation: AnnotationId,
        from: Point,
        to: Point,
    },
    /// Gives the shape `annotation` of page `page` another color and border width (B4-05).
    #[serde(rename_all = "camelCase")]
    SetShapeStyle {
        page: u32,
        annotation: AnnotationId,
        color: InkColor,
        width: InkWidth,
    },
    /// Updates the vertices of polygon or polyline `annotation` of page `page` (B7-10).
    #[serde(rename_all = "camelCase")]
    SetShapeVertices {
        page: u32,
        annotation: AnnotationId,
        vertices: Vec<Point>,
    },
    /// Enables or disables the cloudy border effect (`/BE << /S /C /I 1 >>`) on rectangle or
    /// polygon `annotation` of page `page` (B7-10).
    #[serde(rename_all = "camelCase")]
    SetShapeCloudy {
        page: u32,
        annotation: AnnotationId,
        cloudy: bool,
    },
    /// Sets the value of form field `field` of page `page` (B2-09): the text of a text field, the
    /// chosen option of a combo box or list box, or `on_value` or `"Off"` for a check box (a
    /// radio button only takes its `on_value`, which clears the others of its group).
    SetFieldValue {
        page: u32,
        field: FieldId,
        value: String,
    },
    /// Turns the form into the page content it draws: no field can be filled in afterwards
    /// (B2-09).
    FlattenForm,
    /// Resets every fillable form field in the document back to its default value (`/DV`), or
    /// clears it when there is no valid default (B8-02, Issue #832).
    ResetForm,
    /// Marks `rect` (page space) of page `page` to be redacted (B2-19, ADR 0016): a `Redact`
    /// annotation, which shows the area and can be moved, resized and removed like the other
    /// annotations. Nothing is removed until `ApplyRedactions`.
    AddRedaction { page: u32, rect: Rect },
    /// Marks `rects` (page space) of page `page` as a single redaction item, such as a number
    /// that wraps across lines (B2-19, Issue #330). Each rectangle becomes a `Redact` annotation;
    /// after saving, the removed text of all rectangles in the group is checked as one combined
    /// string. Nothing is removed until `ApplyRedactions`.
    AddRedactionGroup { page: u32, rects: Vec<Rect> },
    /// Applies every redaction mark of the document (B2-19, ADR 0016): what each area reaches is
    /// removed from its page (text, seen or not and in form objects too; the pixels of pictures;
    /// the vector graphics it touches) and a black box drawn there; the other annotations and
    /// form fields that reach into an area are deleted; the marks go. Refused for a signed
    /// document. It can be undone until the document is saved (ADR 0013).
    ApplyRedactions,
    /// Adds a new bookmark pointing to page `page` (0-based) (B3-17). If `parent` is `None`,
    /// added to the top-level outline; `index` is the 0-based insertion position among siblings.
    AddBookmark {
        parent: Option<BookmarkId>,
        index: u32,
        title: String,
        page: u32,
    },
    /// Renames the bookmark `id` to `title` (B3-17).
    RenameBookmark { id: BookmarkId, title: String },
    /// Removes the bookmark `id` and all of its descendants (B3-17).
    DeleteBookmark { id: BookmarkId },
    /// Moves the bookmark `id` (and its descendants) to be the `index`-th child of `parent`
    /// (`None` for top-level) (B3-17). Moving up/down within the same parent and promoting/demoting
    /// between levels are all expressed through this.
    MoveBookmark {
        id: BookmarkId,
        parent: Option<BookmarkId>,
        index: u32,
    },
    /// Crops `pages` (no repeats) by `margins`, measured in from the edges of each page as it is shown,
    /// by setting its `/CropBox` (B6-04); what is outside stays in the file.
    CropPages {
        pages: Vec<u32>,
        margins: CropMargins,
    },
    /// Draws `watermark` on `pages` (no repeats) as page content, as a batch draws it on a copy
    /// (B6-06); `image` is the picture of a picture watermark (what `pick_stamp_image` made of it),
    /// none for words; `watermark.pages` must be `All`, as the edit lists its own pages.
    AddWatermark {
        pages: Vec<u32>,
        watermark: Watermark,
        image: Option<StampImageId>,
    },
    /// Replaces the `count` pages from index `first` on with pages `from` to `to` (0-based, both
    /// included) of the file `source` (what `pick_pages_source` made of the file the user
    /// chose), in their order (B6-05); the pages that go are removed as `DeletePages` removes
    /// them, and the pages that come in bring what `InsertPages` brings.
    ReplacePages {
        first: u32,
        count: u32,
        source: SourceId,
        from: u32,
        to: u32,
    },
    /// Adds a new link over `rect` on page `page` (B6-03, Issue #588).
    #[serde(rename_all = "camelCase")]
    AddLink {
        page: u32,
        rect: Rect,
        target: NewLinkTarget,
    },
    /// Changes where link `link` points to (B6-03, Issue #588).
    #[serde(rename_all = "camelCase")]
    SetLinkTarget { link: LinkId, target: NewLinkTarget },
    /// Removes link `link` (B6-03, Issue #588).
    DeleteLink { link: LinkId },
    /// Replaces one invisible `3 Tr` OCR word `word` on `page` (0-based) with `text` after
    /// verifying its current text equals `expected` (B7-12, #749, ADR 0036).
    #[serde(rename_all = "camelCase")]
    CorrectRecognisedText {
        page: u32,
        word: u32,
        expected: String,
        text: String,
    },
    /// Replaces the line of page text `line` of `page` (0-based), as `get_text_lines` listed it,
    /// with `text`, after checking that the line still says `expected` (B7-13, #750, ADR 0036).
    /// The line's glyphs are taken out of the page's content and `text` is written in their
    /// place: from where the line starts, in its direction, size and colour. It is set in the
    /// line's own font when `model` is `None`, else in the font of `model`, what
    /// `prepare_text_line` prepared (a subset of an installed font, as for a text box).
    #[serde(rename_all = "camelCase")]
    EditTextLine {
        page: u32,
        line: u32,
        expected: String,
        text: String,
        model: Option<TextBoxModelId>,
        /// In-memory OCR lines of a scanned page without a text layer (ADR 0037, #751).
        /// Filled in by the main process from `GetOcrPageText` and persisted in undo history and
        /// the crash recovery journal so replay is deterministic without memory OCR. Never sent
        /// by the frontend (`apply_edit` refuses it if present).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(skip)]
        ocr_lines: Option<Vec<TextLine>>,
    },
    /// Imports a prepared batch of annotations from an XFDF file (B5-10, #447, ADR 0033).
    /// `import` names the prepared payload kept by the main process for this document;
    /// applying it is one undoable edit persisted in the crash recovery journal.
    #[serde(rename_all = "camelCase")]
    ImportAnnotations { import: AnnotationImportId },
    /// Fills in the form fields of a prepared form data import (B9-05, #905, ADR 0042). `import`
    /// names the checked values kept by the main process for this document; applying it is one
    /// undoable edit persisted in the crash recovery journal.
    #[serde(rename_all = "camelCase")]
    ImportFormData { import: FormDataImportId },
    /// Creates a new form field widget on `page` over `rect` with `properties` (B7-05, #687,
    /// ADR 0030). For `NewFieldKind::Radio`, `properties.radio_group` may name an existing radio
    /// group to add a button to.
    #[serde(rename_all = "camelCase")]
    AddField {
        page: u32,
        field_kind: NewFieldKind,
        rect: Rect,
        properties: NewFieldProperties,
    },
    /// Updates selected properties of form field widget `field` (B7-05, #687, ADR 0030).
    /// Field-level properties update the field and all its widgets; widget-level properties
    /// update only `field`. Unspecified properties are left untouched.
    #[serde(rename_all = "camelCase")]
    UpdateField {
        field: FieldId,
        properties: FieldPropertiesPatch,
    },
    /// Moves or resizes form field widget `field` to `rect` on its page (B7-05, #687, ADR 0030).
    #[serde(rename_all = "camelCase")]
    MoveField { field: FieldId, rect: Rect },
    /// Deletes form field widget `field`; deletes the underlying field and removes it from
    /// `/AcroForm /Fields` and `/CO` only when the last widget is removed (B7-05, #687, ADR 0030).
    #[serde(rename_all = "camelCase")]
    DeleteField { field: FieldId },
    /// Sets the Tab order of form field widgets on `page` by reordering them within `/Annots`
    /// while leaving non-widget annotations in place (B7-05, #687, ADR 0030).
    #[serde(rename_all = "camelCase")]
    SetTabOrder { page: u32, fields: Vec<FieldId> },
    /// Creates the form fields accepted from `detect_form_fields` on `page` (B9-09, #929), each as
    /// `AddField` creates one. One edit however many fields, so that one undo takes them all back;
    /// all of them are made or none.
    AddFields {
        page: u32,
        fields: Vec<crate::form_detection::NewField>,
    },
}

impl Edit {
    /// Whether this edit carries a main-process-filled `author` display name (B5-08, ADR 0035).
    /// `apply_edit` refuses edits where the caller supplied one.
    pub fn has_author(&self) -> bool {
        matches!(
            self,
            Self::AddHighlight {
                author: Some(_),
                ..
            } | Self::AddNote {
                author: Some(_),
                ..
            } | Self::AddReply {
                author: Some(_),
                ..
            } | Self::AddInk {
                author: Some(_),
                ..
            } | Self::AddStamp {
                author: Some(_),
                ..
            } | Self::AddSymbol {
                author: Some(_),
                ..
            } | Self::AddImageStamp {
                author: Some(_),
                ..
            } | Self::AddTextBox {
                author: Some(_),
                ..
            } | Self::AddShape {
                author: Some(_),
                ..
            }
        )
    }

    /// Sets the main-process-filled `author` display name on annotation-creating edits (B5-08,
    /// ADR 0035). No-op for edits that do not create annotations.
    pub fn set_author(&mut self, value: Option<String>) {
        match self {
            Self::AddHighlight { author, .. }
            | Self::AddNote { author, .. }
            | Self::AddReply { author, .. }
            | Self::AddInk { author, .. }
            | Self::AddStamp { author, .. }
            | Self::AddSymbol { author, .. }
            | Self::AddImageStamp { author, .. }
            | Self::AddTextBox { author, .. }
            | Self::AddShape { author, .. } => *author = value,
            _ => {}
        }
    }
}

/// The font of a line of page text, as far as the page tells (B7-13, #750, ADR 0036): what the
/// main process looks for among the installed fonts when the line's own font cannot set the new
/// words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EditableLineFont {
    /// The font's name in the file without a subset's `ABCDEF+` tag (display text; may be empty).
    pub name: String,
    pub bold: bool,
    pub italic: bool,
    pub serif: bool,
    pub monospaced: bool,
}

/// Why a line of page text cannot be edited (B7-13, #750; B7-14, #751; ADR 0036). The page is not changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum EditableLineRefusal {
    /// Set in a Type 3 font, whose glyphs are drawn by the file's own content.
    Type3Font,
    /// The font does not say which characters some of its glyphs are (a custom encoding without
    /// a `ToUnicode` map).
    UnknownCharacters,
    /// Written vertically.
    Vertical,
    /// Not simply filled: invisible (`3 Tr`), outlined (`1`, `2 Tr`) or clipping (`4`–`7 Tr`).
    RenderMode,
    /// Its glyphs cannot be placed again: their matrix is degenerate, or they could not be told
    /// apart in the page's content.
    Unplaceable,
    /// Scanned page whose image format is not supported (only 8-bit Gray/RGB JPEG or Flate and
    /// 1-bit Gray raw or Flate without masks or non-default `/Decode`, B7-14, #751).
    ScanImageFormat,
    /// Scanned page whose image placement is not supported (must have one image XObject drawn once,
    /// no Form XObjects, and only multiples of 90° rotation without shear, B7-14, #751).
    ScanImageLayout,
    /// Line on a scanned page is tilted or sheared rather than axis-aligned (B7-14, #751).
    ScanLineSkewed,
    /// Scanned page image exceeds the worker's pixel or side-length limits (B7-14, #751).
    ScanImageTooLarge,
}

/// One line of the text on a page, as "edit text" can change it (B7-13, #750; B7-14, #751; ADR 0036):
/// a run of glyphs on one baseline in one font, size and colour, or an invisible `3 Tr` line on a
/// scanned page image. Positions are in page space (points from the top left of the page as shown).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EditableLine {
    /// Numbers the lines of the page as it is now, in reading order.
    pub id: u32,
    /// What the line says (cleaned display text).
    pub text: String,
    pub rect: Rect,
    /// Upper corners on the ascender side, `ul` where the line starts.
    pub quad: Quad,
    /// The size of the text, in points.
    pub size: f32,
    pub color: Rgb,
    pub font: EditableLineFont,
    /// How far from where the line starts, in points along it, there is room before other text or
    /// the edge of the page: a longer line may cover what lies beyond.
    pub room: f32,
    /// Whether this line comes from an invisible `3 Tr` text layer on a scanned page image
    /// (B7-14, #751): editing fills the image behind it with paper colour and draws visible text
    /// in an installed font.
    pub scanned: bool,
    /// Why the line cannot be changed; `None` when it can.
    pub refusal: Option<EditableLineRefusal>,
}

/// Why no line of a page can be edited (B7-13, #750; B7-14, #751; ADR 0036; ADR 0037).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum EditableLinesUnusable {
    /// The document is signed.
    Signed,
    /// The author's permissions (`/P`) forbid changing it.
    NotAllowed,
    /// The scanned page is still queued or being recognised by OCR (ADR 0037, #751).
    OcrWaiting,
    /// OCR failed on this scanned page (ADR 0037, #751).
    OcrFailed,
    /// OCR timed out on this scanned page (ADR 0037, #751).
    OcrTimedOut,
}

/// The lines of text of one page that "edit text" lists, or why none can be edited (B7-13,
/// #750, ADR 0036; ADR 0037).
#[derive(Debug, Clone, PartialEq, TS)]
#[ts(tag = "status", rename_all = "camelCase")]
pub enum EditableLinesPage {
    #[ts(rename_all = "camelCase")]
    Usable {
        lines: Vec<EditableLine>,
        /// True when the listed lines come from in-memory OCR text (ADR 0037, #751): editing any
        /// line also writes the page's other recognised lines into an invisible `3 Tr` text layer
        /// in the same edit.
        memory_ocr: bool,
    },
    Unusable {
        reason: EditableLinesUnusable,
    },
}

/// Chooses the representation of [`EditableLinesPage`] by format, as for [`RecognisedWordsPage`]:
/// tagged for JSON to the frontend, externally tagged for postcard to and from the worker.
mod editable_lines_page_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{EditableLine, EditableLinesPage, EditableLinesUnusable};

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "status", rename_all = "camelCase")]
    enum Tagged {
        #[serde(rename_all = "camelCase")]
        Usable {
            lines: Vec<EditableLine>,
            #[serde(default)]
            memory_ocr: bool,
        },
        Unusable {
            reason: EditableLinesUnusable,
        },
    }

    #[derive(Serialize, Deserialize)]
    enum Compact {
        Usable {
            lines: Vec<EditableLine>,
            memory_ocr: bool,
        },
        Unusable {
            reason: EditableLinesUnusable,
        },
    }

    macro_rules! convert {
        ($from:ident => $to:ident) => {
            impl From<$from> for $to {
                fn from(value: $from) -> Self {
                    match value {
                        $from::Usable { lines, memory_ocr } => $to::Usable { lines, memory_ocr },
                        $from::Unusable { reason } => $to::Unusable { reason },
                    }
                }
            }
        };
    }
    convert!(EditableLinesPage => Tagged);
    convert!(EditableLinesPage => Compact);
    convert!(Tagged => EditableLinesPage);
    convert!(Compact => EditableLinesPage);

    impl Serialize for EditableLinesPage {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                Tagged::from(self.clone()).serialize(serializer)
            } else {
                Compact::from(self.clone()).serialize(serializer)
            }
        }
    }

    impl<'de> Deserialize<'de> for EditableLinesPage {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                Tagged::deserialize(deserializer).map(Into::into)
            } else {
                Compact::deserialize(deserializer).map(Into::into)
            }
        }
    }
}

/// Arguments of `prepare_text_line` (B7-13, #750, ADR 0036): which line, what it says now, the
/// words to put in its place, and, when the user chose one, the installed font to set them in.
/// Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrepareTextLineArgs {
    pub doc: DocumentId,
    pub page: u32,
    pub line: u32,
    pub expected: String,
    pub text: String,
    /// A font of the list `get_fonts` gave; `None` lets the app choose: the line's own font when
    /// it can set the words, else the closest installed one.
    pub font: Option<FontId>,
}

/// What `prepare_text_line` came to (B7-13, #750, ADR 0036).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PreparedTextLine {
    /// The prepared font to name in `Edit::EditTextLine`; `None` when the line's own font sets
    /// the words.
    pub model: Option<TextBoxModelId>,
    /// The name of the font the words will be set in.
    pub font_name: String,
    /// Neither the line's own font nor one of its family installed here: the editor says so
    /// (「已替代」).
    pub substituted: bool,
    /// The font's licence lets a document with it be viewed and printed only.
    pub view_only: bool,
    /// How long the new words are, in points along the line.
    pub width: f32,
}

/// One invisible (`3 Tr`) OCR word on a page that can be corrected in place (B7-12, #749, ADR 0036).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RecognisedWord {
    /// Deterministic word identifier within the page's current `3 Tr` text layer.
    pub id: u32,
    /// Current extracted word text (cleaned display text).
    pub text: String,
    /// Bounding rectangle in page space (points from top-left).
    pub rect: Rect,
    /// Bounding quadrilateral in page space (points from top-left).
    pub quad: Quad,
}

/// Why a page's `3 Tr` text layer cannot be edited directly (B7-12, #749, ADR 0036).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum RecognisedWordsUnusable {
    /// Document is digitally signed.
    Signed,
    /// Author permissions (`/P`) forbid modifying the document.
    NotAllowed,
    /// Scanned page only has in-memory OCR results (`recognised: true`); save as Searchable PDF first.
    MemoryOcrOnly,
    /// Page has no `3 Tr` invisible text layer.
    NoTextLayer,
    /// Page mixes `3 Tr` inseparably with clipping text render modes (`4`–`7 Tr`) in the same segment.
    MixedRenderModes,
}

/// Editable `3 Tr` words of one page, or why the page cannot be corrected (B7-12, #749, ADR 0036).
#[derive(Debug, Clone, PartialEq, TS)]
#[ts(tag = "status", rename_all = "camelCase")]
pub enum RecognisedWordsPage {
    Usable { words: Vec<RecognisedWord> },
    Unusable { reason: RecognisedWordsUnusable },
}

/// Chooses the representation of [`RecognisedWordsPage`] by format: tagged for human-readable
/// formats (JSON to the frontend), externally tagged otherwise (postcard to and from the worker).
mod recognised_words_page_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{RecognisedWord, RecognisedWordsPage, RecognisedWordsUnusable};

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "status", rename_all = "camelCase")]
    enum Tagged {
        Usable { words: Vec<RecognisedWord> },
        Unusable { reason: RecognisedWordsUnusable },
    }

    #[derive(Serialize, Deserialize)]
    enum Compact {
        Usable { words: Vec<RecognisedWord> },
        Unusable { reason: RecognisedWordsUnusable },
    }

    macro_rules! convert {
        ($from:ident => $to:ident) => {
            impl From<$from> for $to {
                fn from(value: $from) -> Self {
                    match value {
                        $from::Usable { words } => $to::Usable { words },
                        $from::Unusable { reason } => $to::Unusable { reason },
                    }
                }
            }
        };
    }
    convert!(RecognisedWordsPage => Tagged);
    convert!(RecognisedWordsPage => Compact);
    convert!(Tagged => RecognisedWordsPage);
    convert!(Compact => RecognisedWordsPage);

    impl Serialize for RecognisedWordsPage {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                Tagged::from(self.clone()).serialize(serializer)
            } else {
                Compact::from(self.clone()).serialize(serializer)
            }
        }
    }

    impl<'de> Deserialize<'de> for RecognisedWordsPage {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                Tagged::deserialize(deserializer).map(Into::into)
            } else {
                Compact::deserialize(deserializer).map(Into::into)
            }
        }
    }
}

/// What applying the redaction marks of a document would do besides removing what their areas
/// reach (B2-19, ADR 0016): the confirmation says it before anything is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RedactionSummary {
    /// The marks, on all the pages.
    pub marks: u32,
    /// The pages that have marks.
    pub pages: u32,
    /// The other annotations (notes, highlights, drawings…) that reach into an area: deleted.
    pub annotations: u32,
    /// The form fields that reach into an area: deleted, with their values.
    pub fields: u32,
}

/// One of the ten read-only PDF accessibility checks (B8-04, Issue #834).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum AccessibilityCheckId {
    /// 1. Tagged PDF: catalog has `/StructTreeRoot` and `/MarkInfo /Marked` is true.
    Tagged,
    /// 2. Document title: Info or XMP has a title and `/ViewerPreferences /DisplayDocTitle` is true.
    Title,
    /// 3. Document language: catalog `/Lang` is a non-empty string.
    Language,
    /// 4. Extractable text: no scanned pages (image-only pages without text).
    ExtractableText,
    /// 5. Figure alt text: `/Figure` structure elements have `/Alt` or `/ActualText`.
    FigureAltText,
    /// 6. Bookmarks: documents with more than 20 pages have an outline.
    Bookmarks,
    /// 7. Accessibility permissions: encrypted documents allow content extraction for accessibility (`/P` bit 10).
    Permissions,
    /// 8. Form field descriptions: form fields have `/TU` (tooltip).
    FormFieldDescriptions,
    /// 9. Tab order: pages with annotations or fields set `/Tabs` to `/S`.
    TabOrder,
    /// 10. Table headers: `/Table` structure elements contain at least one `/TH` descendant.
    TableHeaders,
}

/// Outcome of one accessibility check (B8-04, Issue #834).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum AccessibilityStatus {
    Pass,
    Fail,
    NotApplicable,
    Unchecked,
}

/// Result of one accessibility check (B8-04, Issue #834).
///
/// Contains only status, count, and bounded 0-based page numbers — never any text, title,
/// alt text, language code, or field name from the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityCheckItem {
    pub id: AccessibilityCheckId,
    pub status: AccessibilityStatus,
    /// Failing items or pages found (up to the traversal limit); 0 unless `status` is `Fail`.
    pub count: u32,
    /// Distinct ascending 0-based page numbers where failures occurred, up to `MAX_ACCESSIBILITY_PAGES`.
    pub pages: Vec<u32>,
    /// True when more failing pages existed than `MAX_ACCESSIBILITY_PAGES`.
    pub pages_truncated: bool,
}

/// Read-only accessibility check report for an open PDF document (B8-04, Issue #834).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityReport {
    /// Exactly ten items, one for each [`AccessibilityCheckId`] in canonical order.
    pub items: Vec<AccessibilityCheckItem>,
}

/// Category of personal data detected in the document (Issue #302).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum PersonalDataCategory {
    /// Taiwan National ID or New Alien Resident Certificate (ARC) number.
    TaiwanId,
    /// Mobile phone number (09xx).
    MobilePhone,
    /// Landline phone number with area code.
    LandlinePhone,
    /// Email address.
    Email,
    /// Credit card number passing Luhn algorithm.
    CreditCard,
    /// Taiwan Unified Business Number (8-digit tax ID).
    UnifiedBusinessNumber,
    /// User-specified custom keyword.
    Keyword,
}

/// Query parameters for finding personal data in a document (Issue #302).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct FindPersonalDataQuery {
    /// Which categories of personal data to search for.
    pub categories: Vec<PersonalDataCategory>,
    /// Optional user-specified keyword (exact match).
    pub keyword: Option<String>,
}

/// One personal data match found in the document (Issue #302).
///
/// Sensitive text is NEVER exposed in full: `preview` is masked (e.g. `A12****789`),
/// and the bounding rectangles (`rects`) allow marking redaction without persisting text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PersonalDataMatch {
    /// Category of the personal data detected.
    pub category: PersonalDataCategory,
    /// 0-based page index.
    pub page: u32,
    /// Bounding rectangles of the match on the page (one per line spanned).
    pub rects: Vec<Rect>,
    /// Masked preview of the detected item (e.g. `A12****789`). Full string never leaves worker.
    pub preview: String,
}

/// Results of scanning a document for personal data (Issue #302).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PersonalDataMatches {
    /// Detected matches up to `MAX_PERSONAL_DATA_MATCHES`.
    pub matches: Vec<PersonalDataMatch>,
    /// Whether more matches existed beyond `MAX_PERSONAL_DATA_MATCHES`.
    pub has_more: bool,
}

/// A form field of an open document: the number of its widget in the document, which stays the
/// same through edits and saving (B2-09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct FieldId(pub u32);

/// What kind of field it is, as far as the app fills it in (B2-09). Push buttons and signature
/// fields are not listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldKind {
    Text,
    Checkbox,
    Radio,
    Combo,
    List,
}

/// Kind of form field that [`Edit::AddField`] can create (B7-05, #687, ADR 0030).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum NewFieldKind {
    Text,
    Checkbox,
    Radio,
    Combo,
    List,
    Signature,
}

/// Standard PDF Base-14 font written into a form field's `/DA` (B7-05, #687, ADR 0030).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldFont {
    #[default]
    Helvetica,
    Times,
    Courier,
}

/// Border style (`/BS /S`) of a form field widget (B7-05, #687, ADR 0030).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldBorderStyle {
    #[default]
    Solid,
    Dashed,
    Beveled,
    Inset,
    Underline,
}

/// Border or background color update for a form field widget (B7-05, #687, ADR 0030).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldColor {
    Transparent,
    Rgb(Rgb),
}

/// `/MaxLen` update for a text form field (B7-05, #687, ADR 0030).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldMaxLen {
    Unlimited,
    Limit(u32),
}

fn default_true() -> bool {
    true
}

fn default_field_border_width() -> f32 {
    1.0
}

fn default_field_font_size() -> f32 {
    12.0
}

fn default_field_text_color() -> Rgb {
    Rgb { r: 0, g: 0, b: 0 }
}

fn default_field_align() -> TextAlign {
    TextAlign::Left
}

/// Properties for creating a new form field with [`Edit::AddField`] (B7-05, #687, ADR 0030).
///
/// Carried in both JSON (`Edit`) and postcard (`WorkerEdit`), so no field uses
/// `skip_serializing_if` (postcard is positional).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct NewFieldProperties {
    /// Partial field name (`/T`). `None` picks the lowest unused default (`Text1`, `Check1`,
    /// `Radio1`, `Choice1`, `List1`, `Signature1`). Must be `None` when `radio_group` is `Some`.
    #[serde(default)]
    #[ts(optional)]
    pub name: Option<String>,
    /// Tooltip / accessible name (`/TU`).
    #[serde(default)]
    #[ts(optional)]
    pub tooltip: Option<String>,
    /// Whether the field is read-only (`/Ff` bit 1).
    #[serde(default)]
    pub read_only: bool,
    /// Whether the field is required (`/Ff` bit 2).
    #[serde(default)]
    pub required: bool,
    /// Whether the widget prints (`/F` Print bit; defaults to `true`).
    #[serde(default = "default_true")]
    pub print: bool,
    /// Whether the widget is hidden (`/F` Hidden bit; defaults to `false`).
    #[serde(default)]
    pub hidden: bool,
    /// Border color (`/MK /BC`); `None` means no border color.
    #[serde(default)]
    #[ts(optional)]
    pub border_color: Option<Rgb>,
    /// Background fill color (`/MK /BG`); `None` means transparent.
    #[serde(default)]
    #[ts(optional)]
    pub background_color: Option<Rgb>,
    /// Border thickness in points (`/BS /W`, `0.0..=MAX_FIELD_BORDER_WIDTH_PT`). Defaults to `1.0`.
    #[serde(default = "default_field_border_width")]
    pub border_width: f32,
    /// Border style (`/BS /S`). Defaults to `Solid`.
    #[serde(default)]
    pub border_style: FieldBorderStyle,
    /// Standard PDF font in `/DA`. Ignored for signature fields (which never use fonts).
    #[serde(default)]
    pub font: FieldFont,
    /// Font size in points (`0.0` = auto, or `MIN_FIELD_FONT_SIZE_PT..=MAX_FIELD_FONT_SIZE_PT`).
    /// Defaults to `12.0`. Ignored for signature fields.
    #[serde(default = "default_field_font_size")]
    pub font_size: f32,
    /// Text color in `/DA`. Defaults to black. Ignored for signature fields.
    #[serde(default = "default_field_text_color")]
    pub text_color: Rgb,
    /// Default & initial value (`/V` and `/DV`) for text, combo, and list fields.
    #[serde(default)]
    #[ts(optional)]
    pub default_value: Option<String>,
    /// Multi-line text field (`/Ff` Multiline; text only).
    #[serde(default)]
    pub multiline: bool,
    /// Maximum character count (`/MaxLen`, `1..=MAX_FIELD_MAX_LEN`; text only).
    #[serde(default)]
    #[ts(optional)]
    pub max_len: Option<u32>,
    /// Fixed-width character cells (`/Ff` Comb; text only, requires `max_len` and `!multiline`).
    #[serde(default)]
    pub comb: bool,
    /// Horizontal text alignment (`/Q`; text only).
    #[serde(default = "default_field_align")]
    pub align: TextAlign,
    /// Prevent scrolling beyond box (`/Ff` DoNotScroll; text only).
    #[serde(default)]
    pub do_not_scroll: bool,
    /// Disable spell-check (`/Ff` DoNotSpellCheck; text only).
    #[serde(default)]
    pub do_not_spell_check: bool,
    /// Export value / on-state name (checkbox and radio only). Defaults to `"Yes"` for
    /// checkboxes and the lowest unused `"ChoiceN"` in the group for radio buttons.
    #[serde(default)]
    #[ts(optional)]
    pub export_value: Option<String>,
    /// Whether the checkbox or radio button is checked/selected by default.
    #[serde(default)]
    pub checked: bool,
    /// Existing radio group to join (radio only; parent `FieldId` or any widget in the group).
    #[serde(default)]
    #[ts(optional)]
    pub radio_group: Option<FieldId>,
    /// Choices (`/Opt`) for combo and list fields.
    #[serde(default)]
    pub options: Vec<FieldOption>,
    /// Whether a combo box allows typing custom text (`/Ff` Edit; combo only).
    #[serde(default)]
    pub editable: bool,
}

impl Default for NewFieldProperties {
    fn default() -> Self {
        Self {
            name: None,
            tooltip: None,
            read_only: false,
            required: false,
            print: true,
            hidden: false,
            border_color: None,
            background_color: None,
            border_width: default_field_border_width(),
            border_style: FieldBorderStyle::Solid,
            font: FieldFont::Helvetica,
            font_size: default_field_font_size(),
            text_color: default_field_text_color(),
            default_value: None,
            multiline: false,
            max_len: None,
            comb: false,
            align: default_field_align(),
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: None,
            checked: false,
            radio_group: None,
            options: Vec::new(),
            editable: false,
        }
    }
}

/// Partial property update for [`Edit::UpdateField`] (B7-05, #687, ADR 0030).
/// Only fields set to `Some` are changed; `None` leaves the existing PDF value untouched.
///
/// Carried in both JSON (`Edit`) and postcard (`WorkerEdit`), so no field uses
/// `skip_serializing_if` (postcard is positional).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct FieldPropertiesPatch {
    /// New partial field name (`/T`, field-level).
    #[serde(default)]
    #[ts(optional)]
    pub name: Option<String>,
    /// New tooltip (`/TU`, field-level); empty string removes `/TU`.
    #[serde(default)]
    #[ts(optional)]
    pub tooltip: Option<String>,
    /// Read-only flag (`/Ff` bit 1, field-level).
    #[serde(default)]
    #[ts(optional)]
    pub read_only: Option<bool>,
    /// Required flag (`/Ff` bit 2, field-level).
    #[serde(default)]
    #[ts(optional)]
    pub required: Option<bool>,
    /// Print flag (`/F` Print bit, widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub print: Option<bool>,
    /// Hidden flag (`/F` Hidden bit, widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub hidden: Option<bool>,
    /// Border color (`/MK /BC`, widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub border_color: Option<FieldColor>,
    /// Background fill color (`/MK /BG`, widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub background_color: Option<FieldColor>,
    /// Border thickness in points (`/BS /W`, widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub border_width: Option<f32>,
    /// Border style (`/BS /S`, widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub border_style: Option<FieldBorderStyle>,
    /// Standard PDF font in `/DA` (widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub font: Option<FieldFont>,
    /// Font size in `/DA` (widget-level; `0.0` = auto).
    #[serde(default)]
    #[ts(optional)]
    pub font_size: Option<f32>,
    /// Text color in `/DA` (widget-level).
    #[serde(default)]
    #[ts(optional)]
    pub text_color: Option<Rgb>,
    /// Default & current value (`/V` and `/DV`, field-level; text, combo, list).
    #[serde(default)]
    #[ts(optional)]
    pub default_value: Option<String>,
    /// Multi-line flag (`/Ff` Multiline, field-level; text only).
    #[serde(default)]
    #[ts(optional)]
    pub multiline: Option<bool>,
    /// Maximum character count (`/MaxLen`, field-level; text only).
    #[serde(default)]
    #[ts(optional)]
    pub max_len: Option<FieldMaxLen>,
    /// Comb flag (`/Ff` Comb, field-level; text only).
    #[serde(default)]
    #[ts(optional)]
    pub comb: Option<bool>,
    /// Horizontal text alignment (`/Q`, field-level; text only).
    #[serde(default)]
    #[ts(optional)]
    pub align: Option<TextAlign>,
    /// Do-not-scroll flag (`/Ff` DoNotScroll, field-level; text only).
    #[serde(default)]
    #[ts(optional)]
    pub do_not_scroll: Option<bool>,
    /// Do-not-spell-check flag (`/Ff` DoNotSpellCheck, field-level; text only).
    #[serde(default)]
    #[ts(optional)]
    pub do_not_spell_check: Option<bool>,
    /// Export value / on-state name (widget-level; checkbox and radio only).
    #[serde(default)]
    #[ts(optional)]
    pub export_value: Option<String>,
    /// Default checked/selected state (field-level; checkbox and radio only).
    #[serde(default)]
    #[ts(optional)]
    pub checked: Option<bool>,
    /// Choices (`/Opt`, field-level; combo and list only).
    #[serde(default)]
    #[ts(optional)]
    pub options: Option<Vec<FieldOption>>,
    /// Editable combo box flag (`/Ff` Edit, field-level; combo only).
    #[serde(default)]
    #[ts(optional)]
    pub editable: Option<bool>,
}

impl FieldPropertiesPatch {
    /// Whether no property in this patch is set.
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.tooltip.is_none()
            && self.read_only.is_none()
            && self.required.is_none()
            && self.print.is_none()
            && self.hidden.is_none()
            && self.border_color.is_none()
            && self.background_color.is_none()
            && self.border_width.is_none()
            && self.border_style.is_none()
            && self.font.is_none()
            && self.font_size.is_none()
            && self.text_color.is_none()
            && self.default_value.is_none()
            && self.multiline.is_none()
            && self.max_len.is_none()
            && self.comb.is_none()
            && self.align.is_none()
            && self.do_not_scroll.is_none()
            && self.do_not_spell_check.is_none()
            && self.export_value.is_none()
            && self.checked.is_none()
            && self.options.is_none()
            && self.editable.is_none()
    }
}

/// One choice of a combo box or list box (B2-09): what is stored and what is shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FieldOption {
    pub value: String,
    pub label: String,
}

/// A form field of a page (B2-09), from the page's worker. Text is cleaned like any text from a
/// PDF. Nothing here is ever run: a field's scripts only make `has_script` true.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct FormField {
    pub id: FieldId,
    /// The field the widget belongs to (its first parent with a name): the widgets of a radio
    /// button group, or of a check box group, have the same.
    pub group: FieldId,
    pub kind: FieldKind,
    /// Where it is on the page (page space).
    pub rect: Rect,
    /// What the field is for: its tooltip, or else its name.
    pub label: Option<String>,
    /// The text of a text field; the chosen option's value of a combo box or list box; for a
    /// check box or radio button the state it is in (`on_value` or `"Off"`).
    pub value: String,
    /// What a check box or radio button is set to when it is on.
    pub on_value: Option<String>,
    pub options: Vec<FieldOption>,
    /// The field cannot be changed: the author says so, or the app cannot do it right (a list
    /// that allows several choices, a value cut short).
    pub read_only: bool,
    pub required: bool,
    pub multiline: bool,
    pub password: bool,
    /// A combo box whose value may also be typed.
    pub editable: bool,
    pub multi_select: bool,
    /// Most characters of a text field.
    pub max_len: Option<u32>,
    /// The field has scripts (to calculate, format, check or react to keys), which are never run.
    pub has_script: bool,
}

/// Border or background color read from an existing widget's `/MK` (B7-05, #687, ADR 0030).
/// `Other` represents a color the editor does not write (such as CMYK), shown as "Other (unchanged)".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldColorValue {
    Transparent,
    Rgb(Rgb),
    Other,
}

/// Text color read from a widget's `/DA` (B7-05, #687, ADR 0030).
/// `Other` represents a missing, unparseable, or non-RGB/gray color (such as CMYK).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldTextColorValue {
    Rgb(Rgb),
    Other,
}

/// `/MaxLen` read from an existing text field (B7-05, #687, ADR 0030).
/// `Other` represents an out-of-range or non-integer `/MaxLen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldMaxLenValue {
    Unlimited,
    Limit(u32),
    Other,
}

/// Why form fields of a document cannot be edited (B7-05, #687, ADR 0030).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FormEditUnusable {
    /// The author's permissions (`/P`) forbid modifying or annotating the document.
    NotAllowed,
    /// The document has a digital signature.
    Signed,
    /// The document has an XFA form (`/AcroForm /XFA`): sanitize a copy first.
    Xfa,
    /// The document's `/AcroForm` structure is malformed or cyclic.
    Malformed,
}

/// Current properties of one editable form field widget on a page (B7-05, #687, ADR 0030).
/// Read-only query result for form edit mode; includes hidden fields and unsigned signature fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EditableFormField {
    pub id: FieldId,
    /// The field head the widget belongs to (shared across radio buttons or multi-widget fields).
    pub group: FieldId,
    /// Number of widgets belonging to `group` across the document (`>= 1`).
    pub widget_count: u32,
    pub kind: NewFieldKind,
    /// Where the widget is on the page (page space).
    pub rect: Rect,
    /// Whether the field or any ancestor has `/A` or `/AA` JavaScript actions (never run).
    pub has_script: bool,
    /// Whether an existing text field has the Password flag (`/Ff` bit 14).
    pub password: bool,
    /// Partial name (`/T`) of the field head, cleaned.
    pub name: String,
    /// Ancestor dotted prefix above the field head (`""` for top-level fields), cleaned.
    pub ancestor_prefix: String,
    /// Tooltip / accessible name (`/TU`) of the field head, cleaned (`""` if absent).
    pub tooltip: String,
    pub read_only: bool,
    pub required: bool,
    pub print: bool,
    pub hidden: bool,
    pub border_color: FieldColorValue,
    pub background_color: FieldColorValue,
    /// Border thickness in points (`/BS /W`); `None` means "Other (unchanged)".
    pub border_width: Option<f32>,
    /// Border style (`/BS /S`); `None` means "Other (unchanged)".
    pub border_style: Option<FieldBorderStyle>,
    /// Standard PDF font from `/DA`; `None` means "Other (unchanged)" (or N/A for signature).
    pub font: Option<FieldFont>,
    /// Font size from `/DA` (`0.0` = auto, or `4.0..=144.0`); `None` means "Other (unchanged)".
    pub font_size: Option<f32>,
    /// Text color from `/DA`; `Other` when missing, CMYK, or N/A for signature.
    pub text_color: FieldTextColorValue,
    /// Default value (`/DV`, cleaned; always empty for password, button, and signature fields).
    pub default_value: String,
    pub multiline: bool,
    pub max_len: FieldMaxLenValue,
    pub comb: bool,
    /// Horizontal alignment (`/Q`); `None` means "Other (unchanged)".
    pub align: Option<TextAlign>,
    pub do_not_scroll: bool,
    pub do_not_spell_check: bool,
    /// Export value / on-state name (checkbox and radio only); `None` if absent/unreadable.
    pub export_value: Option<String>,
    /// Whether this checkbox or radio button is checked/selected by default.
    pub checked: bool,
    /// Choices (`/Opt`) for combo and list fields.
    pub options: Vec<FieldOption>,
    /// Whether a combo box allows custom text (`/Ff` Edit).
    pub editable: bool,
}

/// Editable form fields on one page, or why form fields cannot be edited (B7-05, #687, ADR 0030).
#[derive(Debug, Clone, PartialEq, TS)]
#[ts(tag = "status", rename_all = "camelCase")]
pub enum PageFieldProperties {
    Usable { fields: Vec<EditableFormField> },
    Unusable { reason: FormEditUnusable },
}

/// Chooses the representation of [`PageFieldProperties`] by format: tagged for JSON to the
/// frontend, externally tagged for postcard to and from the worker.
mod page_field_properties_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{EditableFormField, FormEditUnusable, PageFieldProperties};

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "status", rename_all = "camelCase")]
    enum Tagged {
        Usable { fields: Vec<EditableFormField> },
        Unusable { reason: FormEditUnusable },
    }

    #[derive(Serialize, Deserialize)]
    enum Compact {
        Usable { fields: Vec<EditableFormField> },
        Unusable { reason: FormEditUnusable },
    }

    macro_rules! convert {
        ($from:ident => $to:ident) => {
            impl From<$from> for $to {
                fn from(value: $from) -> Self {
                    match value {
                        $from::Usable { fields } => $to::Usable { fields },
                        $from::Unusable { reason } => $to::Unusable { reason },
                    }
                }
            }
        };
    }
    convert!(PageFieldProperties => Tagged);
    convert!(PageFieldProperties => Compact);
    convert!(Tagged => PageFieldProperties);
    convert!(Compact => PageFieldProperties);

    impl Serialize for PageFieldProperties {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                Tagged::from(self.clone()).serialize(serializer)
            } else {
                Compact::from(self.clone()).serialize(serializer)
            }
        }
    }

    impl<'de> Deserialize<'de> for PageFieldProperties {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                Tagged::deserialize(deserializer).map(Self::from)
            } else {
                Compact::deserialize(deserializer).map(Self::from)
            }
        }
    }
}

/// The part of a highlighter mark on one page (B2-07): `quads` in page space, as text selection
/// gives them, one per line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct HighlightMark {
    pub page: u32,
    pub quads: Vec<Quad>,
}

/// The kind of text markup annotation (B2-07, B4-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum TextMarkKind {
    /// A highlighter mark (`Highlight`).
    #[default]
    Highlight,
    /// An underline (`Underline`).
    Underline,
    /// A strikeout / strikethrough line (`StrikeOut`).
    StrikeOut,
    /// A squiggly / wavy underline (`Squiggly`).
    Squiggly,
}

/// The highlighter's colors (B2-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum HighlightColor {
    Yellow,
    Green,
    Blue,
    Pink,
}

/// The pen's colors (B2-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum InkColor {
    Black,
    Red,
    Blue,
    Green,
}

/// How thick the pen draws (B2-08): 1, 2.5 or 5 points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum InkWidth {
    Thin,
    Medium,
    Thick,
}

/// The standard stamps (B2-08): the names PDF gives them, which readers know. MuPDF draws each
/// in English, in a color that suits it, as the other readers' stamps of the same names are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum StampName {
    Approved,
    NotApproved,
    Draft,
    Final,
    Confidential,
    ForComment,
    AsIs,
    TopSecret,
}

/// Fill-and-sign symbol stamps (B9-01, #901).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum SymbolKind {
    Check,
    Cross,
    Dot,
}

/// A picture the user chose for a stamp (B2-08), as the main process keeps it for an open
/// document: only its pixels, in a PNG file. It is named by this number in edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct StampImageId(pub u32);

/// What `pick_stamp_image` tells of the picture the user chose (B2-08): its number for
/// `Edit::AddImageStamp` and its size in pixels, as it will be drawn (a large picture is shrunk).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct StampImageInfo {
    pub image: StampImageId,
    pub width: u32,
    pub height: u32,
}

// ---------------------------------------------------------------------------
// Reusable signatures (B6-02, docs/architecture/signature-images.md)

/// An id of a saved signature image (B6-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
pub struct SignatureImageId(pub u32);

/// Information about a saved signature image (B6-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SignatureImage {
    pub id: SignatureImageId,
    pub width: u32,
    pub height: u32,
}

/// Arguments of commands taking a signature image id (B6-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignatureImageArgs {
    pub id: SignatureImageId,
}

/// Arguments of `add_signature_image` (B6-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddSignatureImageArgs {
    pub png: Vec<u8>,
}

/// Arguments of `prepare_signature_stamp` (B6-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrepareSignatureStampArgs {
    pub doc: DocumentId,
    pub id: SignatureImageId,
}

/// An annotation of an open document: the number of its object in the document, which stays
/// the same through edits until the document is saved (B2-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct AnnotationId(pub u32);

/// A bookmark (outline item) of an open document: the number of its object in the document, which stays
/// the same through edits until the document is saved (B3-17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct BookmarkId(pub u32);

/// What an annotation of a page is, as far as the app edits it (B2-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationKind {
    /// A highlighter mark (`Highlight`): its color can be changed.
    Highlight,
    /// An underline (`Underline`): its color can be changed.
    Underline,
    /// A strikeout / strikethrough line (`StrikeOut`): its color can be changed.
    StrikeOut,
    /// A squiggly / wavy underline (`Squiggly`): its color can be changed.
    Squiggly,
    /// A note (`Text`): what it says can be changed.
    Note,
    /// A drawing of the pen (`Ink`, B2-08): it can be moved, resized and removed.
    Ink,
    /// A stamp (`Stamp`, B2-08): it can be moved, resized and removed.
    Stamp,
    /// A fill-and-sign symbol (`Stamp` with an app-defined `/Name`, B9-01, #901): it can be
    /// moved, resized and removed.
    Symbol,
    /// A text box the app made (`FreeText` with the app's own entry, B2-28): it can be removed;
    /// moving, resizing and changing it follow (B2-29).
    TextBox,
    /// A redaction mark (`Redact`, B2-19, ADR 0016): what its area reaches is removed when the
    /// marks are applied; until then it can be moved, resized and removed.
    Redaction,
    /// A rectangle shape (`Square`, B4-05).
    Rectangle,
    /// An ellipse shape (`Circle`, B4-05).
    Ellipse,
    /// A straight line (`Line`, B4-05).
    Line,
    /// A line with an arrowhead (`Line`, B4-05).
    Arrow,
    /// A closed polygon (`Polygon`, B7-10).
    Polygon,
    /// An open polyline (`PolyLine`, B7-10).
    PolyLine,
    /// Any other kind (a comment box): it can only be removed.
    Other,
}

/// An annotation of a page (B2-07), from the page's worker; links, form fields and pop-up
/// windows are not listed. `text` is what a note says, cleaned like any text from a PDF.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PageAnnotation {
    pub id: AnnotationId,
    pub kind: AnnotationKind,
    /// Where it is on the page (page space).
    pub rect: Rect,
    /// A highlighter mark in one of the app's colors.
    pub color: Option<HighlightColor>,
    pub text: Option<String>,
    /// A picture stamp of the user's own (B3-01): how it is turned, and what it measures.
    pub picture: Option<PictureView>,
    /// Which fill-and-sign symbol this annotation is, when `kind` is `Symbol` (B9-01, #901).
    #[serde(default)]
    #[ts(optional)]
    pub symbol: Option<SymbolKind>,
    /// The colour of a fill-and-sign symbol, when `kind` is `Symbol` and it matches one of the
    /// app's pen colours (B9-01, #901).
    #[serde(default)]
    #[ts(optional)]
    pub symbol_color: Option<InkColor>,
    /// The endpoints of a line or arrow annotation in page space (B4-05).
    pub line_ends: Option<LineEnds>,
    /// The color of a shape annotation (B4-05).
    pub shape_color: Option<InkColor>,
    /// The border width of a shape annotation (B4-05).
    pub shape_width: Option<InkWidth>,
    /// The vertices of a polygon or polyline annotation in page space (B7-10).
    #[serde(default)]
    pub vertices: Option<Vec<Point>>,
    /// Whether a rectangle or polygon uses the cloudy border effect (`/BE << /S /C /I 1 >>`, B7-10).
    #[serde(default)]
    pub shape_cloudy: bool,
    /// The callout leader line of a text box in page space, if it is a callout (`FreeTextCallout`, B7-10).
    #[serde(default)]
    #[ts(optional)]
    pub callout: Option<CalloutLine>,
    /// Cleaned author display name (`/T`, `MAX_TEXT_BYTES`), if present (B5-08, ADR 0035).
    #[serde(default)]
    #[ts(optional)]
    pub author: Option<String>,
    /// Parsed modification (`/M`) or creation (`/CreationDate`) date, if valid (B5-08, ADR 0035).
    #[serde(default)]
    #[ts(optional)]
    pub date: Option<PdfDate>,
    /// Replies attached to this annotation in page `/Annots` order (B5-08, ADR 0035).
    #[serde(default)]
    pub replies: Vec<AnnotationReply>,
}

/// One reply in an annotation's reply thread (B5-08, ADR 0035).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationReply {
    pub id: AnnotationId,
    /// Cleaned note text (`MAX_NOTE_TEXT_BYTES`).
    pub text: String,
    /// Cleaned author display name (`/T`, `MAX_TEXT_BYTES`), if present and non-empty.
    pub author: Option<String>,
    /// Parsed modification (`/M`) or creation (`/CreationDate`) date, if valid.
    pub date: Option<PdfDate>,
    /// Whether the current user may edit this reply's text (ADR 0035 Option 4A: true when
    /// `author` is `None` or matches the current `Settings::author_name`). Filled by the main
    /// process.
    #[serde(default)]
    pub editable: bool,
}

/// How a picture stamp is turned (B3-01), for the page to draw its outline: the picture is
/// `width` by `height` (page space, points) when upright, turned `angle` degrees clockwise about
/// the centre of `PageAnnotation::rect`, which is the box that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PictureView {
    /// Clockwise, in -180 to 180.
    pub angle: f32,
    pub width: f32,
    pub height: f32,
}

/// What a text box says of itself (B2-29), from the page's worker: to fill in the dialog that
/// changes it. The font is the name Windows lists it by; it may not be on this computer any more
/// (the box is still shown and printed, and moved and resized, but other words or another font
/// need a font that is).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TextBoxInfo {
    pub text: String,
    pub font: String,
    pub style: TextBoxStyle,
    /// The font's licence lets a document with it be viewed and printed only.
    pub view_only: bool,
    /// The words do not fit the box: what is below is cut off.
    pub overflow: bool,
    /// The distance between two lines, in thousandths of the font size (matches `TextBoxModel::step`).
    pub line_step: i32,
}

/// Arguments of `apply_edit` (B2-02). Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditArgs {
    pub doc: DocumentId,
    pub edit: Edit,
}

/// What `check_for_updates` found (#64, ADR 0009). Versions are `major.minor.patch`; the latest
/// one is rewritten from its three numbers, so nothing else from GitHub's answer reaches the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UpdateCheck {
    /// No release is newer than this app.
    UpToDate { current: String },
    /// A newer release exists; the page offers the releases page (`open_releases_page`).
    Available { current: String, latest: String },
    /// The project has not published a release yet.
    NoRelease { current: String },
}

/// How `save_document` or `save_document_as` wrote the file (B2-02, ADR 0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    /// Appended to the file instead of rewriting it, to keep its signatures valid: content that
    /// was removed may still be in the file.
    pub incremental: bool,
    /// What reading the written file again found, when redactions were applied since the
    /// document was last saved (B2-20, ADR 0016); otherwise `null`.
    pub redaction: Option<RedactionCheck>,
}

/// What the document's worker found when it read the file it had just written again, after
/// redactions were applied (B2-20, ADR 0016, ADR 0038). It checks visible text and object-level
/// alternate text (`/ActualText`, `/Alt`, `/E`, `/T` in named `/Resources /Properties` and
/// structure elements; inline `BDC`/`DP` content-stream dictionaries are not read yet, #803).
/// Pictures and vector graphics rest on the options redaction is applied with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RedactionCheck {
    /// Redacted areas that still have text in the written file, and removed words that the
    /// file's text still has anywhere: 0 when the visible-text check holds.
    pub places: u32,
    /// Places where removed words were still found in alternate text, plus redacted pages whose
    /// named `/Resources /Properties` still carry `/ActualText`, `/Alt`, or `/E`: 0 when the
    /// alternate-text check holds (ADR 0038, #803).
    pub alt_text_places: u32,
    /// True when reading alternate text hit a traversal or size limit before finishing, so the
    /// file cannot be reported as verified (ADR 0038, #803).
    pub alt_text_unchecked: bool,
}

/// How hard the pictures of a compressed copy are squeezed (B3-01,
/// docs/architecture/compress-images.md): the quality they are encoded again at. What each stands
/// for in numbers is the worker's business.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ImageQuality {
    High,
    Medium,
    Low,
}

/// What a watermark is (B3-04, docs/architecture/watermark.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WatermarkContent {
    /// One line of words, `size` points high, in `color`, set in the font the app carries for
    /// Chinese (Droid Sans Fallback, which has Latin letters too).
    Text { text: String, size: f32, color: Rgb },
    /// A picture the user chose (a PNG or JPEG made into its pixels alone, as a stamp's is,
    /// B2-08), `widthPt` points wide; it keeps its shape.
    #[serde(rename_all = "camelCase")]
    Picture { width_pt: f32 },
}

/// Where on each page a watermark is (B3-04): in the middle, or at the top or the bottom, as the
/// page is shown (a turned page included).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum WatermarkPlace {
    Center,
    Top,
    Bottom,
}

/// Which pages get a watermark (B3-04): the same for every file of a batch, however many pages
/// each has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum WatermarkPages {
    All,
    First,
    AllButFirst,
}

/// A watermark (B3-04): drawn on the pages of a copy as page content, over what is there, so that
/// every reader shows it and it is not an annotation a click takes off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Watermark {
    pub content: WatermarkContent,
    /// How much of it shows, in percent: `MIN_WATERMARK_OPACITY` to 100.
    pub opacity: u8,
    /// Turned to run from the bottom left corner of the page towards the top right one; level
    /// otherwise.
    pub diagonal: bool,
    pub place: WatermarkPlace,
    pub pages: WatermarkPages,
}

/// Where on each page a page mark (header, footer, page number, Bates number) is placed (B3-16).
/// There are six positions corresponding to the header and footer slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum PageMarkPosition {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// The format of a page number mark (B3-16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PageNumberFormat {
    /// Just the number "{n}".
    Number,
    /// "第 {n} 頁".
    Page,
    /// "第 {n} 頁／共 {total} 頁".
    PageOfTotal,
    /// Prefix and suffix around "{n}".
    Custom { prefix: String, suffix: String },
}

/// Page number mark specification (B3-16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageNumberMark {
    pub format: PageNumberFormat,
    pub start: u32,
    pub position: PageMarkPosition,
}

/// Bates numbering mark specification (B3-16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BatesMark {
    /// Up to 32 characters.
    pub prefix: String,
    /// Number of digits: 1 to 12.
    pub digits: u8,
    /// Starting number.
    #[ts(type = "number")]
    pub start: u64,
    pub position: PageMarkPosition,
}

/// Formats a Bates number from `prefix`, zero-padded `digits`, and sequential value `n`.
pub(crate) fn format_bates_value(prefix: &str, digits: u8, n: u64) -> String {
    format!("{prefix}{n:0>width$}", width = usize::from(digits))
}

/// Computes the 0-based page indices to mark and validates Bates capacity against that count.
pub(crate) fn resolve_marked_pages(
    pages: &PageMarkPages,
    bates: Option<(u8, u64)>,
    total_pages: u32,
) -> Result<Vec<u32>, PageMarksError> {
    let marked: Vec<u32> = match pages {
        PageMarkPages::All => (0..total_pages).collect(),
        PageMarkPages::AllButFirst => (1..total_pages).collect(),
        PageMarkPages::Custom { pages } => {
            let mut sorted = pages.clone();
            sorted.sort_unstable();
            sorted.dedup();
            if let Some(&past) = sorted.iter().find(|&&page| page >= total_pages) {
                return Err(PageMarksError::PageOutOfRange(past));
            }
            sorted
        }
    };

    if marked.is_empty() {
        return Err(PageMarksError::NoPageToMark);
    }

    if let Some((digits, start)) = bates {
        let marked_count = marked.len() as u64;
        let last = start
            .checked_add(marked_count - 1)
            .ok_or(PageMarksError::BatesOverflow)?;
        let past_digits = 10_u64
            .checked_pow(u32::from(digits))
            .ok_or(PageMarksError::BatesOverflow)?;
        if last >= past_digits {
            return Err(PageMarksError::BatesOverflow);
        }
    }

    Ok(marked)
}

impl BatesMark {
    /// Formats number `n` with this mark's prefix and zero-padded width.
    pub fn format_number(&self, n: u64) -> String {
        format_bates_value(&self.prefix, self.digits, n)
    }

    /// Formats the range of numbers from `first` to `last`.
    pub fn range(&self, first: u64, last: u64) -> BatesRange {
        BatesRange {
            first: self.format_number(first),
            last: self.format_number(last),
        }
    }
}

/// Header and footer text marks for the six slots (B3-16).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HeaderFooterMarks {
    #[serde(default)]
    pub header_left: Option<String>,
    #[serde(default)]
    pub header_center: Option<String>,
    #[serde(default)]
    pub header_right: Option<String>,
    #[serde(default)]
    pub footer_left: Option<String>,
    #[serde(default)]
    pub footer_center: Option<String>,
    #[serde(default)]
    pub footer_right: Option<String>,
}

/// Which pages receive page marks (B3-16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PageMarkPages {
    All,
    AllButFirst,
    Custom { pages: Vec<u32> },
}

/// Page marks to draw on a copy of a document (B3-16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageMarks {
    #[serde(default)]
    pub page_number: Option<PageNumberMark>,
    #[serde(default)]
    pub bates: Option<BatesMark>,
    #[serde(default)]
    pub header_footer: Option<HeaderFooterMarks>,
    /// Font size in points: 6 to 72 pt.
    pub font_size: f32,
    pub color: Rgb,
    /// Margin from the page edge in points: 0 to 144 pt.
    pub margin_pt: f32,
    pub pages: PageMarkPages,
}

/// Why page marks cannot be drawn on a document of a given page count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageMarksError {
    /// A custom page number is outside the document's pages (0-based index `past >= total_pages`).
    PageOutOfRange(u32),
    /// The marks have no page to be drawn on (for example, "all but the first" on a one-page document).
    NoPageToMark,
    /// The Bates number for the last marked page overflows the configured digits.
    BatesOverflow,
}

impl std::fmt::Display for PageMarksError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PageOutOfRange(page) => write!(f, "page index {page} is out of range"),
            Self::NoPageToMark => write!(f, "no page to mark"),
            Self::BatesOverflow => write!(f, "bates number overflow"),
        }
    }
}

impl std::error::Error for PageMarksError {}

impl PageMarks {
    /// The 0-based page indices where marks will be drawn, in order, for a document with
    /// `total_pages` pages.
    ///
    /// Custom page numbers are sorted and deduplicated. Rejects when a custom page is out of
    /// range, when no pages are marked, or when the Bates numbering overflows the configured
    /// number of digits.
    pub fn marked_pages(&self, total_pages: u32) -> Result<Vec<u32>, PageMarksError> {
        let bates = self.bates.as_ref().map(|b| (b.digits, b.start));
        resolve_marked_pages(&self.pages, bates, total_pages)
    }
}

/// Arguments of `page_marks_copy` (B3-16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageMarksCopyArgs {
    pub doc: DocumentId,
    pub marks: PageMarks,
}

/// Arguments of `compress_images` (B3-01): the open document is written, its pictures encoded
/// again, to a file the user chooses next. Any other field is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompressArgs {
    pub doc: DocumentId,
    pub quality: ImageQuality,
    /// A picture with a longer side than this, in pixels, is shrunk to it (its shape stays);
    /// none: no picture is shrunk.
    pub max_side: Option<u32>,
}

/// What `compress_images` did (B3-01), for the page to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CompressResult {
    /// What the copy would measure with its pictures left as they are (rewritten whole, without
    /// what nothing uses), in bytes.
    #[ts(type = "number")]
    pub before: u64,
    /// What the copy measures, in bytes.
    #[ts(type = "number")]
    pub after: u64,
    /// The pictures in the document (those that are masks of others are not counted) ...
    pub images: u32,
    /// ... and how many of them were encoded again, because that made them smaller.
    pub changed: u32,
    /// The time was up before every picture was looked at: the rest were left as they are.
    pub partial: bool,
}

/// Arguments of `searchable_copy` (B4-08, Issue #416, ADR 0028): the open document is written
/// with an invisible OCR text layer on each recognised scanned page, to a file the user chooses
/// next. Any other field is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchableCopyArgs {
    pub doc: DocumentId,
}

/// Why a page did not receive an invisible OCR text layer in a searchable copy (B4-08, ADR 0028).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum SearchableSkipReason {
    /// The page already has text of its own, or is not mostly an image.
    NotScan,
    /// OCR recognition failed for this page (or was not yet completed).
    Failed,
    /// OCR recognition timed out for this page.
    TimedOut,
    /// OCR recognition found no writable horizontal text on this page.
    NoText,
}

/// A page that did not receive an invisible text layer in `searchable_copy`, and why (B4-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SearchableSkippedPage {
    /// 0-based page index.
    pub page_index: u32,
    pub reason: SearchableSkipReason,
}

/// What `searchable_copy` wrote (B4-08, ADR 0028), for the dialog to report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SearchableCopyResult {
    /// Number of pages that received an invisible text layer.
    pub added_pages: u32,
    /// Pages that did not receive a text layer, in ascending page order, with reasons.
    pub skipped: Vec<SearchableSkippedPage>,
}

/// What to do with annotations when saving a sanitized copy (B3-15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum SanitizeAnnotations {
    /// Leaves annotations as they are.
    #[default]
    Keep,
    /// Removes every annotation other than form fields and links.
    Remove,
    /// Bakes annotations into the page graphics, without form fields.
    Flatten,
}

/// Which items to take out when saving a sanitized copy of a document (B3-15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SanitizeOptions {
    pub actions: bool,
    pub attachments: bool,
    pub form_scripts: bool,
    pub xfa: bool,
    pub rich_media: bool,
    pub hidden_data: bool,
    pub keep_web_links: bool,
    pub annotations: SanitizeAnnotations,
}

impl Default for SanitizeOptions {
    fn default() -> Self {
        Self {
            actions: true,
            attachments: true,
            form_scripts: true,
            xfa: true,
            rich_media: true,
            hidden_data: true,
            keep_web_links: true,
            annotations: SanitizeAnnotations::Keep,
        }
    }
}

/// Tally of items removed from a sanitized copy (B3-15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SanitizeReport {
    pub actions: u32,
    pub links: u32,
    pub attachments: u32,
    pub form_scripts: u32,
    pub xfa: u32,
    pub rich_media: u32,
    pub hidden_data: u32,
    pub annotations: u32,
}

/// Arguments of `sanitize_copy` (B3-15): the open document is sanitized according to `options`
/// and written to a file the user chooses. Any other field is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SanitizeArgs {
    pub doc: DocumentId,
    pub options: SanitizeOptions,
}

/// What `sanitize_copy` did (B3-15), for the page to show what was taken out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SanitizeResult {
    #[ts(type = "number")]
    pub bytes: u64,
    pub report: SanitizeReport,
}

/// What a file is that a PDF is made of (B3-03, docs/architecture/create-pdf.md), which tells
/// MuPDF how to read it. The main process decides it from the file's extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum CreateKind {
    /// A picture (PNG, JPEG, GIF, BMP, TIFF, JPEG 2000, JPEG XR): a page of its own. Several
    /// pictures can make one PDF.
    Image,
    /// A web page (HTML) saved as a file: what it links to is not fetched.
    Html,
    /// Plain text, UTF-8 or UTF-16.
    Text,
    Epub,
    Xps,
    Svg,
    /// Word. The three Office kinds are experimental: MuPDF's reading of them is not Office's.
    Docx,
    Xlsx,
    Pptx,
}

impl CreateKind {
    /// Whether MuPDF's reading of this kind is not as good as the program that made it: the page
    /// says so.
    pub fn is_experimental(self) -> bool {
        matches!(self, Self::Docx | Self::Xlsx | Self::Pptx)
    }
}

/// The size of the pages of a blank document (B10-02, #932).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum BlankPageSize {
    A3,
    A4,
    A5,
    Letter,
    Legal,
}

impl BlankPageSize {
    /// The width and height of an upright page, in points: whole ones, as MuPDF has them and as
    /// the A4 pages a text is laid out on are.
    pub fn upright_pt(self) -> (f32, f32) {
        match self {
            Self::A3 => (842.0, 1191.0),
            Self::A4 => (595.0, 842.0),
            Self::A5 => (420.0, 595.0),
            Self::Letter => (612.0, 792.0),
            Self::Legal => (612.0, 1008.0),
        }
    }
}

/// Which way round the pages of a blank document are (B10-02, #932).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum PageOrientation {
    Portrait,
    Landscape,
}

/// A document of blank pages, all alike (B10-02, #932): 1 to `MAX_BLANK_PAGES` of them. Any other
/// field is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BlankDocument {
    pub size: BlankPageSize,
    pub orientation: PageOrientation,
    pub pages: u32,
}

impl BlankDocument {
    /// The width and height of each page, in points.
    pub fn page_size_pt(&self) -> (f32, f32) {
        let (width, height) = self.size.upright_pt();
        match self.orientation {
            PageOrientation::Portrait => (width, height),
            PageOrientation::Landscape => (height, width),
        }
    }
}

/// Argument of `create_pdf` (B3-03, B10-02): what the PDF is made of, never which files, where
/// it goes or what is on the clipboard: the main process asks the user in the system's dialogs,
/// and reads the clipboard itself, once. Any other field is rejected (which serde does for a
/// variant with braces only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "from", rename_all = "camelCase", deny_unknown_fields)]
pub enum CreatePdfArgs {
    /// Files the user picks (B3-03).
    Files {},
    /// Nothing: a document of blank pages.
    Blank { document: BlankDocument },
    /// The picture on the clipboard, or the text when there is no picture.
    Clipboard {},
}

/// What `create_pdf` made (B3-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CreateResult {
    pub pages: u32,
    /// What the PDF was made of (that of the first file, when there are pictures); null for a
    /// blank document.
    pub kind: Option<CreateKind>,
}

/// Arguments of `set_file_recording` (#73): whether an open document's file may be on the recent
/// files list. Any other field is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileRecordingArgs {
    pub doc: DocumentId,
    pub record: bool,
}

/// An entry of the list of files the user marked as sensitive on this computer (B3-05, ADR 0004),
/// valid while the app runs. The mark itself is in each file (the app's document identifier, ADR
/// 0010); the list keeps only that identifier and the file's name, never a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct SensitiveId(pub u32);

/// A file of that list as the frontend sees it: its name when it was marked, or when it was last
/// opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SensitiveFile {
    pub id: SensitiveId,
    /// File name for display only (no directory components).
    pub display_name: String,
    /// The file is open in a tab now: its mark can be taken off there.
    pub open: bool,
}

/// What writing the sensitive mark into the open document's file, or taking it out, would do
/// (B3-05, ADR 0010), asked before the user confirms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum MarkCheck {
    /// It can be written: appended to the end of the file, whose modification time changes.
    Ready,
    /// The document is encrypted: its permissions password is needed first.
    NeedsPassword,
    /// The document is signed: refused, as every check of its signatures would then say it was
    /// changed after signing.
    Signed,
    /// The file is read-only, or its folder cannot be written.
    ReadOnly,
    /// The document has changes not saved yet, or an earlier run left some (B2-13): they would go
    /// into the file too.
    Unsaved,
    /// Another program changed the file after it was opened or saved.
    ChangedOnDisk,
}

/// Whether the window is kept out of screen captures (B3-13, ADR 0023): it is while a tab shows a
/// sensitive document. Windows still draws it on the screen; PrintScreen, the Snipping Tool,
/// recordings and screen sharing get nothing of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum CaptureProtection {
    /// No sensitive document is open: the window can be captured.
    #[default]
    Off,
    /// A sensitive document is open: the window is kept out of captures.
    On,
    /// A sensitive document is open, but Windows would not keep the window out of captures (an
    /// older Windows): the document is shown all the same.
    Failed,
}

/// Arguments of `set_sensitive` (B3-05): mark the open document's file as sensitive, or take the
/// mark out, once the user confirmed. `password` is the permissions password of an encrypted
/// document (ADR 0010); it is not kept. Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SensitiveArgs {
    pub doc: DocumentId,
    pub sensitive: bool,
    pub password: Option<Password>,
}

/// Caller-chosen id used to correlate and cancel a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct RequestId(pub u32);

/// Page size in PDF points (1/72 inch), before any view rotation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PageSize {
    pub width_pt: f32,
    pub height_pt: f32,
}

/// A clockwise rotation in quarter turns: of the view in `render_page`, which never changes the
/// file, or of pages in `Edit::RotatePages`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum Rotation {
    #[default]
    None,
    Cw90,
    Cw180,
    Cw270,
}

impl Rotation {
    pub fn degrees(self) -> u16 {
        match self {
            Rotation::None => 0,
            Rotation::Cw90 => 90,
            Rotation::Cw180 => 180,
            Rotation::Cw270 => 270,
        }
    }

    /// True when width and height swap.
    pub fn is_quarter_turn(self) -> bool {
        matches!(self, Rotation::Cw90 | Rotation::Cw270)
    }
}

/// A point in page space: PDF points, origin at the top-left of the unrotated page, y down.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// An axis-aligned rectangle in page space (see [`Point`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Margins for cropping pages in PDF points, measured in from the top, right, bottom, and left
/// edges of each page as it is shown (B6-04).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
pub struct CropMargins {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// A quadrilateral in page space, used for text that may be rotated.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
pub struct Quad {
    pub ul: Point,
    pub ur: Point,
    pub ll: Point,
    pub lr: Point,
}

/// A colour of red, green and blue, each from 0 to 255 (text boxes, B2-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Where the lines of a text box are set (B2-28, ADR 0018).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// How a text box sets its words (B2-28, ADR 0018): the part of the choice that does not need the
/// font again. Bold and italic are not here: they are other fonts of the family
/// (`FontInfo::bold` and `italic`), chosen with the words.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TextBoxStyle {
    /// In points: `MIN_TEXT_BOX_SIZE` to `MAX_TEXT_BOX_SIZE`.
    pub size: f32,
    pub color: Rgb,
    pub align: TextAlign,
}

/// Why a font cannot be used for a text box (B2-28, ADR 0018): the first version sets text in
/// TrueType outlines only, in fonts whose licence lets them be embedded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FontRefusal {
    /// The bytes are not a font the worker can read and cut.
    NotAFont,
    /// OpenType with CFF outlines, or a font without outlines of its own.
    NotTrueType,
    /// A variable font.
    Variable,
    /// A colour font (colour layers, bitmaps or SVG).
    Colour,
    /// Its licence (OS/2 `fsType`) forbids embedding it, or cutting it.
    NotEmbeddable,
    /// It has no glyph for a character of the text.
    MissingGlyphs,
}

/// The words of a text box, set in a font and cut to a subset of it, as the main process keeps
/// them for an open document (B2-28, ADR 0018): named by this number in edits, as a picture of a
/// stamp is. The page asks for one with `prepare_text_box` and then puts it in a box with
/// `Edit::AddTextBox`; undo, redo and the crash recovery journal make the edit again from what is
/// kept, without the font file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct TextBoxModelId(pub u32);

/// Arguments of `prepare_text_box` (B2-28): the words and the font to set them in, never a path.
/// Any other field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrepareTextBoxArgs {
    pub doc: DocumentId,
    /// Not empty, at most `MAX_TEXT_BOX_BYTES`; lines are broken at `\n`.
    pub text: String,
    /// A font of the list `get_fonts` gave.
    pub font: FontId,
}

/// What `prepare_text_box` tells of the words it prepared (B2-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PreparedTextBox {
    /// The number to put them in a box with.
    pub model: TextBoxModelId,
    /// The font's licence lets a document with it be viewed and printed only: the page says so.
    pub view_only: bool,
    /// The distance between two lines, in thousandths of the font size (matches `TextBoxModel::step`).
    pub line_step: i32,
}

/// Kinds of active content or remote references found in a document (MVP-11).
/// None of them is ever executed or followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FindingKind {
    JavaScript,
    OpenAction,
    AdditionalActions,
    Launch,
    SubmitForm,
    ImportData,
    RemoteGoTo,
    EmbeddedGoTo,
    RemoteFileSpec,
    UncReference,
    Xfa,
    RichMedia,
    EmbeddedFile,
}

impl FindingKind {
    pub const ALL: [FindingKind; 13] = [
        FindingKind::JavaScript,
        FindingKind::OpenAction,
        FindingKind::AdditionalActions,
        FindingKind::Launch,
        FindingKind::SubmitForm,
        FindingKind::ImportData,
        FindingKind::RemoteGoTo,
        FindingKind::EmbeddedGoTo,
        FindingKind::RemoteFileSpec,
        FindingKind::UncReference,
        FindingKind::Xfa,
        FindingKind::RichMedia,
        FindingKind::EmbeddedFile,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SecurityFinding {
    pub kind: FindingKind,
    pub count: u32,
}

/// Result of the worker's active-content scan. Each kind appears at most once.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SecurityReport {
    pub findings: Vec<SecurityFinding>,
    /// False when the scan hit its time or size budget before finishing.
    pub scan_complete: bool,
    /// The `http` and `https` addresses of remote references (`/FS /URL` file specifications,
    /// and `GoToR` to a URL), exactly as the PDF has them (hidden characters included, as for
    /// links), each once, at most `MAX_REMOTE_ADDRESSES` (B3-08). They are never loaded; the user
    /// may open one in the browser after confirming it (ADR 0022), named by its position here.
    pub remote_addresses: Vec<String>,
}

/// What the document's author allows (MVP-19). An encrypted PDF can forbid copying its text and
/// printing it; the app obeys, as Adobe Acrobat does. An unencrypted document allows everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DocumentPermissions {
    pub copy: bool,
    pub print: bool,
    /// Printing at full quality; without it only a low-resolution image is printed.
    pub print_high_quality: bool,
    /// Changing the document (`/P` bit 4).
    pub modify: bool,
    /// Inserting, deleting and rotating pages (`/P` bit 11, or bit 4 before revision 3).
    pub assemble: bool,
    /// Adding, changing and removing annotations (`/P` bit 6, B2-07).
    pub annotate: bool,
    /// Filling in form fields (`/P` bit 9, or bit 6 which covers annotations and forms, B2-09).
    pub fill_forms: bool,
}

impl DocumentPermissions {
    pub const ALL: Self = Self {
        copy: true,
        print: true,
        print_high_quality: true,
        modify: true,
        assemble: true,
        annotate: true,
        fill_forms: true,
    };
}

/// The signatures of an open document, as far as they could be looked at (B2-14, ADR 0014).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SignatureReport {
    /// One entry for each signature field that has a signature, in the order of the form.
    pub signatures: Vec<SignatureInfo>,
    /// The document has more signature fields than were looked at (`MAX_SIGNATURES`).
    pub truncated: bool,
    /// The document's Catalog has `/Perms /DocMDP`, even when no form field points to it (B9-03).
    #[serde(default)]
    pub has_doc_mdp: bool,
}

/// What verifying one signature of an open document found (B2-14, ADR 0014). It is checked
/// offline: that a signature holds says the signed bytes are as the signer left them, never that
/// the signer is who they say (see `signer_trusted`), and nothing is asked of any server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SignatureInfo {
    pub status: SignatureStatus,
    /// The signer's certificate chains to a root Windows trusts, with what Windows has on this
    /// computer (nothing is fetched; whether it was revoked is not checked). Only meaningful for
    /// a signature that holds (`valid`, `changedAfterSigning`).
    pub signer_trusted: bool,
    /// Why the signature could not be verified (`unverifiable`).
    pub reason: Option<UnverifiableReason>,
    /// The signature field's name, as the file gives it; display only.
    pub field_name: Option<String>,
    /// Who signed, as the certificate names them. Only for a signature that holds.
    pub signer: Option<String>,
    /// When the signer says they signed, as text ("2026-09-24 12:00:00 UTC+08:00"). Only the
    /// signer's own claim: nothing vouches for the time (there is no time stamp, RFC 3161).
    pub claimed_time: Option<String>,
    /// A signature that certifies the document says what may still be changed in it (DocMDP).
    pub certification: Option<Certification>,
}

/// Whether a signature holds (B2-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum SignatureStatus {
    /// The signature holds, and the file ends where the signature's range does: nothing was
    /// changed after.
    Valid,
    /// The signature holds for what was signed, but the file has more after that: it was changed
    /// (or other signatures were added) after.
    ChangedAfterSigning,
    /// The signature does not hold: the signed bytes were changed, or the signature does not fit
    /// the file.
    Invalid,
    /// It could not be verified: `reason` says why.
    Unverifiable,
}

/// Why a signature could not be verified (B2-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum UnverifiableReason {
    /// A kind of signature the app does not verify (an old format, a document time stamp).
    UnsupportedFormat,
    /// It uses an algorithm this computer's Windows does not know.
    UnsupportedAlgorithm,
    /// It is larger than the app looks at.
    TooLarge,
    /// This computer cannot verify signatures (not Windows).
    NotAvailable,
}

/// What a certifying signature allows to be changed after it (DocMDP, B2-14, B9-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum Certification {
    /// Nothing (`/P` 1).
    NoChanges,
    /// Filling in forms and signing (`/P` 2).
    FillForms,
    /// Filling in forms, signing and commenting (`/P` 3).
    FillFormsAndAnnotate,
}

impl Certification {
    /// The DocMDP `/TransformParams /P` integer (ISO 32000-2 §12.8.2.2): 1, 2 or 3.
    pub const fn pdf_permission(self) -> u8 {
        match self {
            Self::NoChanges => 1,
            Self::FillForms => 2,
            Self::FillFormsAndAnnotate => 3,
        }
    }
}

/// Why an empty signature field already in the document cannot be signed into in this version
/// (B9-02, #902).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum SignatureFieldProblem {
    /// The field has a `/Lock` dictionary (FieldMDP: locks other fields on signing).
    FieldLock,
    /// The field has a `/SV` dictionary (seed value restricting how it may be signed).
    SeedValue,
    /// The field has more than one widget annotation.
    MultipleWidgets,
}

/// An unsigned signature field (`/FT /Sig`, no `/V`) already in the document (B9-02, #902).
/// The page receives its number (`field`), cleaned full name, 0-based page index, whether it is
/// visible on the page, and why it cannot be signed into if it cannot. When signing, the worker
/// re-validates `field` from the file and never trusts anything else sent back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EmptySignatureField {
    /// The field dictionary's PDF object number (> 0).
    pub field: u32,
    /// Full field name (joined with `.` from ancestors' `/T`), cleaned display text, up to
    /// `MAX_SIGNATURE_TEXT_BYTES` bytes.
    pub name: String,
    /// 0-based page index of the field's widget.
    pub page_index: u32,
    /// Whether the widget is visible on the page (not hidden/invisible/no-view and has positive
    /// area).
    pub visible: bool,
    /// Why this field cannot be signed into in this version; `None` if it can be.
    pub problem: Option<SignatureFieldProblem>,
}

/// Why a document that can be signed cannot be certified (DocMDP, B9-03, ISO 32000-2 §12.8.2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum CertifyRefusal {
    /// The document already has at least one signed signature field (`/V`): a certifying signature
    /// must be the first signature in the document.
    AlreadySigned,
    /// The form has more fields than are looked at: one of them may have a signature.
    TooManyFields,
    /// The document's Catalog already has `/Perms /DocMDP`: the document is already certified.
    AlreadyCertified,
}

/// Whether the document shown can be signed (B3-06, B9-02, B9-03, ADR 0020,
/// docs/architecture/signing.md): asked when the dialog opens. The first reason it cannot be, or
/// that it can, together with any empty signature fields already in the document and whether it
/// can also be certified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SignCheck {
    /// It can be: the signed copy is a file of its own. `fields` lists empty signature fields
    /// already in the document, ordered by page then top-to-bottom. `cannot_certify` is `None` when
    /// the document can also be certified (no signed field and no `/Perms /DocMDP`), or explains
    /// why the "certify document" option is disabled.
    #[serde(rename_all = "camelCase")]
    Ready {
        fields: Vec<EmptySignatureField>,
        cannot_certify: Option<CertifyRefusal>,
    },
    /// The document is encrypted: not signed in this version.
    Encrypted,
    /// The document has changes not saved yet, or an earlier run left some (B2-13): what is
    /// signed is the file, which does not have them.
    Unsaved,
    /// A certifying signature of the document allows no change, not even another signature
    /// (DocMDP `/P` 1).
    Certified,
}

/// A corner of a page, as the page is shown (B3-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum PageCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Where a signature goes (B3-06, B9-02): a new visible signature box in a corner of a page, or
/// an existing empty signature field already in the document. `SignArgs::place` being `None`
/// means a new invisible signature (seen on no page).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum SignaturePlace {
    /// A new visible signature box with the signer, the date and the reason, in a corner of a
    /// page, with an optional saved signature picture (B7-09).
    #[serde(rename_all = "camelCase")]
    Corner {
        page_index: u32,
        corner: PageCorner,
        /// Optional saved signature image (B6-02, #744); allowed only for visible signatures.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        signature_image: Option<SignatureImageId>,
    },
    /// An existing empty signature field already in the document (B9-02, #902). The worker
    /// re-validates `field` from the file; if the field is hidden or has no area, it is signed
    /// invisibly without an appearance.
    #[serde(rename_all = "camelCase")]
    Field {
        /// The field dictionary's PDF object number (> 0).
        field: u32,
        /// Optional saved signature image (B6-02, #744) for visible existing fields.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        signature_image: Option<SignatureImageId>,
    },
}

impl SignaturePlace {
    /// The chosen saved signature picture, if any.
    pub fn signature_image(&self) -> Option<SignatureImageId> {
        match *self {
            Self::Corner {
                signature_image, ..
            }
            | Self::Field {
                signature_image, ..
            } => signature_image,
        }
    }
}

/// The certificate file chosen for signing (B3-06, ADR 0020): its number and its name, for
/// display. The main process keeps the file; the page never gets its path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SigningFile {
    pub file: u32,
    pub name: String,
}

/// A certificate of the user's own store (the current user's "Personal" store) with a private
/// key, in Windows or on a smart card (B3-06, ADR 0020): what the signing dialog lists. The page
/// gets its number and what to show; the main process keeps the certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct StoreCertificate {
    /// Its number in the list given last; a list given again numbers them anew.
    pub certificate: u32,
    /// Whom it names: the common name of its subject, or the name Windows shows for it.
    pub subject: String,
    /// Who issued it, named the same way.
    pub issuer: String,
    /// The last day it is valid, in UTC.
    pub expires: CertificateDate,
    /// Why it cannot sign; none: it can.
    pub problem: Option<CertificateProblem>,
    /// Whether this certificate was the one used last to sign (B9-04, ADR 0020).
    pub last_used: bool,
}

/// A day of a certificate's validity (B3-06), in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CertificateDate {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

/// Why a certificate of the user's store cannot sign (B3-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum CertificateProblem {
    Expired,
    NotYetValid,
    /// Its key usage leaves out signatures.
    NotForSigning,
}

/// What signs (B3-06, ADR 0020): a certificate file with its password, or a certificate of the
/// user's store, whose key stays in Windows or on its smart card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SigningKey {
    File(SigningFileKey),
    Store(SigningStoreKey),
}

/// The certificate file chosen last (`SigningFile::file`), and its password: it goes to Windows
/// once, and is wiped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SigningFileKey {
    pub file: u32,
    pub password: Password,
}

/// A certificate of the list given last (`StoreCertificate::certificate`). Windows, or the
/// card's own software, asks for its PIN if it has one; the app never sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SigningStoreKey {
    pub certificate: u32,
}

/// Arguments of `sign_document` (B3-06, B9-03, ADR 0020).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignArgs {
    pub doc: DocumentId,
    pub key: SigningKey,
    /// Where a visible signature goes; none: the signature is seen on no page.
    pub place: Option<SignaturePlace>,
    /// Why the document is signed, as the signer says; none: not said.
    pub reason: Option<String>,
    /// The computer's time zone, in minutes east of UTC, for the time the signature gives.
    pub utc_offset_minutes: i16,
    /// Certify the document with this DocMDP permission level (`/P` 1, 2 or 3; B9-03,
    /// ISO 32000-2 §12.8.2.2); none: an ordinary approval signature.
    #[serde(default)]
    pub certify: Option<Certification>,
}

/// What `sign_document` did (B3-06): the name of the signed copy, which opens in a tab of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SignResult {
    pub name: String,
}

/// An open document as the frontend sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DocumentInfo {
    pub doc: DocumentId,
    /// File name for display only (no directory components).
    pub display_name: String,
    /// One entry per page; the page count is `pages.length`.
    pub pages: Vec<PageSize>,
    pub has_outline: bool,
    /// The document has a form (fields to fill in, B2-09), which flattening has not turned into
    /// page content.
    pub has_form: bool,
    pub security: SecurityReport,
    pub permissions: DocumentPermissions,
    /// Changed since it was opened or last saved (B2-02): the file does not have the changes yet.
    pub unsaved: bool,
    /// Encrypted (MVP-16): it has no privacy export (B2-03).
    pub encrypted: bool,
    /// An edit made since the file was last written can be undone (B2-05, ADR 0013). A document
    /// opened with a password asks for it again to undo: it is not kept (MVP-16, #94).
    pub can_undo: bool,
    /// An edit that was undone can be made again.
    pub can_redo: bool,
    /// Unsaved changes an earlier run of the app left for this file (B2-13, ADR 0013).
    pub recovery: Recovery,
    /// A password is remembered for this file (B2-25, ADR 0017): it can be forgotten.
    pub password_remembered: bool,
    /// The file was opened with the remembered password, without the user typing one.
    pub password_recalled: bool,
    /// The file is marked as sensitive (B3-05, ADR 0004): it carries the app's document identifier
    /// (ADR 0010). Text copied from it stays out of Windows' clipboard history and cloud
    /// clipboard, and the file is not on the recent files list.
    pub sensitive: bool,
    /// Page labels defined by the document (/PageLabels, B5-07).
    pub page_labels: Option<Vec<String>>,
    /// Number of OCG layers hidden by default when the document opened (B5-05, Issue #442).
    pub hidden_layer_count: u32,
    /// True when inspecting `/OCProperties` hit `MAX_LAYER_OCG_INSPECT` or the nesting depth
    /// bound, so `hidden_layer_count` may be a lower bound (B5-05, Issue #442).
    pub hidden_layers_truncated: bool,
}

/// The UI kind of one entry in a document's layer list (B5-05, Issue #442).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum LayerEntryKind {
    /// A heading from a string in `/Order`; cannot be toggled.
    Label,
    /// A layer that turns on and off independently.
    Checkbox,
    /// A layer in one of the configuration's `/RBGroups`: turning it on turns others in its group off.
    Radiobox,
}

/// One entry in the document's layer configuration UI (B5-05, Issue #442).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LayerEntry {
    /// Zero-based index in MuPDF's layer configuration UI, passed back to `toggle_layer`.
    pub index: u32,
    /// Cleaned display name (control and invisible formatting characters removed, bounded to
    /// `MAX_LAYER_NAME_CHARS`). Empty when the PDF provides no name.
    pub name: String,
    /// Nesting depth in `/Order` (0 at top level, bounded to `MAX_LAYER_DEPTH`).
    pub depth: u32,
    /// Label, checkbox, or radio button.
    pub kind: LayerEntryKind,
    /// Whether the layer is currently shown (always `false` for a label).
    pub visible: bool,
    /// Whether the entry is locked in `/Locked` (always `true` for a label): toggling does nothing.
    pub locked: bool,
}

/// The document's layers as listed for the sidebar panel (B5-05, Issue #442).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LayersResult {
    /// Entries from the default configuration's `/Order`, up to `MAX_LAYERS`.
    pub entries: Vec<LayerEntry>,
    /// True when `/Order` had more than `MAX_LAYERS` entries (extra entries omitted).
    pub truncated: bool,
    /// Number of OCGs hidden by default in `/OCProperties` that do not appear in `/Order`.
    pub unlisted_hidden_count: u32,
    /// True when inspecting `/OCProperties` hit `MAX_LAYER_OCG_INSPECT` or the nesting depth
    /// bound, so `unlisted_hidden_count` may be a lower bound.
    pub scan_truncated: bool,
}

/// Arguments of `toggle_layer` (B5-05, Issue #442).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToggleLayerArgs {
    pub doc: DocumentId,
    /// Zero-based index into MuPDF's layer configuration UI (`0..MAX_LAYERS`).
    pub index: u32,
}

/// Opaque handle for one scanned page in the active scan session (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct ScanPageId(pub u32);

/// Scanner paper source (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ScanSource {
    Flatbed,
    Feeder,
    Duplex,
}

/// Scanner color mode (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ScanColorMode {
    Color,
    Grayscale,
    Bw,
}

/// Scanner page size (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ScanPaperSize {
    A4,
    Letter,
    Legal,
    Max,
}

impl ScanPaperSize {
    /// Physical page size in inches `(width, height)`. `Max` falls back to A4 when the scanner
    /// does not report bed/feeder bounds.
    pub fn inches(self, max_milli_in: Option<(u32, u32)>) -> (f64, f64) {
        match self {
            Self::A4 => (210.0 / 25.4, 297.0 / 25.4),
            Self::Letter => (8.5, 11.0),
            Self::Legal => (8.5, 14.0),
            Self::Max => match max_milli_in {
                Some((w, h)) if w > 0 && h > 0 => (f64::from(w) / 1000.0, f64::from(h) / 1000.0),
                _ => (210.0 / 25.4, 297.0 / 25.4),
            },
        }
    }
}

/// Whether a scanner communicates locally or over the local network through Windows' WIA service
/// (B7-07, #689, ADR 0031, POC #758).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ScanTransport {
    /// Local device (e.g. USB).
    Local,
    /// Network scanner (WSD or network server): Windows' scan service handles the LAN connection.
    Network,
    /// eSCL device: WIA 2.0 properties do not distinguish IPP-USB from LAN eSCL.
    MayBeNetwork,
}

/// Capabilities reported for one source (flatbed, feeder, or duplex) of a WIA scanner (B7-07).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScanSourceCaps {
    pub source: ScanSource,
    /// Supported resolutions in DPI, sorted ascending.
    pub resolutions: Vec<u32>,
    /// Supported color modes.
    pub color_modes: Vec<ScanColorMode>,
    /// True when the source supports a compressed raster transfer format (JPEG); false when only
    /// uncompressed raster formats (BMP/TIFF) are available.
    pub supports_compressed: bool,
    /// Maximum horizontal scan extent in thousandths of an inch, if reported by the driver.
    pub max_width_milli_in: Option<u32>,
    /// Maximum vertical scan extent in thousandths of an inch, if reported by the driver.
    pub max_height_milli_in: Option<u32>,
}

/// One WIA scanner reported by `scan_list_devices` (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScanDevice {
    /// Opaque WIA device identifier (never a filesystem URI or location).
    pub id: String,
    /// Cleaned display name of the scanner.
    pub name: String,
    /// Cleaned manufacturer string, or empty if unknown.
    pub manufacturer: String,
    pub transport: ScanTransport,
    pub sources: Vec<ScanSourceCaps>,
    /// True while a previously cancelled or timed-out hardware transfer on this device is still
    /// draining in the background.
    pub busy: bool,
}

/// Categorised failure reported by the scanner subsystem (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ScanErrorKind {
    NoDevices,
    ServiceUnavailable,
    DeviceOffline,
    DeviceBusy,
    PaperEmpty,
    PaperJam,
    CoverOpen,
    CommunicationError,
    PageTooLarge,
    BufferFull,
    TooManyPages,
    Timeout,
    Cancelled,
    DecodeFailed,
    UnsupportedSettings,
    DeviceError,
}

/// Outcome of `scan_list_devices` (B7-07, #689).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScanListResult {
    pub devices: Vec<ScanDevice>,
    pub error: Option<ScanErrorKind>,
}

/// Arguments of `scan_start` (B7-07, #689, ADR 0031). Any unknown field is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScanStartArgs {
    pub device_id: String,
    pub source: ScanSource,
    pub color_mode: ScanColorMode,
    pub dpi: u32,
    pub paper_size: ScanPaperSize,
}

/// Summary and worker-rendered PNG thumbnail of one scanned page (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScanPageInfo {
    pub id: ScanPageId,
    pub width_pt: f32,
    pub height_pt: f32,
    pub rotation: Rotation,
    pub thumbnail_width: u32,
    pub thumbnail_height: u32,
    /// PNG thumbnail bytes produced by the sandboxed scan worker.
    pub thumbnail_png: Vec<u8>,
}

/// Arguments of `scan_remove_page` (B7-07, #689).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScanPageRemoveArgs {
    pub page: ScanPageId,
}

/// Arguments of `scan_rotate_page` (B7-07, #689).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScanPageRotateArgs {
    pub page: ScanPageId,
    /// Clockwise turn to add to the page's current rotation.
    pub by: Rotation,
}

/// Arguments of `scan_move_page` (B7-07, #689).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScanPageMoveArgs {
    pub page: ScanPageId,
    /// 0-based destination index in the current list of scanned pages.
    pub to_index: u32,
}

/// Progress and page events streamed over `scan_start`'s channel (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ScanEvent {
    #[serde(rename_all = "camelCase")]
    Progress {
        page_number: u32,
        percent: u8,
    },
    #[serde(rename_all = "camelCase")]
    PageAdded {
        page: ScanPageInfo,
    },
    #[serde(rename_all = "camelCase")]
    PageFailed {
        page_number: u32,
        reason: ScanErrorKind,
    },
    #[serde(rename_all = "camelCase")]
    Finished {
        added: u32,
    },
    #[serde(rename_all = "camelCase")]
    Failed {
        reason: ScanErrorKind,
    },
    Cancelled,
}

/// Result of `scan_create_pdf` (B7-07, #689, ADR 0031).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScanCreateResult {
    pub pages: u32,
}

/// Returns whether a scan combination `(dpi, color_mode, paper_size)` fits within
/// `MAX_SCAN_PAGE_BYTES` (64 MiB) and the 64-megapixel decode limit (B7-07, #689, POC #758).
///
/// For devices that only transfer uncompressed raster formats (BMP/TIFF), combinations whose
/// uncompressed bitmap size exceeds 64 MiB (such as 600 dpi color A4 at ~99.6 MiB) are rejected.
/// Actual bytes written to the `IStream` are always hard-capped at `MAX_SCAN_PAGE_BYTES` as well.
pub fn scan_combination_fits_limit(
    dpi: u32,
    color_mode: ScanColorMode,
    paper_size: ScanPaperSize,
    supports_compressed: bool,
    max_milli_in: Option<(u32, u32)>,
) -> bool {
    use crate::limits::{MAX_SCAN_DPI, MAX_SCAN_PAGE_BYTES, MIN_SCAN_DPI};
    if !(MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&dpi) {
        return false;
    }
    let (w_in, h_in) = paper_size.inches(max_milli_in);
    let width_px = (w_in * f64::from(dpi)).ceil() as u64;
    let height_px = (h_in * f64::from(dpi)).ceil() as u64;
    if width_px == 0 || height_px == 0 || width_px > 65_535 || height_px > 65_535 {
        return false;
    }
    if width_px.saturating_mul(height_px) > 64_000_000 {
        return false;
    }
    if supports_compressed {
        return true;
    }
    let bpp: u64 = match color_mode {
        ScanColorMode::Color => 24,
        // Conservative 8 bpp for B&W because eSCL drivers silently output 8-bpp palette BMP.
        ScanColorMode::Grayscale | ScanColorMode::Bw => 8,
    };
    let stride = width_px.saturating_mul(bpp).saturating_add(31) / 32 * 4;
    let bmp_bytes = stride.saturating_mul(height_px).saturating_add(1078);
    bmp_bytes <= MAX_SCAN_PAGE_BYTES as u64
}

/// Changes to a file that an earlier run of the app made but neither saved nor discarded: it
/// ended first (B2-13, ADR 0013). They are kept in the app's local data folder until the user
/// answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum Recovery {
    /// There are none, or the user has answered.
    None,
    /// They can be made again (`recover_edits`): the file is as it was when they were made.
    Available,
    /// Some can be made again: the others put the pages of another file into the document, or
    /// came after that, and the journal cannot keep another file (B2-06).
    Partial,
    /// None can be made again, for the same reason.
    Lost,
    /// Another program changed the file since: they cannot be made on it any more.
    Stale,
}

/// Arguments of the `render_page` command.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenderPageArgs {
    pub request: RequestId,
    pub doc: DocumentId,
    pub page_index: u32,
    /// 1.0 = one PDF point per pixel. Includes the device pixel ratio.
    pub scale: f32,
    pub rotation: Rotation,
    /// Only this part of the page (B3-09), at `scale` exactly; without it, the whole page, at a
    /// lower scale if it does not fit the raster limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub region: Option<RasterRegion>,
    /// Draws only page contents and form widgets, leaving out annotations (B7-08).
    /// Only allowed together with `region`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub without_annotations: bool,
}

/// A rectangle of a page's raster, in pixels from its top left corner (B3-09): the page at a
/// render scale and rotation, of which only this part is drawn, for zooming far in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RasterRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Actions that are recognised but never performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum BlockedAction {
    Launch,
    RemoteGoTo,
    EmbeddedGoTo,
    JavaScript,
    SubmitForm,
    ImportData,
    /// A `file:` URI on this computer.
    LocalFile,
    /// A UNC path (`\\server\share`), `smb:` or `file://server`: on Windows, following it can
    /// send the user's account hash to that server.
    NetworkShare,
    Other,
}

/// Where a link or outline item points.
///
/// Serialized with a `kind` tag in JSON (for the frontend), but externally tagged in binary
/// formats: postcard, used between the main process and the worker, cannot decode internally
/// tagged enums. See [`link_target_serde`].
#[derive(Debug, Clone, PartialEq, TS)]
#[ts(tag = "kind", rename_all = "camelCase")]
pub enum LinkTarget {
    /// A page in the same document; `x`/`y` are page-space coordinates when specified.
    #[ts(rename_all = "camelCase")]
    Page {
        page_index: u32,
        x: Option<f32>,
        y: Option<f32>,
    },
    /// An external `http`, `https` or `mailto` URI, exactly as the PDF has it (hidden characters
    /// included, so that the confirmation can show them). Opening it requires confirmation and
    /// goes through the main process by link id (MVP-12); the frontend never opens URIs itself.
    Uri { uri: String },
    /// A recognised action that is blocked. `target` is PDF-provided text for display only.
    Blocked {
        action: BlockedAction,
        target: Option<String>,
    },
}

/// Chooses the representation of [`LinkTarget`] by format: tagged for human-readable formats
/// (JSON to the frontend), externally tagged otherwise (postcard to and from the worker).
mod link_target_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{BlockedAction, LinkTarget};

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase")]
    enum Tagged {
        #[serde(rename_all = "camelCase")]
        Page {
            page_index: u32,
            x: Option<f32>,
            y: Option<f32>,
        },
        Uri {
            uri: String,
        },
        Blocked {
            action: BlockedAction,
            target: Option<String>,
        },
    }

    #[derive(Serialize, Deserialize)]
    enum Compact {
        Page {
            page_index: u32,
            x: Option<f32>,
            y: Option<f32>,
        },
        Uri {
            uri: String,
        },
        Blocked {
            action: BlockedAction,
            target: Option<String>,
        },
    }

    macro_rules! convert {
        ($from:ident => $to:ident) => {
            impl From<$from> for $to {
                fn from(target: $from) -> Self {
                    match target {
                        $from::Page { page_index, x, y } => $to::Page { page_index, x, y },
                        $from::Uri { uri } => $to::Uri { uri },
                        $from::Blocked { action, target } => $to::Blocked { action, target },
                    }
                }
            }
        };
    }
    convert!(LinkTarget => Tagged);
    convert!(LinkTarget => Compact);
    convert!(Tagged => LinkTarget);
    convert!(Compact => LinkTarget);

    impl Serialize for LinkTarget {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                Tagged::from(self.clone()).serialize(serializer)
            } else {
                Compact::from(self.clone()).serialize(serializer)
            }
        }
    }

    impl<'de> Deserialize<'de> for LinkTarget {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                Tagged::deserialize(deserializer).map(Into::into)
            } else {
                Compact::deserialize(deserializer).map(Into::into)
            }
        }
    }
}

/// Where a newly added or retargeted link points to (B6-03, Issue #588).
///
/// Handled like [`LinkTarget`]: postcard cannot deserialize internally tagged enums.
/// See [`new_link_target_serde`].
#[derive(Debug, Clone, PartialEq, Eq, TS)]
#[ts(tag = "kind", rename_all = "camelCase")]
pub enum NewLinkTarget {
    /// A page in the same document (0-based).
    Page { page: u32 },
    /// An external web or email address (`http`, `https` or `mailto`).
    Uri { uri: String },
}

mod new_link_target_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::NewLinkTarget;

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase")]
    enum Tagged {
        Page { page: u32 },
        Uri { uri: String },
    }

    #[derive(Serialize, Deserialize)]
    enum Compact {
        Page { page: u32 },
        Uri { uri: String },
    }

    macro_rules! convert {
        ($from:ident => $to:ident) => {
            impl From<$from> for $to {
                fn from(target: $from) -> Self {
                    match target {
                        $from::Page { page } => $to::Page { page },
                        $from::Uri { uri } => $to::Uri { uri },
                    }
                }
            }
        };
    }
    convert!(NewLinkTarget => Tagged);
    convert!(NewLinkTarget => Compact);
    convert!(Tagged => NewLinkTarget);
    convert!(Compact => NewLinkTarget);

    impl Serialize for NewLinkTarget {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                Tagged::from(self.clone()).serialize(serializer)
            } else {
                Compact::from(self.clone()).serialize(serializer)
            }
        }
    }

    impl<'de> Deserialize<'de> for NewLinkTarget {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                Tagged::deserialize(deserializer).map(Into::into)
            } else {
                Compact::deserialize(deserializer).map(Into::into)
            }
        }
    }
}

/// Identifies a link reported by the worker, so the main process can look it up later
/// instead of trusting a URI string sent back by the frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LinkId {
    pub page_index: u32,
    pub index: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct PageLink {
    pub id: LinkId,
    pub rect: Rect,
    pub target: LinkTarget,
}

/// Arguments of `describe_link` and `open_link` (MVP-12): a link the worker reported, by id.
/// There is deliberately no field for a URI; any other field is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkArgs {
    pub doc: DocumentId,
    pub link: LinkId,
}

/// Arguments of `describe_outline_link` and `open_outline_link` (#49): an outline item by its
/// position in the outline the worker reported (`OutlineResult::items`), never a URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutlineLinkArgs {
    pub doc: DocumentId,
    pub item: u32,
}

/// Arguments of `describe_remote_address` and `open_remote_address` (B3-08, ADR 0022): a remote
/// reference by its position in the document's `SecurityReport::remote_addresses`, never a URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteAddressArgs {
    pub doc: DocumentId,
    pub index: u32,
}

/// What the confirmation shows about a web link before it is opened (MVP-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LinkPreview {
    /// The URI exactly as the PDF has it; the frontend writes out its hidden characters.
    pub uri: String,
    /// What the system is given when the user opens it: ASCII only, the host in punycode and
    /// everything else percent-encoded. Also what "copy link" copies.
    pub opens: String,
    /// The site the browser will contact, as it reads. For mailto, every recipient's mail domain
    /// in order, without repeats, joined by ", " (#610).
    pub host: Option<String>,
    /// The host's ASCII (punycode) form when it differs from `host`: an internationalised
    /// name, which may imitate another one.
    pub ascii_host: Option<String>,
}

/// One outline entry, in pre-order; `depth` 0 is the top level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct OutlineItem {
    pub id: BookmarkId,
    pub title: String,
    pub depth: u16,
    pub target: Option<LinkTarget>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
pub struct OutlineResult {
    pub items: Vec<OutlineItem>,
    /// True when the outline exceeded the item or depth limit and was cut short.
    pub truncated: bool,
}

/// Arguments of the `search` command. Results arrive on a Tauri channel as [`SearchEvent`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchArgs {
    pub request: RequestId,
    pub doc: DocumentId,
    pub query: String,
    pub case_sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct SearchHit {
    pub quads: Vec<Quad>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SearchEvent {
    #[serde(rename_all = "camelCase")]
    Hits {
        page_index: u32,
        hits: Vec<SearchHit>,
    },
    #[serde(rename_all = "camelCase")]
    Progress { pages_searched: u32 },
    /// `no_text_layer`: no page had any text, so the document needs OCR to be searchable.
    #[serde(rename_all = "camelCase")]
    Done {
        total_hits: u32,
        truncated: bool,
        no_text_layer: bool,
    },
}

/// A document of the text index in the results of a search of it (B3-21, ADR 0026), valid until
/// the next search. The main process keeps the document's path; the frontend only ever gets this
/// number and the file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct IndexEntryId(pub u32);

/// Arguments of the `search_text_index` command: the documents of the text index are searched for
/// `query`, matched as in one document. Results arrive on a Tauri channel as
/// [`IndexSearchEvent`]s; `cancel` with `request` stops the search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IndexSearchArgs {
    pub request: RequestId,
    pub query: String,
    pub case_sensitive: bool,
}

/// Where a hit is on its page: some text before it, the words found, and some text after it, as
/// plain display text. The text around is cut to `LIMITS.maxIndexSnippetChars` characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct IndexSnippet {
    pub before: String,
    pub matched: String,
    pub after: String,
}

/// A page of a document of the text index with hits: how many, and the first of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct IndexPageHits {
    pub page_index: u32,
    pub hits: u32,
    pub snippet: IndexSnippet,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IndexSearchEvent {
    /// A document with hits, the documents opened last first. No path: only the file name.
    #[serde(rename_all = "camelCase")]
    Found {
        entry: IndexEntryId,
        display_name: String,
        /// Hits in the whole document, at most `LIMITS.maxSearchHits`.
        total_hits: u32,
        /// The first pages with hits, in page order, at most `LIMITS.maxIndexPagesPerDocument`.
        pages: Vec<IndexPageHits>,
        /// How many pages have hits, the ones not listed too.
        pages_with_hits: u32,
        /// Only the first pages of the document are in the index (it has more text than the
        /// index keeps of one document), or not all of them are there yet.
        partial: bool,
    },
    /// The search is over: `documents` were searched, and `found` had hits.
    #[serde(rename_all = "camelCase")]
    Done { documents: u32, found: u32 },
}

/// Arguments of `open_indexed_document`: the document of a result of the last search of the
/// text index. The page to show is the frontend's to go to once the tab has the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenIndexedArgs {
    pub entry: IndexEntryId,
}

/// What the text index keeps on this computer (B3-21), for the settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TextIndexStatus {
    pub documents: u32,
    /// Encrypted, on disk.
    #[ts(type = "number")]
    pub bytes: u64,
}

/// One page's text for selecting and copying (MVP-15): its lines in reading order, from the
/// same text layer that search looks at.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
pub struct PageText {
    pub lines: Vec<TextLine>,
    /// The page had more than `LIMITS.maxPageTextChars` characters; the rest was left out.
    pub truncated: bool,
    /// The page has no text of its own: this was recognised from its picture (OCR, B2-10), and
    /// may be wrong.
    pub recognised: bool,
}

/// A line of text in page space. Its characters sit side by side from the quad's `ul` towards
/// `ur` (the writing direction, which need not be horizontal), and the line reaches from `ul`
/// to `ll` across.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct TextLine {
    /// Plain text: every kind of whitespace is a space, and there are no control or invisible
    /// formatting characters (they could hide or reorder what is pasted).
    pub text: String,
    pub quad: Quad,
    /// Where each character of `text` (a Unicode scalar value) starts, in points from `ul`
    /// towards `ur`, then where the last one ends: one more value than characters, never
    /// decreasing.
    pub edges: Vec<f32>,
}

/// Error codes the frontend maps to localized messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    UnknownDocument,
    InvalidArgument,
    Cancelled,
    NotPdf,
    Corrupted,
    /// The document needs a password (the tab asks for it, MVP-16).
    Encrypted,
    /// Encrypted in a way the app cannot open (not the standard password security handler, for
    /// example with a certificate).
    UnsupportedEncryption,
    /// The author of the document forbids what was asked of it (MVP-19): the pages of a file
    /// cannot be taken out (B2-06).
    NotAllowed,
    Unreadable,
    TooLarge,
    LimitExceeded,
    WorkerCrashed,
    WorkerTimeout,
    /// The worker sent a message that failed validation.
    ProtocolViolation,
    /// Saving (B2-02): the file or its folder cannot be written (read-only, or no access).
    ReadOnly,
    /// Saving: the disk is full.
    DiskFull,
    /// Saving: another program has the file open.
    FileInUse,
    /// Saving: another program changed the file after it was opened; overwriting it would lose
    /// that change, so the user is asked to save a copy instead.
    ChangedOnDisk,
    /// Saving: the file could not be written for another reason.
    Unwritable,
    /// The document is signed, and what was asked would write into its file (the sensitive mark,
    /// B3-05, ADR 0010): every check of the signatures would then say it was changed.
    Signed,
    /// A text box (B2-28, ADR 0018): the font the user chose is not on the computer any more, or
    /// its file cannot be read.
    FontUnavailable,
    /// A text box: the font is not one the app can read.
    FontInvalid,
    /// A text box: the font has no TrueType outlines (OpenType with CFF outlines).
    FontNotTrueType,
    /// A text box: a variable font.
    FontVariable,
    /// A text box: a colour font.
    FontColour,
    /// A text box: the licence of the font forbids embedding it in a document.
    FontNotEmbeddable,
    /// A text box: the font has no glyph for a character of the text.
    FontMissingGlyphs,
    /// A text box: the text needs a script the app does not set yet (Arabic, Hebrew, the scripts
    /// of India and South-East Asia, marks that sit over a letter).
    TextNotSupported,
    /// The update check (#64) got no usable answer from GitHub: offline, blocked, or an answer
    /// it did not expect.
    NetworkFailed,
    /// Windows' Credential Manager cannot be used (B2-25, ADR 0017): forgetting or counting the
    /// remembered passwords failed.
    CredentialsUnavailable,
    /// A picture of the document is stored in a way its metadata (EXIF) cannot be taken out of
    /// without changing it (B3-04): no copy was made.
    PictureNotCleaned,
    /// The file is damaged in a way only found after it was opened, and repairing it took pages,
    /// fields or edits away (#958): nothing was written, and the file is as it was.
    Damaged,
    /// A batch copy with page marks: the Bates numbering overflows the configured digits for this file (B3-19).
    BatesOverflow,
    /// A batch copy with page marks: the file has no pages to mark or custom pages are out of range (B3-19).
    NoPageToMark,
    /// Making a PDF of the clipboard (B10-02, #932): there is no picture and no text on it.
    ClipboardEmpty,
    /// Making a PDF of the clipboard: another program has the clipboard open.
    ClipboardInUse,
    /// Signing (B3-06, ADR 0020): the password of the certificate file is wrong, or the file is
    /// not a certificate with its private key (PKCS #12).
    CertificateUnreadable,
    /// Signing: the certificate has expired.
    CertificateExpired,
    /// Signing: the certificate is not valid yet.
    CertificateNotYetValid,
    /// Signing: the certificate is not for signatures (its key usage), or comes without its
    /// private key.
    CertificateNotForSigning,
    /// Signing: the signature needs more room than the copy keeps for it.
    SignatureTooLarge,
    /// Signing: the signed copy did not verify as valid, so it was not kept.
    SignatureNotValid,
    /// Signing: the certificate of the store chosen is no longer there, or its key cannot be
    /// reached (its smart card was taken out).
    CertificateUnavailable,
    /// Signing: the saved signature image chosen for the appearance is no longer available or
    /// cannot be read (#744).
    SignatureImageUnavailable,
    /// Read aloud (B6-14, #599): no offline speech voices are installed on Windows.
    SpeechNoVoices,
    /// Read aloud: no audio playback device is available.
    SpeechNoAudioDevice,
    /// Read aloud: the requested voice id is not in the list of installed voices.
    SpeechUnknownVoice,
    /// Read aloud: synthesis or playback failed.
    SpeechFailed,
    /// Batch searchable copy (B8-03, Issue #833): no page received an OCR text layer (no scanned
    /// pages, or recognition produced no writable horizontal text), so no copy was created.
    NoRecognisedText,
    Internal,
}

/// Rejection value of every command. `message` is for logs and must not contain paths or
/// document content; the UI shows a localized text chosen by `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct IpcError {
    pub code: ErrorCode,
    pub message: String,
}

/// Progress of making a PDF from images passed via Explorer's context menu (`--create-pdf-from`,
/// B5-13). Paths never leave the main process (ADR 0008): the page only sees counts and outcomes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum ExplorerCreateStatus {
    /// Gathering images from one or more Explorer launches before starting.
    Collecting { count: u32, skipped: u32 },
    /// Asking where to save and converting `count` images into a PDF.
    Creating { count: u32, skipped: u32 },
    /// The PDF was created and opened in a new tab.
    Done { pages: u32, skipped: u32 },
    /// Conversion failed with a known error code (never a path or raw error text).
    Failed { code: ErrorCode },
    /// No longer active (cancelled, all files skipped, or over the image limit).
    Idle,
}

/// Pushed by the main process on the channel passed to `subscribe_open_events`, for documents
/// opened from the dialog, by drag and drop, from the command line or from a second launch of
/// the app. Every file gets its own tab (MVP-14): `Opening` adds it, then `Opened` or `Failed`
/// says how it went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum OpenEvent {
    /// Files are being dragged over the window (`true`), or the drag left without a drop.
    DragHover { active: bool },
    /// A tab was added (or a failed one is being retried) and its file is opening.
    #[serde(rename_all = "camelCase")]
    Opening { tab: TabId, display_name: String },
    #[serde(rename_all = "camelCase")]
    Opened { tab: TabId, info: DocumentInfo },
    /// The tab's file is encrypted and needs a password; `wrong` after one that did not open it.
    /// `can_remember`: the file says what its password is checked by, so the user may ask for
    /// the password to be remembered (B2-25, ADR 0017). `remembered_failed`: a password the app
    /// remembered for the file was tried, and did not open it; the record is still there.
    #[serde(rename_all = "camelCase")]
    PasswordNeeded {
        tab: TabId,
        display_name: String,
        wrong: bool,
        can_remember: bool,
        remembered_failed: bool,
    },
    #[serde(rename_all = "camelCase")]
    Failed {
        tab: TabId,
        display_name: String,
        error: IpcError,
    },
    /// `ignored_files` files were not opened: the window already has `MAX_TABS` tabs.
    #[serde(rename_all = "camelCase")]
    TabLimit { ignored_files: u32 },
    /// The user asked to close the window (B2-02): `tabs` have unsaved changes the main process
    /// knows of, none when only the page can know of any (a value still being typed in a field,
    /// #153). The window stays open until the frontend has sent what it was still sending, asked
    /// what to do and called `close_window`, which asks it again if that made unsaved changes.
    CloseRequested { tabs: Vec<TabId> },
    /// How recognising the text of a tab's scanned pages is going (B2-10); sent when it changes,
    /// and to a page that subscribes while it runs.
    #[serde(rename_all = "camelCase")]
    Ocr { tab: TabId, progress: OcrProgress },
    /// The text of a page of `doc` was recognised (B2-10): what the page says about its text
    /// (selection, search) changed.
    #[serde(rename_all = "camelCase")]
    OcrPage {
        tab: TabId,
        doc: DocumentId,
        page_index: u32,
    },
    /// Whether the window is kept out of screen captures changed (B3-13, ADR 0023); sent before
    /// the `Opened` of the sensitive document that turned it on, and to a page that subscribes
    /// while it is on.
    CaptureProtection { state: CaptureProtection },
    /// Progress of creating a PDF from images passed via Explorer (`--create-pdf-from`, B5-13).
    ExplorerCreate { status: ExplorerCreateStatus },
}

/// A font on this computer that the user can set the text of a text box in (ADR 0018, B2-27).
/// Valid until the next `get_fonts`; the page never gets where the font's file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct FontId(pub u32);

/// Where a font comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FontSource {
    /// Windows has it installed, for everyone or for this user (ADR 0018, the first version).
    Installed,
    /// The user imported the font file into the app (ADR 0018, the second stage).
    Imported,
}

/// One font of the list `get_fonts` gives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct FontInfo {
    pub id: FontId,
    /// What Windows calls it, without its kind: `Arial Bold`, `Microsoft JhengHei UI`.
    pub name: String,
    /// The name without `Bold`, `Italic` and the like: the faces of one family share it.
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub source: FontSource,
}

/// Why importing a font was refused (B2-32, ADR 0018).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FontImportRefusal {
    /// The file could not be read.
    Unreadable,
    /// It is larger than `LIMITS.maxFontBytes`.
    TooLarge,
    /// Not a `.ttf` or `.ttc` extension.
    BadExtension,
    /// `LIMITS.maxImportedFonts` fonts are imported already.
    TooMany,
    /// The bytes are not a TrueType font or collection.
    NotAFont,
    /// OpenType with CFF outlines or not TrueType outlines.
    NotTrueType,
    /// A variable font.
    Variable,
    /// A colour font (colour layers, bitmaps or SVG).
    Colour,
    /// Its licence (OS/2 `fsType`) forbids embedding.
    NotEmbeddable,
}

impl From<FontRefusal> for FontImportRefusal {
    fn from(refusal: FontRefusal) -> Self {
        match refusal {
            FontRefusal::NotAFont | FontRefusal::MissingGlyphs => FontImportRefusal::NotAFont,
            FontRefusal::NotTrueType => FontImportRefusal::NotTrueType,
            FontRefusal::Variable => FontImportRefusal::Variable,
            FontRefusal::Colour => FontImportRefusal::Colour,
            FontRefusal::NotEmbeddable => FontImportRefusal::NotEmbeddable,
        }
    }
}

/// What `import_font` came to (B2-32).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FontImport {
    /// The font is imported; these are all there are now.
    Imported {
        fonts: Vec<FontInfo>,
    },
    /// The user closed the dialog.
    Cancelled,
    Refused {
        reason: FontImportRefusal,
    },
}

/// Arguments of `remove_font` (B2-32).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoveFontArgs {
    pub id: FontId,
}

// ---------------------------------------------------------------------------
// Annotation summary (B3-18, docs/architecture/annotation-summary.md)
// ---------------------------------------------------------------------------

/// The kinds of annotations a summary lists (B3-18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationSummaryKind {
    Highlight,
    Underline,
    StrikeOut,
    Squiggly,
    Note,
    TextBox,
    Callout,
    Ink,
    Stamp,
    Symbol,
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Polygon,
    PolyLine,
}

/// One annotation in a summary (B3-18, B4-06).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationSummaryItem {
    pub id: AnnotationId,
    /// 0-based.
    pub page_index: u32,
    pub kind: AnnotationSummaryKind,
    /// Where it is on the page (page space).
    pub rect: Rect,
    /// What a highlighter mark covers, as display text (empty when it covers none of the page's
    /// text); what a note or text box says, as a note's text; empty for a drawing or a stamp,
    /// which are listed by kind only.
    pub text: String,
    /// Cleaned author display name (`/T`, `MAX_TEXT_BYTES`), if present (B5-08, ADR 0035).
    #[serde(default)]
    #[ts(optional)]
    pub author: Option<String>,
    /// Parsed modification (`/M`) or creation (`/CreationDate`) date, if valid (B5-08, ADR 0035).
    #[serde(default)]
    #[ts(optional)]
    pub date: Option<PdfDate>,
    /// Replies attached to this annotation in page `/Annots` order (B5-08, ADR 0035).
    #[serde(default)]
    pub replies: Vec<AnnotationReply>,
}

/// The annotations of a document (B3-18), page by page and on a page as it is read: from the top
/// down, then from the left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationSummary {
    pub items: Vec<AnnotationSummaryItem>,
    /// The document has more than `LIMITS.maxAnnotationSummaryItems` annotations, or more text
    /// than `LIMITS.maxAnnotationSummaryTotalBytes`: the rest was left out.
    pub truncated: bool,
}

/// The kind of file an annotation summary is written as (B3-18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationSummaryFormat {
    Text,
    Markdown,
}

/// Writes a summary of the annotations of document `doc` (B3-18) as a UTF-8 file of `format`
/// where the user says in the system's save dialog. The main process makes the file; no text of
/// the document passes through the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportAnnotationSummaryArgs {
    pub doc: DocumentId,
    pub format: AnnotationSummaryFormat,
    /// The file starts with the document's file name.
    pub include_name: bool,
}

/// What came of exporting an annotation summary (B3-18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AnnotationSummaryOutcome {
    /// The document has no annotations a summary lists: nothing was asked or written.
    Empty,
    /// The user closed the save dialog: nothing was written.
    Cancelled,
    /// The file lists `count` annotations; `truncated`: the document has more (see
    /// [`AnnotationSummary::truncated`]), and the file says so.
    Written { count: u32, truncated: bool },
}

/// Arguments for exporting annotations as XFDF (B5-09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportXfdfArgs {
    pub doc: DocumentId,
}

/// What came of exporting annotations as XFDF (B5-09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum XfdfOutcome {
    /// The document has no annotations that can be exported: nothing was asked or written.
    Empty { skipped: u32 },
    /// The user closed the save dialog: nothing was written.
    Cancelled,
    /// The file lists `count` annotations; `skipped`: annotations that could not be exported;
    /// `truncated`: the document has more, and the file says so.
    Written {
        count: u32,
        skipped: u32,
        truncated: bool,
    },
}

/// Arguments for exporting form field values as FDF, XFDF, XML, or CSV (B9-05, #905, ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportFormDataArgs {
    pub doc: DocumentId,
}

/// What came of exporting form field values (B9-05, #905, ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormDataExportOutcome {
    /// The document has no exportable form fields: nothing was asked or written. With
    /// `several_choices`, it has that many list boxes, but each with more than one choice made.
    #[serde(rename_all = "camelCase")]
    Empty { several_choices: u32 },
    /// The user closed the save dialog: nothing was written.
    Cancelled,
    /// The file lists `count` fields; `truncated`: the document has more fields or longer values
    /// than the limits allow; `several_choices` list boxes with more than one choice made are not in
    /// the file.
    #[serde(rename_all = "camelCase")]
    Written {
        count: u32,
        truncated: bool,
        several_choices: u32,
    },
}

/// An opaque id of a prepared form data import kept by the main process (B9-05, #905, ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct FormDataImportId(pub u32);

/// Arguments for choosing and parsing a form data file to import into `doc` (B9-05, #905,
/// ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportFormDataArgs {
    pub doc: DocumentId,
}

/// Fields of a form data file that are not filled in, counted by reason (B9-05, #905, ADR 0042).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormDataSkipCounts {
    /// The document has no field with this full name.
    pub unknown_field: u32,
    /// The field is hidden.
    pub hidden: u32,
    /// The field is read-only, or the app cannot change it (a list that allows several choices).
    pub read_only: u32,
    /// The field is a push button.
    pub button: u32,
    /// The field is a signature field.
    pub signature: u32,
    /// The field is a password field: its value is never written to a file (#864).
    pub password: u32,
    /// The field cannot have this value: too long, several lines in one, not one of the options,
    /// not a state of the check box.
    pub invalid_value: u32,
}

impl FormDataSkipCounts {
    /// Total number of skipped fields across all reasons.
    pub fn total(&self) -> u32 {
        self.unknown_field
            .saturating_add(self.hidden)
            .saturating_add(self.read_only)
            .saturating_add(self.button)
            .saturating_add(self.signature)
            .saturating_add(self.password)
            .saturating_add(self.invalid_value)
    }
}

/// Why a form data file was rejected as a whole before importing (B9-05, #905, ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FormDataRefusalReason {
    /// The selected file could not be opened or read.
    Unreadable,
    /// The selected path is not a regular file.
    NotRegularFile,
    /// The file is larger than `MAX_FORM_DATA_BYTES` (16 MiB).
    TooLargeFile,
    /// The file name does not end in `.fdf`, `.xfdf`, `.xml` or `.csv`.
    UnknownFormat,
    /// XFDF, XML and CSV: the file is not UTF-8.
    UnsupportedEncoding,
    /// XFDF and XML: the file has a `<!DOCTYPE>` declaration.
    DocTypeForbidden,
    /// XFDF and XML: an entity other than the five predefined ones.
    EntityForbidden,
    /// More than `MAX_XFDF_DEPTH` elements, or `MAX_FDF_DEPTH` objects or fields, inside one
    /// another.
    DepthExceeded,
    /// The file breaks the rules of its format (XML 1.0, PDF syntax, RFC 4180).
    Malformed,
    /// The file is not form data in the format its name says (FDF header, root element).
    NotFormData,
    /// FDF: the file has a stream.
    StreamForbidden,
    /// FDF: the file is encrypted.
    Encrypted,
    /// FDF: a reference to an object the file does not have, or that leads back to itself.
    BrokenReference,
    /// CSV: no row of values, or more than one.
    NotOneRow,
    /// CSV: the row of values has not as many cells as the row of names.
    UnevenRows,
    /// Two fields have the same full name.
    DuplicateField,
    /// More than `MAX_FORM_DATA_FIELDS` fields.
    TooManyFields,
    /// A value is longer than `MAX_FIELD_VALUE_BYTES`.
    ValueTooLong,
    /// More objects, bytes of names and values, or places to fill in than one import may have.
    TooMuchData,
}

/// Result of `pick_form_data_import`: the main process picks and reads the file, and the
/// document's worker parses it, without showing any path, raw content or value to the frontend
/// (B9-05, #905, ADR 0042).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormDataImportOutcome {
    /// User cancelled the file dialog: nothing was read or changed.
    Cancelled,
    /// Parsed and checked; ready to apply with `Edit::ImportFormData { import }`.
    #[serde(rename_all = "camelCase")]
    Ready {
        import: FormDataImportId,
        /// Fields that will be filled in.
        count: u32,
        skipped: FormDataSkipCounts,
        /// Scripts, actions, annotations and other parts of an FDF file that were not read.
        ignored: u32,
        /// Cleaned base name of the PDF the file says it belongs to, if any (never a path).
        source_name: Option<String>,
        /// Current document's display name (never a path).
        document_name: String,
        /// Whether `source_name` is present and differs from `document_name` (case-insensitive).
        name_mismatch: bool,
    },
    /// Valid form data, but no field of the document can be filled in with it.
    #[serde(rename_all = "camelCase")]
    Empty {
        skipped: FormDataSkipCounts,
        ignored: u32,
    },
    /// Rejected as a whole for security, format, or size reasons.
    #[serde(rename_all = "camelCase")]
    Refused { reason: FormDataRefusalReason },
}

/// An opaque id of a prepared XFDF annotation import kept by the main process (B5-10, #447, ADR 0033).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
pub struct AnnotationImportId(pub u32);

/// Arguments for choosing and parsing an XFDF file to import into `doc` (B5-10, #447, ADR 0033).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportXfdfArgs {
    pub doc: DocumentId,
}

/// Counts of annotations skipped during an XFDF import, grouped by reason (B5-10, #447, ADR 0033).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct XfdfSkipCounts {
    /// Annotation element kind, stamp icon, `<imagedata>`, or `hidden`/`noview` flag not supported.
    pub unsupported_kind: u32,
    /// Reply annotation (`inreplyto` attribute present).
    pub reply: u32,
    /// Missing, non-numeric, or out-of-range `page` attribute.
    pub page_out_of_range: u32,
    /// Invalid coordinates, outside page bounds, too small, or empty note/text box content.
    pub invalid_geometry: u32,
    /// Exceeds per-annotation, per-page, or per-import text box count limit.
    pub exceeds_limit: u32,
    /// FreeText box whose text could not be shaped with any candidate font.
    pub font_unavailable: u32,
}

impl XfdfSkipCounts {
    /// Total number of skipped annotations across all reasons.
    pub fn total(&self) -> u32 {
        self.unsupported_kind
            .saturating_add(self.reply)
            .saturating_add(self.page_out_of_range)
            .saturating_add(self.invalid_geometry)
            .saturating_add(self.exceeds_limit)
            .saturating_add(self.font_unavailable)
    }
}

/// Why an XFDF file was rejected as a whole before importing (B5-10, #447, ADR 0033).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum XfdfRefusalReason {
    /// The selected file could not be opened or read.
    Unreadable,
    /// The selected path is not a regular file.
    NotRegularFile,
    /// The XFDF file is larger than `MAX_XFDF_BYTES` (16 MiB).
    TooLargeFile,
    /// The XFDF file is not UTF-8 (e.g. UTF-16 BOM or non-UTF-8 encoding declaration).
    UnsupportedEncoding,
    /// The XML contains a forbidden `<!DOCTYPE>` declaration.
    DocTypeForbidden,
    /// The XML contains an undeclared or forbidden entity reference.
    EntityForbidden,
    /// Element nesting exceeds `MAX_XFDF_DEPTH` (32).
    DepthExceeded,
    /// The file is not well-formed XML 1.0.
    MalformedXml,
    /// The root element is not `<xfdf>` (or uses an unexpected namespace).
    NotXfdf,
    /// The file contains more than `MAX_SOURCE_ANNOTATIONS` (10,000) annotations.
    TooManyAnnotations,
    /// The projected journal size of the import exceeds `MAX_XFDF_IMPORT_BYTES` (3 MiB).
    TooMuchData,
    /// After preparing text box font subsets, the import exceeds `MAX_XFDF_IMPORT_BYTES` (3 MiB).
    TooManyTextBoxes,
}

/// Result of `pick_xfdf_import`: the main process picks, reads, parses, and prepares the XFDF file
/// without exposing any path, raw XML, or annotation payloads to the frontend (B5-10, #447, ADR 0033).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum XfdfImportOutcome {
    /// User cancelled the file dialog: nothing was read or changed.
    Cancelled,
    /// Parsed and prepared; ready to apply with `Edit::ImportAnnotations { import }`.
    #[serde(rename_all = "camelCase")]
    Ready {
        import: AnnotationImportId,
        count: u32,
        style_adjusted: u32,
        skipped: XfdfSkipCounts,
        /// Cleaned base name from `<f href>`, if present (never a path).
        source_name: Option<String>,
        /// Current document's display name (never a path).
        document_name: String,
        /// Whether `source_name` is present and differs from `document_name` (case-insensitive).
        name_mismatch: bool,
    },
    /// Valid XFDF file, but zero annotations can be imported.
    #[serde(rename_all = "camelCase")]
    Empty { skipped: XfdfSkipCounts },
    /// Rejected as a whole for security, format, or size reasons.
    #[serde(rename_all = "camelCase")]
    Refused { reason: XfdfRefusalReason },
}

/// Compares the text of two open documents `doc_a` and `doc_b` (B3-24, E9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompareTextArgs {
    pub doc_a: DocumentId,
    pub doc_b: DocumentId,
}

/// One difference in text between two documents (B3-24, E9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextDiffItem {
    /// 0-indexed page in document A where the deletion occurred or is situated.
    pub page_a: u32,
    /// 0-indexed page in document B where the insertion occurred or is situated.
    pub page_b: u32,
    /// Deleted text in document A. Empty if purely an addition in B.
    pub deleted: String,
    /// Inserted text in document B. Empty if purely a deletion in A.
    pub inserted: String,
    /// Whether either deleted or inserted text was truncated because it exceeded `MAX_COMPARE_TEXT_BYTES`.
    pub truncated: bool,
}

/// The outcome of comparing text between two open documents (B3-24, E9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompareTextResult {
    /// The differences found between the two documents.
    pub items: Vec<TextDiffItem>,
    /// Both documents have identical text.
    pub identical: bool,
    /// Neither document had any extractable text (e.g. scans without OCR).
    pub empty: bool,
    /// Document A had no extractable text.
    pub empty_a: bool,
    /// Document B had no extractable text.
    pub empty_b: bool,
    /// At least one page in either document was OCR-recognised text.
    pub recognised: bool,
    /// At least one page had text cut off by worker text length limits.
    pub page_text_truncated: bool,
    /// The diff computation stopped before completion due to bounds or deadline.
    pub truncated: bool,
}

/// Format of an exported text comparison file (B3-24, E9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum CompareExportFormat {
    Text,
    Markdown,
}

/// Exports the text comparison of documents `doc_a` and `doc_b` (B3-24, E9) as a UTF-8 file
/// where the user says in the system's save dialog. Content is generated directly in the main
/// process; no document text passes through the WebView.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportCompareTextArgs {
    pub doc_a: DocumentId,
    pub doc_b: DocumentId,
    pub format: CompareExportFormat,
}

/// What came of exporting a text comparison (B3-24, E9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExportCompareTextOutcome {
    /// The user closed the save dialog: nothing was written.
    Cancelled,
    /// The file was written with `count` diff items; `truncated` if limits were reached.
    Written { count: u32, truncated: bool },
}

/// An attachment of a document, identified by an opaque number (B3-20, ADR 0025).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
pub struct AttachmentId(pub u32);

/// Where an attachment is attached: at the document level or on a specific page (B3-20, ADR 0025).
///
/// Serialized with a `type` tag in JSON (for the frontend), but externally tagged in binary
/// formats: postcard, used between the main process and the worker, cannot decode internally
/// tagged enums. See [`attachment_source_serde`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, TS)]
#[ts(tag = "type", rename_all = "camelCase")]
pub enum AttachmentSource {
    /// Attached at the document level (/Names /EmbeddedFiles).
    Document,
    /// Attached as a page annotation (/FileAttachment).
    Page { page: u32 },
}

mod attachment_source_serde {
    use super::*;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "camelCase")]
    enum Tagged {
        Document,
        Page { page: u32 },
    }

    #[derive(Serialize, Deserialize)]
    enum Compact {
        Document,
        Page { page: u32 },
    }

    impl From<AttachmentSource> for Tagged {
        fn from(source: AttachmentSource) -> Self {
            match source {
                AttachmentSource::Document => Tagged::Document,
                AttachmentSource::Page { page } => Tagged::Page { page },
            }
        }
    }

    impl From<AttachmentSource> for Compact {
        fn from(source: AttachmentSource) -> Self {
            match source {
                AttachmentSource::Document => Compact::Document,
                AttachmentSource::Page { page } => Compact::Page { page },
            }
        }
    }

    impl From<Tagged> for AttachmentSource {
        fn from(source: Tagged) -> Self {
            match source {
                Tagged::Document => AttachmentSource::Document,
                Tagged::Page { page } => AttachmentSource::Page { page },
            }
        }
    }

    impl From<Compact> for AttachmentSource {
        fn from(source: Compact) -> Self {
            match source {
                Compact::Document => AttachmentSource::Document,
                Compact::Page { page } => AttachmentSource::Page { page },
            }
        }
    }

    impl Serialize for AttachmentSource {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                Tagged::from(*self).serialize(serializer)
            } else {
                Compact::from(*self).serialize(serializer)
            }
        }
    }

    impl<'de> Deserialize<'de> for AttachmentSource {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                Tagged::deserialize(deserializer).map(Into::into)
            } else {
                Compact::deserialize(deserializer).map(Into::into)
            }
        }
    }
}

/// Information about one attachment shown to the user (B3-20, ADR 0025).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    /// Opaque token identifying the attachment within this document worker.
    pub id: AttachmentId,
    /// Cleaned filename (basename only, sanitized).
    pub name: String,
    /// Genuine extension (e.g. ".pdf", ".exe"), or empty if none.
    pub extension: String,
    /// Declared size in bytes (/Params /Size), if provided: the file says it, so it may be wrong.
    #[ts(type = "number | null")]
    pub size: Option<u64>,
    /// Cleaned description (/Desc), if provided.
    pub description: Option<String>,
    /// Source location (document level or page annotation).
    pub source: AttachmentSource,
    /// Whether this attachment type is dangerous (executable, script, macro, etc.).
    pub is_dangerous: bool,
}

/// The result of saving an attachment to disk (B3-20, ADR 0025).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SaveAttachmentResult {
    /// Bytes written to disk.
    #[ts(type = "number")]
    pub bytes: u64,
    /// Whether it was marked as from the internet (the `Zone.Identifier` stream): not on a file
    /// system without streams, such as FAT32.
    pub marked: bool,
}

/// Parsed date from a PDF date string (`D:YYYYMMDDHHmmSSOHH'mm'`) (B5-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PdfDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Offset from UTC in minutes, positive for east (e.g. +480 for UTC+8), negative for west. None if unspecified.
    pub tz_offset_minutes: Option<i32>,
}

/// The next two bytes as a number when both are ASCII digits, so a field is never cut inside a character (#627).
fn two_digits(rest: &str) -> Option<u8> {
    match rest.as_bytes() {
        [a, b, ..] if a.is_ascii_digit() && b.is_ascii_digit() => {
            Some((a - b'0') * 10 + (b - b'0'))
        }
        _ => None,
    }
}

impl PdfDate {
    /// Parses a PDF date string (`D:YYYYMMDDHHmmSSOHH'mm'`) as defined in PDF 1.7 spec 7.9.4.
    /// The prefix `D:` is optional. Early truncation (e.g. `D:YYYY` or `D:YYYYMMDD`) is supported.
    /// Returns `None` if the string cannot be parsed or if any date/time component is invalid.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.strip_prefix("D:").unwrap_or(raw).trim();
        if s.len() < 4 {
            return None;
        }
        let year: i32 = s.get(0..4)?.parse().ok()?;
        if !(1000..=9999).contains(&year) {
            return None;
        }
        let mut rest = &s[4..];

        let month = if let Some(m) = two_digits(rest) {
            if !(1..=12).contains(&m) {
                return None;
            }
            rest = &rest[2..];
            m
        } else {
            1
        };

        let day = if let Some(d) = two_digits(rest) {
            if !(1..=31).contains(&d) {
                return None;
            }
            rest = &rest[2..];
            d
        } else {
            1
        };

        let hour = if let Some(h) = two_digits(rest) {
            if h > 23 {
                return None;
            }
            rest = &rest[2..];
            h
        } else {
            0
        };

        let minute = if let Some(m) = two_digits(rest) {
            if m > 59 {
                return None;
            }
            rest = &rest[2..];
            m
        } else {
            0
        };

        let second = if let Some(sec) = two_digits(rest) {
            if sec > 59 {
                return None;
            }
            rest = &rest[2..];
            sec
        } else {
            0
        };

        let tz_offset_minutes = if rest.is_empty() {
            None
        } else {
            let sign = match rest.chars().next() {
                Some('Z') => 0,
                Some('+') => 1,
                Some('-') => -1,
                _ => return None,
            };
            if sign == 0 {
                Some(0)
            } else {
                let rest_tz = &rest[1..];
                let parts: Vec<&str> = rest_tz.split('\'').collect();
                let hours_str = *parts.first()?;
                if hours_str.is_empty() || !hours_str.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let hours: i32 = hours_str.parse().ok()?;
                if hours > 23 {
                    return None;
                }
                let minutes: i32 = if let Some(m_str) = parts.get(1) {
                    let m_str = m_str.trim_end_matches('\'');
                    if m_str.is_empty() {
                        0
                    } else {
                        if !m_str.bytes().all(|b| b.is_ascii_digit()) {
                            return None;
                        }
                        let m: i32 = m_str.parse().ok()?;
                        if m > 59 {
                            return None;
                        }
                        m
                    }
                } else {
                    0
                };
                let total = sign * (hours * 60 + minutes);
                if !(-840..=840).contains(&total) {
                    return None;
                }
                Some(total)
            }
        };

        Some(PdfDate {
            year,
            month,
            day,
            hour,
            minute,
            second,
            tz_offset_minutes,
        })
    }
}

/// A font found in a document (B5-04).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFontEntry {
    /// Font name, stripped of any 6-character subset prefix (`ABCDEF+`) and sanitized.
    pub name: String,
    /// Subtype string: "Type 1", "TrueType", "Type 0", "Type 3", "MMType 1", etc.
    pub subtype: String,
    /// Whether the font program is embedded in the PDF file.
    pub embedded: bool,
}

/// Fonts collected from a document (B5-04).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFonts {
    pub fonts: Vec<DocumentFontEntry>,
    /// False if the font scan hit depth, object, entry, or time limits before examining all pages.
    pub complete: bool,
}

/// Document properties and security summary displayed in the properties dialog (B5-04).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DocumentProperties {
    /// Document display name (file name without directory path).
    pub display_name: String,
    /// File size in bytes.
    #[ts(type = "number")]
    pub file_size: u64,
    /// Total number of pages.
    pub page_count: u32,
    /// Sizes of all pages in the document.
    pub page_sizes: Vec<PageSize>,
    /// PDF version/format string (e.g. "PDF 1.7").
    pub format: Option<String>,
    /// Encryption method description if encrypted.
    pub encryption_method: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub creation_date: Option<PdfDate>,
    pub mod_date: Option<PdfDate>,
    /// Whether the catalog dictionary has an XMP metadata stream.
    pub has_xmp: bool,
    /// Number of digital signatures found.
    pub signatures_count: u32,
    /// True if there are more signatures or fields than the limit looked at ("至少 N 個").
    pub signatures_truncated: bool,
    /// Number of embedded file attachments.
    pub attachment_count: u32,
    /// Active content scan findings.
    pub security: SecurityReport,
    /// User permissions allowed by the document.
    pub permissions: DocumentPermissions,
    /// Whether the file is marked as sensitive.
    pub sensitive: bool,
    /// Whether the document is encrypted.
    pub encrypted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pdf_dates() {
        let d = PdfDate::parse("D:20261114234500+08'00'").unwrap();
        assert_eq!(
            d,
            PdfDate {
                year: 2026,
                month: 11,
                day: 14,
                hour: 23,
                minute: 45,
                second: 0,
                tz_offset_minutes: Some(480),
            }
        );

        let d2 = PdfDate::parse("D:20261114234500Z").unwrap();
        assert_eq!(d2.tz_offset_minutes, Some(0));

        let d3 = PdfDate::parse("D:20261114234500-05'00'").unwrap();
        assert_eq!(d3.tz_offset_minutes, Some(-300));

        let d4 = PdfDate::parse("20261114").unwrap();
        assert_eq!(
            d4,
            PdfDate {
                year: 2026,
                month: 11,
                day: 14,
                hour: 0,
                minute: 0,
                second: 0,
                tz_offset_minutes: None,
            }
        );

        let d5 = PdfDate::parse("D:2026").unwrap();
        assert_eq!(d5.year, 2026);
        assert_eq!(d5.month, 1);
        assert_eq!(d5.day, 1);

        assert!(PdfDate::parse("").is_none());
        assert!(PdfDate::parse("invalid").is_none());
        assert!(PdfDate::parse("D:999").is_none());
        assert!(PdfDate::parse("D:20261301").is_none());
        assert!(PdfDate::parse("D:20260132").is_none());
        assert!(PdfDate::parse("D:20260101250000").is_none());
        assert!(PdfDate::parse("D:20260101006000").is_none());
        assert!(PdfDate::parse("D:20260101000060").is_none());
    }

    #[test]
    fn parse_pdf_dates_with_non_ascii_characters() {
        for raw in [
            "D:2024年1月1日",
            "D:20241é",
            "D:2024011中",
            "D:2024010112é",
            "D:20240101120000é",
            "D:2024é",
        ] {
            assert_eq!(PdfDate::parse(raw), None, "{raw:?}");
        }

        assert_eq!(
            PdfDate::parse("D:2024\u{00A0}"),
            Some(PdfDate {
                year: 2024,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
                tz_offset_minutes: None,
            })
        );
    }

    #[test]
    fn parse_pdf_dates_never_panics() {
        let prefixes = [
            "D:2024",
            "D:202401",
            "D:20240101",
            "D:2024010112",
            "D:202401011200",
            "D:20240101120000",
            "2024",
        ];
        let chars = [
            "0", "1", "2", "5", "9", "'", "+", "-", "Z", "é", "中", "😀", "\u{00A0}", " ",
        ];
        for prefix in prefixes {
            for c1 in chars {
                let s1 = format!("{prefix}{c1}");
                let _ = PdfDate::parse(&s1);
                for c2 in chars {
                    let s2 = format!("{prefix}{c1}{c2}");
                    let _ = PdfDate::parse(&s2);
                    for c3 in chars {
                        let s3 = format!("{prefix}{c1}{c2}{c3}");
                        let _ = PdfDate::parse(&s3);
                    }
                }
            }
        }
    }

    #[test]
    fn parse_pdf_dates_take_only_digits_in_the_time_zone() {
        assert_eq!(PdfDate::parse("D:20240101000000+-08'00'"), None);
        assert_eq!(PdfDate::parse("D:20240101000000-+08'00'"), None);
        assert_eq!(PdfDate::parse("D:20240101000000+08'-5'"), None);

        assert_eq!(
            PdfDate::parse("D:20240101000000+08'00'")
                .unwrap()
                .tz_offset_minutes,
            Some(480)
        );
        assert_eq!(
            PdfDate::parse("D:20240101000000+08")
                .unwrap()
                .tz_offset_minutes,
            Some(480)
        );
        assert_eq!(
            PdfDate::parse("D:20240101000000+08'")
                .unwrap()
                .tz_offset_minutes,
            Some(480)
        );

        assert_eq!(
            PdfDate::parse("D:20240101000000-05'00'")
                .unwrap()
                .tz_offset_minutes,
            Some(-300)
        );
        assert_eq!(
            PdfDate::parse("D:2024Zé").unwrap().tz_offset_minutes,
            Some(0)
        );
    }

    #[test]
    fn settings_travel_as_camel_case_and_take_no_other_field() {
        let settings = Settings {
            theme: ThemePreference::Dark,
            language: LanguagePreference::En,
            record_recent_files: false,
            ocr_auto: false,
            ocr_language: Some("eng".to_owned()),
            text_index: true,
            speech_voice_id: Some("voice-1".to_owned()),
            speech_rate: 1.5,
            author_name: "Alice".to_owned(),
        };
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "theme": "dark",
                "language": "en",
                "recordRecentFiles": false,
                "ocrAuto": false,
                "ocrLanguage": "eng",
                "textIndex": true,
                "speechVoiceId": "voice-1",
                "speechRate": 1.5,
                "authorName": "Alice"
            })
        );
        let with = |name: &str, value: serde_json::Value| {
            let mut json = serde_json::json!({
                "theme": "dark", "language": "system", "recordRecentFiles": false, "ocrAuto": true, "ocrLanguage": null,
                "textIndex": false, "speechVoiceId": null, "speechRate": 1.0, "authorName": ""
            });
            json[name] = value;
            json
        };
        assert!(serde_json::from_value::<Settings>(with("theme", "light".into())).is_ok());
        assert!(serde_json::from_value::<Settings>(with("language", "zh-TW".into())).is_ok());
        assert!(serde_json::from_value::<Settings>(with("language", "en".into())).is_ok());
        assert!(serde_json::from_value::<Settings>(with("language", "system".into())).is_ok());
        assert!(serde_json::from_value::<Settings>(with("language", "fr".into())).is_err());
        assert!(serde_json::from_value::<Settings>(with("path", "C:/x".into())).is_err());
        assert!(serde_json::from_value::<Settings>(with("theme", "sepia".into())).is_err());
        assert!(serde_json::from_value::<Settings>(with("ocrAuto", "yes".into())).is_err());
        assert_eq!(Settings::default().theme, ThemePreference::System);
        assert_eq!(Settings::default().language, LanguagePreference::System);
        assert!(Settings::default().record_recent_files);
        assert!(Settings::default().ocr_auto);
        assert_eq!(Settings::default().ocr_language, None);
        // The text index is the user's choice (ADR 0026).
        assert!(!Settings::default().text_index);
        assert_eq!(Settings::default().speech_voice_id, None);
        assert_eq!(Settings::default().speech_rate, 1.0);
        let mut without = with("theme", "dark".into());
        without.as_object_mut().unwrap().remove("textIndex");
        assert!(serde_json::from_value::<Settings>(without).is_err());
    }

    #[test]
    fn page_marks_marked_pages_and_bates_formatting_rules() {
        let make_marks = |pages: PageMarkPages, bates: Option<BatesMark>| PageMarks {
            page_number: None,
            bates,
            header_footer: None,
            font_size: 10.0,
            color: Rgb { r: 0, g: 0, b: 0 },
            margin_pt: 36.0,
            pages,
        };

        // All pages.
        let all = make_marks(PageMarkPages::All, None);
        assert_eq!(all.marked_pages(5), Ok(vec![0, 1, 2, 3, 4]));

        // All but the first page.
        let all_but_first = make_marks(PageMarkPages::AllButFirst, None);
        assert_eq!(all_but_first.marked_pages(5), Ok(vec![1, 2, 3, 4]));
        // A single-page document has no pages left to mark.
        assert_eq!(
            all_but_first.marked_pages(1),
            Err(PageMarksError::NoPageToMark)
        );

        // Custom pages: sorted and deduplicated.
        let custom = make_marks(
            PageMarkPages::Custom {
                pages: vec![4, 1, 4, 2, 1],
            },
            None,
        );
        assert_eq!(custom.marked_pages(10), Ok(vec![1, 2, 4]));

        // Custom pages: out of bounds rejected.
        let oob = make_marks(PageMarkPages::Custom { pages: vec![1, 5] }, None);
        assert_eq!(oob.marked_pages(5), Err(PageMarksError::PageOutOfRange(5)));

        // Bates overflow check: digits: 2 -> max is 99 (10^2 - 1).
        let bates_2digits = |start: u64| {
            Some(BatesMark {
                prefix: "CASE-".to_string(),
                digits: 2,
                start,
                position: PageMarkPosition::BottomRight,
            })
        };
        // 10 pages marked (0..10), start: 90 -> last is 99 (10^2 - 1) -> Ok.
        let fits = make_marks(PageMarkPages::All, bates_2digits(90));
        assert!(fits.marked_pages(10).is_ok());
        // 10 pages marked (0..10), start: 91 -> last is 100 (10^2) -> BatesOverflow.
        let overflows = make_marks(PageMarkPages::All, bates_2digits(91));
        assert_eq!(
            overflows.marked_pages(10),
            Err(PageMarksError::BatesOverflow)
        );

        // Bates number and range formatting.
        let bates = BatesMark {
            prefix: "DOC-".to_string(),
            digits: 6,
            start: 1,
            position: PageMarkPosition::BottomRight,
        };
        assert_eq!(bates.format_number(1), "DOC-000001");
        assert_eq!(bates.format_number(42), "DOC-000042");
        assert_eq!(
            bates.range(1, 10),
            BatesRange {
                first: "DOC-000001".to_string(),
                last: "DOC-000010".to_string(),
            }
        );
        assert_eq!(
            bates.range(5, 5),
            BatesRange {
                first: "DOC-000005".to_string(),
                last: "DOC-000005".to_string(),
            }
        );
    }

    #[test]
    fn pages_source_carries_has_layers_in_camel_case() {
        for has_layers in [false, true] {
            let src = PagesSource {
                source: SourceId(7),
                pages: 3,
                has_layers,
            };
            let json = serde_json::to_value(src).unwrap();
            assert_eq!(
                json,
                serde_json::json!({
                    "source": 7,
                    "pages": 3,
                    "hasLayers": has_layers,
                })
            );
            assert_eq!(serde_json::from_value::<PagesSource>(json).unwrap(), src);
        }
    }
}
