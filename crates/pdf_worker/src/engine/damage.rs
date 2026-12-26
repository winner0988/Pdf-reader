//! Damage that MuPDF only finds after a file was opened (#958).
//!
//! A file whose cross-reference table gives a wrong place for an object opens normally, until that
//! object is read. MuPDF then builds the table again from what is in the file and forgets every
//! change made to the document since it was opened. The document may also come out with fewer
//! pages or fields, when an older version of an object is still in the file. Writing a document
//! whole reads every object, so this used to happen while saving, and the file saved had lost the
//! user's edits without a word.
//!
//! So every object is read before the first edit, when there is nothing to lose yet, and before a
//! copy is written. A document that has the same pages and fields after the repair goes on as
//! usual; one that has not is refused with [`EngineError::Damaged`], and its file is left alone.

use std::cell::Cell;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};

use mupdf::pdf::{PdfDocument as MuPdfDocument, PdfObject};

use super::{EngineError, PdfDocument};

/// The most nodes of the page tree and of the field tree that are looked at, each.
const MAX_TREE_NODES: usize = 200_000;

/// What is known of the damage in a document.
#[derive(Debug)]
pub(super) struct Damage {
    /// The pages and fields the document had when it was opened.
    at_open: u64,
    /// No repair can come any more: there was one, or every object has been read.
    settled: Cell<bool>,
    /// MuPDF had repaired the document by the time it was open.
    repaired_at_open: bool,
    edited: Cell<bool>,
    /// A repair took something away: stays so until the document is opened again.
    lost: Cell<bool>,
}

impl Damage {
    /// Of a document made in memory: it has no file that could be damaged.
    pub(super) fn none() -> Self {
        Self {
            at_open: 0,
            settled: Cell::new(true),
            repaired_at_open: false,
            edited: Cell::new(false),
            lost: Cell::new(false),
        }
    }

    /// Of a document just opened.
    pub(super) fn of(doc: &MuPdfDocument) -> Self {
        let mut at_open = pages_and_fields(doc);
        let repaired = was_repaired(doc);
        if repaired {
            // Reading the pages may have been what repaired it.
            at_open = pages_and_fields(doc);
        }
        Self {
            at_open,
            settled: Cell::new(repaired),
            repaired_at_open: repaired,
            edited: Cell::new(false),
            lost: Cell::new(false),
        }
    }
}

impl PdfDocument {
    /// Before an edit. A signed document is only ever appended to, which does not need every
    /// object, and appending is not possible once it was repaired: it is not provoked there.
    pub fn before_edit(&self) -> Result<(), EngineError> {
        self.refuse_lost(!self.is_signed())?;
        self.damage.edited.set(true);
        Ok(())
    }

    /// After an edit, which may have been the first to read a damaged object.
    pub fn after_edit(&self) -> Result<(), EngineError> {
        self.refuse_lost(false)
    }

    /// Before the document is written whole, which reads every object.
    pub(super) fn before_rewrite(&self) -> Result<(), EngineError> {
        self.refuse_lost(true)
    }

    /// Before the document is saved; `Ok(true)` when the changes are to be appended. A signed
    /// document that was repaired after it was opened is refused: written whole, its signatures
    /// would not hold, and opened again its changes can still be appended.
    pub(super) fn before_save(&self) -> Result<bool, EngineError> {
        if !self.is_signed() {
            self.before_rewrite()?;
            return Ok(false);
        }
        self.refuse_lost(false)?;
        let append = self.doc.can_be_saved_incrementally();
        if !append {
            if !self.damage.repaired_at_open {
                return Err(EngineError::Damaged);
            }
            self.before_rewrite()?;
        }
        Ok(append)
    }

    fn refuse_lost(&self, read_everything: bool) -> Result<(), EngineError> {
        let damage = &self.damage;
        if damage.lost.get() {
            return Err(EngineError::Damaged);
        }
        // Once settled, `was_repaired` must not be asked: it is also true after redacting.
        if damage.settled.get() {
            return Ok(());
        }
        if read_everything {
            read_every_object(&self.doc)?;
        }
        if was_repaired(&self.doc) {
            if damage.edited.get() || pages_and_fields(&self.doc) != damage.at_open {
                damage.lost.set(true);
                return Err(EngineError::Damaged);
            }
            damage.settled.set(true);
        } else if read_everything {
            damage.settled.set(true);
        }
        Ok(())
    }
}

/// Whether MuPDF repaired `doc` (or redacted it, the other reason nothing can be appended).
fn was_repaired(doc: &MuPdfDocument) -> bool {
    !doc.can_be_saved_incrementally()
}

/// Reads every object, as MuPDF does before it writes a document whole. An object that cannot be
/// read is passed over, as there.
fn read_every_object(doc: &MuPdfDocument) -> Result<(), EngineError> {
    let mut number = 1;
    // Counted again each time: a repair may change how many there are.
    while number < doc.xref_len()? {
        let _ = doc.xref_object(i32::try_from(number).unwrap_or(i32::MAX));
        number += 1;
    }
    Ok(())
}

/// The pages of `doc`, with what each has, and its form fields, as one number to compare.
fn pages_and_fields(doc: &MuPdfDocument) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Ok(catalog) = doc.catalog() {
        let pages = catalog.get_dict("Pages").ok().flatten();
        hash_tree(pages, &mut hasher, |node| node.to_string().into_bytes());
        let fields = catalog
            .get_dict("AcroForm")
            .ok()
            .flatten()
            .and_then(|form| form.get_dict("Fields").ok().flatten());
        // Only the name: MuPDF itself puts the look of a field into it when a page is shown.
        hash_tree(fields, &mut hasher, |node| {
            let name = node.get_dict("T").ok().flatten();
            name.and_then(|name| name.as_bytes().ok())
                .unwrap_or_default()
        });
    }
    hasher.finish()
}

/// Puts every node below `root`, an array of nodes or a node with `/Kids`, into `hasher`, each once.
fn hash_tree(
    root: Option<PdfObject>,
    hasher: &mut DefaultHasher,
    text: impl Fn(&PdfObject) -> Vec<u8>,
) {
    let mut pending: Vec<PdfObject> = root.into_iter().collect();
    let mut seen: HashSet<i32> = HashSet::new();
    let mut nodes = 0usize;
    while let Some(node) = pending.pop() {
        nodes += 1;
        if nodes > MAX_TREE_NODES {
            break;
        }
        let number = node.as_indirect().unwrap_or(0);
        number.hash(hasher);
        // In a damaged tree nodes may be below one another, or below many others.
        if number != 0 && !seen.insert(number) {
            continue;
        }
        let node = node.resolve().ok().flatten().unwrap_or(node);
        let kids = if node.is_array().unwrap_or(false) {
            Some(node)
        } else {
            text(&node).hash(hasher);
            node.get_dict("Kids").ok().flatten()
        };
        let Some(kids) = kids else { continue };
        let count = kids.len().unwrap_or(0).min(MAX_TREE_NODES);
        count.hash(hasher);
        for index in (0..count).rev() {
            let kid = kids.get_array(i32::try_from(index).unwrap_or(i32::MAX));
            pending.extend(kid.ok().flatten());
        }
    }
}
