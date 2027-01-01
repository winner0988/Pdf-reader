//! Redaction (B2-19, ADR 0016): areas of pages are marked with `Redact` annotations, and applying
//! them with MuPDF's `pdf_redact_page` removes what the areas reach from the document, not only
//! covers it: text (seen or not, also in form objects), the pixels of pictures, and the vector
//! graphics an area touches. The other annotations and form fields that reach into an area go
//! too, with the values of the fields. Saving then rewrites the file without what nothing uses
//! (ADR 0013), so the removed content does not stay in it.
//!
//! After saving, the written file is read again (B2-20): what applying removed is kept in the
//! worker's memory until then, and the file must have no text left in a redacted area and none of
//! the removed words anywhere in its text.

use std::collections::{HashMap, HashSet};

use ipc_contract::types::{Rect, RedactionCheck, RedactionSummary};
use mupdf::color::AnnotationColor;
use mupdf::pdf::{
    PdfAnnotationType, PdfDocument as MuPdfDocument, PdfObject, PdfPage, PdfRedactImageMethod,
    PdfRedactLineArtMethod, PdfRedactOptions, PdfRedactTextMethod, PdfWriteOptions,
};
use mupdf::{Point, TextChar, TextPageFlags, WriteMode};
use zeroize::Zeroizing;

use super::annotations::{binding_rect, collect_reply_descendants};
use super::redaction_alt_text::{
    AltTextScan, ResourceWalk, check_alt_text_limits, collect_alt_text, strip_parent_tree,
};
#[cfg(test)]
use super::write_limited;
use super::{EngineError, PdfDocument, write_unencrypted_copy};

/// How the areas are applied (ADR 0016, the POC's options): a black box where something was
/// removed, the pixels of pictures in the area blanked, vector graphics removed when the area
/// touches them, and text removed whether it is seen or not. None of the options that only cover
/// what is there (POC 4). The alternate text written inline in the page's marked content
/// (`/Span <</ActualText (...)>> BDC`, and in the forms it draws) goes too (ADR 0038, #803): an
/// option of the fork's MuPDF patch; the named property lists and structure elements are
/// `redaction_alt_text`'s.
const APPLY: PdfRedactOptions = PdfRedactOptions {
    black_boxes: true,
    image_method: PdfRedactImageMethod::Pixels,
    line_art: PdfRedactLineArtMethod::RemoveIfTouched,
    text: PdfRedactTextMethod::Remove,
    remove_marked_content_alt_text: true,
};

/// A mark until it is applied: MuPDF draws it as a red outline over a pale area (a `Redact`
/// annotation has no interior colour of its own).
const MARK_RED: AnnotationColor = AnnotationColor::Rgb {
    red: 0.85,
    green: 0.1,
    blue: 0.1,
};
const MARK_OPACITY: f32 = 0.35;

/// How far up the field tree a widget's value may be inherited from; deeper trees are not walked.
const MAX_FIELD_DEPTH: usize = 32;

impl PdfDocument {
    /// Marks `rect` (page space) of page `index` to be redacted: a `Redact` annotation. Nothing is
    /// removed yet. Refused for a signed document, which cannot be redacted (ADR 0016).
    pub fn add_redaction(&mut self, index: u32, rect: Rect) -> Result<(), EngineError> {
        self.refuse_signed()?;
        let mut page = self.pdf_page(index)?;
        let mut mark = page.add_redact_annotation(binding_rect(rect))?;
        mark.set_color(MARK_RED)?;
        mark.set_opacity(MARK_OPACITY)?;
        mark.update()?;
        Ok(())
    }

    /// Marks `rects` (page space) of page `index` to be redacted as a single group (Issue #330):
    /// one `Redact` annotation per rectangle. Their group association is kept in worker memory
    /// only so that after saving, their removed text is checked as a single combined string.
    pub fn add_redaction_group(&mut self, index: u32, rects: &[Rect]) -> Result<(), EngineError> {
        self.refuse_signed()?;
        if rects.is_empty() {
            return Err(EngineError::InvalidEdit("redaction group cannot be empty"));
        }
        if rects.len() > ipc_contract::limits::MAX_REDACTION_GROUP_RECTS {
            return Err(EngineError::InvalidEdit(
                "too many rects in redaction group",
            ));
        }
        let group_id = self.redaction_groups.next_id;
        self.redaction_groups.next_id += 1;
        let mut page = self.pdf_page(index)?;
        for (seg_idx, &rect) in rects.iter().enumerate() {
            let mut mark = page.add_redact_annotation(binding_rect(rect))?;
            mark.set_color(MARK_RED)?;
            mark.set_opacity(MARK_OPACITY)?;
            mark.update()?;
            let xref = mark.xref()?;
            self.redaction_groups
                .by_xref
                .insert(xref, (group_id, seg_idx));
        }
        Ok(())
    }

    /// Prunes recorded redaction group entries whose object numbers are no longer `Redact`
    /// annotations in the document (for example, after marks or pages containing them are deleted).
    ///
    /// Only the mismatched xrefs are removed, leaving other groups intact. This is safe because:
    /// 1. Within the same open worker document, MuPDF appends newly created objects to the end
    ///    of the xref table and never reuses existing object numbers.
    /// 2. Saving uses `set_garbage(true)` (MuPDF garbage collection level 1), which cleans
    ///    unreferenced objects without renumbering existing objects.
    /// 3. Rebase (`WorkerRequest::Rebase`) only updates `originals` with the saved bytes for future
    ///    undo operations; it does not replace or reload the in-memory document.
    /// 4. Undo and redo reopen the document afresh from bytes, and groups are reconstructed from
    ///    replayed edits (`AddRedactionGroup`).
    pub fn prune_groups(&mut self) {
        if self.redaction_groups.by_xref.is_empty() {
            return;
        }
        let Ok(actual_redact_xrefs) = self.collect_redact_xrefs() else {
            return;
        };
        self.redaction_groups
            .by_xref
            .retain(|xref, _| actual_redact_xrefs.contains(xref));
    }

    fn collect_redact_xrefs(&self) -> Result<HashSet<i32>, EngineError> {
        let mut actual_redact_xrefs = HashSet::new();
        for index in 0..self.page_count()? {
            let page = self.pdf_page(index)?;
            for annot in page.annotations() {
                if annot.r#type()? == PdfAnnotationType::Redact {
                    actual_redact_xrefs.insert(annot.xref()?);
                }
            }
        }
        Ok(actual_redact_xrefs)
    }

    /// What applying the marks would do besides removing what their areas reach: how many marks
    /// on how many pages, and how many other annotations and form fields reach into an area.
    pub fn redaction_summary(&self) -> Result<RedactionSummary, EngineError> {
        let mut summary = RedactionSummary {
            marks: 0,
            pages: 0,
            annotations: 0,
            fields: 0,
        };
        for index in 0..self.page_count()? {
            let page = self.pdf_page(index)?;
            let marks = marks_of(&page)?;
            if marks.is_empty() {
                continue;
            }
            summary.marks += u32::try_from(marks.len()).unwrap_or(u32::MAX);
            summary.pages += 1;
            let reaching = reaching(&page, &marks)?;
            summary.annotations += u32::try_from(reaching.annotations.len()).unwrap_or(u32::MAX);
            summary.fields += u32::try_from(reaching.widgets.len()).unwrap_or(u32::MAX);
        }
        Ok(summary)
    }

    /// Applies every mark of the document (ADR 0016): on each page that has some, the other
    /// annotations and the form fields reaching into an area are deleted (fields with their
    /// values), then MuPDF removes what the areas reach and draws the black boxes; the marks go.
    /// What was read from those pages (OCR, ADR 0015) is forgotten: their pictures changed.
    /// Refused for a signed document, and when nothing is marked.
    pub fn apply_redactions(&mut self) -> Result<(), EngineError> {
        self.apply_redactions_with(APPLY)
    }

    /// As [`apply_redactions`](Self::apply_redactions), with `options`: the tests use options
    /// that only cover, which the checks after saving must catch (B2-20).
    pub(super) fn apply_redactions_with(
        &mut self,
        options: PdfRedactOptions,
    ) -> Result<(), EngineError> {
        self.refuse_signed()?;
        // Asked now: afterwards MuPDF says of a redacted document what it says of a repaired one.
        self.before_rewrite()?;
        self.prune_groups();
        let mut marked_pages = Vec::new();
        for index in 0..self.page_count()? {
            let page = self.pdf_page(index)?;
            let mark_items = mark_items_of(&page)?;
            if !mark_items.is_empty() {
                marked_pages.push((index, mark_items));
            }
        }
        if marked_pages.is_empty() {
            return Err(EngineError::InvalidEdit("nothing is marked to be redacted"));
        }
        let marked_indices: Vec<u32> = marked_pages.iter().map(|(index, _)| *index).collect();
        let mut struct_parents = check_alt_text_limits(&self.doc, &marked_indices)?;
        let without_layers = self.without_layers()?;

        let mut resource_walk = ResourceWalk::default();
        let mut redacted = Vec::new();
        for (index, mark_items) in marked_pages {
            let mut page = self.pdf_page(index)?;
            let marks: Vec<mupdf::Rect> = mark_items.iter().map(|item| item.rect).collect();
            // What the areas have before they are applied, for the check after saving.
            let number = page_number(&page)?;
            let before = match &without_layers {
                Some(copy) => text_in_areas(&copy.pdf_page(index)?, &marks, true)?,
                None => text_in_areas(&page, &marks, true)?,
            };
            let reaching = reaching(&page, &marks)?;
            self.remove_reaching(&mut page, reaching)?;
            page.redact_with_options(options)?;
            resource_walk.strip_page(&self.doc, index, &mut struct_parents)?;
            for (item, text) in mark_items.into_iter().zip(before) {
                let group = self.redaction_groups.by_xref.remove(&item.xref);
                self.removed.areas.push(RemovedArea {
                    page: number,
                    area: item.rect,
                    text,
                    group,
                });
            }
            redacted.push(index);
        }
        strip_parent_tree(&self.doc, &struct_parents)?;
        self.ocr_turned(&redacted);
        self.clear_text_cache();
        Ok(())
    }

    /// What reading `bytes` (the document just written) again finds of what applying the
    /// redactions removed since the last save (B2-20, ADR 0016, ADR 0038): each redacted area
    /// that still has text on its page, each area's removed words (of `MIN_CHECKED_CHARS` letters
    /// and more) that the file's text or alternate text (named `/Resources /Properties`, inline
    /// `BDC`/`DP` content-stream dictionaries and drawn Form XObjects, and `/StructTreeRoot`
    /// elements) still has anywhere, and each redacted page whose marked-content property lists
    /// (named or inline) still carry `/ActualText`, `/Alt`, or `/E`. A page that was removed since
    /// has no area to check. An encrypted document is written again without its encryption, in
    /// memory only, to be read: the worker keeps no password; the objects are the same.
    pub(super) fn check_removed(&self, bytes: &[u8]) -> Result<RedactionCheck, EngineError> {
        self.check_removed_with(bytes, collect_alt_text)
    }

    fn check_removed_with(
        &self,
        bytes: &[u8],
        collect: impl FnOnce(&MuPdfDocument, u32, &[u32]) -> Result<AltTextScan, EngineError>,
    ) -> Result<RedactionCheck, EngineError> {
        let reread = match PdfDocument::open(bytes, None) {
            Err(EngineError::Encrypted) => {
                let mut options = PdfWriteOptions::default();
                options.set_garbage(true);
                let mut plain = Vec::new();
                write_unencrypted_copy(&self.doc, &mut plain, options)?;
                PdfDocument::open(&plain, None)?
            }
            other => other?,
        };
        let without_layers = reread.without_layers()?;
        // Where each page of the document is now: the written file keeps their order.
        let mut index_of = HashMap::new();
        for index in 0..self.page_count()? {
            index_of.insert(page_number(&self.pdf_page(index)?)?, index);
        }
        let count = reread.page_count()?;
        let mut places = 0u32;
        let mut redacted_pages_set = HashSet::new();
        {
            let text_source = without_layers.as_ref().unwrap_or(&reread);
            for removed in &self.removed.areas {
                let Some(&index) = index_of.get(&removed.page) else {
                    continue;
                };
                if index < count {
                    redacted_pages_set.insert(index);
                    let page = text_source.pdf_page(index)?;
                    let left = text_in_areas(&page, &[removed.area], false)?;
                    if left.iter().any(|text| !text.trim().is_empty()) {
                        places += 1;
                    }
                }
            }
            let mut all = Zeroizing::new(String::new());
            for index in 0..count {
                let page = text_source.pdf_page(index)?;
                all.push_str(&page_words(&page)?);
                all.push(' ');
            }
            places = places.saturating_add(count_removed_matches(&all, &self.removed.areas));
        }
        drop(without_layers);

        // Read alternate text from the same reopened document (ADR 0038, #803): named
        // `/Resources /Properties` and inline `BDC`/`DP` content-stream dictionaries (including
        // drawn Form XObjects) on every page, plus all structure elements under `/StructTreeRoot
        // /K` and `/ParentTree`.
        let mut redacted_pages: Vec<u32> = redacted_pages_set.into_iter().collect();
        redacted_pages.sort_unstable();
        let (alt_text_places, alt_text_unchecked) =
            match collect(&reread.doc, count, &redacted_pages) {
                Ok(alt) => (
                    alt.redacted_pages_with_property_keys
                        .saturating_add(count_removed_matches(&alt.text, &self.removed.areas)),
                    alt.unchecked,
                ),
                Err(_) => (0, true),
            };

        Ok(RedactionCheck {
            places,
            alt_text_places,
            alt_text_unchecked,
        })
    }

    /// Forgets what applying the redactions removed: the file that was checked has taken the
    /// document's file's place (B2-20).
    pub fn forget_removed(&mut self) {
        self.removed = Removed::default();
        self.prune_groups();
    }

    fn refuse_signed(&self) -> Result<(), EngineError> {
        if self.is_signed() {
            return Err(EngineError::InvalidEdit(
                "a signed document cannot be redacted: appending keeps the old content, rewriting breaks the signatures",
            ));
        }
        Ok(())
    }

    /// Deletes the annotations and the form fields of `page` in `reaching`, with their pop-up
    /// windows, and takes the values out of the fields; then what still points to any of them
    /// points nowhere, so that a rewrite leaves them out of the file ([`crate::unlink`]).
    fn remove_reaching(&self, page: &mut PdfPage, reaching: Reaching) -> Result<(), EngineError> {
        if reaching.annotations.is_empty() && reaching.widgets.is_empty() {
            return Ok(());
        }
        let mut gone = HashSet::new();
        for widget in &reaching.widgets {
            clear_field_value(&widget_object(page, *widget)?)?;
        }
        let numbers: HashSet<i32> = reaching
            .annotations
            .iter()
            .chain(&reaching.widgets)
            .copied()
            .collect();
        // Found again one at a time: deleting while going through the page's list is not safe.
        for number in numbers {
            let annotation = page
                .annotations()
                .find(|annotation| annotation.xref().is_ok_and(|xref| xref == number))
                .or_else(|| {
                    page.widgets()
                        .find(|widget| widget.xref().is_ok_and(|xref| xref == number))
                        .map(mupdf::pdf::PdfWidget::into_annotation)
                });
            let Some(annotation) = annotation else {
                continue;
            };
            gone.insert(number);
            if let Some(popup) = annotation.object().get_dict("Popup")?
                && let Ok(popup) = popup.as_indirect()
                && popup > 0
            {
                gone.insert(popup);
            }
            page.delete_annotation(annotation)?;
        }
        crate::unlink::unlink(&self.doc, &gone)
    }
}

/// Which marks belong to the same found personal data item (Issue #330).
/// Stored in worker memory only, never written into the PDF.
#[derive(Default, Clone)]
pub(super) struct RedactionGroups {
    pub(super) next_id: u64,
    /// Maps annotation xref -> (group_id, segment_index)
    pub(super) by_xref: HashMap<i32, (u64, usize)>,
}

/// What applying the redactions removed since the document was last saved (B2-20): only in the
/// worker's memory, never in a journal, a log or an answer; the words are wiped when dropped.
#[derive(Default)]
pub(super) struct Removed {
    areas: Vec<RemovedArea>,
}

impl Removed {
    pub(super) fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }
}

struct RemovedArea {
    /// The page's object number: pages may be moved before the document is saved.
    page: i32,
    area: mupdf::Rect,
    text: Zeroizing<String>,
    group: Option<(u64, usize)>,
}

/// Removed words shorter than this (not counting spaces) are not looked for in the whole text:
/// they would be found in ordinary words. The areas themselves are checked all the same.
const MIN_CHECKED_CHARS: usize = 4;

/// The object number of `page`, which stays the same while the document is open.
fn page_number(page: &PdfPage) -> Result<i32, EngineError> {
    Ok(page.object().as_indirect()?)
}

/// An advance of more ems than this, or a box higher than [`MAX_HEIGHT_EMS`], is no letter's: it
/// only comes from a file whose font does not say what its glyphs are like.
const MAX_ADVANCE_EMS: f32 = 10.0;
const MAX_HEIGHT_EMS: f32 = 4.0;

/// A character without an advance whose origin is on the letter before or after it, or closer than
/// this (in ems), belongs to that one: a mark over it, or a later letter of a ligature. It has to be
/// as far inside an area to be in it, since the letters beside it end and start where it is.
const JOINED_EMS: f32 = 0.1;

/// Where to look for a character in an area, and how far inside the area it has to be.
struct Places {
    middle: (f32, f32),
    drawn: Option<(f32, f32)>,
    margin: f32,
}

impl Places {
    fn are_in(&self, area: &mupdf::Rect) -> bool {
        let inside = |(x, y): (f32, f32)| {
            area.x0 + self.margin <= x
                && x <= area.x1 - self.margin
                && area.y0 + self.margin <= y
                && y <= area.y1 - self.margin
        };
        inside(self.middle) || self.drawn.is_some_and(inside)
    }
}

/// Where to look for a character in an area: the middle of its box, and, when its box does not
/// tell where it is drawn, also a quarter of an em right of and above its origin, where its glyph
/// is. Every other character has one place only, so that an area may end a little into it.
///
/// `direction` is the way its line is written, whatever the sign of its advance; None for vertical
/// writing, where the middle of the box is all there is. `joined` is true for a character that
/// belongs to another when it has no advance ([`JOINED_EMS`]).
fn places_of(ch: &TextChar<'_>, direction: Option<Point>, joined: bool) -> Places {
    let (quad, origin, em) = (ch.quad(), ch.origin(), ch.size());
    let mut places = Places {
        middle: (
            (quad.ul.x + quad.ur.x + quad.ll.x + quad.lr.x) / 4.0,
            (quad.ul.y + quad.ur.y + quad.ll.y + quad.lr.y) / 4.0,
        ),
        drawn: None,
        margin: 0.0,
    };
    let Some(direction) = direction else {
        return places;
    };
    let up = (quad.ul.x - quad.ll.x, quad.ul.y - quad.ll.y);
    let height = up.0.hypot(up.1);
    let odd = if has_advance(ch) {
        let along = advance_of(ch);
        let advance = along.0 * direction.x + along.1 * direction.y;
        advance < 0.0 || advance > em * MAX_ADVANCE_EMS || height > em * MAX_HEIGHT_EMS
    } else {
        if joined {
            places.margin = em * JOINED_EMS;
        }
        !joined
    };
    if odd && height > 0.0 {
        places.drawn = Some((
            origin.x + (direction.x + up.0 / height) * em / 4.0,
            origin.y + (direction.y + up.1 / height) * em / 4.0,
        ));
    }
    places
}

fn advance_of(ch: &TextChar<'_>) -> (f32, f32) {
    let quad = ch.quad();
    (quad.lr.x - quad.ll.x, quad.lr.y - quad.ll.y)
}

fn has_advance(ch: &TextChar<'_>) -> bool {
    let (x, y) = advance_of(ch);
    x.hypot(y) >= ch.size() / 1000.0
}

/// For each character of a line, whether its origin is on the letter with an advance before or
/// after it ([`JOINED_EMS`]). Spaces are no letters: one MuPDF adds fills the gap between two.
fn joined(line: &[TextChar<'_>]) -> Vec<bool> {
    let on = |letter: Option<&TextChar<'_>>, at: Point| {
        letter.is_some_and(|letter| {
            let (x, y) = advance_of(letter);
            let (origin, advance) = (letter.origin(), x.hypot(y));
            let along = ((at.x - origin.x) * x + (at.y - origin.y) * y) / advance;
            let near = letter.size() * JOINED_EMS;
            advance <= letter.size() * MAX_ADVANCE_EMS && -near <= along && along <= advance + near
        })
    };
    let is_letter =
        |ch: &TextChar<'_>| has_advance(ch) && ch.char().is_some_and(|c| !c.is_whitespace());
    let mut found = vec![false; line.len()];
    let mut letter = None;
    for (ch, found) in line.iter().zip(&mut found) {
        *found = on(letter, ch.origin());
        if is_letter(ch) {
            letter = Some(ch);
        }
    }
    letter = None;
    for (ch, found) in line.iter().zip(&mut found).rev() {
        *found |= on(letter, ch.origin());
        if is_letter(ch) {
            letter = Some(ch);
        }
    }
    found
}

/// The text of `page` in each of `areas`: the characters with one of their [`Places`] in the area,
/// a line after another with a space between. With `edges`, a character that belongs to another
/// ([`JOINED_EMS`]) counts on the edge of an area, too: the last letter of a marked word may be one,
/// and the word is looked for in the document. After the redaction it is no text left in the area.
fn text_in_areas(
    page: &PdfPage,
    areas: &[mupdf::Rect],
    edges: bool,
) -> Result<Vec<Zeroizing<String>>, EngineError> {
    let text_page = page.to_text_page(TextPageFlags::empty())?;
    let mut found: Vec<Zeroizing<String>> = areas.iter().map(|_| Zeroizing::default()).collect();
    for block in text_page.blocks() {
        for line in block.lines() {
            let mut in_line: Vec<bool> = vec![false; areas.len()];
            let direction = (line.wmode() == WriteMode::Horizontal).then(|| line.direction());
            let chars: Vec<TextChar<'_>> = line.chars().collect();
            for (ch, joined) in chars.iter().zip(joined(&chars)) {
                let Some(c) = ch.char() else {
                    continue;
                };
                let mut places = places_of(ch, direction, joined);
                if edges {
                    places.margin = 0.0;
                }
                for (index, area) in areas.iter().enumerate() {
                    if places.are_in(area) {
                        if !in_line[index] && !found[index].is_empty() {
                            found[index].push(' ');
                        }
                        in_line[index] = true;
                        found[index].push(c);
                    }
                }
            }
        }
    }
    Ok(found)
}

/// All the text of `page`, a line after another with a space between.
fn page_words(page: &PdfPage) -> Result<Zeroizing<String>, EngineError> {
    let text_page = page.to_text_page(TextPageFlags::empty())?;
    let mut words = Zeroizing::new(String::new());
    for block in text_page.blocks() {
        for line in block.lines() {
            for ch in line.chars() {
                if let Some(c) = ch.char() {
                    words.push(c);
                }
            }
            words.push(' ');
        }
    }
    Ok(words)
}

/// `text` with every run of white space made one space, and none at either end.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Counts how many standalone removed marks (collapsed, at least `MIN_CHECKED_CHARS` non-space
/// chars) and grouped removed marks (joined in order with all whitespace stripped, at least
/// `MIN_CHECKED_CHARS` chars) still appear in `haystack`.
fn count_removed_matches(haystack: &str, areas: &[RemovedArea]) -> u32 {
    if haystack.trim().is_empty() {
        return 0;
    }
    let haystack_collapsed = Zeroizing::new(collapse(haystack));
    let haystack_no_spaces: Zeroizing<String> =
        Zeroizing::new(haystack.chars().filter(|c| !c.is_whitespace()).collect());

    let mut matches = 0u32;

    // Standalone marks: checked piece by piece against collapsed text.
    for removed in areas {
        if removed.group.is_some() {
            continue;
        }
        let words = Zeroizing::new(collapse(&removed.text));
        if words.chars().filter(|c| !c.is_whitespace()).count() >= MIN_CHECKED_CHARS
            && haystack_collapsed.contains(words.as_str())
        {
            matches = matches.saturating_add(1);
        }
    }

    // Grouped marks: segments joined in addition order, all whitespace stripped, checked as one.
    let mut groups: HashMap<u64, Vec<(usize, &Zeroizing<String>)>> = HashMap::new();
    for removed in areas {
        if let Some((group_id, seg_idx)) = removed.group {
            groups
                .entry(group_id)
                .or_default()
                .push((seg_idx, &removed.text));
        }
    }
    for (_group_id, mut segments) in groups {
        segments.sort_by_key(|(seg_idx, _)| *seg_idx);
        let mut combined = Zeroizing::new(String::new());
        for (_, text) in segments {
            for c in text.chars() {
                if !c.is_whitespace() {
                    combined.push(c);
                }
            }
        }
        if combined.chars().count() >= MIN_CHECKED_CHARS
            && haystack_no_spaces.contains(combined.as_str())
        {
            matches = matches.saturating_add(1);
        }
    }

    matches
}

#[cfg(test)]
pub(super) fn count_removed_text_matches(haystack: &str, removed_texts: &[&str]) -> u32 {
    let areas: Vec<RemovedArea> = removed_texts
        .iter()
        .map(|text| RemovedArea {
            page: 0,
            area: mupdf::Rect::new(0.0, 0.0, 0.0, 0.0),
            text: Zeroizing::new((*text).to_owned()),
            group: None,
        })
        .collect();
    count_removed_matches(haystack, &areas)
}

struct MarkItem {
    xref: i32,
    rect: mupdf::Rect,
}

fn mark_items_of(page: &PdfPage) -> Result<Vec<MarkItem>, EngineError> {
    let mut marks = Vec::new();
    for annotation in page.annotations() {
        if annotation.r#type()? == PdfAnnotationType::Redact {
            marks.push(MarkItem {
                xref: annotation.xref()?,
                rect: annotation.rect()?,
            });
        }
    }
    Ok(marks)
}

/// The areas of the marks of `page`.
fn marks_of(page: &PdfPage) -> Result<Vec<mupdf::Rect>, EngineError> {
    Ok(mark_items_of(page)?
        .into_iter()
        .map(|item| item.rect)
        .collect())
}

/// What of a page reaches into one of its marks: annotation and widget numbers.
struct Reaching {
    annotations: Vec<i32>,
    widgets: Vec<i32>,
}

/// The annotations (other than the marks and pop-up windows) and the form fields of `page` whose
/// bounds reach into one of `marks`, together with their same-page reply threads (including
/// nested replies and review states, ADR 0035 Option 3A).
fn reaching(page: &PdfPage, marks: &[mupdf::Rect]) -> Result<Reaching, EngineError> {
    let touches = |bounds: mupdf::Rect| marks.iter().any(|mark| overlaps(&bounds, mark));
    let mut direct_annotations = Vec::new();
    for annotation in page.annotations() {
        let kind = annotation.r#type()?;
        if matches!(kind, PdfAnnotationType::Redact | PdfAnnotationType::Popup) {
            continue;
        }
        if touches(annotation.bounds()?) {
            direct_annotations.push(annotation.xref()?);
        }
    }
    let annotations = if direct_annotations.is_empty() {
        Vec::new()
    } else {
        let expanded = collect_reply_descendants(page, &direct_annotations)?;
        let mut list: Vec<i32> = expanded.into_iter().collect();
        list.sort_unstable();
        list
    };
    let mut widgets = Vec::new();
    for widget in page.widgets() {
        if touches(widget.annotation().bounds()?) {
            widgets.push(widget.xref()?);
        }
    }
    Ok(Reaching {
        annotations,
        widgets,
    })
}

/// Whether two rectangles share some area (touching edges do not count).
fn overlaps(a: &mupdf::Rect, b: &mupdf::Rect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}

/// The dictionary of widget `number` of `page`.
fn widget_object(page: &PdfPage, number: i32) -> Result<PdfObject, EngineError> {
    page.widgets()
        .find(|widget| widget.xref().is_ok_and(|xref| xref == number))
        .map(|widget| widget.annotation().object())
        .ok_or(EngineError::InvalidEdit("no such form field on the page"))
}

/// Takes the value of the field a widget belongs to out of the document: `/V` and `/DV` of the
/// widget and of the fields above it (a value can be inherited), and the appearance of every
/// widget of that field (one elsewhere on the page or in the document would still draw the
/// value). The widget itself is deleted by the caller.
fn clear_field_value(widget: &PdfObject) -> Result<(), EngineError> {
    let mut node = Some(widget.clone());
    let mut field = None;
    for _ in 0..MAX_FIELD_DEPTH {
        let Some(mut current) = node.take() else {
            break;
        };
        current.dict_delete("V")?;
        current.dict_delete("DV")?;
        // The field is the nearest one with a name: its widgets are it, or its kids.
        if field.is_none() && current.get_dict("T")?.is_some() {
            field = Some(current.clone());
        }
        node = current.get_dict("Parent")?;
    }
    let field = field.unwrap_or_else(|| widget.clone());
    let mut widgets = vec![field.clone()];
    if let Some(kids) = field.get_dict("Kids")? {
        for index in 0..kids.len()?.min(MAX_KIDS) {
            if let Some(kid) = kids.get_array(i32::try_from(index).unwrap_or(i32::MAX))? {
                widgets.push(kid);
            }
        }
    }
    for mut each in widgets {
        each.dict_delete("AP")?;
        each.dict_delete("AS")?;
    }
    Ok(())
}

/// The most widgets of one field whose appearance is taken away.
const MAX_KIDS: usize = 10_000;

#[cfg(test)]
mod tests {
    use ipc_contract::types::{Rect, RedactionCheck};
    use mupdf::pdf::{PdfRedactOptions, PdfRedactTextMethod};

    use super::APPLY;
    use crate::engine::{EngineError, PdfDocument};

    const SECRET: &str = "SECRET-ALPHA-123 inside";

    /// Pages each with a public line 700 points up and `lines[i]` 650 points up on page i.
    fn pages(lines: &[&str]) -> Vec<u8> {
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                (0..lines.len())
                    .map(|index| format!("{} 0 R", 4 + 2 * index))
                    .collect::<Vec<_>>()
                    .join(" "),
                lines.len()
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        for (index, line) in lines.iter().enumerate() {
            let content = format!(
                "BT /F1 18 Tf 72 700 Td (Public line {index}) Tj ET\nBT /F1 18 Tf 72 650 Td ({line}) Tj ET\n"
            );
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>",
                5 + 2 * index
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ));
        }
        pdf(&objects)
    }

    /// The first page of `pages(&[SECRET])`, tagged: the secret line is marked content 0, and its
    /// structure element has `element_entries` too.
    fn tagged_page(element_entries: &str) -> Vec<u8> {
        let content = format!(
            "BT /F1 18 Tf 72 700 Td (Public line 0) Tj ET\n/Span << /MCID 0 >> BDC BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n"
        );
        pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R /MarkInfo << /Marked true >> >>"
                .to_owned(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> /StructParents 0 >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /StructTreeRoot /K [7 0 R] /ParentTree 8 0 R /ParentTreeNextKey 1 >>"
                .to_owned(),
            format!("<< /Type /StructElem /S /Span /P 6 0 R /Pg 4 0 R /K 0 {element_entries} >>"),
            "<< /Nums [0 [7 0 R]] >>".to_owned(),
        ])
    }

    /// A PDF file of `objects`, numbered from 1; the first is the catalog.
    fn pdf(objects: &[String]) -> Vec<u8> {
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

    /// The area of the line 650 points up (page space, from the top).
    const AREA: Rect = Rect {
        x0: 60.0,
        y0: 120.0,
        x1: 330.0,
        y1: 150.0,
    };

    fn saved_check(doc: &PdfDocument) -> (Vec<u8>, Option<RedactionCheck>) {
        let mut out = Vec::new();
        let written = doc.save_checked(&mut out).expect("saved");
        assert_eq!(written.bytes, out.len() as u64);
        (out, written.redaction)
    }

    fn places(doc: &PdfDocument) -> Option<u32> {
        saved_check(doc).1.map(|check| check.places)
    }

    fn has(bytes: &[u8], needle: &str) -> bool {
        bytes
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
    }

    const ONLY_COVER: PdfRedactOptions = PdfRedactOptions {
        text: PdfRedactTextMethod::None,
        ..APPLY
    };

    /// Everything found as personal data (#302), marked and applied, is gone from the saved file:
    /// the check after saving (B2-20) finds none of it, the pieces of an ID wrapped over two lines
    /// included.
    #[test]
    fn found_personal_data_is_removed_and_the_check_after_saving_holds() {
        use ipc_contract::types::{FindPersonalDataQuery, PersonalDataCategory};

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/personal-data.pdf");
        let mut doc = PdfDocument::from_bytes(&std::fs::read(path).expect("corpus")).expect("open");
        let found = doc
            .find_personal_data(&FindPersonalDataQuery {
                categories: vec![
                    PersonalDataCategory::TaiwanId,
                    PersonalDataCategory::MobilePhone,
                    PersonalDataCategory::LandlinePhone,
                    PersonalDataCategory::Email,
                    PersonalDataCategory::CreditCard,
                    PersonalDataCategory::UnifiedBusinessNumber,
                ],
                keyword: None,
            })
            .expect("find");
        assert_eq!(found.matches.len(), 11);
        for found in &found.matches {
            for rect in &found.rects {
                doc.add_redaction(found.page, *rect).expect("mark");
            }
        }
        doc.apply_redactions().expect("apply");
        assert_eq!(places(&doc), Some(0));
    }

    #[test]
    fn a_saved_redaction_is_read_again_and_holds() {
        let mut doc = PdfDocument::from_bytes(&pages(&[SECRET])).expect("open");
        // Nothing applied: nothing to check.
        assert_eq!(places(&doc), None);
        doc.add_redaction(0, AREA).expect("mark");
        assert_eq!(places(&doc), None, "a mark alone removes nothing");
        doc.apply_redactions().expect("apply");
        let (bytes, check) = saved_check(&doc);
        assert_eq!(check.map(|check| check.places), Some(0));
        assert!(!has(&bytes, "SECRET-ALPHA-123"));
        // Saved again before the file took the document's place: checked again.
        assert_eq!(places(&doc), Some(0));
        // Once it has, the removed words are forgotten, and nothing is left to check.
        doc.forget_removed();
        assert_eq!(places(&doc), None);
    }

    #[test]
    fn options_that_only_cover_fail_the_check() {
        // The negative control: the text stays under the box.
        let mut doc = PdfDocument::from_bytes(&pages(&[SECRET])).expect("open");
        doc.add_redaction(0, AREA).expect("mark");
        doc.apply_redactions_with(ONLY_COVER).expect("apply");
        let (bytes, check) = saved_check(&doc);
        // The area still has text, and its words are in the document: two places.
        assert_eq!(check.map(|check| check.places), Some(2));
        assert!(has(&bytes, "SECRET-ALPHA-123"));
    }

    /// The `/ActualText` of a structure element that gives its line word for word loses the words
    /// removed from the line (MuPDF 1.28.7, upstream e26e97e2). This only holds MuPDF to what it
    /// does: ADR 0016 still leaves `ActualText` alone, and the apply dialog still says so.
    #[test]
    fn a_structure_elements_actual_text_loses_the_removed_line() {
        let mut doc = PdfDocument::from_bytes(&tagged_page(&format!("/ActualText ({SECRET})")))
            .expect("open");
        doc.add_redaction(0, AREA).expect("mark");
        doc.apply_redactions().expect("apply");
        let (bytes, check) = saved_check(&doc);
        assert_eq!(check.map(|check| check.places), Some(0));
        let saved = mupdf::pdf::PdfDocument::from_bytes(&bytes).expect("reopen");
        let element = saved
            .catalog()
            .expect("catalog")
            .get_dict("StructTreeRoot")
            .expect("structure tree")
            .expect("structure tree")
            .get_dict("K")
            .expect("kids")
            .expect("kids")
            .get_array(0)
            .expect("element")
            .expect("element");
        let actual_text = element
            .get_dict("ActualText")
            .expect("ActualText")
            .map(|text| text.as_string().expect("text"));
        // The whole line went, so nothing of it is left to stand for.
        assert_eq!(
            actual_text.as_deref().unwrap_or_default(),
            "",
            "the element's /ActualText"
        );
        assert!(!has(&bytes, "SECRET-ALPHA-123"));
    }

    /// The fonts of `odd_widths_page`: one without a font file, which MuPDF replaces, and a Type3
    /// font whose glyphs are drawn right after their origin. Both take the advances from `/Widths`.
    #[derive(Clone, Copy, Debug)]
    enum OddFont {
        Replaced,
        Type3,
    }

    /// What the glyphs of a Type3 font draw here: a box right after their origin.
    const GLYPH: &str = "600 0 0 0 600 700 d1 0 0 600 700 re f";
    const FONT_BOX: &str = "0 -200 1000 900";
    const ASCENT: &str = "/Ascent 900 /Descent -200 /CapHeight 700";

    /// A font without a font file, which says each of its glyphs is `width` wide.
    fn replaced_font(width: i32, ascent: &str) -> String {
        let widths = vec![width.to_string(); 95].join(" ");
        format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /FooSans /FirstChar 32 /LastChar 126 /Widths [{widths}] /FontDescriptor << /Type /FontDescriptor /FontName /FooSans /Flags 32 /FontBBox [{FONT_BOX}] /ItalicAngle 0 {ascent} /StemV 80 /MissingWidth {width} >> >>"
        )
    }

    /// A Type3 font of `unit` text space units to a glyph space unit; all its glyphs are object 7.
    fn type3_font(width: i32, unit: &str, font_box: &str) -> String {
        let widths = vec![width.to_string(); 95].join(" ");
        let names: Vec<String> = (32..=126).map(|code| format!("/g{code}")).collect();
        format!(
            "<< /Type /Font /Subtype /Type3 /FontBBox [{font_box}] /FontMatrix [{unit} 0 0 {unit} 0 0] /CharProcs << {} >> /Encoding << /Type /Encoding /Differences [32 {}] >> /FirstChar 32 /LastChar 126 /Widths [{widths}] /ToUnicode 8 0 R >>",
            names
                .iter()
                .map(|name| format!("{name} 7 0 R "))
                .collect::<String>(),
            names.join(" "),
        )
    }

    /// A page that shows `content`: `/F1` is Helvetica, and `/F2` is `font`.
    fn font_page(content: &str, font: String, glyph: &str) -> Vec<u8> {
        font_page_with(content, font, glyph, &[])
    }

    /// The same with more streams, from object 9.
    fn font_page_with(content: &str, font: String, glyph: &str, more: &[&str]) -> Vec<u8> {
        let stream =
            |data: &str| format!("<< /Length {} >>\nstream\n{data}\nendstream", data.len());
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 3 0 R /F2 6 0 R >> >> >>".to_owned(),
            stream(content),
            font,
            stream(glyph),
            stream(TO_UNICODE),
        ];
        objects.extend(more.iter().map(|data| stream(data)));
        pdf(&objects)
    }

    /// "Public line 0" as in `pages`, and under it the letters of SECRETALPHA 20 points apart
    /// (from 72 to 272) in the font F2, `size` points large.
    fn spaced_letters(size: i32) -> String {
        let mut content =
            format!("BT /F1 18 Tf 72 700 Td (Public line 0) Tj ET\nBT /F2 {size} Tf 72 650 Td");
        for (index, letter) in "SECRETALPHA".chars().enumerate() {
            let step = if index > 0 { "20 0 Td" } else { "" };
            content.push_str(&format!(" {step} ({letter}) Tj"));
        }
        content + " ET"
    }

    /// The page of `spaced_letters` in a `font` that says every glyph is `width` wide.
    fn odd_widths_page(font: OddFont, width: i32) -> Vec<u8> {
        let font = match font {
            OddFont::Replaced => replaced_font(width, ASCENT),
            OddFont::Type3 => type3_font(width, "0.001", FONT_BOX),
        };
        font_page(&spaced_letters(18), font, GLYPH)
    }

    /// Codes are their own characters, but `1`, `2` and `3` are presentation forms that have no
    /// decomposition, and `4` is the ligature of f and i.
    const TO_UNICODE: &str = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /S def 1 begincodespacerange <00> <FF> endcodespacerange 1 beginbfrange <20> <7E> <0020> endbfrange 4 beginbfchar <31> <FDE2> <32> <FB07> <33> <FDD0> <34> <FB01> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";

    /// The letters and digits on the first page of `bytes`.
    fn letters(bytes: &[u8]) -> String {
        let doc = PdfDocument::from_bytes(bytes).expect("reopen");
        let words = super::page_words(&doc.pdf_page(0).expect("page")).expect("words");
        words.chars().filter(|c| c.is_alphanumeric()).collect()
    }

    const ODD_WIDTHS: [i32; 5] = [600, -600, -3000, -30_000, 30_000];

    #[test]
    fn glyphs_are_removed_whatever_advance_the_file_gives_them() {
        for font in [OddFont::Replaced, OddFont::Type3] {
            for width in ODD_WIDTHS {
                let bytes = odd_widths_page(font, width);
                assert_eq!(
                    letters(&bytes),
                    "Publicline0SECRETALPHA",
                    "{font:?} {width}"
                );
                let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
                doc.add_redaction(0, AREA).expect("mark");
                doc.apply_redactions().expect("apply");
                let (saved, check) = saved_check(&doc);
                assert_eq!(letters(&saved), "Publicline0", "{font:?} {width}");
                assert_eq!(check.map(|check| check.places), Some(0), "{font:?} {width}");
            }
        }
    }

    /// Only the fourth letter of `spaced_letters` as it is drawn, right of its origin (132).
    const FOURTH: Rect = Rect {
        x0: 133.5,
        x1: 141.0,
        ..AREA
    };

    /// Marks only the fourth letter of `spaced_letters`: it goes, and the letters beside it stay.
    fn only_the_fourth_letter_goes(bytes: &[u8], what: &str) {
        let mut doc = PdfDocument::from_bytes(bytes).expect("open");
        doc.add_redaction(0, FOURTH).expect("mark");
        doc.apply_redactions().expect("apply");
        let (saved, check) = saved_check(&doc);
        assert_eq!(check.map(|check| check.places), Some(0), "{what}");
        let left = letters(&saved);
        assert!(left.starts_with("Publicline0SEC"), "{what}: {left}");
        assert!(left.ends_with("TALPHA"), "{what}: {left}");
        assert!(!left.contains('R'), "{what}: {left}");
    }

    #[test]
    fn a_glyph_is_removed_where_it_is_drawn_and_its_neighbours_stay() {
        // The box of a negative advance is on the other side of the origin.
        for font in [OddFont::Replaced, OddFont::Type3] {
            for width in [600, -600] {
                let bytes = odd_widths_page(font, width);
                only_the_fourth_letter_goes(&bytes, &format!("{font:?} {width}"));
            }
        }
    }

    #[test]
    fn a_type3_glyph_is_measured_whatever_its_font_says() {
        for width in [600, -600] {
            // The box `d1` gives is not where the glyph is; it draws with the page's line width.
            let glyph = "600 0 0 0 0.5 0.5 d1 0 0 600 700 re f 0 0 10 10 re s";
            let font = type3_font(width, "0.001", FONT_BOX);
            let bytes = font_page(&spaced_letters(18), font, glyph);
            only_the_fourth_letter_goes(&bytes, &format!("d1 {width}"));
            // Very small units, and a size as large.
            let font = type3_font(width, "0.0000001", FONT_BOX);
            let bytes = font_page(&spaced_letters(180_000), font, "600 0 d0 0 0 600 700 re f");
            only_the_fourth_letter_goes(&bytes, &format!("units {width}"));
        }
    }

    /// MuPDF loads no glyph after one with too many nested graphics states, and draws none of them;
    /// other readers may well do.
    #[test]
    fn a_type3_glyph_is_measured_after_one_that_does_not_load() {
        for width in [600, -600] {
            let font = type3_font(width, "0.001", FONT_BOX).replace("/g32 7 0 R", "/g32 9 0 R");
            let nested = "q ".repeat(10_000);
            let bytes = font_page_with(&spaced_letters(18), font, GLYPH, &[&nested]);
            only_the_fourth_letter_goes(&bytes, &format!("{width}"));
        }
    }

    /// Where a glyph is drawn counts only when its advance does not tell: an area over the edge of
    /// a glyph wider than its advance, or over the origin of one that draws nothing, leaves it.
    #[test]
    fn a_glyph_stays_when_only_its_edge_is_marked() {
        let wide = "600 0 d0 -150 0 900 700 re f";
        let wide = font_page(
            &spaced_letters(18),
            type3_font(600, "0.001", FONT_BOX),
            wide,
        );
        let blank = replaced_font(600, ASCENT).replace(
            " >> >>",
            " >> /ToUnicode 8 0 R /Encoding << /Type /Encoding /Differences [82 /space] >> >>",
        );
        let blank = font_page(&spaced_letters(18), blank, GLYPH);
        for (bytes, x0, x1) in [(wide, 142.8, 149.0), (blank, 126.0, 132.9)] {
            let before = characters(&bytes);
            assert!(before.iter().any(|(c, at, _)| *c == 'R' && at.x == 132.0));
            let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
            doc.add_redaction(0, Rect { x0, x1, ..AREA }).expect("mark");
            doc.apply_redactions().expect("apply");
            let (saved, check) = saved_check(&doc);
            assert_eq!(check.map(|check| check.places), Some(0));
            assert_eq!(characters(&saved).len(), before.len());
        }
    }

    /// The characters on the first page of `bytes` but the spaces, each with its origin and quad.
    fn characters(bytes: &[u8]) -> Vec<(char, mupdf::Point, mupdf::Quad)> {
        let doc = PdfDocument::from_bytes(bytes).expect("reopen");
        let page = doc.pdf_page(0).expect("page");
        let text = page
            .to_text_page(mupdf::TextPageFlags::empty())
            .expect("text");
        let mut found = Vec::new();
        for block in text.blocks() {
            for line in block.lines() {
                for ch in line.chars() {
                    let c = ch.char().expect("a character");
                    if !c.is_whitespace() {
                        found.push((c, ch.origin(), ch.quad()));
                    }
                }
            }
        }
        found
    }

    /// Each character of `bytes` in turn, marked alone in its middle: it goes, the check finds
    /// nothing, and every other one is where it was.
    fn each_goes_alone(bytes: &[u8], what: &str) {
        let before = characters(bytes);
        assert!(!before.is_empty(), "{what}");
        for (index, (c, _, quad)) in before.iter().enumerate() {
            let x = (quad.ul.x + quad.ur.x + quad.ll.x + quad.lr.x) / 4.0;
            let y = (quad.ul.y + quad.ur.y + quad.ll.y + quad.lr.y) / 4.0;
            let area = Rect {
                x0: x - 1.0,
                y0: y - 1.0,
                x1: x + 1.0,
                y1: y + 1.0,
            };
            let mut doc = PdfDocument::from_bytes(bytes).expect("open");
            doc.add_redaction(0, area).expect("mark");
            doc.apply_redactions().expect("apply");
            let (saved, check) = saved_check(&doc);
            assert_eq!(
                check.map(|check| check.places),
                Some(0),
                "{what}: {index} {c}"
            );
            let after = characters(&saved);
            let kept = before.iter().enumerate().filter(|(kept, _)| *kept != index);
            assert_eq!(after.len(), before.len() - 1, "{what}: {index} {c}");
            for ((_, (was, from, _)), (is, to, _)) in kept.zip(&after) {
                assert_eq!(was, is, "{what}: {index} {c}");
                let moved = (from.x - to.x).hypot(from.y - to.y);
                assert!(moved < 0.05, "{what}: {index} {c}: {is} moved by {moved}");
            }
        }
    }

    #[test]
    fn the_letters_after_a_removed_one_stay_where_they_are() {
        for (size, matrix) in [
            (18, "1 0 0 1 200 400"),
            // Turned a little, by a quarter, and in small units.
            (18, "0.9986 0.0523 -0.0523 0.9986 200 400"),
            (18, "0 1 -1 0 200 400"),
            (1800, "0.009986 0.000523 -0.000523 0.009986 203.7 411.3"),
        ] {
            for show in [
                "(SECRETALPHA) Tj",
                "(SECRET) Tj (ALPHA) Tj",
                "150 Tz (SECRETALPHA) Tj",
                "[(SEC) -200 (RET) 100 (ALPHA)] TJ",
                "50 Tz [(SEC) -200 (RET) 100 (ALPHA)] TJ",
                "-100 Tz [(SECRET) -50 (ALPHA)] TJ",
            ] {
                let content = format!("BT /F1 {size} Tf {matrix} Tm {show} ET");
                let bytes = font_page(&content, replaced_font(600, ASCENT), GLYPH);
                each_goes_alone(&bytes, &content);
            }
        }
    }

    #[test]
    fn the_check_sees_glyphs_whatever_advance_the_file_gives_them() {
        // The negative control: the text stays under the box.
        for font in [OddFont::Replaced, OddFont::Type3] {
            for width in ODD_WIDTHS {
                let mut doc = PdfDocument::from_bytes(&odd_widths_page(font, width)).expect("open");
                doc.add_redaction(0, AREA).expect("mark");
                doc.apply_redactions_with(ONLY_COVER).expect("apply");
                assert_eq!(places(&doc), Some(2), "{font:?} {width}");
            }
        }
    }

    /// The same for one letter between others, marked where it is drawn.
    #[test]
    fn the_check_sees_one_glyph_among_others() {
        for font in [OddFont::Replaced, OddFont::Type3] {
            for width in [600, 0, -600, -3000, 30_000] {
                let mut doc = PdfDocument::from_bytes(&odd_widths_page(font, width)).expect("open");
                doc.add_redaction(0, FOURTH).expect("mark");
                doc.apply_redactions_with(ONLY_COVER).expect("apply");
                assert_eq!(places(&doc), Some(1), "{font:?} {width}");
            }
            // On one line, 0.6 ems apart: the space MuPDF sees between them is no character that
            // the next one, without an advance, could belong to.
            let font = match font {
                OddFont::Replaced => replaced_font(0, ASCENT),
                OddFont::Type3 => type3_font(0, "0.001", FONT_BOX),
            };
            let content = "BT /F2 18 Tf 72 650 Td [(S) -600 (E) -600 (C) -600 (R)] TJ ET";
            let mut doc = PdfDocument::from_bytes(&font_page(content, font, GLYPH)).expect("open");
            let third = Rect {
                x0: 72.0 + 21.6 + 2.0,
                x1: 72.0 + 32.4 - 2.0,
                ..AREA
            };
            doc.add_redaction(0, third).expect("mark");
            doc.apply_redactions_with(ONLY_COVER).expect("apply");
            assert_eq!(places(&doc), Some(1), "one line");
        }
        // One without an advance 0.5 ems after an ordinary letter, and one at the end of a letter
        // whose advance is no letter's.
        let mut list = vec!["0".to_owned(); 95];
        list[usize::from(b'S' - b' ')] = "11000".to_owned();
        let font =
            type3_font(0, "0.001", FONT_BOX).replace(&vec!["0"; 95].join(" "), &list.join(" "));
        for (content, x) in [
            ("/F1 18 Tf 72 650 Td (H) Tj 22 0 Td /F2 18 Tf (E) Tj", 94.0),
            ("/F2 18 Tf 72 650 Td (SE) Tj", 72.0 + 11.0 * 18.0),
        ] {
            let bytes = font_page(&format!("BT {content} ET"), font.clone(), GLYPH);
            let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
            let area = Rect {
                x0: x + 1.5,
                x1: x + 9.0,
                ..AREA
            };
            doc.add_redaction(0, area).expect("mark");
            doc.apply_redactions_with(ONLY_COVER).expect("apply");
            assert_eq!(places(&doc), Some(1), "{content}");
        }
    }

    /// In vertical writing a character is looked for in the middle of its box only.
    #[test]
    fn each_character_of_a_column_is_found_in_its_box() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/docx-vertical-zh.pdf");
        let doc = PdfDocument::from_bytes(&std::fs::read(path).expect("corpus")).expect("open");
        let page = doc.pdf_page(0).expect("page");
        let text = page
            .to_text_page(mupdf::TextPageFlags::empty())
            .expect("text");
        let mut found = 0;
        for block in text.blocks() {
            for line in block.lines() {
                for ch in line.chars() {
                    let quad = ch.quad();
                    let xs = [quad.ul.x, quad.lr.x];
                    let ys = [quad.ul.y, quad.lr.y];
                    let area = mupdf::Rect {
                        x0: xs[0].min(xs[1]) + 1.0,
                        y0: ys[0].min(ys[1]) + 1.0,
                        x1: xs[0].max(xs[1]) - 1.0,
                        y1: ys[0].max(ys[1]) - 1.0,
                    };
                    let there = super::text_in_areas(&page, &[area], false).expect("text there");
                    assert_eq!(there[0].chars().next(), ch.char());
                    assert_eq!(there[0].chars().count(), 1);
                    found += 1;
                }
            }
        }
        assert!(found > 15, "{found}");
    }

    /// The same for a single letter marked where it is drawn, whichever way it is written.
    #[test]
    fn the_check_sees_one_glyph_where_it_is_drawn() {
        // The text matrix, and the horizontal scale.
        let ways = [
            ([1.0, 0.0, 0.0, 1.0], 1.0),
            ([0.0, 1.0, -1.0, 0.0], 1.0),
            ([0.7, -0.7, 0.7, 0.7], 1.0),
            ([1.0, 0.0, 0.0, 1.0], -1.0),
            ([-1.0, 0.0, 0.0, 1.0], 1.0),
            ([1.0, 0.0, 0.0, -1.0], 1.0),
        ];
        for ([a, b, c, d], scale) in ways {
            // The corners of the glyph, 0.6 by 0.7 of 18 points, on the page (from the top).
            let corners = [(0.0, 0.0), (10.8, 0.0), (0.0, 12.6), (10.8, 12.6)].map(|(x, y)| {
                let x: f32 = x * scale;
                (300.0 + a * x + c * y, 392.0 - b * x - d * y)
            });
            let area = Rect {
                x0: corners.iter().map(|at| at.0).fold(f32::MAX, f32::min) + 0.5,
                y0: corners.iter().map(|at| at.1).fold(f32::MAX, f32::min) + 0.5,
                x1: corners.iter().map(|at| at.0).fold(f32::MIN, f32::max) - 0.5,
                y1: corners.iter().map(|at| at.1).fold(f32::MIN, f32::max) - 0.5,
            };
            let content = format!(
                "BT /F2 18 Tf {} Tz {a} {b} {c} {d} 300 400 Tm (S) Tj ET",
                scale * 100.0
            );
            let sees = |font: String, what: &str| {
                let mut doc =
                    PdfDocument::from_bytes(&font_page(&content, font, GLYPH)).expect("open");
                doc.add_redaction(0, area).expect("mark");
                doc.apply_redactions_with(ONLY_COVER).expect("apply");
                assert_eq!(places(&doc), Some(1), "{what}: {content}");
            };
            for width in [600, 0, -600, -3000, -6000, -30_000, 12_000, 30_000] {
                sees(replaced_font(width, ASCENT), &format!("replaced {width}"));
                sees(
                    type3_font(width, "0.001", FONT_BOX),
                    &format!("Type3 {width}"),
                );
            }
            sees(
                type3_font(600, "0.001", "0 50000 1000 100000"),
                "a high box",
            );
        }
    }

    /// An area may end a little into a letter it leaves: that letter stays, and the check says so.
    #[test]
    fn a_letter_an_area_only_touches_is_not_left_text() {
        // The letters start `step` points apart at 72, and their baseline is 142 points down.
        let touches = |font: String, step: f32, into: f32, what: &str| {
            let content = "BT /F2 18 Tf 72 650 Td (SECRET) Tj ET";
            let mut doc = PdfDocument::from_bytes(&font_page(content, font, GLYPH)).expect("open");
            let area = Rect {
                x0: 72.0,
                y0: 128.0,
                x1: 72.0 + 3.0 * step + into,
                y1: 144.0,
            };
            doc.add_redaction(0, area).expect("mark");
            doc.apply_redactions().expect("apply");
            let (saved, check) = saved_check(&doc);
            assert_eq!(letters(&saved), "RET", "{what}");
            assert_eq!(check.map(|check| check.places), Some(0), "{what}");
        };
        touches(replaced_font(600, ASCENT), 10.8, 0.9, "ordinary");
        // A font that says its letters have next to no height.
        let low = replaced_font(600, "/Ascent 1 /Descent 0");
        touches(low, 10.8, 0.9, "low");
        // Glyphs six ems wide, as a logo or a line may be.
        let wide = "6000 0 0 0 6000 700 d1 300 0 5400 700 re f";
        let content = "BT /F2 18 Tf 72 650 Td (SE) Tj ET";
        let bytes = font_page(content, type3_font(6000, "0.001", "0 -200 6000 900"), wide);
        let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
        let area = Rect {
            x0: 72.0,
            y0: 128.0,
            x1: 72.0 + 108.0 + 9.0,
            y1: 144.0,
        };
        doc.add_redaction(0, area).expect("mark");
        doc.apply_redactions().expect("apply");
        let (saved, check) = saved_check(&doc);
        assert_eq!(letters(&saved), "E");
        assert_eq!(check.map(|check| check.places), Some(0));
    }

    /// The later letters of a ligature and a character without an advance are where the one before
    /// them ends: an area over the letter after them has nothing of them.
    #[test]
    fn characters_without_an_advance_belong_to_the_one_before() {
        // `4` is the ligature of f and i, and `2` a character that draws nothing; both are
        // between S and C.
        let widths = |narrow: i32| {
            let font = type3_font(600, "0.001", FONT_BOX);
            let all = vec!["600"; 95].join(" ");
            let mut list = vec!["600".to_owned(); 95];
            list[usize::from(b'2' - b' ')] = narrow.to_string();
            font.replace(&all, &list.join(" "))
                .replace("/g50 7 0 R ", "")
        };
        for (shown, narrow, index, left) in [
            ("(S4CRET) Tj", 600, 3, "SfiRET"),
            ("[(S) 20 (2) -50 (CRET)] TJ", 0, 2, "S\u{fb07}RET"),
        ] {
            let content = format!("BT /F2 18 Tf 72 650 Td {shown} ET");
            let bytes = font_page(&content, widths(narrow), GLYPH);
            let (c, _, quad) = characters(&bytes).swap_remove(index);
            assert_eq!(c, 'C', "{shown}");
            // Its box, as a selection marks it, and a little less and more.
            for inset in [0.0, 1.0, -0.5] {
                let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
                let area = Rect {
                    x0: quad.ul.x + inset,
                    y0: quad.ul.y,
                    x1: quad.lr.x - inset,
                    y1: quad.lr.y,
                };
                doc.add_redaction(0, area).expect("mark");
                doc.apply_redactions().expect("apply");
                let (saved, check) = saved_check(&doc);
                let shown_now: String = characters(&saved).iter().map(|ch| ch.0).collect();
                assert_eq!(shown_now, left, "{shown} {inset}");
                assert_eq!(check.map(|check| check.places), Some(0), "{shown} {inset}");
            }
        }
    }

    /// A word marked as a selection marks it is looked for with all its letters, also when it ends
    /// in a ligature, whose later letters are on the edge of the area.
    #[test]
    fn a_word_that_ends_in_a_ligature_is_found_elsewhere() {
        let font = type3_font(600, "0.001", FONT_BOX);
        let content = "BT /F2 18 Tf 72 700 Td (SE4) Tj 0 -50 Td (SE4) Tj ET";
        let bytes = font_page(content, font, GLYPH);
        let word = characters(&bytes).split_off(4);
        assert_eq!(word.iter().map(|ch| ch.0).collect::<String>(), "SEfi");
        let (first, last) = (&word[0].2, &word[3].2);
        // The whole height of the line, and a little more than its lower half.
        for y0 in [first.ul.y, (first.ul.y + first.ll.y) / 2.0 - 0.5] {
            let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
            let area = Rect {
                x0: first.ul.x,
                y0,
                x1: last.lr.x,
                y1: last.lr.y,
            };
            doc.add_redaction(0, area).expect("mark");
            doc.apply_redactions().expect("apply");
            let (saved, check) = saved_check(&doc);
            assert_eq!(characters(&saved).len(), 4);
            assert_eq!(check.map(|check| check.places), Some(1), "{y0}");
        }
    }

    /// A mark without an advance is drawn over its base, wherever its origin is: after the base as
    /// in most scripts, or before it as in text written from right to left. An area over a letter
    /// beside the base has nothing of it.
    #[test]
    fn a_mark_belongs_to_the_letter_it_is_over() {
        // The base is the first E, the mark C. `at` is the origin of the mark from that of the base.
        for (first, at) in [
            (false, 600),
            (false, 680),
            (false, 400),
            (true, 600),
            (true, 450),
            (true, 0),
            (true, -80),
        ] {
            let mut list = vec!["600".to_owned(); 95];
            list[usize::from(b'C' - b' ')] = "0".to_owned();
            let font = type3_font(600, "0.001", FONT_BOX)
                .replace(&vec!["600"; 95].join(" "), &list.join(" "))
                .replace("/g67 7 0 R", "/g67 9 0 R");
            let content = if first {
                format!("[(S) {} (C) {at} (ERET)] TJ", -at)
            } else {
                format!("[(SE) {} (C) {} (RET)] TJ", 600 - at, at - 600)
            };
            let mark = format!("0 0 d0 {} 750 160 100 re f", 220 - at);
            let content = format!("BT /F2 18 Tf 72 650 Td {content} ET");
            let bytes = font_page_with(&content, font, GLYPH, &[&mark]);
            let before = characters(&bytes);
            for letter in ['S', 'R'] {
                let quad = &before.iter().find(|ch| ch.0 == letter).expect("letter").2;
                for inset in [0.0, 1.0, 2.5, -1.0] {
                    let what = format!("{first} {at} {letter} {inset}");
                    let area = Rect {
                        x0: quad.ul.x + inset,
                        y0: quad.ul.y,
                        x1: quad.lr.x - inset,
                        y1: quad.lr.y,
                    };
                    let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
                    doc.add_redaction(0, area).expect("mark");
                    doc.apply_redactions().expect("apply");
                    let (saved, check) = saved_check(&doc);
                    assert_eq!(check.map(|check| check.places), Some(0), "{what}");
                    let left: String = characters(&saved).iter().map(|ch| ch.0).collect();
                    assert_eq!(left.replace('C', ""), "SERET".replace(letter, ""), "{what}");
                }
            }
        }
    }

    #[test]
    fn an_area_that_ends_where_the_next_letter_starts_passes_the_check() {
        // The boxes of a selection: the next letter's origin is on the edge of the area.
        let bytes = pages(&[SECRET]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        let text = doc
            .pdf_page(0)
            .expect("page")
            .to_text_page(mupdf::TextPageFlags::empty())
            .expect("text");
        let mut quads = Vec::new();
        for block in text.blocks() {
            for line in block.lines() {
                if line.chars().any(|ch| ch.char() == Some('-')) {
                    quads.extend(line.chars().map(|ch| ch.quad()));
                }
            }
        }
        // "SECRET", up to the "-".
        let area = Rect {
            x0: quads[0].ul.x,
            y0: quads[0].ul.y,
            x1: quads[5].lr.x,
            y1: quads[5].lr.y,
        };
        assert_eq!(area.x1, quads[6].ll.x);
        let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
        doc.add_redaction(0, area).expect("mark");
        doc.apply_redactions().expect("apply");
        let (saved, check) = saved_check(&doc);
        assert_eq!(check.map(|check| check.places), Some(0));
        assert_eq!(letters(&saved), "Publicline0ALPHA123inside");
    }

    /// A font MuPDF keeps no boxes of single glyphs for (its CJK fallback font) says the box of the
    /// whole font for each: a letter beside the area, far narrower than that, must not go with it.
    #[test]
    fn the_narrow_neighbours_of_a_removed_glyph_stay_in_a_cjk_fallback_font() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/docx-header-footer-zh.pdf");
        let bytes = std::fs::read(path).expect("corpus");
        let words = |doc: &PdfDocument| {
            let page = doc.pdf_page(0).expect("page");
            super::page_words(&page).expect("words").to_string()
        };
        let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
        let before = words(&doc);
        let mut area = None;
        let text = doc
            .pdf_page(0)
            .expect("page")
            .to_text_page(mupdf::TextPageFlags::empty())
            .expect("text");
        for block in text.blocks() {
            for line in block.lines() {
                for ch in line.chars().filter(|ch| ch.char() == Some('第')) {
                    let quad = ch.quad();
                    area.get_or_insert(Rect {
                        x0: quad.ul.x,
                        y0: quad.ul.y,
                        x1: quad.lr.x,
                        y1: quad.lr.y,
                    });
                }
            }
        }
        drop(text);
        assert!(before.contains("第 1 章節"), "{before}");
        doc.add_redaction(0, area.expect("第")).expect("mark");
        doc.apply_redactions().expect("apply");
        let (saved, check) = saved_check(&doc);
        assert_eq!(check.map(|check| check.places), Some(0));
        // Only that letter: the space after it stays.
        let after = words(&PdfDocument::from_bytes(&saved).expect("reopen"));
        assert_eq!(after, before.replacen('第', "", 1));
    }

    #[test]
    fn presentation_forms_without_a_decomposition_are_read_as_they_are() {
        let content = odd_widths_page(OddFont::Type3, 600);
        let content = String::from_utf8(content).expect("ASCII");
        let bytes = content
            .replace("(S) Tj", "(1) Tj")
            .replace("(E) Tj", "(2) Tj");
        let doc =
            PdfDocument::from_bytes(bytes.replace("(C) Tj", "(3) Tj").as_bytes()).expect("open");
        let words = super::page_words(&doc.pdf_page(0).expect("page")).expect("words");
        let read: String = words.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(read, "Publicline0\u{fde2}\u{fb07}\u{fdd0}R\u{fb07}TALPHA");
    }

    #[test]
    fn pages_moved_or_removed_after_applying_are_found_or_left_out() {
        // The secret on the second page; the first page goes after applying: the area is found
        // on the page that is now first.
        let mut doc = PdfDocument::from_bytes(&pages(&["nothing here", SECRET])).expect("open");
        doc.add_redaction(1, AREA).expect("mark");
        doc.apply_redactions_with(ONLY_COVER).expect("apply");
        doc.delete_pages(&[0]).expect("delete");
        assert_eq!(places(&doc), Some(2));

        // The redacted page itself goes: no area to check, and its words are nowhere.
        let mut doc = PdfDocument::from_bytes(&pages(&[SECRET, "other words"])).expect("open");
        doc.add_redaction(0, AREA).expect("mark");
        doc.apply_redactions_with(ONLY_COVER).expect("apply");
        doc.delete_pages(&[0]).expect("delete");
        assert_eq!(places(&doc), Some(0));
    }

    #[test]
    fn short_removed_words_are_not_looked_for_everywhere() {
        // "Pub" is removed from the area but stays in the public line above it ("Public"): too
        // short to mean anything elsewhere. The area itself is still checked, and holds. Four
        // letters are looked for: "line" would be found there.
        let mut doc = PdfDocument::from_bytes(&pages(&["Pub"])).expect("open");
        doc.add_redaction(0, AREA).expect("mark");
        doc.apply_redactions().expect("apply");
        assert_eq!(places(&doc), Some(0));
        let mut doc = PdfDocument::from_bytes(&pages(&["line"])).expect("open");
        doc.add_redaction(0, AREA).expect("mark");
        doc.apply_redactions().expect("apply");
        assert_eq!(places(&doc), Some(1));
    }

    #[test]
    fn an_encrypted_document_is_read_again_without_its_encryption() {
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/corpus/benign/restricted-no-copy-no-print.pdf"),
        )
        .expect("corpus");
        let mut doc = PdfDocument::open(&bytes, Some("owner")).expect("open");
        let hits = doc
            .search_page(0, "no printing", true, 4)
            .expect("search")
            .hits;
        assert_eq!(hits.len(), 1);
        let points: Vec<_> = hits[0]
            .quads
            .iter()
            .flat_map(|quad| [quad.ul, quad.ur, quad.ll, quad.lr])
            .collect();
        let area = Rect {
            x0: points.iter().map(|p| p.x).fold(f32::MAX, f32::min) - 1.0,
            y0: points.iter().map(|p| p.y).fold(f32::MAX, f32::min) - 1.0,
            x1: points.iter().map(|p| p.x).fold(f32::MIN, f32::max) + 1.0,
            y1: points.iter().map(|p| p.y).fold(f32::MIN, f32::max) + 1.0,
        };
        doc.add_redaction(0, area).expect("mark");
        doc.apply_redactions().expect("apply");
        let (written, check) = saved_check(&doc);
        assert_eq!(check.map(|check| check.places), Some(0));
        // Still encrypted as it was; opened again with its password, the words are gone.
        assert!(matches!(
            PdfDocument::open(&written, None),
            Ok(_) | Err(EngineError::Encrypted)
        ));
        let again = PdfDocument::open(&written, Some("owner")).expect("reopen");
        assert!(
            again
                .search_page(0, "no printing", true, 4)
                .unwrap()
                .hits
                .is_empty()
        );
    }

    fn search_area_hit(doc: &PdfDocument, page: u32, query: &str, hit_index: usize) -> Rect {
        let hits = doc.search_page(page, query, true, 8).expect("search").hits;
        assert!(
            hits.len() > hit_index,
            "query '{query}' hit {hit_index} on page {page}"
        );
        let points: Vec<_> = hits[hit_index]
            .quads
            .iter()
            .flat_map(|quad| [quad.ul, quad.ur, quad.ll, quad.lr])
            .collect();
        Rect {
            x0: points.iter().map(|p| p.x).fold(f32::MAX, f32::min) - 1.0,
            y0: points.iter().map(|p| p.y).fold(f32::MAX, f32::min) - 1.0,
            x1: points.iter().map(|p| p.x).fold(f32::MIN, f32::max) + 1.0,
            y1: points.iter().map(|p| p.y).fold(f32::MIN, f32::max) + 1.0,
        }
    }

    fn search_area(doc: &PdfDocument, page: u32, query: &str) -> Rect {
        search_area_hit(doc, page, query, 0)
    }

    fn make_lines_doc(lines: &[&str]) -> (PdfDocument, Vec<u8>) {
        let mut text = String::new();
        let mut y = 700.0;
        for content in lines {
            text.push_str(&format!("BT /F1 18 Tf 72 {y} Td ({content}) Tj ET\n"));
            y -= 50.0;
        }
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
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
        let doc = PdfDocument::from_bytes(&out).expect("open");
        (doc, out)
    }

    fn wrapped_number_doc(extra_line: &str) -> (PdfDocument, Rect, Rect) {
        let (doc, _) = make_lines_doc(&["ends with A1234", "56789 begins line", extra_line]);
        let area1 = search_area(&doc, 0, "A1234");
        let area2 = search_area(&doc, 0, "56789");
        (doc, area1, area2)
    }

    #[test]
    fn separate_marks_false_positive_on_wrapped_match_piece() {
        // Line 3 has wrong checksum A123456780.
        // Marking A1234 and 56789 with separate AddRedaction reports at least 1 place!
        let (mut doc, area1, area2) = wrapped_number_doc("wrong checksum A123456780");
        doc.add_redaction(0, area1).expect("mark 1");
        doc.add_redaction(0, area2).expect("mark 2");
        doc.apply_redactions().expect("apply");
        let check_places = places(&doc);
        assert_eq!(
            check_places,
            Some(1),
            "separate marks falsely report piece A1234 found in A123456780"
        );
    }

    #[test]
    fn wrapped_personal_data_group_clears_false_positive() {
        // Marking A1234 and 56789 as a single group checks the whole string A123456789
        // without spaces. A123456780 does not match it, so 0 places are reported.
        let (mut doc, area1, area2) = wrapped_number_doc("wrong checksum A123456780");
        doc.add_redaction_group(0, &[area1, area2]).expect("group");
        doc.apply_redactions().expect("apply");
        assert_eq!(places(&doc), Some(0));
    }

    #[test]
    fn true_residual_whole_number_unwrapped_elsewhere_is_reported() {
        // The whole number A123456789 appears on line 3 without wrapping.
        let (mut doc, area1, area2) = wrapped_number_doc("unwrapped A123456789 elsewhere");
        doc.add_redaction_group(0, &[area1, area2]).expect("group");
        doc.apply_redactions().expect("apply");
        assert_eq!(places(&doc), Some(1));
    }

    #[test]
    fn true_residual_wrapped_across_lines_elsewhere_is_reported() {
        // The whole number wraps across line 3 and line 4 elsewhere in the document.
        let (mut doc, _) = make_lines_doc(&[
            "ends with A1234",
            "56789 begins line",
            "elsewhere also ends with A1234",
            "56789 begins another line",
        ]);
        let area1 = search_area_hit(&doc, 0, "A1234", 0);
        let area2 = search_area_hit(&doc, 0, "56789", 0);
        doc.add_redaction_group(0, &[area1, area2]).expect("group");
        doc.apply_redactions().expect("apply");
        assert_eq!(places(&doc), Some(1));
    }

    #[test]
    fn only_cover_option_reports_all_areas() {
        // With ONLY_COVER, underlying text remains in the stream: both areas fail the
        // in-area check, and the combined string is found in the text stream (total 3).
        let (mut doc, area1, area2) = wrapped_number_doc("plain line without match");
        doc.add_redaction_group(0, &[area1, area2]).expect("group");
        doc.apply_redactions_with(ONLY_COVER).expect("apply");
        assert_eq!(places(&doc), Some(3));
    }

    #[test]
    fn undo_and_redo_rebuilds_group_and_still_checks_together() {
        let (doc, raw_bytes) = make_lines_doc(&[
            "ends with A1234",
            "56789 begins line",
            "wrong checksum A123456780",
        ]);
        let area1 = search_area_hit(&doc, 0, "A1234", 0);
        let area2 = search_area_hit(&doc, 0, "56789", 0);

        let edits = vec![
            ipc_contract::worker::WorkerEdit::AddRedactionGroup {
                page: 0,
                rects: vec![area1, area2],
            },
            ipc_contract::worker::WorkerEdit::ApplyRedactions,
        ];

        // Replaying edits (revert) restores the group in memory.
        let mut replayed = PdfDocument::open(&raw_bytes, None).expect("reopen");
        for edit in &edits {
            match edit {
                ipc_contract::worker::WorkerEdit::AddRedactionGroup { page, rects } => {
                    replayed.add_redaction_group(*page, rects).unwrap();
                }
                ipc_contract::worker::WorkerEdit::ApplyRedactions => {
                    replayed.apply_redactions().unwrap();
                }
                _ => unreachable!(),
            }
        }
        assert_eq!(places(&replayed), Some(0));
    }

    #[test]
    fn a_group_added_after_an_earlier_apply_is_still_checked_whole() {
        let (mut doc, _) = make_lines_doc(&[
            "ends with A1234",
            "56789 begins line",
            "wrong checksum A123456780",
            "then ends with B9876",
            "54321 begins line",
            "wrong checksum B987654320",
        ]);
        let a1 = search_area_hit(&doc, 0, "A1234", 0);
        let a2 = search_area_hit(&doc, 0, "56789", 0);
        let b1 = search_area_hit(&doc, 0, "B9876", 0);
        let b2 = search_area_hit(&doc, 0, "54321", 0);
        doc.add_redaction_group(0, &[a1, a2]).expect("group a");
        doc.apply_redactions().expect("apply a");
        doc.add_redaction_group(0, &[b1, b2]).expect("group b");
        doc.apply_redactions().expect("apply b");
        assert_eq!(
            places(&doc),
            Some(0),
            "second group fell back to piece by piece"
        );
    }

    #[test]
    fn deleting_a_page_with_a_group_keeps_the_other_groups() {
        let (mut doc, _) = make_lines_doc(&[
            "ends with A1234",
            "56789 begins line",
            "wrong checksum A123456780",
        ]);
        let a1 = search_area_hit(&doc, 0, "A1234", 0);
        let a2 = search_area_hit(&doc, 0, "56789", 0);
        doc.insert_blank_page(1, 0).expect("blank page");
        doc.add_redaction_group(1, &[a1])
            .expect("group on the blank page");
        doc.delete_pages(&[1]).expect("delete the blank page");
        doc.add_redaction_group(0, &[a1, a2]).expect("group a");
        doc.apply_redactions().expect("apply");
        assert_eq!(
            places(&doc),
            Some(0),
            "group fell back to piece by piece after a page was deleted"
        );
    }

    #[test]
    fn check_removed_counts_redacted_page_with_remaining_property_alt_key() {
        // Hand-crafted document (not passed through apply_redactions) where page 0 is recorded as
        // redacted and its named `/Resources /Properties` still carries `/Alt` with an unrelated
        // string: `check_removed` must report 1 in `alt_text_places` and 0 in `places`.
        let content = "BT /F1 18 Tf 72 700 Td (Public line 0) Tj ET\n";
        let raw = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> /Properties << /MC0 6 0 R >> >> >>"
                .to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /MCID 0 /Alt (unrelated alt text) >>".to_owned(),
        ]);
        let mut doc = PdfDocument::from_bytes(&raw).expect("open");
        let page_num = super::page_number(&doc.pdf_page(0).expect("page")).expect("page_number");
        doc.removed.areas.push(super::RemovedArea {
            page: page_num,
            area: mupdf::Rect {
                x0: 60.0,
                y0: 120.0,
                x1: 330.0,
                y1: 150.0,
            },
            text: zeroize::Zeroizing::new(SECRET.to_owned()),
            group: None,
        });
        let check = doc.check_removed(&raw).expect("check_removed");
        assert_eq!(
            check,
            RedactionCheck {
                places: 0,
                alt_text_places: 1,
                alt_text_unchecked: false,
            }
        );
    }

    #[test]
    fn check_removed_marks_alt_text_unchecked_when_collector_errors_without_failing_save() {
        // When `collect_alt_text` fails with an error other than `TooComplex`, `check_removed`
        // keeps `places` from page text and marks `alt_text_unchecked = true` instead of failing.
        let mut doc = PdfDocument::from_bytes(&pages(&[SECRET])).expect("open");
        doc.add_redaction(0, AREA).expect("mark");
        doc.apply_redactions_with(ONLY_COVER).expect("apply");
        let mut written = Vec::new();
        super::write_limited(
            &doc.doc,
            &mut written,
            mupdf::pdf::PdfWriteOptions::default(),
        )
        .expect("write");

        let check = doc
            .check_removed_with(&written, |_, _, _| {
                Err(EngineError::InvalidEdit("simulated alt-text read failure"))
            })
            .expect("alt-text error must not fail check_removed");
        assert_eq!(
            check,
            RedactionCheck {
                places: 2,
                alt_text_places: 0,
                alt_text_unchecked: true,
            }
        );

        let mut clean_doc = PdfDocument::from_bytes(&pages(&[SECRET])).expect("open");
        clean_doc.add_redaction(0, AREA).expect("mark");
        clean_doc.apply_redactions().expect("apply");
        let mut clean_written = Vec::new();
        super::write_limited(
            &clean_doc.doc,
            &mut clean_written,
            mupdf::pdf::PdfWriteOptions::default(),
        )
        .expect("write");

        let clean_check = clean_doc
            .check_removed_with(&clean_written, |_, _, _| {
                Err(EngineError::InvalidEdit("simulated alt-text read failure"))
            })
            .expect("alt-text error must not fail check_removed");
        assert_eq!(
            clean_check,
            RedactionCheck {
                places: 0,
                alt_text_places: 0,
                alt_text_unchecked: true,
            }
        );
    }

    const HIDDEN_NORMAL_ID: &str = "A123456789";
    const HIDDEN_LISTED_PHONE: &str = "0912345678";
    const HIDDEN_UNLISTED_EMAIL: &str = "poc@example.com";

    const RECT_NORMAL: Rect = Rect {
        x0: 60.0,
        y0: 70.0,
        x1: 420.0,
        y1: 108.0,
    };
    const RECT_HIDDEN_LISTED: Rect = Rect {
        x0: 60.0,
        y0: 150.0,
        x1: 420.0,
        y1: 188.0,
    };
    const RECT_HIDDEN_UNLISTED: Rect = Rect {
        x0: 60.0,
        y0: 230.0,
        x1: 420.0,
        y1: 268.0,
    };

    fn hidden_layer_pii_pdf() -> Vec<u8> {
        let stream = format!(
            "BT /F1 14 Tf 72 700 Td (Normal ID {HIDDEN_NORMAL_ID}) Tj ET\n\
             q /OC /OCHidListed BDC\nBT /F1 14 Tf 72 620 Td (Listed hidden {HIDDEN_LISTED_PHONE}) Tj ET\nEMC Q\n\
             q /OC /OCHidUnlisted BDC\nBT /F1 14 Tf 72 540 Td (Unlisted hidden {HIDDEN_UNLISTED_EMAIL}) Tj ET\nEMC Q\n"
        );
        pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [6 0 R 7 0 R 8 0 R] \
             /D << /BaseState /ON /OFF [7 0 R 8 0 R] /Order [6 0 R 7 0 R] >> >> >>"
                .to_owned(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
             /Resources << /Font << /F1 3 0 R >> /Properties << /OCVis 6 0 R /OCHidListed 7 0 R /OCHidUnlisted 8 0 R >> >> >>"
                .to_owned(),
            format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
            "<< /Type /OCG /Name (Visible Layer) >>".to_owned(),
            "<< /Type /OCG /Name (Hidden Listed Layer) >>".to_owned(),
            "<< /Type /OCG /Name (Hidden Unlisted Layer) >>".to_owned(),
        ])
    }

    fn duplicate_across_layers_pdf() -> Vec<u8> {
        let stream = format!(
            "BT /F1 14 Tf 72 700 Td ({HIDDEN_NORMAL_ID}) Tj ET\n\
             q /OC /OCHidListed BDC\nBT /F1 14 Tf 72 620 Td ({HIDDEN_LISTED_PHONE}) Tj ET\nEMC Q\n\
             q /OC /OCHidUnlisted BDC\nBT /F1 14 Tf 72 300 Td ({HIDDEN_NORMAL_ID}) Tj ET\nEMC Q\n\
             BT /F1 14 Tf 72 220 Td ({HIDDEN_LISTED_PHONE}) Tj ET\n"
        );
        pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [6 0 R 7 0 R] \
             /D << /BaseState /ON /OFF [6 0 R 7 0 R] /Order [6 0 R] >> >> >>"
                .to_owned(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
             /Resources << /Font << /F1 3 0 R >> /Properties << /OCHidListed 6 0 R /OCHidUnlisted 7 0 R >> >> >>"
                .to_owned(),
            format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
            "<< /Type /OCG /Name (Hidden Listed Layer) >>".to_owned(),
            "<< /Type /OCG /Name (Hidden Unlisted Layer) >>".to_owned(),
        ])
    }

    #[test]
    fn only_cover_on_hidden_layers_fails_post_save_check() {
        let bytes = hidden_layer_pii_pdf();

        // Listed default-hidden layer (/Order): cover-only leaves text behind -> places > 0.
        let mut listed = PdfDocument::open(&bytes, None).expect("open listed");
        listed.add_redaction(0, RECT_HIDDEN_LISTED).expect("mark");
        listed.apply_redactions_with(ONLY_COVER).expect("apply");
        assert!(
            places(&listed).expect("check") > 0,
            "ONLY_COVER on listed hidden layer must fail post-save check"
        );

        // Unlisted default-hidden layer (absent from /Order): cover-only -> places > 0.
        let mut unlisted = PdfDocument::open(&bytes, None).expect("open unlisted");
        unlisted
            .add_redaction(0, RECT_HIDDEN_UNLISTED)
            .expect("mark");
        unlisted.apply_redactions_with(ONLY_COVER).expect("apply");
        assert!(
            places(&unlisted).expect("check") > 0,
            "ONLY_COVER on unlisted hidden layer must fail post-save check"
        );
    }

    #[test]
    fn duplicate_across_visible_and_hidden_layers_fails_post_save_check() {
        let bytes = duplicate_across_layers_pdf();

        // Case 1: redact visible normal copy, duplicate stays in unlisted hidden layer.
        let mut visible_redacted = PdfDocument::open(&bytes, None).expect("open case 1");
        visible_redacted
            .add_redaction(0, RECT_NORMAL)
            .expect("mark");
        visible_redacted.apply_redactions().expect("apply");
        assert!(
            places(&visible_redacted).expect("check") > 0,
            "post-save check must catch remaining duplicate in unlisted hidden layer"
        );

        // Case 2: redact listed hidden copy while layer is OFF, duplicate stays in normal text.
        let mut hidden_redacted = PdfDocument::open(&bytes, None).expect("open case 2");
        hidden_redacted
            .add_redaction(0, RECT_HIDDEN_LISTED)
            .expect("mark");
        hidden_redacted.apply_redactions().expect("apply");
        assert!(
            places(&hidden_redacted).expect("check") > 0,
            "post-save check must capture `before` from hidden layers and catch visible duplicate"
        );
    }

    #[test]
    fn apply_redactions_removes_normal_and_hidden_layer_text_and_passes_check() {
        use ipc_contract::types::{FindPersonalDataQuery, PersonalDataCategory};

        let bytes = hidden_layer_pii_pdf();
        let mut doc = PdfDocument::open(&bytes, None).expect("open");
        let query = FindPersonalDataQuery {
            categories: vec![
                PersonalDataCategory::TaiwanId,
                PersonalDataCategory::MobilePhone,
                PersonalDataCategory::Email,
            ],
            keyword: None,
        };
        assert_eq!(
            doc.find_personal_data(&query)
                .expect("find before")
                .matches
                .len(),
            3
        );

        for area in [RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED] {
            doc.add_redaction(0, area).expect("mark");
        }
        doc.apply_redactions().expect("apply");
        let (saved, check) = saved_check(&doc);
        assert_eq!(check.map(|c| c.places), Some(0));

        let reopened = PdfDocument::open(&saved, None).expect("reopen");
        assert!(
            reopened
                .find_personal_data(&query)
                .expect("find after")
                .matches
                .is_empty()
        );
    }

    #[test]
    fn encrypted_hidden_layer_only_cover_fails_post_save_check() {
        use ipc_contract::types::Restrictions;

        let plain = PdfDocument::open(&hidden_layer_pii_pdf(), None).expect("open plain");
        let mut enc_bytes = Vec::new();
        plain
            .encrypted_copy(
                Some("open-pw-825"),
                "owner-pw-825",
                Restrictions {
                    print: false,
                    copy: false,
                    modify: false,
                },
                &mut enc_bytes,
            )
            .expect("encrypt");

        let mut doc = PdfDocument::open(&enc_bytes, Some("owner-pw-825")).expect("open enc");
        doc.add_redaction(0, RECT_HIDDEN_UNLISTED).expect("mark");
        doc.apply_redactions_with(ONLY_COVER).expect("apply");
        assert!(
            places(&doc).expect("check") > 0,
            "encrypted post-save check must catch ONLY_COVER on unlisted hidden layer"
        );
    }
}
