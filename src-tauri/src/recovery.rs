//! Crash recovery (B2-13, ADR 0013, docs/architecture/crash-recovery.md). The edits a document
//! has and that are not in its file yet are kept in a journal in the app's local data folder,
//! rewritten after every change. Saving, discarding the changes or closing the tab deletes it;
//! one that is still there when its file opens again was left by a run that ended first, and
//! the user is offered to make its edits again.
//!
//! A journal is read as untrusted data, like any file in the data folder: with a size limit,
//! only in the app's format, and with every edit checked as an edit from the page is. The
//! pictures of picture stamps (B2-08) are in it too, as the edits name them: as hex text, each
//! a PNG file that is checked as the worker's is. So are the prepared words of text boxes
//! (B2-29): each a small model with a subset of the font (hex text, too), never the font, and
//! checked as the worker's models are.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ipc_contract::limits::{
    MAX_FORM_IMPORT_BYTES, MAX_SOURCE_ANNOTATIONS, MAX_SOURCE_TEXT_BOXES, MAX_UNDO_EDITS,
    MAX_XFDF_IMPORT_BYTES,
};
use ipc_contract::types::{
    AnnotationImportId, Edit, FormDataImportId, StampImageId, TextBoxModelId,
};
use ipc_contract::validate::{Validate, check_prepared_form_data, stamp_png_size};
use ipc_contract::worker::{PreparedFieldValue, PreparedXfdfAnnotation, TextBoxModel};
use serde::{Deserialize, Serialize};

use crate::imports::MAX_IMPORTS;
use crate::local_data;
use crate::pictures::MAX_PICTURES;
use crate::recent::key;
use crate::saving::FileIdentity;
use crate::text_boxes::MAX_TEXT_BOX_MODELS;

/// The folder in the data folder.
pub const FOLDER_NAME: &str = "recovery";
/// The largest journal. An edit that would make one larger is refused: the document has to be
/// saved first.
pub const MAX_JOURNAL_BYTES: usize = 4 * 1024 * 1024;
/// Journals looked at when a file opens. A run has at most one per tab; more were not all left
/// by the app.
const MAX_JOURNALS: usize = 64;
const VERSION: u32 = 1;
const ID_BYTES: usize = 16;
const EXTENSION: &str = "json";

/// A journal file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    version: u32,
    /// The file's full path, as it was opened.
    path: String,
    /// The file as it was read: its size, and when it last changed (since the Unix epoch).
    len: u64,
    modified_secs: u64,
    modified_nanos: u32,
    /// The edits made to it since, in order.
    edits: Vec<Edit>,
    /// The pictures those edits name (B2-08).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pictures: Vec<StoredPicture>,
    /// The prepared words those edits name (B2-29).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    text_boxes: Vec<StoredTextBox>,
    /// The prepared XFDF annotation imports those edits name (B5-10, #447, ADR 0033).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    imports: Vec<StoredImport>,
    /// The form data imports those edits name (B9-05, #905, ADR 0042).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    form_imports: Vec<StoredFormImport>,
    /// How many more were made, which are not here: the first that put the pages of another file
    /// into the document, and all after it (B2-06; the journal cannot keep the other file).
    #[serde(default, skip_serializing_if = "is_zero")]
    lost: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// A picture in a journal: its number, and its PNG file as hex text.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredPicture {
    id: u32,
    png: String,
}

/// The prepared words of a text box in a journal: their number, and the model, whose subset is
/// hex text in JSON.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredTextBox {
    id: u32,
    model: TextBoxModel,
}

/// A prepared XFDF annotation import in a journal (B5-10, #447, ADR 0033): its number, and the
/// prepared annotations (any text box's font subset is lowercase hex text in JSON).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredImport {
    id: u32,
    items: Vec<PreparedXfdfAnnotation>,
}

/// A form data import in a journal (B9-05, #905, ADR 0042): its number, and the values it fills in.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredFormImport {
    id: u32,
    fields: Vec<PreparedFieldValue>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredImportRef<'a> {
    id: u32,
    items: &'a [PreparedXfdfAnnotation],
}

/// Exact serialized size in bytes of a single prepared XFDF import in the crash-recovery journal
/// JSON format (including 2x lowercase-hex font subsets for any text boxes, ADR 0033).
pub fn import_journal_bytes(items: &[PreparedXfdfAnnotation]) -> Option<usize> {
    serde_json::to_vec(&StoredImportRef { id: 0, items })
        .ok()
        .map(|json| json.len())
}

/// The size in bytes of the values of one form data import in the journal's JSON.
pub fn form_import_journal_bytes(fields: &[PreparedFieldValue]) -> Option<usize> {
    serde_json::to_vec(fields).ok().map(|json| json.len())
}

/// The pictures an edit list names, with their PNG files (B2-08).
pub type PictureFiles<'a> = &'a [(StampImageId, &'a [u8])];

/// The same, read from a journal.
pub type ReadPictures = Vec<(StampImageId, Vec<u8>)>;

/// The prepared words an edit list names, with their models (B2-29).
pub type TextBoxFiles<'a> = &'a [(TextBoxModelId, &'a TextBoxModel)];

/// The same, read from a journal.
pub type ReadTextBoxes = Vec<(TextBoxModelId, TextBoxModel)>;

/// The prepared XFDF imports an edit list names (B5-10).
pub type ImportFiles<'a> = &'a [(AnnotationImportId, &'a [PreparedXfdfAnnotation])];

/// The same, read from a journal.
pub type ReadImports = Vec<(AnnotationImportId, Vec<PreparedXfdfAnnotation>)>;

/// The form data imports an edit list names (B9-05).
pub type FormImportFiles<'a> = &'a [(FormDataImportId, &'a [PreparedFieldValue])];

/// The same, read from a journal.
pub type ReadFormImports = Vec<(FormDataImportId, Vec<PreparedFieldValue>)>;

/// What the edits of a journal name besides themselves: the pictures of picture stamps (B2-08),
/// the prepared words of text boxes (B2-29), prepared XFDF imports (B5-10), and form data imports
/// (B9-05).
#[derive(Clone, Copy, Default)]
pub struct Named<'a> {
    pub pictures: PictureFiles<'a>,
    pub text_boxes: TextBoxFiles<'a>,
    pub imports: ImportFiles<'a>,
    pub form_imports: FormImportFiles<'a>,
}

/// A journal's file name in the folder: random, so the folder says nothing of the files.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JournalId(String);

/// A journal an earlier run left for a file.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub id: JournalId,
    pub edits: Vec<Edit>,
    /// The pictures the edits name, under the numbers they have in them.
    pub pictures: ReadPictures,
    /// The prepared words the edits name, under the numbers they have in them.
    pub text_boxes: ReadTextBoxes,
    /// The prepared XFDF imports the edits name, under the numbers they have in them (B5-10).
    pub imports: ReadImports,
    /// The form data imports the edits name, under the numbers they have in them (B9-05).
    pub form_imports: ReadFormImports,
    /// How many edits of the run are not in `edits` (see `Stored::lost`).
    pub lost: u32,
    /// The file is as it was when the edits were made: they can be made on it again.
    pub same_file: bool,
}

/// The journal would be larger than `MAX_JOURNAL_BYTES`.
#[derive(Debug, PartialEq, Eq)]
pub struct TooLarge;

pub struct Journals {
    /// `None` without a data folder: then nothing is kept.
    folder: Option<PathBuf>,
    /// The journals this run uses: its tabs' own, and those offered to a tab. No other tab is
    /// offered them, and clearing leaves them.
    in_use: Mutex<HashSet<JournalId>>,
}

impl Journals {
    pub fn new(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            in_use: Mutex::new(HashSet::new()),
        }
    }

    /// A name for a new journal; nothing is written until `write`. `None` without a data folder.
    pub fn create(&self) -> Option<JournalId> {
        self.folder.as_ref()?;
        let mut bytes = [0u8; ID_BYTES];
        getrandom::fill(&mut bytes).ok()?;
        let id = JournalId(bytes.iter().map(|byte| format!("{byte:02x}")).collect());
        self.lock().insert(id.clone());
        Some(id)
    }

    /// Whether a journal of `edits` (and the pictures and prepared words they name) to the file at `path`, and
    /// `lost` more that it cannot keep, would be small enough to keep.
    pub fn check(
        path: &Path,
        identity: Option<FileIdentity>,
        edits: &[Edit],
        named: Named,
        lost: u32,
    ) -> Result<(), TooLarge> {
        match encode(path, identity, edits, named, lost) {
            Some(json) if json.len() > MAX_JOURNAL_BYTES => Err(TooLarge),
            _ => Ok(()),
        }
    }

    /// Replaces journal `id` with `edits` to the file at `path`, which was `identity` when read,
    /// and the pictures and prepared words they name, and says that `lost` more were made. Best effort: if the file
    /// cannot be written, a crash loses the changes, nothing else.
    pub fn write(
        &self,
        id: &JournalId,
        path: &Path,
        identity: Option<FileIdentity>,
        edits: &[Edit],
        named: Named,
        lost: u32,
    ) -> Result<(), TooLarge> {
        let (Some(file), Some(json)) = (self.file(id), encode(path, identity, edits, named, lost))
        else {
            return Ok(());
        };
        if json.len() > MAX_JOURNAL_BYTES {
            return Err(TooLarge);
        }
        let _ = local_data::write(&file, &json);
        Ok(())
    }

    /// Deletes journal `id`: its edits were saved or discarded.
    pub fn remove(&self, id: &JournalId) {
        if let Some(file) = self.file(id) {
            local_data::remove(&file);
        }
        self.lock().remove(id);
    }

    /// Leaves journal `id` for a later run, or a later opening of its file: its tab closed
    /// before the user answered, or lost its document.
    pub fn release(&self, id: &JournalId) {
        self.lock().remove(id);
    }

    /// The journal an earlier run left for the file at `path`, which is now `now`; it is then in
    /// use. Journals that are not the app's, or whose edits are not valid, are left alone.
    pub fn find(&self, path: &Path, now: Option<FileIdentity>) -> Option<Found> {
        let folder = self.folder.as_ref()?;
        let mut names: Vec<String> = fs::read_dir(folder)
            .ok()?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| id_of(name).is_some())
            .collect();
        names.sort();
        names.truncate(MAX_JOURNALS);
        names
            .iter()
            .filter_map(|name| id_of(name))
            .find_map(|id| self.take(&id, path, now))
    }

    /// Journal `id`, if it is one for the file at `path` and not in use; it is then in use.
    pub fn take(&self, id: &JournalId, path: &Path, now: Option<FileIdentity>) -> Option<Found> {
        if self.lock().contains(id) {
            return None;
        }
        let (stored, read) = read(&self.file(id)?, path)?;
        // Checked by `read`: the nanoseconds never carry into the seconds.
        let then = FileIdentity::from_parts(
            stored.len,
            Duration::new(stored.modified_secs, stored.modified_nanos),
        );
        // Another tab may have taken it meanwhile.
        if !self.lock().insert(id.clone()) {
            return None;
        }
        Some(Found {
            id: id.clone(),
            edits: stored.edits,
            pictures: read.pictures,
            text_boxes: read.text_boxes,
            imports: read.imports,
            form_imports: read.form_imports,
            lost: stored.lost,
            same_file: now.is_some() && now == then,
        })
    }

    /// Deletes every journal this run does not use (clearing the recent files list, B2-12).
    pub fn clear_unused(&self) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        let in_use = self.lock().clone();
        for entry in entries.filter_map(Result::ok) {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // A leftover of an interrupted write (`local_data::write`) too.
            let stem = name.strip_suffix(".tmp").unwrap_or(&name);
            if id_of(stem).is_some_and(|id| !in_use.contains(&id)) {
                local_data::remove(&entry.path());
            }
        }
    }

    fn file(&self, id: &JournalId) -> Option<PathBuf> {
        Some(self.folder.as_ref()?.join(format!("{}.{EXTENSION}", id.0)))
    }

    fn lock(&self) -> MutexGuard<'_, HashSet<JournalId>> {
        self.in_use.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The id of a journal file name: 32 lowercase hex digits and the extension.
fn id_of(name: &str) -> Option<JournalId> {
    let hex = name.strip_suffix(EXTENSION)?.strip_suffix('.')?;
    (hex.len() == 2 * ID_BYTES
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| JournalId(hex.to_owned()))
}

/// The journal file's content; `None` if the file has no usable identity or its path no text.
fn encode(
    path: &Path,
    identity: Option<FileIdentity>,
    edits: &[Edit],
    named: Named,
    lost: u32,
) -> Option<Vec<u8>> {
    let (len, since_epoch) = identity?.parts()?;
    serde_json::to_vec(&Stored {
        version: VERSION,
        path: path.to_str()?.to_owned(),
        len,
        modified_secs: since_epoch.as_secs(),
        modified_nanos: since_epoch.subsec_nanos(),
        edits: edits.to_vec(),
        pictures: named
            .pictures
            .iter()
            .map(|(id, png)| StoredPicture {
                id: id.0,
                png: hex(png),
            })
            .collect(),
        text_boxes: named
            .text_boxes
            .iter()
            .map(|(id, model)| StoredTextBox {
                id: id.0,
                model: (*model).clone(),
            })
            .collect(),
        imports: named
            .imports
            .iter()
            .map(|(id, items)| StoredImport {
                id: id.0,
                items: (*items).to_vec(),
            })
            .collect(),
        form_imports: named
            .form_imports
            .iter()
            .map(|(id, fields)| StoredFormImport {
                id: id.0,
                fields: (*fields).to_vec(),
            })
            .collect(),
        lost,
    })
    .ok()
}

/// `bytes` as lowercase hex text.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

/// The bytes of lowercase hex `text`; `None` for anything else.
fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|&[high, low]| Some(digit(high)? << 4 | digit(low)?))
        .collect()
}

/// `Named`, read from a journal and checked.
struct Read {
    pictures: ReadPictures,
    text_boxes: ReadTextBoxes,
    imports: ReadImports,
    form_imports: ReadFormImports,
}

/// Journal `file`, if it is one the app could have written for the file at `path`; with its
/// pictures, prepared words, and prepared imports, decoded.
fn read(file: &Path, path: &Path) -> Option<(Stored, Read)> {
    let json = local_data::read(file, MAX_JOURNAL_BYTES as u64)?;
    let stored: Stored = serde_json::from_slice(&json).ok()?;
    let valid = stored.version == VERSION
        && Path::new(&stored.path).is_absolute()
        && key(Path::new(&stored.path)) == key(path)
        && stored.modified_nanos < 1_000_000_000
        && (!stored.edits.is_empty() || stored.lost > 0)
        && stored.edits.len() <= MAX_UNDO_EDITS as usize
        && stored.lost <= MAX_UNDO_EDITS
        && stored.edits.len() + stored.lost as usize <= MAX_UNDO_EDITS as usize
        // The journal cannot keep another file: it never has an edit that takes its pages.
        && stored
            .edits
            .iter()
            .all(|edit| !matches!(edit, Edit::InsertPages { .. } | Edit::ReplacePages { .. }) && edit.validate().is_ok());
    if !valid {
        return None;
    }
    let read = Read {
        pictures: pictures_of(&stored)?,
        text_boxes: text_boxes_of(&stored)?,
        imports: imports_of(&stored)?,
        form_imports: form_imports_of(&stored)?,
    };
    Some((stored, read))
}

/// The form data imports of a journal, if all are valid: bounded count, no duplicate id, each
/// non-empty, within `MAX_FORM_IMPORT_BYTES` and as the worker's are, and every `ImportFormData`
/// edit names one that is present (B9-05, #905, ADR 0042).
fn form_imports_of(stored: &Stored) -> Option<ReadFormImports> {
    if stored.form_imports.len() > MAX_IMPORTS {
        return None;
    }
    let mut imports = ReadFormImports::new();
    for kept in &stored.form_imports {
        let id = FormDataImportId(kept.id);
        if imports.iter().any(|(seen, _)| *seen == id)
            || kept.fields.is_empty()
            || check_prepared_form_data(&kept.fields).is_err()
            || form_import_journal_bytes(&kept.fields)? > MAX_FORM_IMPORT_BYTES
        {
            return None;
        }
        imports.push((id, kept.fields.clone()));
    }
    let named = stored.edits.iter().all(|edit| match edit {
        Edit::ImportFormData { import } => imports.iter().any(|(id, _)| id == import),
        _ => true,
    });
    named.then_some(imports)
}

/// The prepared XFDF imports of a journal, if all are valid: bounded count, no duplicate id,
/// each non-empty and within `MAX_SOURCE_ANNOTATIONS`, `MAX_SOURCE_TEXT_BOXES`, and
/// `MAX_XFDF_IMPORT_BYTES`, every annotation passes `Validate`, and every `ImportAnnotations`
/// edit names one that is present (B5-10, #447, ADR 0033).
fn imports_of(stored: &Stored) -> Option<ReadImports> {
    if stored.imports.len() > MAX_IMPORTS {
        return None;
    }
    let mut imports = ReadImports::new();
    for kept in &stored.imports {
        let id = AnnotationImportId(kept.id);
        if imports.iter().any(|(seen, _)| *seen == id)
            || kept.items.is_empty()
            || kept.items.len() > MAX_SOURCE_ANNOTATIONS as usize
        {
            return None;
        }
        let mut text_boxes = 0u32;
        for item in &kept.items {
            item.validate().ok()?;
            if matches!(item, PreparedXfdfAnnotation::TextBox { .. }) {
                text_boxes = text_boxes.saturating_add(1);
                if text_boxes > MAX_SOURCE_TEXT_BOXES {
                    return None;
                }
            }
        }
        if import_journal_bytes(&kept.items)? > MAX_XFDF_IMPORT_BYTES {
            return None;
        }
        imports.push((id, kept.items.clone()));
    }
    let named = stored.edits.iter().all(|edit| match edit {
        Edit::ImportAnnotations { import } => imports.iter().any(|(id, _)| id == import),
        _ => true,
    });
    named.then_some(imports)
}

/// The prepared words of a journal, if they are all good: each model passes the check every
/// model does (the worker checks it again, and cuts the subset again, when an edit puts it on a
/// page), no number twice, at most what a document keeps, and one for every text box the edits
/// put in (B2-29).
fn text_boxes_of(stored: &Stored) -> Option<ReadTextBoxes> {
    if stored.text_boxes.len() > MAX_TEXT_BOX_MODELS {
        return None;
    }
    let mut models = ReadTextBoxes::new();
    for kept in &stored.text_boxes {
        let id = TextBoxModelId(kept.id);
        if models.iter().any(|(seen, _)| *seen == id) || kept.model.validate().is_err() {
            return None;
        }
        models.push((id, kept.model.clone()));
    }
    let named = stored.edits.iter().all(|edit| match edit {
        Edit::AddTextBox { model, .. } => models.iter().any(|(id, _)| id == model),
        Edit::SetTextBox {
            model: Some(model), ..
        }
        | Edit::EditTextLine {
            model: Some(model), ..
        } => models.iter().any(|(id, _)| id == model),
        _ => true,
    });
    named.then_some(models)
}

/// The pictures of a journal, if they are all good: each a PNG file whose header says a size a
/// stamp can have, no number twice, and one for every picture the edits name (B2-08). The worker
/// checks and decodes a picture again when an edit puts it on a page.
fn pictures_of(stored: &Stored) -> Option<ReadPictures> {
    if stored.pictures.len() > MAX_PICTURES {
        return None;
    }
    let mut pictures = ReadPictures::new();
    for picture in &stored.pictures {
        let id = StampImageId(picture.id);
        let png = unhex(&picture.png).filter(|png| stamp_png_size(png).is_ok())?;
        if pictures.iter().any(|(seen, _)| *seen == id) {
            return None;
        }
        pictures.push((id, png));
    }
    let named = stored.edits.iter().all(|edit| match edit {
        Edit::AddImageStamp { image, .. } => pictures.iter().any(|(id, _)| id == image),
        Edit::AddWatermark {
            image: Some(image), ..
        } => pictures.iter().any(|(id, _)| id == image),
        _ => true,
    });
    named.then_some(pictures)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use ipc_contract::types::{
        FieldId, Rotation, Watermark, WatermarkContent, WatermarkPages, WatermarkPlace,
    };
    use ipc_contract::worker::{FieldWidget, ModelGlyph};

    use super::*;

    /// A data folder of its own for each test, removed when dropped.
    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let folder = std::env::temp_dir().join(format!(
                "pdf-reader-recovery-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&folder);
            Self(folder)
        }

        fn journals(&self) -> Journals {
            Journals::new(Some(self.0.join(FOLDER_NAME)))
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.0.join(FOLDER_NAME))
                .map(|entries| {
                    entries
                        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                        .collect()
                })
                .unwrap_or_default();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn file() -> PathBuf {
        PathBuf::from(r"C:\Users\someone\報告.pdf")
    }

    fn identity(len: u64) -> Option<FileIdentity> {
        FileIdentity::from_parts(len, Duration::new(1_790_000_000, 123))
    }

    fn edits() -> Vec<Edit> {
        vec![
            Edit::DeletePages { pages: vec![2] },
            Edit::RotatePages {
                pages: vec![0, 1],
                by: Rotation::Cw90,
            },
        ]
    }

    #[test]
    fn a_journal_left_by_an_earlier_run_is_found_for_its_file_only() {
        let folder = Folder::new();
        let earlier = folder.journals();
        let id = earlier.create().unwrap();
        earlier
            .write(&id, &file(), identity(1_000), &edits(), Named::default(), 0)
            .unwrap();
        assert_eq!(folder.files(), [format!("{}.json", id.0)]);
        // The name says nothing of the file.
        assert!(!folder.files()[0].contains("報告"));

        let later = folder.journals();
        assert_eq!(
            later.find(Path::new(r"C:\Users\someone\other.pdf"), identity(1_000)),
            None
        );
        // Windows paths ignore case.
        let found = later
            .find(Path::new(r"c:\users\SOMEONE\報告.PDF"), identity(1_000))
            .unwrap();
        assert_eq!(
            found,
            Found {
                id: id.clone(),
                edits: edits(),
                pictures: Vec::new(),
                text_boxes: Vec::new(),
                imports: Vec::new(),
                form_imports: Vec::new(),
                lost: 0,
                same_file: true
            }
        );
        // In use now: not offered twice.
        assert_eq!(later.find(&file(), identity(1_000)), None);
        later.remove(&id);
        assert!(folder.files().is_empty());
    }

    #[test]
    fn a_file_changed_since_is_told_apart() {
        let folder = Folder::new();
        let earlier = folder.journals();
        let id = earlier.create().unwrap();
        earlier
            .write(&id, &file(), identity(1_000), &edits(), Named::default(), 0)
            .unwrap();
        let found = folder.journals().find(&file(), identity(999)).unwrap();
        assert!(!found.same_file);
        assert!(!folder.journals().find(&file(), None).unwrap().same_file);
    }

    #[test]
    fn this_runs_journals_are_not_offered_until_released() {
        let folder = Folder::new();
        let journals = folder.journals();
        let id = journals.create().unwrap();
        journals
            .write(&id, &file(), identity(1_000), &edits(), Named::default(), 0)
            .unwrap();
        assert_eq!(journals.find(&file(), identity(1_000)), None);
        journals.release(&id);
        assert_eq!(journals.find(&file(), identity(1_000)).unwrap().id, id);
    }

    #[test]
    fn clearing_deletes_the_journals_not_in_use() {
        let folder = Folder::new();
        let earlier = folder.journals();
        let left = earlier.create().unwrap();
        earlier
            .write(
                &left,
                &file(),
                identity(1_000),
                &edits(),
                Named::default(),
                0,
            )
            .unwrap();
        let journals = folder.journals();
        let own = journals.create().unwrap();
        journals
            .write(
                &own,
                &file(),
                identity(1_000),
                &edits(),
                Named::default(),
                0,
            )
            .unwrap();
        fs::write(
            folder
                .0
                .join(FOLDER_NAME)
                .join(format!("{}.json.tmp", left.0)),
            b"{",
        )
        .unwrap();
        fs::write(
            folder.0.join(FOLDER_NAME).join("notes.txt"),
            b"not the app's",
        )
        .unwrap();

        journals.clear_unused();
        assert_eq!(
            folder.files(),
            [format!("{}.json", own.0), "notes.txt".to_owned()]
        );
    }

    #[test]
    fn a_journal_is_never_larger_than_the_limit() {
        let folder = Folder::new();
        let journals = folder.journals();
        let id = journals.create().unwrap();
        let all: Vec<u32> = (0..99_999).collect();
        let large = vec![Edit::DeletePages { pages: all }; 10];
        assert_eq!(
            Journals::check(&file(), identity(1_000), &large, Named::default(), 0),
            Err(TooLarge)
        );
        assert_eq!(
            journals.write(&id, &file(), identity(1_000), &large, Named::default(), 0),
            Err(TooLarge)
        );
        assert!(folder.files().is_empty());
        assert_eq!(
            Journals::check(&file(), identity(1_000), &edits(), Named::default(), 0),
            Ok(())
        );
        // Without the file's identity there is nothing to check a later file against.
        journals
            .write(&id, &file(), None, &edits(), Named::default(), 0)
            .unwrap();
        assert!(folder.files().is_empty());
    }

    #[test]
    fn journals_are_checked_as_untrusted_data() {
        let folder = Folder::new();
        let dir = folder.0.join(FOLDER_NAME);
        fs::create_dir_all(&dir).unwrap();
        let path = serde_json::to_string(&file().to_str().unwrap()).unwrap();
        let journal = |edits: &str, extra: &str| {
            format!(
                r#"{{"version":1,"path":{path},"len":1000,"modifiedSecs":1790000000,"modifiedNanos":123,"edits":{edits}{extra}}}"#
            )
        };
        let bad = [
            // Not JSON, another version, unknown fields.
            "{".to_owned(),
            journal(r#"[{"kind":"deletePages","pages":[2]}]"#, "")
                .replace("\"version\":1", "\"version\":2"),
            journal(r#"[{"kind":"deletePages","pages":[2]}]"#, r#","more":1"#),
            // An edit of a later version: none of the edits is made, not only those before it.
            journal(
                r#"[{"kind":"deletePages","pages":[2]},{"kind":"ofALaterVersion","page":0}]"#,
                "",
            ),
            // No edits, an edit that is not valid (a page twice), too many edits.
            journal("[]", ""),
            journal(r#"[{"kind":"deletePages","pages":[2,2]}]"#, ""),
            journal(
                &format!(
                    "[{}]",
                    vec![r#"{"kind":"deletePages","pages":[2]}"#; MAX_UNDO_EDITS as usize + 1]
                        .join(",")
                ),
                "",
            ),
            // Values of form scripts (#238): none, a field twice, more than one script may give,
            // text that is not clean, an entry that is not known.
            journal(r#"[{"kind":"setFieldValues","changes":[]}]"#, ""),
            journal(
                &format!(
                    r#"[{{"kind":"setFieldValues","changes":[{0},{0}]}}]"#,
                    r#"{"page":0,"field":5,"value":"a","shown":null}"#
                ),
                "",
            ),
            journal(
                &format!(
                    r#"[{{"kind":"setFieldValues","changes":[{}]}}]"#,
                    (0..=ipc_contract::limits::MAX_CHANGED_FIELDS)
                        .map(|index| format!(
                            r#"{{"page":0,"field":{},"value":"a","shown":null}}"#,
                            index + 1
                        ))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                "",
            ),
            journal(
                r#"[{"kind":"setFieldValues","changes":[{"page":0,"field":5,"value":"a","shown":"\u202e"}]}]"#,
                "",
            ),
            journal(
                r#"[{"kind":"setFieldValues","changes":[{"page":0,"field":5,"value":"a","shown":null,"script":"b"}]}]"#,
                "",
            ),
            // An edit of a later version.
            journal(r#"[{"kind":"notKnownHere"}]"#, ""),
            // A relative path.
            journal(r#"[{"kind":"deletePages","pages":[2]}]"#, "").replace(&path, r#""報告.pdf""#),
        ];
        for (index, content) in bad.iter().enumerate() {
            let name = format!("{index:032x}.json");
            fs::write(dir.join(&name), content).unwrap();
            assert_eq!(
                folder
                    .journals()
                    .find(Path::new("報告.pdf"), identity(1_000)),
                None,
                "{content}"
            );
            assert_eq!(
                folder.journals().find(&file(), identity(1_000)),
                None,
                "{content}"
            );
            // Left where it is, for a version that can read it.
            fs::remove_file(dir.join(name)).unwrap();
        }
        // Too large, even if it were valid.
        let mut huge = journal(r#"[{"kind":"deletePages","pages":[2]}]"#, "");
        huge.insert_str(1, &" ".repeat(MAX_JOURNAL_BYTES));
        fs::write(dir.join(format!("{:032x}.json", 0)), &huge).unwrap();
        assert_eq!(folder.journals().find(&file(), identity(1_000)), None);
        // A time the system cannot represent: no file is like that.
        let far = journal(r#"[{"kind":"deletePages","pages":[2]}]"#, "")
            .replace("1790000000", &u64::MAX.to_string());
        fs::write(dir.join(format!("{:032x}.json", 0)), far).unwrap();
        assert!(
            !folder
                .journals()
                .find(&file(), identity(1_000))
                .unwrap()
                .same_file
        );
        // And the same journal, the right size, is found.
        fs::write(
            dir.join(format!("{:032x}.json", 0)),
            journal(r#"[{"kind":"deletePages","pages":[2]}]"#, ""),
        )
        .unwrap();
        assert!(
            folder
                .journals()
                .find(&file(), identity(1_000))
                .unwrap()
                .same_file
        );
    }

    #[test]
    fn without_a_data_folder_nothing_is_kept() {
        let journals = Journals::new(None);
        assert_eq!(journals.create(), None);
        assert_eq!(journals.find(&file(), identity(1_000)), None);
        journals.clear_unused();
    }

    /// A PNG file as far as its header goes, which is all a journal's picture is checked for here
    /// (the worker decodes it when an edit puts it on a page).
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png
    }

    fn picture_stamp(image: u32) -> Edit {
        Edit::AddImageStamp {
            page: 0,
            rect: ipc_contract::types::Rect {
                x0: 100.0,
                y0: 100.0,
                x1: 228.0,
                y1: 164.0,
            },
            image: StampImageId(image),
            author: None,
        }
    }

    #[test]
    fn hex_text_is_lowercase_and_strict() {
        assert_eq!(hex(&[0, 15, 255, 0x4a]), "000fff4a");
        assert_eq!(unhex("000fff4a"), Some(vec![0, 15, 255, 0x4a]));
        assert_eq!(unhex(""), Some(Vec::new()));
        for bad in ["0", "000FFF", "0g", "00 0f", "é0"] {
            assert_eq!(unhex(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_pictures_of_picture_stamps_are_kept_as_hex_text_and_come_back() {
        let folder = Folder::new();
        let journals = folder.journals();
        let id = journals.create().unwrap();
        let picture = png(64, 32);
        let edits = vec![picture_stamp(3), Edit::DeletePages { pages: vec![2] }];
        journals
            .write(
                &id,
                &file(),
                identity(1_000),
                &edits,
                Named {
                    pictures: &[(StampImageId(3), &picture)],
                    ..Named::default()
                },
                0,
            )
            .unwrap();
        let text =
            fs::read_to_string(folder.0.join(FOLDER_NAME).join(format!("{}.json", id.0))).unwrap();
        assert!(text.contains(&hex(&picture)));
        journals.release(&id);
        let found = folder.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!(found.edits, edits);
        assert_eq!(found.pictures, [(StampImageId(3), picture)]);
    }

    #[test]
    fn a_journal_with_a_picture_it_cannot_have_is_not_the_apps() {
        let folder = Folder::new();
        let dir = folder.0.join(FOLDER_NAME);
        fs::create_dir_all(&dir).unwrap();
        let path = serde_json::to_string(&file().to_str().unwrap()).unwrap();
        let journal = |pictures: &str| {
            format!(
                r#"{{"version":1,"path":{path},"len":1000,"modifiedSecs":1790000000,"modifiedNanos":123,"edits":[{{"kind":"addImageStamp","page":0,"rect":{{"x0":100,"y0":100,"x1":228,"y1":164}},"image":3}}],"pictures":{pictures}}}"#
            )
        };
        let picture = |id: u32, png: &[u8]| format!(r#"{{"id":{id},"png":"{}"}}"#, hex(png));
        let good = journal(&format!("[{}]", picture(3, &png(64, 32))));
        let many: Vec<String> = (3..3 + crate::pictures::MAX_PICTURES as u32 + 1)
            .map(|id| picture(id, &png(8, 8)))
            .collect();
        let bad = [
            // The edit names a picture that is not there, or there is none.
            journal("[]"),
            journal(&format!("[{}]", picture(4, &png(64, 32)))),
            // Not hex in the app's way; not a PNG file; a size no stamp has; a number twice; and
            // more pictures than a document keeps.
            journal(r#"[{"id":3,"png":"89504E47"}]"#),
            journal(r#"[{"id":3,"png":"0"}]"#),
            journal(&format!("[{}]", picture(3, b"not a picture at all"))),
            journal(&format!("[{}]", picture(3, &png(0, 32)))),
            journal(&format!("[{}]", picture(3, &png(64, 5_000)))),
            journal(&format!(
                "[{},{}]",
                picture(3, &png(64, 32)),
                picture(3, &png(8, 8))
            )),
            journal(&format!("[{}]", many.join(","))),
            journal(r#"[{"id":3,"png":"","more":1}]"#),
        ];
        for (index, content) in bad.iter().enumerate() {
            let name = format!("{index:032x}.json");
            fs::write(dir.join(&name), content).unwrap();
            assert_eq!(
                folder.journals().find(&file(), identity(1_000)),
                None,
                "{content}"
            );
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::write(dir.join(format!("{:032x}.json", 0)), good).unwrap();
        let found = folder.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!(found.pictures, [(StampImageId(3), png(64, 32))]);
    }

    #[test]
    fn one_picture_fits_a_journal_and_two_of_the_largest_do_not() {
        let mut large = png(64, 32);
        large.resize(ipc_contract::limits::MAX_STAMP_PNG_BYTES, 0);
        let edits = vec![picture_stamp(3), picture_stamp(4)];
        let one = [(StampImageId(3), &large[..])];
        let two = [(StampImageId(3), &large[..]), (StampImageId(4), &large[..])];
        assert_eq!(
            Journals::check(
                &file(),
                identity(1_000),
                &edits,
                Named {
                    pictures: &one,
                    ..Named::default()
                },
                0,
            ),
            Ok(())
        );
        assert_eq!(
            Journals::check(
                &file(),
                identity(1_000),
                &edits,
                Named {
                    pictures: &two,
                    ..Named::default()
                },
                0,
            ),
            Err(TooLarge)
        );
    }

    #[test]
    fn what_a_journal_could_not_keep_is_counted() {
        let folder = Folder::new();
        let journals = folder.journals();
        let id = journals.create().unwrap();
        // Two edits kept, three left out.
        journals
            .write(&id, &file(), identity(1_000), &edits(), Named::default(), 3)
            .unwrap();
        let path = folder.0.join(FOLDER_NAME).join(format!("{}.json", id.0));
        assert!(fs::read_to_string(&path).unwrap().contains(r#""lost":3"#));
        journals.release(&id);
        let found = folder.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!((found.edits.len(), found.lost), (2, 3));
        // None kept at all is a journal too, if something was left out; and none of either is not.
        let other = Folder::new();
        let journals = other.journals();
        let id = journals.create().unwrap();
        journals
            .write(&id, &file(), identity(1_000), &[], Named::default(), 1)
            .unwrap();
        journals.release(&id);
        let found = other.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!((found.edits.len(), found.lost), (0, 1));
        let path = other.0.join(FOLDER_NAME).join(format!("{}.json", id.0));
        let empty = fs::read_to_string(&path)
            .unwrap()
            .replace(r#","lost":1"#, "");
        fs::write(&path, empty).unwrap();
        assert_eq!(other.journals().find(&file(), identity(1_000)), None);
    }

    #[test]
    fn a_journal_that_has_the_pages_of_another_file_or_too_many_left_out_is_not_the_apps() {
        let folder = Folder::new();
        let dir = folder.0.join(FOLDER_NAME);
        fs::create_dir_all(&dir).unwrap();
        let path = serde_json::to_string(&file().to_str().unwrap()).unwrap();
        let journal = |edits: &str, lost: u32| {
            format!(
                r#"{{"version":1,"path":{path},"len":1000,"modifiedSecs":1790000000,"modifiedNanos":123,"edits":{edits},"lost":{lost}}}"#
            )
        };
        let delete = r#"{"kind":"deletePages","pages":[2]}"#;
        let bad = [
            // The pages of another file cannot be in a journal: it cannot keep the file.
            journal(r#"[{"kind":"insertPages","at":1,"source":3}]"#, 0),
            journal(
                r#"[{"kind":"replacePages","first":1,"count":1,"source":3,"from":0,"to":0}]"#,
                0,
            ),
            // Nor a text box: its font is up to 64 MiB (B2-28; B2-29 keeps a subset).
            journal(
                r#"[{"kind":"addTextBox","page":0,"rect":{"x0":72.0,"y0":72.0,"x1":372.0,"y1":132.0},"model":7,"style":{"size":12.0,"color":{"r":0,"g":0,"b":0},"align":"left"}}]"#,
                0,
            ),
            // More left out than a document has edits.
            journal(&format!("[{delete}]"), MAX_UNDO_EDITS),
            journal("[]", MAX_UNDO_EDITS + 1),
        ];
        for (index, content) in bad.iter().enumerate() {
            let name = format!("{index:032x}.json");
            fs::write(dir.join(&name), content).unwrap();
            assert_eq!(
                folder.journals().find(&file(), identity(1_000)),
                None,
                "{content}"
            );
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::write(
            dir.join(format!("{:032x}.json", 0)),
            journal(&format!("[{delete}]"), 4),
        )
        .unwrap();
        assert_eq!(
            folder
                .journals()
                .find(&file(), identity(1_000))
                .map(|found| found.lost),
            Some(4)
        );
    }

    fn model() -> TextBoxModel {
        TextBoxModel {
            text: "Hi".to_owned(),
            font: "Arial".to_owned(),
            face: 0,
            view_only: false,
            base: "ABCDEF+Arial".to_owned(),
            ascent: 905,
            descent: -212,
            cap_height: 716,
            step: 1_150,
            bbox: [-665, -325, 2_000, 1_006],
            glyphs: vec![
                ModelGlyph {
                    ch: 'H',
                    cid: 1,
                    advance: 722,
                },
                ModelGlyph {
                    ch: 'i',
                    cid: 2,
                    advance: 222,
                },
            ],
            subset: vec![0, 1, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9],
        }
    }

    fn text_box(model: u32) -> Edit {
        Edit::AddTextBox {
            page: 0,
            rect: ipc_contract::types::Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 372.0,
                y1: 132.0,
            },
            model: TextBoxModelId(model),
            style: ipc_contract::types::TextBoxStyle {
                size: 12.0,
                color: ipc_contract::types::Rgb { r: 0, g: 0, b: 0 },
                align: ipc_contract::types::TextAlign::Left,
            },
            callout: None,
            author: None,
        }
    }

    #[test]
    fn the_prepared_words_of_text_boxes_are_kept_as_hex_text_and_come_back_checked() {
        let folder = Folder::new();
        let journals = folder.journals();
        let id = journals.create().unwrap();
        let words = model();
        let edits = vec![text_box(5), Edit::DeletePages { pages: vec![2] }];
        journals
            .write(
                &id,
                &file(),
                identity(1_000),
                &edits,
                Named {
                    text_boxes: &[(TextBoxModelId(5), &words)],
                    ..Named::default()
                },
                0,
            )
            .unwrap();
        let file_name = format!("{}.json", id.0);
        let dir = folder.0.join(FOLDER_NAME);
        let text = fs::read_to_string(dir.join(&file_name)).unwrap();
        // The subset is hex text, as a picture is, and the edit names the words by their number.
        assert!(
            text.contains(r#""subset":"000100000909090909090909""#),
            "{text}"
        );
        assert!(text.contains(r#""textBoxes":[{"id":5,"model":"#), "{text}");
        let found = folder.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!(found.text_boxes, [(TextBoxModelId(5), words.clone())]);
        assert_eq!(found.edits, edits);

        // A journal that is not the app's is left alone: it is read as untrusted data.
        fs::remove_file(dir.join(&file_name)).unwrap();
        let other = format!("{:032x}.json", 1);
        let variant = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
            change(&mut json);
            fs::write(dir.join(&other), json.to_string()).unwrap();
            let found = folder.journals().find(&file(), identity(1_000));
            fs::remove_file(dir.join(&other)).unwrap();
            found
        };
        assert!(variant(&|_| {}).is_some());
        let model_of = |json: &mut serde_json::Value| json["textBoxes"][0]["model"].take();
        // The words an edit names are not there, or are there twice.
        assert!(variant(&|json| json["textBoxes"] = serde_json::json!([])).is_none());
        assert!(variant(&|json| json["textBoxes"][0]["id"] = serde_json::json!(6)).is_none());
        assert!(
            variant(&|json| {
                let again = json["textBoxes"][0].clone();
                json["textBoxes"].as_array_mut().unwrap().push(again);
            })
            .is_none()
        );
        // A model that fails the check every model does: a character without a glyph, a name
        // that is no subset's, a width that cannot be, a subset that is not hex, a field it
        // does not have.
        assert!(
            variant(&|json| {
                json["textBoxes"][0]["model"]["glyphs"]
                    .as_array_mut()
                    .unwrap()
                    .pop();
            })
            .is_none()
        );
        for (field, value) in [
            ("base", serde_json::json!("Arial")),
            ("subset", serde_json::json!("xyz")),
            ("subset", serde_json::json!("000100")),
            ("extra", serde_json::json!(1)),
        ] {
            assert!(
                variant(&|json| json["textBoxes"][0]["model"][field] = value.clone()).is_none(),
                "{field}"
            );
        }
        assert!(
            variant(&|json| {
                let words = model_of(json);
                let mut words = words;
                words["glyphs"][0]["advance"] = serde_json::json!(60_000);
                json["textBoxes"][0]["model"] = words;
            })
            .is_none()
        );
    }

    #[test]
    fn recovery_handles_arbitrary_and_mutated_inputs_without_panic() {
        struct XorShift64(u64);
        impl XorShift64 {
            fn next_u64(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            fn next_u8(&mut self) -> u8 {
                self.next_u64() as u8
            }
        }

        let folder = Folder::new();
        let dir = folder.0.join(FOLDER_NAME);
        fs::create_dir_all(&dir).unwrap();
        let journal_file = dir.join(format!("{:032x}.json", 1));

        let valid_sample = encode(&file(), identity(1_000), &edits(), Named::default(), 0).unwrap();

        // 1. Truncations of sample
        for len in (0..=valid_sample.len()).step_by(4) {
            fs::write(&journal_file, &valid_sample[..len]).unwrap();
            let _ = read(&journal_file, &file());
        }

        // 2. Single-byte mutations at each position
        for pos in (0..valid_sample.len()).step_by(2) {
            for mutated_byte in [0x00, 0x7f, 0xff, b'{', b'"', b'0', b':', b','] {
                let mut mutated = valid_sample.clone();
                mutated[pos] = mutated_byte;
                fs::write(&journal_file, &mutated).unwrap();
                let _ = read(&journal_file, &file());
            }
        }

        // 3. Pseudo-random inputs with fixed seed
        let mut rng = XorShift64(0x123456789abcdef0);
        for _ in 0..300 {
            let len = (rng.next_u64() as usize) % 512;
            let mut buf = vec![0u8; len];
            for b in &mut buf {
                *b = rng.next_u8();
            }
            fs::write(&journal_file, &buf).unwrap();
            let _ = read(&journal_file, &file());
        }

        // 4. Over size limit (MAX_JOURNAL_BYTES = 4 MiB)
        let oversized = vec![b'a'; MAX_JOURNAL_BYTES + 1024];
        fs::write(&journal_file, &oversized).unwrap();
        assert!(read(&journal_file, &file()).is_none());
    }

    #[test]
    fn a_journal_keeps_watermark_picture() {
        let folder = Folder::new();
        let earlier = folder.journals();
        let id = earlier.create().unwrap();
        let png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let edit = Edit::AddWatermark {
            pages: vec![0],
            watermark: Watermark {
                content: WatermarkContent::Picture { width_pt: 100.0 },
                opacity: 50,
                diagonal: false,
                place: WatermarkPlace::Center,
                pages: WatermarkPages::All,
            },
            image: Some(StampImageId(7)),
        };
        let pictures = [(StampImageId(7), png.as_slice())];
        earlier
            .write(
                &id,
                &file(),
                identity(1_000),
                std::slice::from_ref(&edit),
                Named {
                    pictures: &pictures,
                    ..Named::default()
                },
                0,
            )
            .unwrap();
        let found = folder.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!(found.edits, vec![edit]);
        assert_eq!(found.pictures, vec![(StampImageId(7), png.to_vec())]);
    }

    #[test]
    fn edit_text_line_journal_compat_validation_size_and_measurement() {
        use ipc_contract::limits::MAX_OCR_EDIT_LINES;
        use ipc_contract::types::{Point, Quad, TextLine};

        let make_line = |text: &str, y: f32| {
            let count = text.chars().count();
            let width = count as f32 * 6.5;
            TextLine {
                text: text.to_owned(),
                quad: Quad {
                    ul: Point { x: 72.0, y },
                    ur: Point { x: 72.0 + width, y },
                    ll: Point {
                        x: 72.0,
                        y: y + 12.0,
                    },
                    lr: Point {
                        x: 72.0 + width,
                        y: y + 12.0,
                    },
                },
                edges: (0..=count)
                    .map(|i| (i as f32 * 6.5 * 100.0).round() / 100.0)
                    .collect(),
            }
        };

        let folder = Folder::new();
        let dir = folder.0.join(FOLDER_NAME);
        fs::create_dir_all(&dir).unwrap();
        let path_json = serde_json::to_string(&file().to_str().unwrap()).unwrap();
        let journal = |edits: &str| {
            format!(
                r#"{{"version":1,"path":{path_json},"len":1000,"modifiedSecs":1790000000,"modifiedNanos":123,"edits":{edits}}}"#
            )
        };

        // 1. Old #768 / #776 format (no `ocrLines` field) still reads cleanly.
        let old_file = dir.join(format!("{:032x}.json", 10));
        fs::write(
            &old_file,
            journal(
                r#"[{"kind":"editTextLine","page":0,"line":0,"expected":"Old","text":"New","model":null}]"#,
            ),
        )
        .unwrap();
        let found = folder.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!(
            found.edits,
            vec![Edit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Old".to_owned(),
                text: "New".to_owned(),
                model: None,
                ocr_lines: None,
            }]
        );
        fs::remove_file(&old_file).unwrap();

        // 2. Bad `ocrLines` fields in a journal are rejected when reading.
        let mut non_mono = make_line("Abc", 100.0);
        non_mono.edges = vec![0.0, 12.0, 6.0, 18.0];
        let mut bad_edges_len = make_line("Abc", 100.0);
        bad_edges_len.edges = vec![0.0, 6.0];
        let mut bad_coord = make_line("Abc", 100.0);
        bad_coord.quad.ur.x = 1e9;
        let bad_ctrl = make_line("Ab\u{0007}c", 100.0);
        let too_many_lines: Vec<TextLine> = (0..=MAX_OCR_EDIT_LINES)
            .map(|i| make_line("a", 10.0 + (i % 500) as f32))
            .collect();

        let bad_edits = [
            Edit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Abc".to_owned(),
                text: "Xyz".to_owned(),
                model: None,
                ocr_lines: Some(vec![]),
            },
            Edit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Abc".to_owned(),
                text: "Xyz".to_owned(),
                model: None,
                ocr_lines: Some(vec![non_mono]),
            },
            Edit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Abc".to_owned(),
                text: "Xyz".to_owned(),
                model: None,
                ocr_lines: Some(vec![bad_edges_len]),
            },
            Edit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Abc".to_owned(),
                text: "Xyz".to_owned(),
                model: None,
                ocr_lines: Some(vec![bad_coord]),
            },
            Edit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Abc".to_owned(),
                text: "Xyz".to_owned(),
                model: None,
                ocr_lines: Some(vec![bad_ctrl]),
            },
            Edit::EditTextLine {
                page: 0,
                line: 0,
                expected: "a".to_owned(),
                text: "b".to_owned(),
                model: None,
                ocr_lines: Some(too_many_lines),
            },
        ];
        for (idx, bad) in bad_edits.iter().enumerate() {
            let p = dir.join(format!("{:032x}.json", 20 + idx));
            let body = encode(
                &file(),
                identity(1_000),
                std::slice::from_ref(bad),
                Named::default(),
                0,
            )
            .unwrap();
            fs::write(&p, body).unwrap();
            assert_eq!(
                folder.journals().find(&file(), identity(1_000)),
                None,
                "bad ocr_lines case {idx} should be rejected"
            );
            fs::remove_file(&p).unwrap();
        }

        // 3. Journals::check counts `ocr_lines` size and refuses > MAX_JOURNAL_BYTES.
        let dense_line = make_line(&"X".repeat(200), 100.0);
        let big_edit = Edit::EditTextLine {
            page: 0,
            line: 0,
            expected: "X".to_owned(),
            text: "Y".to_owned(),
            model: None,
            ocr_lines: Some(vec![dense_line; 450]),
        };
        let huge = vec![big_edit; 8];
        assert_eq!(
            Journals::check(&file(), identity(1_000), &huge, Named::default(), 0),
            Err(TooLarge)
        );

        // 4. Measure typical page journal overhead for PR reporting.
        let base_edit = Edit::EditTextLine {
            page: 0,
            line: 0,
            expected: "Line 01".to_owned(),
            text: "Line 01 edited".to_owned(),
            model: None,
            ocr_lines: None,
        };
        let base_len = encode(
            &file(),
            identity(1_000),
            std::slice::from_ref(&base_edit),
            Named::default(),
            0,
        )
        .unwrap()
        .len();

        let en_40_lines: Vec<TextLine> = (0..40)
            .map(|i| {
                make_line(
                    "The quick brown fox jumps over the lazy dog in this paragraph.",
                    72.0 + i as f32 * 16.0,
                )
            })
            .collect();
        let en_edit = Edit::EditTextLine {
            page: 0,
            line: 0,
            expected: "Line 01".to_owned(),
            text: "Line 01 edited".to_owned(),
            model: None,
            ocr_lines: Some(en_40_lines),
        };
        let en_len = encode(
            &file(),
            identity(1_000),
            std::slice::from_ref(&en_edit),
            Named::default(),
            0,
        )
        .unwrap()
        .len();

        let zh_40_lines: Vec<TextLine> = (0..40)
            .map(|i| {
                make_line(
                    "這是一頁典型中文掃描文件的辨識文字範例段落用來量測崩潰復原日誌增加的位元組數。",
                    72.0 + i as f32 * 18.0,
                )
            })
            .collect();
        let zh_edit = Edit::EditTextLine {
            page: 0,
            line: 0,
            expected: "Line 01".to_owned(),
            text: "Line 01 edited".to_owned(),
            model: None,
            ocr_lines: Some(zh_40_lines),
        };
        let zh_len = encode(
            &file(),
            identity(1_000),
            std::slice::from_ref(&zh_edit),
            Named::default(),
            0,
        )
        .unwrap()
        .len();

        eprintln!(
            "ADR 0037 journal overhead: base={base_len} B, EN 40 lines (2480 chars) delta={} B, ZH 40 lines (1600 chars) delta={} B",
            en_len - base_len,
            zh_len - base_len,
        );
        assert!(en_len > base_len && zh_len > base_len);
    }

    #[test]
    fn xfdf_imports_are_kept_in_journal_with_hex_subsets_and_enforced_by_size_cap() {
        let folder = Folder::new();
        let journals = folder.journals();
        let id = journals.create().unwrap();

        let make_box = |subset_len: usize| {
            let mut subset = vec![0u8; subset_len.max(12)];
            subset[..4].copy_from_slice(&[0, 1, 0, 0]);
            PreparedXfdfAnnotation::TextBox {
                page: 0,
                rect: ipc_contract::types::Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 272.0,
                    y1: 132.0,
                },
                model: TextBoxModel {
                    text: "Hi".to_owned(),
                    font: "Arial".to_owned(),
                    face: 0,
                    view_only: false,
                    base: "ABCDEF+Arial".to_owned(),
                    ascent: 905,
                    descent: -212,
                    cap_height: 716,
                    step: 1_150,
                    bbox: [-665, -325, 2_000, 1_006],
                    glyphs: vec![
                        ModelGlyph {
                            ch: 'H',
                            cid: 1,
                            advance: 722,
                        },
                        ModelGlyph {
                            ch: 'i',
                            cid: 2,
                            advance: 278,
                        },
                    ],
                    subset,
                },
                style: ipc_contract::types::TextBoxStyle {
                    size: 12.0,
                    color: ipc_contract::types::Rgb { r: 0, g: 0, b: 0 },
                    align: ipc_contract::types::TextAlign::Left,
                },
            }
        };

        let items = vec![
            PreparedXfdfAnnotation::Note {
                page: 0,
                at: ipc_contract::types::Point { x: 50.0, y: 60.0 },
                text: "Imported note".to_owned(),
            },
            make_box(64),
        ];
        let import_id = AnnotationImportId(4);
        let edits = vec![Edit::ImportAnnotations { import: import_id }];
        let measured = import_journal_bytes(&items).unwrap();
        assert!(measured < MAX_XFDF_IMPORT_BYTES);

        journals
            .write(
                &id,
                &file(),
                identity(1_000),
                &edits,
                Named {
                    imports: &[(import_id, &items)],
                    ..Named::default()
                },
                0,
            )
            .unwrap();

        journals.release(&id);
        let found = folder.journals().find(&file(), identity(1_000)).unwrap();
        assert_eq!(found.edits, edits);
        assert_eq!(found.imports, vec![(import_id, items)]);

        // A single import whose text box subsets push serialized JSON past MAX_XFDF_IMPORT_BYTES (3 MiB)
        let huge_boxes: Vec<PreparedXfdfAnnotation> = (0..10).map(|_| make_box(200_000)).collect();
        // 10 * 200_000 * 2 (hex) = ~4 MiB > MAX_XFDF_IMPORT_BYTES
        assert!(import_journal_bytes(&huge_boxes).unwrap() > MAX_XFDF_IMPORT_BYTES);
    }

    #[test]
    fn form_data_imports_are_kept_in_the_journal_and_checked_when_read() {
        let folder = Folder::new();
        let widget = |field: u32| FieldWidget {
            page: 0,
            field: FieldId(field),
        };
        let fields = vec![
            PreparedFieldValue {
                value: "陳小華\nsecond line".to_owned(),
                widgets: vec![widget(5), widget(6)],
            },
            PreparedFieldValue {
                value: String::new(),
                widgets: vec![widget(7)],
            },
        ];
        let edit = Edit::ImportFormData {
            import: FormDataImportId(2),
        };
        let write = |fields: &[PreparedFieldValue], number: u32| {
            let journals = folder.journals();
            let id = journals.create().unwrap();
            journals
                .write(
                    &id,
                    &file(),
                    identity(1_000),
                    std::slice::from_ref(&edit),
                    Named {
                        form_imports: &[(FormDataImportId(number), fields)],
                        ..Named::default()
                    },
                    0,
                )
                .unwrap();
            journals.release(&id);
            let found = folder.journals().find(&file(), identity(1_000));
            journals.remove(&id);
            found
        };

        let found = write(&fields, 2).unwrap();
        assert_eq!(found.edits, std::slice::from_ref(&edit));
        assert_eq!(found.form_imports, [(FormDataImportId(2), fields.clone())]);

        // The edit names none, one without a value, a widget twice, and more than one import may be.
        assert_eq!(write(&fields, 3), None);
        assert_eq!(write(&[], 2), None);
        let twice = [fields[0].clone(), fields[0].clone()];
        assert_eq!(write(&twice, 2), None);
        let many: Vec<_> = (0..200)
            .map(|index| PreparedFieldValue {
                value: "v".repeat(16 * 1024),
                widgets: vec![widget(index + 1)],
            })
            .collect();
        assert!(form_import_journal_bytes(&many).unwrap() > MAX_FORM_IMPORT_BYTES);
        assert_eq!(write(&many, 2), None);
        assert!(write(&many[..190], 2).is_some());
    }
}
