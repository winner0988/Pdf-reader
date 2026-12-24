//! Prepared imports kept by the main process for an open document: XFDF annotations (B5-10,
//! #447, ADR 0033) and form data (B9-05, #905, ADR 0042).
//!
//! Mirroring `pictures.rs` and `text_boxes.rs`: the frontend receives only an opaque
//! [`AnnotationImportId`] or [`FormDataImportId`] and summary counts (never paths, raw content,
//! annotation payloads, or field values). What was prepared (including text box font subsets)
//! stays here for as long as an edit in undo/redo history references it, and is persisted
//! alongside edits in the crash recovery journal (`recovery.rs`).

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use ipc_contract::limits::{MAX_FORM_DATA_BYTES, MAX_UNDO_EDITS, MAX_XFDF_BYTES};
use ipc_contract::types::{
    AnnotationImportId, Edit, FormDataImportId, FormDataRefusalReason, XfdfRefusalReason,
};
use ipc_contract::worker::{PreparedFieldValue, PreparedXfdfAnnotation};

/// Most prepared imports of one kind one document keeps at once.
pub const MAX_IMPORTS: usize = MAX_UNDO_EDITS as usize;

/// Most bytes of prepared imports of one kind kept in memory per document (64 MiB).
pub const MAX_IMPORT_MEMORY_BYTES: usize = 64 * 1024 * 1024;

/// There is no room for another prepared import: every kept one is used by an edit.
#[derive(Debug, PartialEq, Eq)]
pub struct Full;

/// One of the things an import puts into the document.
pub trait Item: Clone {
    /// What an edit names the import by.
    type Id: Copy + PartialEq + std::fmt::Debug;

    fn id(number: u32) -> Self::Id;
    fn number(id: Self::Id) -> u32;
    /// The import of this kind `edit` makes.
    fn used_by(edit: &Edit) -> Option<Self::Id>;
    /// About how much memory it takes.
    fn approx_bytes(&self) -> usize;
}

impl Item for PreparedXfdfAnnotation {
    type Id = AnnotationImportId;

    fn id(number: u32) -> AnnotationImportId {
        AnnotationImportId(number)
    }

    fn number(id: AnnotationImportId) -> u32 {
        id.0
    }

    fn used_by(edit: &Edit) -> Option<AnnotationImportId> {
        match edit {
            Edit::ImportAnnotations { import } => Some(*import),
            _ => None,
        }
    }

    fn approx_bytes(&self) -> usize {
        match self {
            PreparedXfdfAnnotation::Highlight { quads, .. } => 64 + quads.len() * 64,
            PreparedXfdfAnnotation::Note { text, .. } => 64 + text.len(),
            PreparedXfdfAnnotation::Ink { strokes, .. } => {
                64 + strokes.iter().map(|s| s.len() * 16).sum::<usize>()
            }
            PreparedXfdfAnnotation::Stamp { .. } | PreparedXfdfAnnotation::Shape { .. } => 96,
            PreparedXfdfAnnotation::TextBox { model, .. } => {
                128 + model.text.len() + model.subset.len() + model.glyphs.len() * 12
            }
        }
    }
}

impl Item for PreparedFieldValue {
    type Id = FormDataImportId;

    fn id(number: u32) -> FormDataImportId {
        FormDataImportId(number)
    }

    fn number(id: FormDataImportId) -> u32 {
        id.0
    }

    fn used_by(edit: &Edit) -> Option<FormDataImportId> {
        match edit {
            Edit::ImportFormData { import } => Some(*import),
            _ => None,
        }
    }

    fn approx_bytes(&self) -> usize {
        64 + self.value.len() + self.widgets.len() * 8
    }
}

#[derive(Debug, Clone)]
struct KeptImport<T: Item> {
    id: T::Id,
    items: Arc<Vec<T>>,
    approx_bytes: usize,
    /// Document `edit_count` when parsed; `None` if restored from a crash-recovery journal.
    base_edit_count: Option<u64>,
}

/// Prepared imports of one kind owned by one open document.
#[derive(Debug, Clone)]
pub struct Imports<T: Item> {
    kept: Vec<KeptImport<T>>,
    next: u32,
}

/// Prepared XFDF annotation imports.
pub type AnnotationImports = Imports<PreparedXfdfAnnotation>;

/// Prepared form data imports.
pub type FormDataImports = Imports<PreparedFieldValue>;

impl<T: Item> Default for Imports<T> {
    fn default() -> Self {
        Self {
            kept: Vec::new(),
            next: 0,
        }
    }
}

fn approx_bytes_of<T: Item>(items: &[T]) -> usize {
    items.iter().map(T::approx_bytes).sum()
}

impl<T: Item> Imports<T> {
    /// Clones what was prepared under `id` to send to the worker.
    pub fn items(&self, id: T::Id) -> Option<Vec<T>> {
        self.kept
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.items.as_ref().clone())
    }

    /// Borrowed slice of what was prepared under `id`.
    pub fn slice(&self, id: T::Id) -> Option<&[T]> {
        self.kept
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.items.as_slice())
    }

    /// Whether `id` was parsed at `current_edit_count` (ADR 0033: if another edit occurred after
    /// parsing and before confirming, the import must be refused so the user retries).
    pub fn is_fresh(&self, id: T::Id, current_edit_count: u64) -> bool {
        self.kept
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| entry.base_edit_count == Some(current_edit_count))
    }

    /// Keeps `items` under a new id, dropping previously prepared imports not referenced by
    /// `history`.
    pub fn add<'a>(
        &mut self,
        items: Vec<T>,
        base_edit_count: u64,
        history: impl IntoIterator<Item = &'a Edit>,
    ) -> Result<T::Id, Full> {
        let used: Vec<T::Id> = history.into_iter().filter_map(T::used_by).collect();
        self.kept.retain(|entry| used.contains(&entry.id));
        let approx = approx_bytes_of(&items);
        let used_bytes: usize = self.kept.iter().map(|e| e.approx_bytes).sum();
        if self.kept.len() >= MAX_IMPORTS
            || used_bytes.saturating_add(approx) > MAX_IMPORT_MEMORY_BYTES
        {
            return Err(Full);
        }
        let id = T::id(self.next);
        self.next = self.next.saturating_add(1);
        self.kept.push(KeptImport {
            id,
            items: Arc::new(items),
            approx_bytes: approx,
            base_edit_count: Some(base_edit_count),
        });
        Ok(id)
    }

    /// The prepared imports referenced by `edits`, each once in first-use order: what a crash
    /// recovery journal keeps.
    pub fn used_by<'a>(&'a self, edits: &[Edit]) -> Vec<(T::Id, &'a [T])> {
        let mut found: Vec<(T::Id, &[T])> = Vec::new();
        for id in edits.iter().filter_map(T::used_by) {
            if found.iter().all(|(seen, _)| *seen != id)
                && let Some(entry) = self.kept.iter().find(|entry| entry.id == id)
            {
                found.push((id, entry.items.as_slice()));
            }
        }
        found
    }

    /// Takes prepared imports restored from a crash recovery journal under their own ids. They
    /// take the place of ones kept under the same ids: numbers start again with every open
    /// document, and before a recovery no edit uses what was read since.
    pub fn restore(&mut self, imports: Vec<(T::Id, Vec<T>)>) {
        for (id, items) in imports {
            self.kept.retain(|entry| entry.id != id);
            let approx_bytes = approx_bytes_of(&items);
            self.next = self.next.max(T::number(id).saturating_add(1));
            self.kept.push(KeptImport {
                id,
                items: Arc::new(items),
                approx_bytes,
                base_edit_count: None,
            });
        }
    }
}

/// Why a file to import was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unread {
    Unreadable,
    NotRegularFile,
    TooLarge,
}

impl From<Unread> for XfdfRefusalReason {
    fn from(why: Unread) -> Self {
        match why {
            Unread::Unreadable => Self::Unreadable,
            Unread::NotRegularFile => Self::NotRegularFile,
            Unread::TooLarge => Self::TooLargeFile,
        }
    }
}

impl From<Unread> for FormDataRefusalReason {
    fn from(why: Unread) -> Self {
        match why {
            Unread::Unreadable => Self::Unreadable,
            Unread::NotRegularFile => Self::NotRegularFile,
            Unread::TooLarge => Self::TooLargeFile,
        }
    }
}

/// Reads the XFDF file at `path`, of at most `MAX_XFDF_BYTES` (ADR 0033).
pub fn read_xfdf_file(path: &Path) -> Result<Vec<u8>, XfdfRefusalReason> {
    Ok(read_file(path, MAX_XFDF_BYTES)?)
}

/// Reads the form data file at `path`, of at most `MAX_FORM_DATA_BYTES` (ADR 0042).
pub fn read_form_data_file(path: &Path) -> Result<Vec<u8>, FormDataRefusalReason> {
    Ok(read_file(path, MAX_FORM_DATA_BYTES)?)
}

/// Opens `path`, checks on the **open handle** that it is a regular file no larger than
/// `max_bytes`, and reads at most `max_bytes + 1` bytes so a file growing after the metadata
/// check is still rejected.
fn read_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, Unread> {
    read_handle(File::open(path).map_err(|_| Unread::Unreadable)?, max_bytes)
}

fn read_handle(file: File, max_bytes: usize) -> Result<Vec<u8>, Unread> {
    let metadata = file.metadata().map_err(|_| Unread::Unreadable)?;
    if !metadata.is_file() {
        return Err(Unread::NotRegularFile);
    }
    if metadata.len() > max_bytes as u64 {
        return Err(Unread::TooLarge);
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(max_bytes));
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| Unread::Unreadable)?;
    if bytes.len() > max_bytes {
        return Err(Unread::TooLarge);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    use ipc_contract::types::Point;

    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pdf-reader-xfdf-imports-{}-{}-{tag}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_items() -> Vec<PreparedXfdfAnnotation> {
        vec![PreparedXfdfAnnotation::Note {
            page: 0,
            at: Point { x: 10.0, y: 20.0 },
            text: "Hello".to_owned(),
        }]
    }

    #[test]
    fn imports_keep_referenced_entries_and_enforce_freshness() {
        let mut imports = AnnotationImports::default();
        let a = imports.add(sample_items(), 0, []).unwrap();
        assert!(imports.is_fresh(a, 0));
        assert!(!imports.is_fresh(a, 1));

        let edit_a = Edit::ImportAnnotations { import: a };
        let b = imports.add(sample_items(), 1, [&edit_a]).unwrap();
        assert!(imports.items(a).is_some());
        assert!(imports.items(b).is_some());
        assert_eq!(imports.used_by(std::slice::from_ref(&edit_a)).len(), 1);

        // Unused entry `b` is dropped on the next add.
        let c = imports.add(sample_items(), 2, [&edit_a]).unwrap();
        assert!(imports.items(a).is_some());
        assert!(imports.items(b).is_none());
        assert!(imports.items(c).is_some());
        assert!(c.0 > b.0);
    }

    #[test]
    fn form_data_imports_are_kept_apart_from_annotations() {
        let value = |value: &str| {
            vec![PreparedFieldValue {
                value: value.to_owned(),
                widgets: Vec::new(),
            }]
        };
        let mut imports = FormDataImports::default();
        let a = imports.add(value("a"), 0, []).unwrap();
        // An import of annotations with the same number keeps nothing.
        let other = Edit::ImportAnnotations {
            import: AnnotationImportId(a.0),
        };
        let b = imports.add(value("b"), 0, [&other]).unwrap();
        assert!(imports.items(a).is_none());
        assert!(imports.used_by(&[other]).is_empty());
        let used = Edit::ImportFormData { import: b };
        assert_eq!(imports.used_by(&[used.clone(), used.clone()]).len(), 1);

        let mut later = FormDataImports::default();
        later.restore(vec![(b, value("b"))]);
        assert_eq!(later.items(b), Some(value("b")));
        // One from a journal was not just parsed.
        assert!(!later.is_fresh(b, 0));
        assert_eq!(later.add(value("c"), 0, [&used]).unwrap().0, b.0 + 1);

        // One read since the file was opened, with the number of the journal's, gives way to it.
        let mut later = FormDataImports::default();
        let read = later.add(value("read since"), 0, []).unwrap();
        later.restore(vec![(read, value("journal")), (b, value("b"))]);
        assert_eq!(later.items(read), Some(value("journal")));
        assert!(!later.is_fresh(read, 0));
        assert_eq!(later.items(b), Some(value("b")));
        assert_eq!(later.kept.len(), 2);

        let mut full = FormDataImports::default();
        let long = value(&"v".repeat(MAX_IMPORT_MEMORY_BYTES / 2));
        let first = full.add(long.clone(), 0, []).unwrap();
        let first = Edit::ImportFormData { import: first };
        assert_eq!(full.add(long, 0, [&first]), Err(Full));
    }

    #[test]
    fn read_xfdf_file_checks_regular_file_and_size_cap_on_open_handle() {
        let dir = temp_dir("handle");
        // Directory is not a regular file (on Windows File::open on a dir fails with Unreadable,
        // so both Unreadable and NotRegularFile are safe refusals).
        assert!(matches!(
            read_xfdf_file(&dir),
            Err(XfdfRefusalReason::NotRegularFile | XfdfRefusalReason::Unreadable)
        ));

        let missing = dir.join("missing.xfdf");
        assert_eq!(read_xfdf_file(&missing), Err(XfdfRefusalReason::Unreadable));

        let ok_file = dir.join("ok.xfdf");
        fs::write(&ok_file, b"<xfdf><annots/></xfdf>").unwrap();
        assert_eq!(read_xfdf_file(&ok_file).unwrap(), b"<xfdf><annots/></xfdf>");

        // Test exact boundary and +1 rejection using read_handle with a small cap
        let exact = dir.join("exact.xfdf");
        fs::write(&exact, vec![b'a'; 16]).unwrap();
        assert_eq!(
            read_handle(File::open(&exact).unwrap(), 16).unwrap().len(),
            16
        );
        let over = dir.join("over.xfdf");
        fs::write(&over, vec![b'a'; 17]).unwrap();
        assert_eq!(
            read_handle(File::open(&over).unwrap(), 16),
            Err(Unread::TooLarge)
        );

        // Form data is read the same way, with its own reasons.
        assert_eq!(read_form_data_file(&exact).unwrap().len(), 16);
        assert_eq!(
            read_form_data_file(&missing),
            Err(FormDataRefusalReason::Unreadable)
        );
        let huge = File::create(dir.join("huge.fdf")).unwrap();
        huge.set_len(MAX_FORM_DATA_BYTES as u64 + 1).unwrap();
        drop(huge);
        assert_eq!(
            read_form_data_file(&dir.join("huge.fdf")),
            Err(FormDataRefusalReason::TooLargeFile)
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
