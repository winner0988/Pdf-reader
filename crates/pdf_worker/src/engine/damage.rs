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
//!
//! A file that was cut short also has references to objects that are not there any more, and what
//! an edit adds would be taken for them (#1026). They are cut before the first edit and before the
//! document is written whole. In the page tree a blank page takes their place, which is how MuPDF
//! shows them. A document that is only looked at stays as it is.

use std::cell::Cell;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};

use mupdf::pdf::{PdfDocument as MuPdfDocument, PdfObject};

use super::{EngineError, PdfDocument};
use crate::unlink::unlink_missing;

/// The most nodes of the page tree and of the field tree that are looked at, each.
const MAX_TREE_NODES: usize = 200_000;

/// The most bytes of them. A node written inside an array that many others share is read again
/// for each of those.
const MAX_TREE_BYTES: usize = 64 * 1024 * 1024;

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
    /// Nothing refers to missing objects any more.
    replaced: Cell<bool>,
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
            replaced: Cell::new(false),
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
            replaced: Cell::new(false),
            lost: Cell::new(false),
        }
    }
}

impl PdfDocument {
    /// Before an edit. A signed document is only ever appended to, which does not need every
    /// object, and appending is not possible once it was repaired: it is not provoked there. When
    /// something else has provoked it, the edit is refused, as [`Self::before_save`] would refuse
    /// to save it.
    ///
    /// For the same reason the references to missing objects stay in a signed document that can be
    /// appended to, and in its copies: cutting them would change what was signed.
    pub fn before_edit(&self) -> Result<(), EngineError> {
        self.get_ready()?;
        self.damage.edited.set(true);
        Ok(())
    }

    /// What is done to a document before its first edit. Once is enough.
    pub fn get_ready(&self) -> Result<(), EngineError> {
        let signed = self.is_signed();
        self.refuse_lost(!signed)?;
        if signed && self.repaired_since_open() {
            return Err(EngineError::Damaged);
        }
        self.replace_missing()
    }

    /// Cuts the references to objects that are not there, and puts a blank page where the page
    /// tree has one: always the same, so that an edit made again finds the same numbers.
    fn replace_missing(&self) -> Result<(), EngineError> {
        let damage = &self.damage;
        if damage.replaced.get() || (self.is_signed() && !damage.repaired_at_open) {
            return Ok(());
        }
        damage.replaced.set(true);
        // Where the page tree cannot be read, all of them stay: a page without even a reference
        // to it would keep the others from being edited.
        let Ok(missing) = self.missing_pages() else {
            return Ok(());
        };
        // The pages come last, or they would have the numbers of what else is missing.
        let replaced = unlink_missing(&self.doc).and_then(|()| self.put_blank_pages(missing));
        damage.lost.set(replaced.is_err());
        replaced
    }

    /// The nodes of the page tree that point to pages that are not there, and where in `/Kids`.
    fn missing_pages(&self) -> Result<Vec<(PdfObject, Vec<i32>)>, EngineError> {
        let mut nodes: Vec<PdfObject> =
            self.doc.catalog()?.get_dict("Pages")?.into_iter().collect();
        let (mut seen, mut looked_at, mut found) = (HashSet::new(), 0usize, Vec::new());
        while let Some(node) = nodes.pop() {
            let number = node.as_indirect().unwrap_or(0);
            if number != 0 && !seen.insert(number) {
                continue;
            }
            let Some(kids) = node.get_dict("Kids")? else {
                continue;
            };
            let mut missing = Vec::new();
            for index in 0..kids.len()? {
                looked_at += 1;
                if looked_at > MAX_TREE_NODES {
                    return Err(EngineError::TooComplex);
                }
                let index = i32::try_from(index).unwrap_or(i32::MAX);
                let Some(kid) = kids.get_array(index)? else {
                    continue;
                };
                // Not there at all, or only as `null`.
                let there = kid
                    .resolve()?
                    .is_some_and(|kid| !kid.is_null().unwrap_or(false));
                if there || !kid.is_indirect()? {
                    nodes.push(kid);
                } else {
                    missing.push(index);
                }
            }
            if !missing.is_empty() {
                found.push((node, missing));
            }
        }
        Ok(found)
    }

    fn put_blank_pages(&self, missing: Vec<(PdfObject, Vec<i32>)>) -> Result<(), EngineError> {
        for (node, places) in missing {
            let (Some(mut kids), Some(mut doc)) = (node.get_dict("Kids")?, node.document()) else {
                continue;
            };
            for index in places {
                // As MuPDF shows a page that is not there, whatever the tree says of its pages.
                let mut page = doc.new_object_from_str(
                    "<< /Type /Page /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Rotate 0 \
                     /Resources << >> >>",
                )?;
                // A node written inside another has no number to point to.
                if node.is_indirect()? {
                    page.dict_put("Parent", node.try_clone()?)?;
                }
                kids.array_put(index, doc.add_object(&page)?)?;
            }
        }
        Ok(())
    }

    /// After an edit, which may have been the first to read a damaged object.
    pub fn after_edit(&self) -> Result<(), EngineError> {
        self.refuse_lost(false)
    }

    /// Before the document is written whole, which reads every object.
    pub(super) fn before_rewrite(&self) -> Result<(), EngineError> {
        self.refuse_lost(true)?;
        self.replace_missing()
    }

    /// Before the document is saved; `Ok(true)` when the changes are to be appended. A signed
    /// document that was repaired after it was opened is refused: written whole, its signatures
    /// would not hold.
    pub(super) fn before_save(&self) -> Result<bool, EngineError> {
        if !self.is_signed() {
            self.before_rewrite()?;
            return Ok(false);
        }
        self.refuse_lost(false)?;
        if self.repaired_since_open() {
            return Err(EngineError::Damaged);
        }
        let append = self.doc.can_be_saved_incrementally();
        if !append {
            self.before_rewrite()?;
        }
        Ok(append)
    }

    /// Of a signed document, which cannot be redacted.
    fn repaired_since_open(&self) -> bool {
        !self.damage.repaired_at_open && was_repaired(&self.doc)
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
    let mut next = root;
    let mut seen: HashSet<i32> = HashSet::new();
    let (mut nodes, mut bytes) = (0usize, 0usize);
    // The arrays being gone through, and how far: never all the nodes in them at once.
    let mut open: Vec<(PdfObject, usize, usize)> = Vec::new();
    loop {
        let node = match next.take() {
            Some(node) => node,
            None => {
                let Some((kids, index, count)) = open.last_mut() else {
                    break;
                };
                if index == count {
                    open.pop();
                    continue;
                }
                let kid = kids.get_array(i32::try_from(*index).unwrap_or(i32::MAX));
                *index += 1;
                // One that is not there counts too, or an array of those would take long.
                match kid.ok().flatten() {
                    Some(kid) => kid,
                    None => {
                        nodes += 1;
                        continue;
                    }
                }
            }
        };
        nodes += 1;
        if nodes > MAX_TREE_NODES || bytes > MAX_TREE_BYTES {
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
            let text = text(&node);
            bytes += text.len();
            text.hash(hasher);
            node.get_dict("Kids").ok().flatten()
        };
        let Some(kids) = kids else { continue };
        let count = kids.len().unwrap_or(0).min(MAX_TREE_NODES);
        count.hash(hasher);
        open.push((kids, 0, count));
    }
}
