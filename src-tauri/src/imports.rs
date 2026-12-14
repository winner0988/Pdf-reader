//! Prepared XFDF annotation imports kept by the main process for an open document (B5-10,
//! #447, ADR 0033).
//!
//! Mirroring `pictures.rs` and `text_boxes.rs`: the frontend receives only an opaque
//! [`AnnotationImportId`] and summary counts (never paths, raw XML, or annotation payloads).
//! The prepared annotations (including text box font subsets) stay here for as long as an edit in
//! undo/redo history references them, and are persisted alongside edits in the crash recovery
//! journal (`recovery.rs`).

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use ipc_contract::limits::{MAX_UNDO_EDITS, MAX_XFDF_BYTES};
use ipc_contract::types::{AnnotationImportId, Edit, XfdfRefusalReason};
use ipc_contract::worker::PreparedXfdfAnnotation;

/// Most prepared XFDF imports one document keeps at once.
pub const MAX_IMPORTS: usize = MAX_UNDO_EDITS as usize;

/// Most bytes of prepared XFDF import payloads kept in memory per document (64 MiB).
pub const MAX_IMPORT_MEMORY_BYTES: usize = 64 * 1024 * 1024;

/// There is no room for another prepared XFDF import: every kept one is used by an edit.
#[derive(Debug, PartialEq, Eq)]
pub struct Full;

#[derive(Debug)]
struct KeptImport {
    id: AnnotationImportId,
    items: Arc<Vec<PreparedXfdfAnnotation>>,
    approx_bytes: usize,
    /// Document `edit_count` when parsed; `None` if restored from a crash-recovery journal.
    base_edit_count: Option<u64>,
}

/// Prepared XFDF imports owned by one open document.
#[derive(Debug, Default)]
pub struct Imports {
    kept: Vec<KeptImport>,
    next: u32,
}

fn used_by(edit: &Edit) -> Option<AnnotationImportId> {
    match edit {
        Edit::ImportAnnotations { import } => Some(*import),
        _ => None,
    }
}

fn approx_bytes_of(items: &[PreparedXfdfAnnotation]) -> usize {
    items
        .iter()
        .map(|item| match item {
            PreparedXfdfAnnotation::Highlight { quads, .. } => 64 + quads.len() * 64,
            PreparedXfdfAnnotation::Note { text, .. } => 64 + text.len(),
            PreparedXfdfAnnotation::Ink { strokes, .. } => {
                64 + strokes.iter().map(|s| s.len() * 16).sum::<usize>()
            }
            PreparedXfdfAnnotation::Stamp { .. } | PreparedXfdfAnnotation::Shape { .. } => 96,
            PreparedXfdfAnnotation::TextBox { model, .. } => {
                128 + model.text.len() + model.subset.len() + model.glyphs.len() * 12
            }
        })
        .sum()
}

impl Imports {
    /// Clones the prepared annotations named by `id` to send to the worker.
    pub fn items(&self, id: AnnotationImportId) -> Option<Vec<PreparedXfdfAnnotation>> {
        self.kept
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.items.as_ref().clone())
    }

    /// Borrowed slice of the prepared annotations named by `id`.
    pub fn slice(&self, id: AnnotationImportId) -> Option<&[PreparedXfdfAnnotation]> {
        self.kept
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.items.as_slice())
    }

    /// Whether `id` was parsed at `current_edit_count` (ADR 0033: if another edit occurred after
    /// parsing and before confirming, the import must be refused so the user retries).
    pub fn is_fresh(&self, id: AnnotationImportId, current_edit_count: u64) -> bool {
        self.kept
            .iter()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| entry.base_edit_count == Some(current_edit_count))
    }

    /// Keeps `items` under a new id, dropping previously prepared imports not referenced by
    /// `history`.
    pub fn add<'a>(
        &mut self,
        items: Vec<PreparedXfdfAnnotation>,
        base_edit_count: u64,
        history: impl IntoIterator<Item = &'a Edit>,
    ) -> Result<AnnotationImportId, Full> {
        let used: Vec<AnnotationImportId> = history.into_iter().filter_map(used_by).collect();
        self.kept.retain(|entry| used.contains(&entry.id));
        let approx = approx_bytes_of(&items);
        let used_bytes: usize = self.kept.iter().map(|e| e.approx_bytes).sum();
        if self.kept.len() >= MAX_IMPORTS
            || used_bytes.saturating_add(approx) > MAX_IMPORT_MEMORY_BYTES
        {
            return Err(Full);
        }
        let id = AnnotationImportId(self.next);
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
    pub fn used_by<'a>(
        &'a self,
        edits: &[Edit],
    ) -> Vec<(AnnotationImportId, &'a [PreparedXfdfAnnotation])> {
        let mut found: Vec<(AnnotationImportId, &[PreparedXfdfAnnotation])> = Vec::new();
        for id in edits.iter().filter_map(used_by) {
            if found.iter().all(|(seen, _)| *seen != id)
                && let Some(entry) = self.kept.iter().find(|entry| entry.id == id)
            {
                found.push((id, entry.items.as_slice()));
            }
        }
        found
    }

    /// Takes prepared imports restored from a crash recovery journal under their own ids.
    pub fn restore(&mut self, imports: Vec<(AnnotationImportId, Vec<PreparedXfdfAnnotation>)>) {
        for (id, items) in imports {
            if self.kept.iter().all(|entry| entry.id != id) {
                let approx_bytes = approx_bytes_of(&items);
                self.next = self.next.max(id.0.saturating_add(1));
                self.kept.push(KeptImport {
                    id,
                    items: Arc::new(items),
                    approx_bytes,
                    base_edit_count: None,
                });
            }
        }
    }
}

/// Opens `path`, checks on the **open handle** that it is a regular file no larger than
/// `MAX_XFDF_BYTES`, and reads at most `MAX_XFDF_BYTES + 1` bytes so a file growing after the
/// metadata check is still rejected (ADR 0033).
pub fn read_xfdf_file(path: &Path) -> Result<Vec<u8>, XfdfRefusalReason> {
    let file = File::open(path).map_err(|_| XfdfRefusalReason::Unreadable)?;
    read_xfdf_handle(file, MAX_XFDF_BYTES)
}

fn read_xfdf_handle(file: File, max_bytes: usize) -> Result<Vec<u8>, XfdfRefusalReason> {
    let metadata = file.metadata().map_err(|_| XfdfRefusalReason::Unreadable)?;
    if !metadata.is_file() {
        return Err(XfdfRefusalReason::NotRegularFile);
    }
    if metadata.len() > max_bytes as u64 {
        return Err(XfdfRefusalReason::TooLargeFile);
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(max_bytes));
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| XfdfRefusalReason::Unreadable)?;
    if bytes.len() > max_bytes {
        return Err(XfdfRefusalReason::TooLargeFile);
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
        let mut imports = Imports::default();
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

        // Test exact boundary and +1 rejection using read_xfdf_handle with a small cap
        let exact = dir.join("exact.xfdf");
        fs::write(&exact, vec![b'a'; 16]).unwrap();
        assert_eq!(
            read_xfdf_handle(File::open(&exact).unwrap(), 16)
                .unwrap()
                .len(),
            16
        );
        let over = dir.join("over.xfdf");
        fs::write(&over, vec![b'a'; 17]).unwrap();
        assert_eq!(
            read_xfdf_handle(File::open(&over).unwrap(), 16),
            Err(XfdfRefusalReason::TooLargeFile)
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
