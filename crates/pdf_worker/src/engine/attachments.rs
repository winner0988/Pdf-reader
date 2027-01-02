//! Attachments: files embedded in a document (B3-20, ADR 0025).
//!
//! A PDF carries them at the document level (/Names /EmbeddedFiles) and in file attachment
//! annotations on its pages (/Subtype /FileAttachment). The app never opens them: it lists them,
//! and writes one, decoded, to a handle the main process gives.
//!
//! Attaching a file and removing one are edits (B14-01, ADR 0013). Both write the whole name tree
//! again as one sorted node, and change nothing when it cannot be read to its end: what is in a
//! part that was not read would be lost.

use std::collections::{HashMap, HashSet};
use std::io::Write;

use ipc_contract::attachments::clean_attachment_name;
use ipc_contract::limits::{MAX_ATTACHMENT_DESC_BYTES, MAX_ATTACHMENTS, MAX_DOCUMENT_BYTES};
use ipc_contract::text::clean_display_text;
use ipc_contract::types::{AttachmentId, AttachmentSource};
use ipc_contract::worker::WorkerAttachment;
use mupdf::Buffer;
use mupdf::pdf::{PdfAnnotationType, PdfObject, PdfPage};

use super::annotations::collect_reply_descendants;
use super::{EngineError, PdfDocument, text};
use crate::unlink::each_node;

/// Deepest name tree walked: a real one is a few levels deep; a made-up one could be deep enough
/// to overflow the stack.
const MAX_NAME_TREE_DEPTH: usize = 32;

/// Most names of attachments gone through to change them. The list shows `MAX_ATTACHMENTS`; a
/// document may have more.
const MAX_NAMES: usize = 100_000;

/// Where a file specification has its file, in the order they are looked for.
const FILE_KEYS: [&str; 5] = ["UF", "F", "DOS", "Mac", "Unix"];

/// What a file specification has in it by the PDF standard. Some programs add keys of their own:
/// with those, a dictionary is one only where a file specification belongs. Anywhere else it may be
/// a page or another part of the document, and deleting a file takes its specifications out.
const SPECIFICATION_KEYS: [&[u8]; 16] = [
    b"Type",
    b"FS",
    b"F",
    b"UF",
    b"DOS",
    b"Mac",
    b"Unix",
    b"ID",
    b"V",
    b"EF",
    b"RF",
    b"Desc",
    b"CI",
    b"Thumb",
    b"EP",
    b"AFRelationship",
];

/// An attachment found in the document: what the list says, and its embedded file stream.
struct Found {
    listed: WorkerAttachment,
    stream: PdfObject,
}

impl PdfDocument {
    /// The attachments of the document (ADR 0025): those of /Names /EmbeddedFiles first, then
    /// those of the pages' file attachment annotations, at most `MAX_ATTACHMENTS`. An attachment
    /// is known by the object number of its embedded file stream, so one attached twice (for
    /// example in the names and on a page) is listed once.
    pub fn list_attachments(&self) -> Vec<WorkerAttachment> {
        self.attachments()
            .into_iter()
            .map(|found| found.listed)
            .collect()
    }

    /// Writes attachment `id`, decoded, to `out` and returns its length; at most
    /// `MAX_DOCUMENT_BYTES` (ADR 0025). Only an attachment the list has can be written: `id` is
    /// not a way to read any other object of the file.
    ///
    /// MuPDF decodes the whole stream into memory first. It stops a compression bomb itself
    /// (`fz_read_best`: past about 600 times the stream's length, and at least 100 MiB), and the
    /// worker's memory limit stops the rest; what decodes to more than the limit is refused.
    pub fn write_attachment(
        &self,
        id: AttachmentId,
        out: &mut impl Write,
    ) -> Result<u64, EngineError> {
        let found = self
            .attachments()
            .into_iter()
            .find(|found| found.listed.id == id)
            .ok_or(EngineError::InvalidEdit("no such attachment"))?;
        let decoded = found.stream.read_stream()?;
        let length = decoded.len() as u64;
        if length > MAX_DOCUMENT_BYTES {
            return Err(EngineError::OutputTooLarge);
        }
        out.write_all(&decoded).map_err(EngineError::Write)?;
        out.flush().map_err(EngineError::Write)?;
        Ok(length)
    }

    /// Attaches a file named `name` with the content `bytes` to the document (B14-01), not to a
    /// page. The document gets its name, its content and its size, and nothing else of it. One
    /// more than `MAX_ATTACHMENTS` is refused.
    pub fn add_attachment(&mut self, name: &str, bytes: &[u8]) -> Result<(), EngineError> {
        let mut names = self.attachment_names()?;
        let limit = MAX_ATTACHMENTS as usize;
        if names.len() >= limit || self.attachments().len() >= limit {
            return Err(EngineError::TooComplex);
        }
        // The main process cleaned it already; it is shown as the list shows it.
        let name = clean_attachment_name(name, 1);

        let mut params = self.doc.new_dict()?;
        params.dict_put("Size", self.doc.new_int(int(bytes.len()))?)?;
        let mut head = self.doc.new_dict()?;
        head.dict_put("Type", self.doc.new_name("EmbeddedFile")?)?;
        head.dict_put("Params", params)?;
        let stream = self
            .doc
            .add_stream(&Buffer::from_bytes(bytes)?, Some(&head), false)?;
        let number = stream.as_indirect()?;

        let mut files = self.doc.new_dict()?;
        files.dict_put("F", stream.try_clone()?)?;
        files.dict_put("UF", stream)?;
        let mut filespec = self.doc.new_dict()?;
        filespec.dict_put("Type", self.doc.new_name("Filespec")?)?;
        // /F is for readers from before PDF 1.7, which know no other letters; /UF is the name.
        let plain: String = name
            .chars()
            .map(|c| if c.is_ascii() { c } else { '_' })
            .collect();
        filespec.dict_put("F", self.doc.new_string(&plain)?)?;
        filespec.dict_put("UF", self.doc.new_string(&name)?)?;
        filespec.dict_put("EF", files)?;
        let filespec = self.doc.add_object(&filespec)?;

        // A key is there once: a second file of the same name gets the next free one.
        let taken: HashSet<Vec<u8>> = names.iter().map(|entry| entry.sort_key.clone()).collect();
        let mut key = self.doc.new_string(&name)?;
        let mut copy = 2;
        while taken.contains(&key.as_bytes()?) {
            key = self.doc.new_string(&format!("{name} ({copy})"))?;
            copy += 1;
        }
        names.push(Name {
            sort_key: key.as_bytes()?,
            key,
            filespec,
        });
        self.write_attachment_names(names)?;
        if !self.has_attachment(number) {
            return Err(EngineError::EditNotVerified("the file was not attached"));
        }
        Ok(())
    }

    /// Removes attachment `id` (B14-01) everywhere the document has it: its names, the file
    /// attachment annotations with it, on any page, with their replies and pop-ups, and every
    /// other file specification of it, such as an associated file (/AF). A rewrite then leaves its
    /// content out of the file ([`crate::unlink`]), and its name too, except for the limits a name
    /// tree of another kind may have in its nodes.
    ///
    /// The author's permission to annotate is asked for only when there is such an annotation. A
    /// file that is also something else, such as what a page shows, is refused as damage: that
    /// would go with it. `TooComplex` says, here and in `add_attachment`, that nothing was
    /// changed.
    pub fn delete_attachment(&mut self, id: AttachmentId) -> Result<(), EngineError> {
        if !self.has_attachment(number_of(id)) {
            return Err(EngineError::InvalidEdit("no such attachment"));
        }
        let names = self.attachment_names()?;
        let annotate = self.permissions().annotate;
        let mut pages = Vec::new();
        for index in 0..self.page_count()? {
            let page = self.pdf_page(index)?;
            if next_with(&page, id)?.is_some() {
                pages.push(index);
            }
        }
        if !pages.is_empty() && !annotate {
            return Err(EngineError::NotAllowed(
                "removing an attachment of a page removes its annotation",
            ));
        }

        let uses = self.uses_of(number_of(id))?;
        if uses.other {
            return Err(EngineError::CorruptedAttachments);
        }

        // Nothing has been changed up to here.
        self.remove_attachment(id, names, pages, uses)
            .map_err(|error| match error {
                EngineError::TooComplex => {
                    EngineError::EditNotVerified("the attachment was not removed everywhere")
                }
                error => error,
            })
    }

    /// The second half of [`delete_attachment`](Self::delete_attachment): `names` are all the
    /// names of the document's attachments, `pages` those with an annotation that holds it, `uses`
    /// where else it is.
    fn remove_attachment(
        &mut self,
        id: AttachmentId,
        names: Vec<Name>,
        pages: Vec<u32>,
        uses: Uses,
    ) -> Result<(), EngineError> {
        let mut gone = HashSet::from([number_of(id)]);
        let (removed, kept): (Vec<Name>, Vec<Name>) = names
            .into_iter()
            .partition(|name| embedded_number(&name.filespec) == Some(number_of(id)));
        // What the document may still call it by; not when another attachment has the same name.
        let mut keys: HashSet<String> = removed.iter().filter_map(Name::text).collect();
        for name in &kept {
            if let Some(key) = name.text() {
                keys.remove(&key);
            }
        }
        if !removed.is_empty() {
            self.write_attachment_names(kept)?;
        }
        for index in pages {
            self.delete_direct_attachment_annotations(index, id, &mut gone)?;
            let mut page = self.pdf_page(index)?;
            self.delete_attachment_annotations(&mut page, id, &mut gone)?;
        }
        self.forget_file(number_of(id), &keys, uses, &mut gone)?;
        crate::unlink::unlink(&self.doc, &gone)?;
        if self.has_attachment(number_of(id)) {
            return Err(EngineError::EditNotVerified(
                "the attachment is still there",
            ));
        }
        Ok(())
    }

    /// Takes out of page `index` the annotations that hold attachment `id` and are written in the
    /// page's list itself, with their pop-ups; adds to `gone` what is to be pointed to no more.
    ///
    /// Not with `delete_annotation`: MuPDF looks for the annotation in the list by what it is, and
    /// once the list was changed it no longer finds one that has no number. It would be gone from
    /// the page as it is open, and still be in the file.
    fn delete_direct_attachment_annotations(
        &self,
        index: u32,
        id: AttachmentId,
        gone: &mut HashSet<i32>,
    ) -> Result<(), EngineError> {
        let page = self.doc.find_page(int(index as usize))?;
        let Some(mut list) = page.get_dict("Annots")? else {
            return Ok(());
        };
        if !list.is_array()? {
            return Ok(());
        }
        let mut popups = HashSet::new();
        take_out(&mut list, 1, |annotation| {
            if indirect_number(annotation).is_some() || !is_file_attachment(annotation)? {
                return Ok(false);
            }
            let Some(filespec) = annotation.get_dict("FS")? else {
                return Ok(false);
            };
            if embedded_number(&filespec) != Some(number_of(id)) {
                return Ok(false);
            }
            gone.extend(indirect_number(&filespec));
            if let Some(popup) = annotation.get_dict("Popup")? {
                popups.extend(indirect_number(&popup));
            }
            Ok(true)
        })?;
        if !popups.is_empty() {
            take_out(&mut list, 1, |item| {
                Ok(indirect_number(item).is_some_and(|number| popups.contains(&number)))
            })?;
        }
        gone.extend(popups);
        Ok(())
    }

    /// Deletes the other annotations of `page` that hold attachment `id`, with the replies to
    /// them, and adds to `gone` what is to be pointed to no more.
    fn delete_attachment_annotations(
        &self,
        page: &mut PdfPage,
        id: AttachmentId,
        gone: &mut HashSet<i32>,
    ) -> Result<(), EngineError> {
        while let Some(found) = next_with(page, id)? {
            let number = found
                .number
                .ok_or(EngineError::EditNotVerified("the attachment's annotation"))?;
            gone.extend(found.filespec);
            // Found before any of them goes: afterwards nothing says what they answer.
            for number in collect_reply_descendants(page, &[number])? {
                gone.insert(number);
                let annotation = page
                    .annotations()
                    .find(|annotation| annotation.xref().is_ok_and(|xref| xref == number));
                if let Some(annotation) = annotation {
                    if let Some(popup) = annotation.object().get_dict("Popup")? {
                        gone.extend(indirect_number(&popup));
                    }
                    page.delete_annotation(annotation)?;
                }
            }
        }
        Ok(())
    }

    /// Finds what points to the embedded file `number` in the whole document. Changes nothing.
    fn uses_of(&self, number: i32) -> Result<Uses, EngineError> {
        let mut uses = Uses::default();
        // How many references there are to the file, and how many of them file specifications have.
        let (mut all, mut as_file) = (0, 0);
        let (mut counted, mut listed) = (HashSet::new(), HashSet::new());
        // The objects that are a file specification of it if one belongs where they are, with their
        // references to it, and the objects that are where one belongs.
        let (mut doubtful, mut placed) = (Vec::new(), HashSet::new());
        each_node(&self.doc, |node, values, itself| {
            let mut holds = false;
            for value in values {
                match indirect_number(value) {
                    Some(to) => all += usize::from(to == number),
                    None => holds = holds || specifies(value, number)?,
                }
            }
            if node.is_array()? {
                if holds {
                    uses.arrays.push(node);
                }
                return Ok(());
            }

            // Where a file specification belongs: a name for it, an associated file, and what a
            // file attachment annotation is about.
            let names = new_list(node.get_dict("Names")?, &mut listed)?;
            let files = new_list(node.get_dict("AF")?, &mut listed)?;
            let attached = if is_file_attachment(&node)? {
                node.get_dict("FS")?
            } else {
                None
            };
            let mut places = Vec::new();
            if let Some(names) = &names {
                for at in (1..names.len()?).step_by(2) {
                    places.extend(names.get_array(int(at))?);
                }
            }
            if let Some(files) = &files {
                places.extend(crate::unlink::values(files)?);
            }
            places.extend(attached);
            for value in places {
                if let Some(to) = indirect_number(&value) {
                    // Only the reference says whether it is one to a stream.
                    if !value.is_stream()? {
                        placed.insert(to);
                    }
                } else if may_specify(&value, number)? && !is_specification(&value)? {
                    as_file += file_references(&value, number, &mut counted)?;
                    holds = true;
                }
            }
            uses.pairs.extend(names);
            uses.files.extend(files);

            if is_specification(&node)? {
                as_file += file_references(&node, number, &mut counted)?;
                if let Some(related) = node.get_dict("RF")? {
                    for pairs in crate::unlink::values(&related)? {
                        uses.pairs.extend(new_list(Some(pairs), &mut listed)?);
                    }
                }
                if let Some(itself) = itself
                    && embedded_number(&node) == Some(number)
                {
                    uses.specifications.insert(itself);
                }
            } else if let Some(itself) = itself
                && may_specify(&node, number)?
            {
                let references = file_references(&node, number, &mut counted)?;
                doubtful.push((itself, references));
            }
            uses.targets.extend(target_of_link(&node)?);
            if holds {
                uses.holders.push(node);
            }
            Ok(())
        })?;
        for (itself, references) in doubtful {
            if placed.contains(&itself) {
                as_file += references;
                uses.specifications.insert(itself);
            }
        }
        uses.other = all > as_file;
        Ok(uses)
    }

    /// Takes what names the embedded file `number` out of the whole document: every file
    /// specification of it, as `uses` found them (one that is an object of its own goes to
    /// `gone`), with the name that stands before it in a name tree, and where the document calls an
    /// attachment by one of `keys`: the one a portfolio shows first, and the targets of links into
    /// attachments.
    fn forget_file(
        &self,
        number: i32,
        keys: &HashSet<String>,
        uses: Uses,
        gone: &mut HashSet<i32>,
    ) -> Result<(), EngineError> {
        let is_called_by = |name: Result<Option<PdfObject>, _>| {
            text(name).is_some_and(|name| keys.contains(&name))
        };
        if let Some(mut collection) = self.doc.catalog()?.get_dict("Collection")?
            && is_called_by(collection.get_dict("D"))
        {
            collection.dict_delete("D")?;
        }
        for mut target in uses.targets {
            if is_called_by(target.get_dict("N")) {
                target.dict_delete("N")?;
            }
        }
        let is_it = |value: &PdfObject| match indirect_number(value) {
            Some(to) => Ok(to == number || uses.specifications.contains(&to)),
            None => may_specify(value, number),
        };
        for mut pairs in uses.pairs {
            take_out(&mut pairs, 2, is_it)?;
        }
        for mut files in uses.files {
            take_out(&mut files, 1, is_it)?;
        }
        // Anywhere else the place in the list may mean something: it stays, as `unlink` leaves it.
        for mut array in uses.arrays {
            for at in 0..array.len()? {
                if let Some(value) = array.get_array(int(at))?
                    && indirect_number(&value).is_none()
                    && specifies(&value, number)?
                {
                    array.array_put(int(at), PdfObject::new_null())?;
                }
            }
        }
        for mut holder in uses.holders {
            let attachment = is_file_attachment(&holder)?;
            // Keys first: changing an entry while going through them by index is not safe.
            let mut cut = Vec::new();
            for index in 0..holder.dict_len()? {
                if let (Some(key), Some(value)) = (
                    holder.get_dict_key(int(index))?,
                    holder.get_dict_val(int(index))?,
                ) && indirect_number(&value).is_none()
                    && (specifies(&value, number)?
                        || (attachment && key.as_name()? == b"FS" && may_specify(&value, number)?))
                {
                    cut.push(key);
                }
            }
            // Not deleted: with a great many of them that takes minutes.
            for key in cut {
                holder.dict_put(key, PdfObject::new_null())?;
            }
        }
        gone.extend(uses.specifications);
        Ok(())
    }

    fn has_attachment(&self, number: i32) -> bool {
        self.attachments()
            .iter()
            .any(|found| number_of(found.listed.id) == number)
    }

    /// Every name of the document's own attachments, or why they cannot be changed: a part of the
    /// tree that cannot be read, is there twice or has a name without a file is damage.
    fn attachment_names(&self) -> Result<Vec<Name>, EngineError> {
        let Some(names) = self.doc.catalog()?.get_dict("Names")? else {
            return Ok(Vec::new());
        };
        if names.is_null()? {
            return Ok(Vec::new());
        }
        if !names.is_dict()? {
            return Err(EngineError::CorruptedAttachments);
        }
        let Some(tree) = names.get_dict("EmbeddedFiles")? else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        if !tree.is_null()? {
            read_names(&tree, 0, &mut HashSet::new(), &mut found)?;
        }
        Ok(found)
    }

    /// Makes `names` the names of the document's own attachments: one node, sorted as PDF wants
    /// them, in place of the whole tree.
    fn write_attachment_names(&mut self, mut names: Vec<Name>) -> Result<(), EngineError> {
        let mut catalog = self.doc.catalog()?;
        let mut all = match catalog.get_dict("Names")? {
            Some(all) if all.is_dict()? => all,
            _ => {
                catalog.dict_put("Names", self.doc.new_dict()?)?;
                catalog
                    .get_dict("Names")?
                    .ok_or(EngineError::EditNotVerified("the document's names"))?
            }
        };
        if names.is_empty() {
            all.dict_delete("EmbeddedFiles")?;
            return Ok(());
        }
        names.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
        let mut pairs = self.doc.new_array_with_capacity(int(names.len() * 2))?;
        for name in names {
            pairs.array_push(name.key)?;
            pairs.array_push(name.filespec)?;
        }
        let mut tree = self.doc.new_dict()?;
        tree.dict_put("Names", pairs)?;
        let tree = self.doc.add_object(&tree)?;
        all.dict_put("EmbeddedFiles", tree)?;
        Ok(())
    }

    fn attachments(&self) -> Vec<Found> {
        let limit = MAX_ATTACHMENTS as usize;
        let mut found = Vec::new();
        let mut streams = HashSet::new();
        let mut add = |filespec: &PdfObject,
                       source: AttachmentSource,
                       key: Option<String>,
                       found: &mut Vec<Found>| {
            if found.len() < limit
                && let Some(item) = attachment(filespec, source, key, found.len() + 1, &mut streams)
            {
                found.push(item);
            }
        };

        let names = self
            .doc
            .catalog()
            .ok()
            .and_then(|catalog| catalog.get_dict("Names").ok().flatten())
            .and_then(|names| names.get_dict("EmbeddedFiles").ok().flatten());
        if let Some(tree) = names {
            let mut entries = Vec::new();
            walk_name_tree(&tree, 0, &mut HashSet::new(), &mut entries, limit);
            for (key, filespec) in entries {
                add(&filespec, AttachmentSource::Document, key, &mut found);
            }
        }

        // Where each is in the list, for counting the annotations that have it.
        let mut places: HashMap<i32, usize> = found
            .iter()
            .enumerate()
            .map(|(at, item)| (number_of(item.listed.id), at))
            .collect();
        let pages = self.page_count().unwrap_or(0);
        for page in 0..pages {
            let Ok(pdf_page) = self.pdf_page(page) else {
                continue;
            };
            for annotation in pdf_page.annotations() {
                if annotation.r#type().ok() != Some(PdfAnnotationType::FileAttachment) {
                    continue;
                }
                let Ok(Some(filespec)) = annotation.object().get_dict("FS") else {
                    continue;
                };
                let before = found.len();
                add(&filespec, AttachmentSource::Page { page }, None, &mut found);
                // Without a description of its own, the annotation's text says what it is.
                if found.len() > before
                    && let Some(item) = found.last_mut()
                    && item.listed.description.is_none()
                {
                    item.listed.description = annotation
                        .contents()
                        .ok()
                        .flatten()
                        .map(|contents| {
                            clean_display_text(contents, MAX_ATTACHMENT_DESC_BYTES as usize)
                        })
                        .filter(|contents| !contents.is_empty());
                }
                let Some(number) = embedded_number(&filespec) else {
                    continue;
                };
                if found.len() > before {
                    places.insert(number, before);
                }
                if let Some(item) = places.get(&number).and_then(|&at| found.get_mut(at)) {
                    item.listed.annotations = item.listed.annotations.saturating_add(1);
                }
            }
        }
        // As `save` decides it.
        let stays_in_file = self.is_signed() && self.doc.can_be_saved_incrementally();
        for item in &mut found {
            item.listed.stays_in_file = stays_in_file;
        }
        found
    }
}

/// One name of the document's own attachments, and what it names.
struct Name {
    /// The bytes of `key`, by which a name tree is sorted.
    sort_key: Vec<u8>,
    key: PdfObject,
    filespec: PdfObject,
}

impl Name {
    fn text(&self) -> Option<String> {
        text(Ok(Some(self.key.try_clone().ok()?)))
    }
}

/// Where a document has an embedded file, found before anything is changed.
#[derive(Default)]
struct Uses {
    /// Something that is not a file specification points to it.
    other: bool,
    /// The file specifications of it that are objects of their own.
    specifications: HashSet<i32>,
    /// The dictionaries and arrays that have one written in them.
    holders: Vec<PdfObject>,
    arrays: Vec<PdfObject>,
    /// Every list of names with what each names (/Names, /RF), and of associated files (/AF).
    pairs: Vec<PdfObject>,
    files: Vec<PdfObject>,
    /// What the links into an attachment of this document point to.
    targets: Vec<PdfObject>,
}

/// Whether `node` can be a file specification: nothing in it says that it is something else.
fn may_be_specification(node: &PdfObject) -> Result<bool, EngineError> {
    if !node.is_dict()? || node.is_stream()? {
        return Ok(false);
    }
    Ok(match node.get_dict("Type")? {
        // `FileSpec` is a common mistake, which MuPDF accepts too.
        Some(kind) => {
            kind.is_name()?
                && matches!(kind.as_name()?.as_slice(), b"Filespec" | b"FileSpec" | b"F")
        }
        None => true,
    })
}

/// Whether `node` is a file specification and nothing else, wherever it is.
fn is_specification(node: &PdfObject) -> Result<bool, EngineError> {
    if (node.get_dict("EF")?.is_none() && node.get_dict("RF")?.is_none())
        || !may_be_specification(node)?
    {
        return Ok(false);
    }
    for index in 0..node.dict_len()? {
        let Some(key) = node.get_dict_key(int(index))? else {
            return Ok(false);
        };
        if !SPECIFICATION_KEYS.contains(&key.as_name()?.as_slice()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether `value` is a file specification of the embedded file `number`.
fn specifies(value: &PdfObject, number: i32) -> Result<bool, EngineError> {
    Ok(embedded_number(value) == Some(number) && is_specification(value)?)
}

/// The same for a value that is where a file specification belongs: it may have keys of its own.
fn may_specify(value: &PdfObject, number: i32) -> Result<bool, EngineError> {
    Ok(embedded_number(value) == Some(number) && may_be_specification(value)?)
}

/// `found`, if it is a list that is not in `listed` yet. One that is an object of its own may be in
/// several places.
fn new_list(
    found: Option<PdfObject>,
    listed: &mut HashSet<i32>,
) -> Result<Option<PdfObject>, EngineError> {
    Ok(match found {
        Some(list)
            if list.is_array()?
                && indirect_number(&list).is_none_or(|number| listed.insert(number)) =>
        {
            Some(list)
        }
        _ => None,
    })
}

/// How many references the file specification `node` has to the embedded file `number`. Related
/// files (/RF) are a part of it, and have the file itself among them.
fn file_references(
    node: &PdfObject,
    number: i32,
    counted: &mut HashSet<i32>,
) -> Result<usize, EngineError> {
    let mut found = 0;
    if let Some(files) = node.get_dict("EF")? {
        found += references(&files, number, counted)?;
    }
    if let Some(related) = node.get_dict("RF")? {
        found += references(&related, number, counted)?;
        for pairs in crate::unlink::values(&related)? {
            if pairs.is_array()? {
                found += references(&pairs, number, counted)?;
            }
        }
    }
    Ok(found)
}

/// What `node` points to when it is a link into an attachment of this document (/GoToE), which it
/// calls by its name (/N). One that starts from another file (/F), or from the document this one is
/// attached to, has names of files in there.
fn target_of_link(node: &PdfObject) -> Result<Option<PdfObject>, EngineError> {
    let is = |value: Option<PdfObject>, name: &[u8]| -> Result<bool, EngineError> {
        Ok(match value {
            Some(value) => value.is_name()? && value.as_name()? == name,
            None => false,
        })
    };
    let Some(target) = node.get_dict("T")? else {
        return Ok(None);
    };
    let found = target.is_dict()?
        && is(node.get_dict("S")?, b"GoToE")?
        && node.get_dict("F")?.is_none()
        && is(target.get_dict("R")?, b"C")?;
    Ok(found.then_some(target))
}

/// Takes the groups of `size` items whose last one is `gone` out of `list`, and leaves the others in
/// their order. In one pass: deleting them one by one moves the rest of the list each time.
fn take_out(
    list: &mut PdfObject,
    size: usize,
    mut gone: impl FnMut(&PdfObject) -> Result<bool, EngineError>,
) -> Result<(), EngineError> {
    let length = list.len()?;
    let mut kept = 0;
    for start in (0..length).step_by(size) {
        let end = (start + size).min(length);
        if end - start == size
            && let Some(last) = list.get_array(int(end - 1))?
            && gone(&last)?
        {
            continue;
        }
        for at in start..end {
            if kept < at {
                let item = list.get_array(int(at))?.unwrap_or_else(PdfObject::new_null);
                list.array_put(int(kept), item)?;
            }
            kept += 1;
        }
    }
    for at in (kept..length).rev() {
        list.array_delete(int(at))?;
    }
    Ok(())
}

/// How many values of `part`, a part of a file specification, are references to object `number`.
/// A part that is an object of its own may be in several, and counts once (`counted`).
fn references(
    part: &PdfObject,
    number: i32,
    counted: &mut HashSet<i32>,
) -> Result<usize, EngineError> {
    if indirect_number(part).is_some_and(|part| !counted.insert(part)) {
        return Ok(0);
    }
    Ok(crate::unlink::values(part)?
        .iter()
        .filter(|value| indirect_number(value) == Some(number))
        .count())
}

/// Collects the names of a name tree for changing them: as [`walk_name_tree`], but what that one
/// passes over is an error here. A name for nothing (`null`) is dropped: there is no file to lose.
fn read_names(
    node: &PdfObject,
    depth: usize,
    visited: &mut HashSet<i32>,
    found: &mut Vec<Name>,
) -> Result<(), EngineError> {
    if depth > MAX_NAME_TREE_DEPTH
        || !node.is_dict()?
        || indirect_number(node).is_some_and(|number| !visited.insert(number))
    {
        return Err(EngineError::CorruptedAttachments);
    }
    let (kids, names) = (node.get_dict("Kids")?, node.get_dict("Names")?);
    match (kids, names) {
        (Some(kids), None) => {
            if !kids.is_array()? {
                return Err(EngineError::CorruptedAttachments);
            }
            for index in 0..kids.len()? {
                let kid = kids
                    .get_array(int(index))?
                    .ok_or(EngineError::CorruptedAttachments)?;
                read_names(&kid, depth + 1, visited, found)?;
            }
        }
        (None, Some(names)) => {
            if !names.is_array()? || !names.len()?.is_multiple_of(2) {
                return Err(EngineError::CorruptedAttachments);
            }
            for index in (0..names.len()?).step_by(2) {
                let key = names
                    .get_array(int(index))?
                    .ok_or(EngineError::CorruptedAttachments)?;
                if !key.is_string()? {
                    return Err(EngineError::CorruptedAttachments);
                }
                // `None` for a `null` in the list, the other for a reference to nothing.
                let Some(filespec) = names.get_array(int(index + 1))? else {
                    continue;
                };
                if filespec.is_null()? {
                    continue;
                }
                if found.len() >= MAX_NAMES {
                    return Err(EngineError::TooComplex);
                }
                found.push(Name {
                    sort_key: key.as_bytes()?,
                    key,
                    filespec,
                });
            }
        }
        // An empty tree is no damage; one node with both says two things.
        (None, None) => {}
        (Some(_), Some(_)) => return Err(EngineError::CorruptedAttachments),
    }
    Ok(())
}

/// A file attachment annotation of a page: its object number and that of its file specification,
/// `None` for one written in place.
struct Holder {
    number: Option<i32>,
    filespec: Option<i32>,
}

/// The first annotation of `page` that holds attachment `id`.
fn next_with(page: &PdfPage, id: AttachmentId) -> Result<Option<Holder>, EngineError> {
    for annotation in page.annotations() {
        if annotation.r#type().ok() != Some(PdfAnnotationType::FileAttachment) {
            continue;
        }
        let object = annotation.object();
        let Some(filespec) = object.get_dict("FS")? else {
            continue;
        };
        if embedded_number(&filespec) == Some(number_of(id)) {
            return Ok(Some(Holder {
                number: indirect_number(&object),
                filespec: indirect_number(&filespec),
            }));
        }
    }
    Ok(None)
}

fn is_file_attachment(annotation: &PdfObject) -> Result<bool, EngineError> {
    if !annotation.is_dict()? {
        return Ok(false);
    }
    Ok(match annotation.get_dict("Subtype")? {
        Some(kind) => kind.is_name()? && kind.as_name()? == b"FileAttachment",
        None => false,
    })
}

fn number_of(id: AttachmentId) -> i32 {
    i32::try_from(id.0).unwrap_or(0)
}

fn int(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// The object number of `object`, if it is a reference.
fn indirect_number(object: &PdfObject) -> Option<i32> {
    object.as_indirect().ok().filter(|&number| number > 0)
}

/// The embedded file stream of a file specification, and its object number.
fn embedded(filespec: &PdfObject) -> Option<(PdfObject, i32)> {
    if !filespec.is_dict().ok()? {
        return None;
    }
    let files = filespec.get_dict("EF").ok()??;
    let stream = FILE_KEYS
        .into_iter()
        .find_map(|key| files.get_dict(key).ok().flatten())?;
    if !stream.is_stream().ok()? {
        return None;
    }
    let number = indirect_number(&stream)?;
    Some((stream, number))
}

fn embedded_number(filespec: &PdfObject) -> Option<i32> {
    embedded(filespec).map(|(_, number)| number)
}

/// Collects the (key, value) pairs of a name tree, at most `limit`, ignoring a node met twice.
fn walk_name_tree(
    node: &PdfObject,
    depth: usize,
    visited: &mut HashSet<i32>,
    entries: &mut Vec<(Option<String>, PdfObject)>,
    limit: usize,
) {
    if entries.len() >= limit || depth > MAX_NAME_TREE_DEPTH {
        return;
    }
    if let Ok(number) = node.as_indirect()
        && number > 0
        && !visited.insert(number)
    {
        return;
    }
    if let Ok(Some(kids)) = node.get_dict("Kids") {
        let Ok(kids) = kids.array_iter() else {
            return;
        };
        for kid in kids.flatten() {
            if entries.len() >= limit {
                return;
            }
            walk_name_tree(&kid, depth + 1, visited, entries, limit);
        }
    } else if let Ok(Some(names)) = node.get_dict("Names") {
        let Ok(names) = names.array_iter() else {
            return;
        };
        let mut key = None;
        for item in names.flatten() {
            if entries.len() >= limit {
                return;
            }
            match key.take() {
                None => key = Some(text(Ok(Some(item)))),
                Some(name) => entries.push((name, item)),
            }
        }
    }
}

/// The attachment a file specification embeds, if it embeds one not already found: its stream
/// must be an indirect object (as PDF requires), which then identifies it.
fn attachment(
    filespec: &PdfObject,
    source: AttachmentSource,
    key: Option<String>,
    index: usize,
    streams: &mut HashSet<i32>,
) -> Option<Found> {
    let (stream, number) = embedded(filespec)?;
    if !streams.insert(number) {
        return None;
    }

    let raw_name = FILE_KEYS
        .into_iter()
        .find_map(|key| text(filespec.get_dict(key)))
        .or(key)
        .unwrap_or_default();
    let size = stream
        .get_dict("Params")
        .ok()
        .flatten()
        .and_then(|params| params.get_dict("Size").ok().flatten())
        .and_then(|size| size.as_int().ok())
        .and_then(|size| u64::try_from(size).ok());
    let description = text(filespec.get_dict("Desc"))
        .map(|description| clean_display_text(&description, MAX_ATTACHMENT_DESC_BYTES as usize))
        .filter(|description| !description.is_empty());

    Some(Found {
        listed: WorkerAttachment {
            id: AttachmentId(number.unsigned_abs()),
            name: clean_attachment_name(&raw_name, index),
            size,
            description,
            source,
            // Both are known once the whole document was gone through.
            annotations: 0,
            stays_in_file: false,
        },
        stream,
    })
}

#[cfg(test)]
mod tests {
    use ipc_contract::worker::WorkerEdit;
    use mupdf::pdf::{Encryption, PdfWriteOptions, Permission};

    use super::*;
    use crate::engine::tests::build_pdf;

    const CONTENT: &str = "SECRET-CONTENT-OF-THE-FILE";

    /// One page (object 3); `more` are objects 4 and on, `catalog` and `page` go into those.
    fn sample(catalog: &str, page: &str, more: &[String]) -> Vec<u8> {
        let catalog = format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>");
        let page = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] {page} >>");
        let mut objects = vec![
            catalog.as_str(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            page.as_str(),
        ];
        objects.extend(more.iter().map(String::as_str));
        build_pdf(&objects)
    }

    fn file(content: &str) -> String {
        format!(
            "<< /Type /EmbeddedFile /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        )
    }

    fn spec(name: &str, stream: u32) -> String {
        format!("<< /Type /Filespec /F ({name}) /UF ({name}) /EF << /F {stream} 0 R >> >>")
    }

    fn open(bytes: &[u8]) -> PdfDocument {
        PdfDocument::open(bytes, None).expect("open")
    }

    fn names_of(doc: &PdfDocument) -> Vec<String> {
        let listed = doc.list_attachments();
        listed.into_iter().map(|item| item.name).collect()
    }

    fn id_of(doc: &PdfDocument, name: &str) -> AttachmentId {
        let mut listed = doc.list_attachments().into_iter();
        listed.find(|item| item.name == name).expect(name).id
    }

    fn content_of(doc: &PdfDocument, name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        doc.write_attachment(id_of(doc, name), &mut out)
            .expect("write");
        out
    }

    fn saved(doc: &PdfDocument) -> Vec<u8> {
        let mut out = Vec::new();
        doc.save(&mut out).expect("save");
        out
    }

    fn has(bytes: &[u8], what: &str) -> bool {
        bytes
            .windows(what.len())
            .any(|window| window == what.as_bytes())
    }

    fn annotations(doc: &PdfDocument) -> usize {
        doc.pdf_page(0).expect("page").annotations().count()
    }

    #[test]
    fn a_file_is_attached_to_a_document_without_attachments() {
        let mut doc = open(&sample("", "", &[]));
        let bytes: Vec<u8> = (0..=255).cycle().take(5_000).collect();
        doc.add_attachment("報表 2027.xlsx", &bytes).expect("add");
        doc.add_attachment("empty.txt", b"").expect("add");
        let out = saved(&doc);
        for doc in [&doc, &open(&out)] {
            assert_eq!(names_of(doc), ["empty.txt", "報表 2027.xlsx"]);
            assert_eq!(content_of(doc, "報表 2027.xlsx"), bytes);
            assert_eq!(content_of(doc, "empty.txt"), b"");
            let listed = doc.list_attachments();
            assert_eq!(listed[1].size, Some(5_000));
            assert_eq!(listed[1].source, AttachmentSource::Document);
            assert_eq!(listed[1].description, None);
        }
        // For readers that know no other letters, and nothing about the file but its size.
        assert!(has(&out, "__ 2027.xlsx"), "the plain name");
        for other in ["ModDate", "CreationDate", "CheckSum", "/Desc", "/Author"] {
            assert!(!has(&out, other), "{other}");
        }
    }

    #[test]
    fn a_second_file_of_the_same_name_is_attached_beside_the_first() {
        let mut doc = open(&sample("", "", &[]));
        for content in ["one", "two", "three"] {
            doc.add_attachment("same.txt", content.as_bytes())
                .expect("add");
        }
        let doc = open(&saved(&doc));
        assert_eq!(names_of(&doc), ["same.txt"; 3]);
        let contents: Vec<Vec<u8>> = doc
            .list_attachments()
            .iter()
            .map(|item| {
                let mut out = Vec::new();
                doc.write_attachment(item.id, &mut out).expect("write");
                out
            })
            .collect();
        assert_eq!(
            contents,
            [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
        );
        let names = doc.attachment_names().expect("names");
        let keys: HashSet<_> = names.iter().map(|name| name.sort_key.clone()).collect();
        assert_eq!(keys.len(), 3, "each key once");
    }

    /// A tree of three levels with b.txt, d.txt, f.txt, and a name for nothing.
    fn tree() -> Vec<u8> {
        sample(
            "/Names << /EmbeddedFiles 4 0 R /Dests 14 0 R >>",
            "",
            &[
                "<< /Kids [5 0 R 6 0 R] >>".into(),
                "<< /Kids [7 0 R] /Limits [(b) (d)] >>".into(),
                "<< /Names [(f) 13 0 R (g) null] /Limits [(f) (g)] >>".into(),
                "<< /Names [(b) 11 0 R (d) 12 0 R] /Limits [(b) (d)] >>".into(),
                file("content b"),
                file(CONTENT),
                file("content f"),
                spec("b.txt", 8),
                spec("d-SECRET-NAME.txt", 9),
                spec("f.txt", 10),
                "<< /Names [(place) [3 0 R /Fit]] >>".into(),
            ],
        )
    }

    #[test]
    fn attachments_in_a_deep_name_tree_stay_when_one_is_added_or_deleted() {
        let mut doc = open(&tree());
        doc.add_attachment("c.txt", b"content c").expect("add");
        doc.add_attachment("a.txt", b"content a").expect("add");
        let all = ["a.txt", "b.txt", "c.txt", "d-SECRET-NAME.txt", "f.txt"];
        assert_eq!(names_of(&doc), all);

        let id = id_of(&doc, "d-SECRET-NAME.txt");
        doc.delete_attachment(id).expect("delete");
        let out = saved(&doc);
        let doc = open(&out);
        assert_eq!(names_of(&doc), ["a.txt", "b.txt", "c.txt", "f.txt"]);
        for letter in ["a", "b", "c", "f"] {
            let content = content_of(&doc, &format!("{letter}.txt"));
            assert_eq!(content, format!("content {letter}").into_bytes());
        }
        assert!(!has(&out, CONTENT) && !has(&out, "SECRET-NAME"));
        // The document's other names are not touched.
        assert!(has(&out, "(place)"));
        assert!(matches!(
            open(&out).delete_attachment(AttachmentId(9_999)),
            Err(EngineError::InvalidEdit(_))
        ));
    }

    #[test]
    fn deleting_the_last_attachment_leaves_no_empty_tree() {
        let mut doc = open(&sample("", "", &[]));
        doc.add_attachment("only.txt", CONTENT.as_bytes())
            .expect("add");
        doc.delete_attachment(id_of(&doc, "only.txt"))
            .expect("delete");
        let out = saved(&doc);
        assert!(names_of(&open(&out)).is_empty());
        assert!(!has(&out, "EmbeddedFile") && !has(&out, CONTENT));
    }

    /// The file of object 4 by its name, in two annotations (one written in the page itself), as
    /// an associated file and in a second file specification; b.txt beside it in each place.
    fn in_many_places() -> Vec<u8> {
        let annotation = |more: &str| {
            format!("<< /Type /Annot /Subtype /FileAttachment /Rect [10 10 30 30] {more} >>")
        };
        sample(
            "/Names << /EmbeddedFiles << /Names [(a) 6 0 R (b) 7 0 R] >> >> /AF [6 0 R 7 0 R]",
            &format!(
                "/Annots [8 0 R {} 9 0 R 10 0 R 11 0 R {} 12 0 R 16 0 R]",
                annotation("/FS 13 0 R"),
                annotation("/FS 13 0 R /Popup 16 0 R")
            ),
            &[
                file(CONTENT),
                file("content b"),
                spec("SECRET-NAME.txt", 4),
                spec("b.txt", 5),
                annotation("/FS 6 0 R /Popup 11 0 R /Contents (SECRET-NOTE)"),
                annotation("/FS 14 0 R"),
                "<< /Type /Annot /Subtype /Text /Rect [1 1 9 9] /IRT 8 0 R /Contents (SECRET-REPLY) >>"
                    .into(),
                "<< /Type /Annot /Subtype /Popup /Rect [1 1 9 9] /Parent 8 0 R >>".into(),
                "<< /Type /Annot /Subtype /Square /Rect [40 40 90 90] /Contents (a square) >>".into(),
                spec("SECRET-OTHER-NAME.txt", 4),
                spec("c.txt", 15),
                file("content c"),
                "<< /Type /Annot /Subtype /Popup /Rect [1 1 9 9] >>".into(),
            ],
        )
    }

    #[test]
    fn a_file_attached_in_several_places_is_deleted_from_all_of_them() {
        let mut doc = open(&in_many_places());
        assert_eq!(names_of(&doc), ["SECRET-NAME.txt", "b.txt", "c.txt"]);
        let id = id_of(&doc, "SECRET-NAME.txt");
        doc.delete_attachment(id).expect("delete");
        assert_eq!(annotations(&doc), 2, "the other file's and the square");
        let out = saved(&doc);
        let doc = open(&out);
        assert_eq!(names_of(&doc), ["b.txt", "c.txt"]);
        assert_eq!(content_of(&doc, "b.txt"), b"content b");
        assert_eq!(content_of(&doc, "c.txt"), b"content c");
        assert_eq!(annotations(&doc), 2);
        assert!(has(&out, "(a square)"));
        for gone in [CONTENT, "SECRET-", "/Popup"] {
            assert!(!has(&out, gone), "{gone} is still in the file");
        }
    }

    #[test]
    fn a_deleted_attachment_is_named_nowhere_in_the_file() {
        let secret = "SECRET-NAME.txt";
        // Object 6 is the attachment's file specification, 7 another one of the same file.
        let more = |last: &str| {
            vec![
                file(CONTENT),
                file("content b"),
                spec(secret, 4),
                spec(secret, 4),
                spec("b.txt", 5),
                last.to_owned(),
            ]
        };
        let names = |more: &str| {
            format!("/Names << /EmbeddedFiles << /Names [(b) 8 0 R ({secret}) 6 0 R] >> >> {more}")
        };
        let in_place = spec(secret, 4);
        for (what, catalog, page, last) in [
            ("nothing else", names(""), String::new(), "null".to_owned()),
            (
                "another specification",
                names("/AF [7 0 R 8 0 R]"),
                String::new(),
                "null".into(),
            ),
            (
                "one in a list",
                names(&format!("/AF [{in_place} 8 0 R]")),
                String::new(),
                "null".into(),
            ),
            (
                "one in a dictionary",
                names("/PieceInfo 9 0 R"),
                String::new(),
                format!("<< /A << /Private {in_place} >> >>"),
            ),
            (
                "what a portfolio shows first",
                names(&format!("/Collection << /D ({secret}) >>")),
                String::new(),
                "null".into(),
            ),
            (
                "the assets of rich media",
                names(""),
                "/Annots [9 0 R]".into(),
                format!(
                    "<< /Type /Annot /Subtype /RichMedia /Rect [1 1 9 9] /RichMediaContent << /Assets << /Names [(a) 8 0 R ({secret}) 7 0 R] >> >> >>"
                ),
            ),
            (
                "a link into it",
                names(""),
                "/Annots [9 0 R]".into(),
                format!(
                    "<< /Type /Annot /Subtype /Link /Rect [1 1 9 9] /A << /S /GoToE /D [0 /Fit] /T << /R /C /N ({secret}) >> >> >>"
                ),
            ),
            (
                "related files, the file itself among them",
                names("/AF 9 0 R"),
                String::new(),
                format!(
                    "<< /Type /Filespec /F (b.txt) /EF << /F 5 0 R >> /RF << /F [({secret}) 4 0 R (b.txt) 5 0 R] >> >>"
                ),
            ),
        ] {
            let mut doc = open(&sample(&catalog, &page, &more(&last)));
            doc.delete_attachment(id_of(&doc, secret)).expect(what);
            let out = saved(&doc);
            for gone in [CONTENT, "SECRET"] {
                assert!(!has(&out, gone), "{what}: {gone} is still in the file");
            }
            let doc = open(&out);
            assert_eq!(names_of(&doc), ["b.txt"], "{what}");
            assert_eq!(content_of(&doc, "b.txt"), b"content b", "{what}");
            assert_eq!(
                doc.pdf_page(0)
                    .expect("page")
                    .object()
                    .get_dict("Annots")
                    .expect("read")
                    .is_some(),
                !page.is_empty(),
                "{what}"
            );
        }
    }

    #[test]
    fn a_name_two_attachments_share_still_names_the_other() {
        let mut doc = open(&sample(
            "/Names << /EmbeddedFiles << /Names [(a) 6 0 R (a) 7 0 R] >> >> /Collection << /D (a) >>",
            "",
            &[file("one"), file("two"), spec("1.txt", 4), spec("2.txt", 5)],
        ));
        doc.delete_attachment(id_of(&doc, "1.txt")).expect("delete");
        assert!(has(&saved(&doc), "/D(a)"));
        doc.delete_attachment(id_of(&doc, "2.txt")).expect("delete");
        assert!(!has(&saved(&doc), "(a)"));
    }

    #[test]
    fn a_file_that_is_also_something_else_is_not_deleted() {
        let names = "/Names << /EmbeddedFiles << /Names [(a) 5 0 R] >> >>";
        let drawing = file("1 0 0 rg 0 0 300 300 re f");
        for (catalog, page) in [
            (names.to_owned(), "/Contents 4 0 R"),
            (names.to_owned(), "/Contents [4 0 R]"),
            (format!("{names} /Metadata 4 0 R"), ""),
        ] {
            let mut doc = open(&sample(
                &catalog,
                page,
                &[drawing.clone(), spec("a.txt", 4)],
            ));
            let before = saved(&doc);
            let id = id_of(&doc, "a.txt");
            assert!(matches!(
                doc.delete_attachment(id),
                Err(EngineError::CorruptedAttachments)
            ));
            assert!(saved(&doc) == before, "changed: {catalog} {page}");
        }
    }

    #[test]
    fn what_only_looks_like_a_file_specification_is_not_taken_out() {
        let names = "/Names << /EmbeddedFiles << /Names [(a) 5 0 R] >> >>";
        let has_it = "/EF << /F 4 0 R >>";
        let drawing = "1 0 0 rg 0 0 300 300 re f";
        for (catalog, page, last) in [
            // The page itself, its content, its resources, and a part of the document.
            (names.to_owned(), has_it, "null".to_owned()),
            (
                names.to_owned(),
                "/Contents 6 0 R",
                format!(
                    "<< {has_it} /Length {} >>\nstream\n{drawing}\nendstream",
                    drawing.len()
                ),
            ),
            (
                names.to_owned(),
                "/Resources 6 0 R",
                format!("<< /Font << >> {has_it} >>"),
            ),
            (
                format!("{names} /PieceInfo 6 0 R"),
                "",
                format!("<< /Type /Other {has_it} >>"),
            ),
        ] {
            let mut doc = open(&sample(
                &catalog,
                page,
                &[file(CONTENT), spec("a.txt", 4), last],
            ));
            let before = saved(&doc);
            let id = id_of(&doc, "a.txt");
            assert!(
                matches!(
                    doc.delete_attachment(id),
                    Err(EngineError::CorruptedAttachments)
                ),
                "{page}"
            );
            assert!(saved(&doc) == before, "changed: {catalog} {page}");
        }
    }

    #[test]
    fn what_stands_beside_a_deleted_file_stays() {
        let secret = "SECRET-NAME.txt";
        let in_place = spec(secret, 4);
        let link = |more: &str, target: &str| {
            format!(
                "<< /Type /Annot /Subtype /Link /Rect [1 1 9 9] /A << /S /GoToE {more} /T {target} >> >>"
            )
        };
        for (what, last, stays) in [
            (
                "words in a list that is not one of names",
                format!("<< /Private [(keep me) 6 0 R (and me) {in_place} (me too)] >>"),
                "[(keep me)null(and me)null(me too)]",
            ),
            (
                "a number in front of it",
                "<< /Nums [7 6 0 R 8 (eight)] >>".to_owned(),
                "[7 null 8(eight)]",
            ),
            (
                "a name for it, and a name without anything",
                "<< /Names [(a) 7 0 R (SECRET) 6 0 R (b) 7 0 R (odd)] >>".to_owned(),
                "[(a)7 0 R(b)7 0 R(odd)]",
            ),
            (
                "a link that starts from another document",
                link("/F (other.pdf)", &format!("<< /R /C /N ({secret}) >>")),
                "/N(SECRET-NAME.txt)",
            ),
            (
                "a link into the document this one is attached to",
                link("", &format!("<< /R /P /T << /R /C /N ({secret}) >> >>")),
                "/N(SECRET-NAME.txt)",
            ),
        ] {
            let mut doc = open(&sample(
                &format!(
                    "/Names << /EmbeddedFiles << /Names [({secret}) 6 0 R] >> >> /PieceInfo 8 0 R"
                ),
                "",
                &[
                    file(CONTENT),
                    file("content b"),
                    spec(secret, 4),
                    "(beside it)".into(),
                    last,
                ],
            ));
            doc.delete_attachment(id_of(&doc, secret)).expect(what);
            let object = doc.doc.xref_object(8).expect("read").expect("object 8");
            let now = object.to_string();
            assert!(now.contains(stays), "{what}: {now}");
            assert!(!has(&saved(&doc), CONTENT), "{what}");
        }
    }

    #[test]
    fn a_file_specification_may_have_keys_of_its_own_where_one_belongs() {
        let name = "SECRET-NAME.txt";
        let annotation = |specification: &str| {
            format!(
                "<< /Type /Annot /Subtype /FileAttachment /Rect [1 1 9 9] /FS {specification} >>"
            )
        };
        let named = "/Names << /EmbeddedFiles << /Names [(a) 5 0 R] >> >>";
        for more in [
            "/Type /FileSpec",
            "/Type /Filespec /ABCD_Info (x)",
            "/Subtype /Image /Params << /Size 3 >>",
            "/Metadata 7 0 R /AF [7 0 R]",
        ] {
            let own = format!("<< {more} /F ({name}) /EF << /F 4 0 R >> >>");
            for (catalog, page, last) in [
                (named.to_owned(), String::new(), "null".to_owned()),
                (
                    format!("/Names << /EmbeddedFiles << /Names [(a) {own}] >> >> /AF [{own}]"),
                    String::new(),
                    "null".to_owned(),
                ),
                (
                    format!("{named} /AF [5 0 R]"),
                    "/Annots [6 0 R]".to_owned(),
                    annotation("5 0 R"),
                ),
                (
                    String::new(),
                    format!("/Annots [6 0 R {}]", annotation(&own)),
                    annotation(&own),
                ),
                // Not on any page.
                (
                    format!("{named} /PieceInfo 6 0 R"),
                    String::new(),
                    annotation(&own),
                ),
            ] {
                let what = format!("{more}: {catalog} {page}");
                let fifth = if format!("{catalog}{last}").contains("5 0 R") {
                    own.clone()
                } else {
                    "null".into()
                };
                let mut doc = open(&sample(
                    &catalog,
                    &page,
                    &[file(CONTENT), fifth, last, "(x)".into()],
                ));
                let id = doc.list_attachments()[0].id;
                doc.delete_attachment(id).expect(&what);
                let out = saved(&doc);
                assert!(!has(&out, CONTENT) && !has(&out, name), "{what}");
                assert!(open(&out).list_attachments().is_empty(), "{what}");
            }
            // Anywhere else nothing says that it is one.
            let mut doc = open(&sample(
                &format!("{named} /PieceInfo << /Private 6 0 R >>"),
                "",
                &[
                    file(CONTENT),
                    spec("a.txt", 4),
                    format!("<< {more} /Private 1 /EF << /F 4 0 R >> >>"),
                    "(x)".into(),
                ],
            ));
            let id = id_of(&doc, "a.txt");
            assert!(matches!(
                doc.delete_attachment(id),
                Err(EngineError::CorruptedAttachments)
            ));
        }
    }

    /// The cross-reference table gives a wrong place for one object: MuPDF finds out when it reads
    /// that one, repairs the document and forgets what was done to it until then (#958). Of a
    /// deleted attachment nothing may come back with that.
    #[test]
    fn a_deleted_attachment_stays_deleted_when_the_file_is_repaired() {
        let inline = "<< /Type /Filespec /F (a.txt) /UF (a.txt) /EF << /F 4 0 R >> >>";
        let bytes = sample(
            &format!(
                "/Names << /EmbeddedFiles << /Names [(a.txt) 5 0 R (b.txt) 6 0 R] >> >> \
                 /AF [{inline} 5 0 R]"
            ),
            &format!("/AF [{inline}] /Contents 8 0 R"),
            &[
                file(CONTENT),
                spec("a.txt", 4),
                spec("b.txt", 7),
                file("content b"),
                "<< /Length 0 >>\nstream\n\nendstream".to_owned(),
            ],
        );
        let entries = bytes
            .windows(18)
            .position(|window| window == b"0000000000 65535 f")
            .expect("a table");
        for number in 4..=8 {
            let mut bytes = bytes.clone();
            let entry = entries + number * 20;
            let place: usize = str::from_utf8(&bytes[entry..entry + 10])
                .unwrap()
                .parse()
                .unwrap();
            bytes[entry..entry + 10].copy_from_slice(format!("{:010}", place + 7).as_bytes());
            let mut doc = open(&bytes);
            let edit = WorkerEdit::DeleteAttachment {
                attachment: id_of(&doc, "a.txt"),
            };
            crate::serve::apply(&mut doc, &edit).unwrap_or_else(|e| panic!("{number}: {e:?}"));
            let out = saved(&doc);
            assert!(!has(&out, "a.txt"), "{number}: the name is still there");
            assert!(!has(&out, CONTENT), "{number}: the content is still there");
            for doc in [&doc, &open(&out)] {
                assert_eq!(names_of(doc), ["b.txt"], "{number}");
                assert_eq!(content_of(doc, "b.txt"), b"content b", "{number}");
            }
        }
    }

    /// What a page shows stays, also where a file specification belongs.
    #[test]
    fn a_stream_is_never_a_file_specification() {
        let drawing = "1 0 0 rg 0 0 300 300 re f";
        let content = format!(
            "<< /EF << /F 4 0 R >> /Length {} >>\nstream\n{drawing}\nendstream",
            drawing.len()
        );
        // With an appearance: MuPDF draws one for an annotation that has none.
        let annotation = "/Annots [<< /Type /Annot /Subtype /FileAttachment /Rect [1 1 9 9] \
                          /FS 6 0 R /AP << /N 7 0 R >> >>]";
        let appearance = "<< /Type /XObject /Subtype /Form /BBox [0 0 8 8] /Length 0 >>\n\
                          stream\n\nendstream";
        for (catalog, page) in [
            ("/AF [6 0 R]", ""),
            ("/PieceInfo << /Names [(a) null (b) 6 0 R] >>", ""),
            ("", annotation),
        ] {
            let mut doc = open(&sample(
                &format!("/Names << /EmbeddedFiles << /Names [(a) 5 0 R] >> >> {catalog}"),
                &format!("/Contents 6 0 R {page}"),
                &[
                    file(CONTENT),
                    spec("a.txt", 4),
                    content.clone(),
                    appearance.to_owned(),
                ],
            ));
            let before = saved(&doc);
            let id = id_of(&doc, "a.txt");
            assert!(
                matches!(
                    doc.delete_attachment(id),
                    Err(EngineError::CorruptedAttachments)
                ),
                "{catalog} {page}"
            );
            assert!(saved(&doc) == before, "changed: {catalog} {page}");
        }
    }

    /// As many as a hostile file of a few megabytes can have: one at a time this takes minutes.
    #[test]
    fn a_file_listed_a_great_many_times_is_deleted_in_one_go() {
        const TIMES: usize = 120_000;
        let list = |one: &str| one.repeat(TIMES);
        let in_place: String = (0..TIMES / 4)
            .map(|index| format!("/X{index} << /EF << /F 4 0 R >> >> "))
            .collect();
        let mut doc = open(&sample(
            &format!(
                "/Names << /EmbeddedFiles << /Names [(a) 6 0 R] >> >> /AF [{}] /PieceInfo << {in_place} /Names [{}] >>",
                list("6 0 R 7 0 R "),
                list("(a) 6 0 R (b) 7 0 R "),
            ),
            "",
            &[
                file(CONTENT),
                file("content b"),
                spec("a.txt", 4),
                spec("b.txt", 5),
            ],
        ));
        let started = std::time::Instant::now();
        doc.delete_attachment(id_of(&doc, "a.txt")).expect("delete");
        let taken = started.elapsed();
        assert!(taken.as_secs() < 30, "{taken:?}");
        let catalog = doc.doc.catalog().expect("catalog");
        let files = catalog.get_dict("AF").expect("read").expect("AF");
        assert_eq!(files.len().expect("length"), TIMES);
        let out = saved(&doc);
        assert!(!has(&out, CONTENT), "the content is still there");
        assert!(!has(&out, "(a)"), "a name is still there");
        assert!(has(&out, "content b"), "the other file is gone");
    }

    #[test]
    fn the_list_says_what_deleting_takes_away_and_what_stays() {
        let counts = |bytes: &[u8]| {
            let listed = open(bytes).list_attachments();
            let counts = listed
                .iter()
                .map(|item| (item.annotations, item.stays_in_file));
            counts.collect::<Vec<_>>()
        };
        assert_eq!(
            counts(&in_many_places()),
            [(3, false), (0, false), (1, false)]
        );

        // A form with a place to sign, where nobody has signed yet, is saved by adding to it.
        let bytes = sample(
            "/Names << /EmbeddedFiles << /Names [(a) 5 0 R] >> >> /AcroForm << /SigFlags 1 /Fields [6 0 R] >>",
            "/Annots [6 0 R]",
            &[
                file(CONTENT),
                spec("a.txt", 4),
                "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sign) /Rect [1 1 9 9] >>".into(),
            ],
        );
        assert_eq!(counts(&bytes), [(0, true)]);
        let mut doc = open(&bytes);
        doc.delete_attachment(id_of(&doc, "a.txt")).expect("delete");
        let out = saved(&doc);
        assert!(has(&out, CONTENT) && names_of(&open(&out)).is_empty());
    }

    #[test]
    fn deleting_the_attachment_of_a_page_leaves_the_documents_own() {
        let mut doc = open(&in_many_places());
        doc.delete_attachment(id_of(&doc, "c.txt")).expect("delete");
        let out = saved(&doc);
        let doc = open(&out);
        assert_eq!(names_of(&doc), ["SECRET-NAME.txt", "b.txt"]);
        assert!(has(&out, "SECRET-NOTE") && !has(&out, "content c"));
    }

    #[test]
    fn an_attachment_of_a_page_needs_the_permission_to_annotate() {
        let restricted = |without: Permission| {
            let mut options = PdfWriteOptions::default();
            options.set_encryption(Encryption::Aes256);
            options.set_owner_password("owner");
            options.set_permissions(Permission::all() - without);
            let mut out = Vec::new();
            open(&in_many_places())
                .doc
                .write_to_with_options(&mut out, options)
                .expect("write");
            out
        };
        let mut doc = open(&restricted(Permission::ANNOTATE));
        let id = id_of(&doc, "SECRET-NAME.txt");
        assert!(matches!(
            doc.delete_attachment(id),
            Err(EngineError::NotAllowed(_))
        ));
        assert_eq!(names_of(&doc), ["SECRET-NAME.txt", "b.txt", "c.txt"]);
        // One that is on no page does not.
        doc.delete_attachment(id_of(&doc, "b.txt")).expect("b.txt");
        doc.add_attachment("d.txt", b"content d").expect("add");
        // An encrypted document stays encrypted, the new file with it.
        let out = saved(&doc);
        assert!(!has(&out, "content d"));
        let doc = open(&out);
        assert_eq!(names_of(&doc), ["SECRET-NAME.txt", "d.txt", "c.txt"]);
        assert_eq!(content_of(&doc, "d.txt"), b"content d");

        let mut doc = open(&restricted(Permission::empty()));
        doc.delete_attachment(id_of(&doc, "SECRET-NAME.txt"))
            .expect("allowed");
    }

    #[test]
    fn a_damaged_name_tree_is_not_changed() {
        let good = "<< /Names [(a) 6 0 R] >>";
        let deep = |levels: u32| {
            let mut objects = vec![file("content a"), spec("a.txt", 4)];
            objects.extend((0..levels).map(|level| format!("<< /Kids [{} 0 R] >>", 8 + level)));
            objects.push("<< /Names [(a) 5 0 R] >>".into());
            sample("/Names << /EmbeddedFiles 7 0 R >>", "", &{
                objects.insert(2, "null".into());
                objects
            })
        };
        // What the tree is, and whether a.txt can still be seen in it.
        let damaged = [
            ("<< /Kids [7 0 R 4 0 R] >>", "a loop"),
            ("<< /Kids [8 0 R 8 0 R] >>", "a node there twice"),
            ("<< /Kids [8 0 R 99 0 R] >>", "a node that is not there"),
            ("<< /Kids 8 0 R >>", "kids that are no list"),
            ("<< /Names [(a) 6 0 R (b)] >>", "a name without a file"),
            ("<< /Names [/a 6 0 R] >>", "a key that is no string"),
            ("<< /Names (a) >>", "names that are no list"),
            ("<< /Names [(a) 6 0 R] /Kids [8 0 R] >>", "both at once"),
            ("[(a) 6 0 R]", "a list for a node"),
        ];
        let mut cases: Vec<(Vec<u8>, &str)> = damaged
            .iter()
            .map(|&(tree, what)| {
                let objects = [
                    "null".into(),
                    file("content a"),
                    spec("a.txt", 5),
                    tree.into(),
                    good.into(),
                ];
                let catalog = "/Names << /EmbeddedFiles 7 0 R >>";
                (sample(catalog, "", &objects), what)
            })
            .collect();
        cases.push((deep(40), "too many levels"));
        cases.push((
            sample("/Names [1 2]", "", &[]),
            "names that are no dictionary",
        ));
        for (bytes, what) in cases {
            let mut doc = open(&bytes);
            let before = (names_of(&doc), doc.doc.xref_len().expect("length"));
            let added = doc.add_attachment("b.txt", b"content b");
            assert!(
                matches!(added, Err(EngineError::CorruptedAttachments)),
                "{what}: {added:?}"
            );
            if !before.0.is_empty() {
                let deleted = doc.delete_attachment(id_of(&doc, "a.txt"));
                assert!(
                    matches!(deleted, Err(EngineError::CorruptedAttachments)),
                    "{what}: {deleted:?}"
                );
            }
            assert_eq!(
                (names_of(&doc), doc.doc.xref_len().expect("length")),
                before,
                "{what}"
            );
        }
        // As deep as a name tree may be, it is read.
        let mut doc = open(&deep(MAX_NAME_TREE_DEPTH as u32));
        doc.add_attachment("b.txt", b"content b").expect("add");
        assert_eq!(names_of(&doc), ["a.txt", "b.txt"]);
    }

    #[test]
    fn a_document_has_so_many_attachments() {
        let count = MAX_ATTACHMENTS as usize;
        let mut objects = vec![String::new()];
        let mut names = String::new();
        for index in 0..count {
            names.push_str(&format!("({index:04}) {} 0 R ", 5 + 2 * index));
            objects.push(spec(&format!("{index:04}.txt"), 6 + 2 * index as u32));
            objects.push(file("x"));
        }
        objects[0] = format!("<< /Names [{names}] >>");
        let mut doc = open(&sample("/Names << /EmbeddedFiles 4 0 R >>", "", &objects));
        assert_eq!(doc.list_attachments().len(), count);
        assert!(matches!(
            doc.add_attachment("more.txt", b"more"),
            Err(EngineError::TooComplex)
        ));
        doc.delete_attachment(id_of(&doc, "0500.txt"))
            .expect("delete");
        doc.add_attachment("more.txt", b"more").expect("add");
        assert_eq!(doc.list_attachments().len(), count);
    }

    #[test]
    fn the_same_edits_on_the_same_file_give_the_same_numbers() {
        // Undo opens the document again and makes the edits before the last again: a later edit
        // names an attachment by the number it had.
        let made = || {
            let mut doc = open(&tree());
            doc.add_attachment("x.txt", b"x").expect("add");
            doc.delete_attachment(id_of(&doc, "b.txt")).expect("delete");
            doc.add_attachment("y.txt", b"y").expect("add");
            doc.list_attachments()
        };
        assert_eq!(made(), made());
    }
}
