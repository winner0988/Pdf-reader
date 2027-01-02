//! Reading the signature fields of a document as the file has them (B2-14, ADR 0014,
//! docs/architecture/signatures.md). Nothing is judged here: the values are only read, each on
//! its own, so that one that cannot be read does not hide the others. `crate::signatures` judges
//! them.

use std::collections::{HashMap, HashSet};

use ipc_contract::limits::{
    MAX_EMPTY_SIGNATURE_FIELDS, MAX_FIELDS_PER_PAGE, MAX_SIGNATURE_TEXT_BYTES, MAX_SIGNATURES,
};
use ipc_contract::text::clean_display_text;
use ipc_contract::types::{EmptySignatureField, SignatureFieldProblem};
use mupdf::pdf::PdfObject;

use super::{EngineError, MAX_FORM_FIELDS, PdfDocument};

/// How deep the tree of fields is followed: a cycle or an absurd depth is cut.
const MAX_FIELD_DEPTH: usize = 64;

/// Total annotation references inspected across all pages when mapping widgets to pages.
const MAX_WIDGET_PAGE_ANNOTS: usize = 100_000;

/// Widget `/F` annotation flag bits that make a widget invisible (ISO 32000-1, Table 165):
/// Invisible (bit 1 = 1), Hidden (bit 2 = 2), NoView (bit 6 = 32).
const HIDDEN_WIDGET_FLAGS: i32 = 1 | 2 | 32;

/// The signature fields of a document that have a signature in them, in the order of the form.
#[derive(Default)]
pub struct SignatureFields {
    pub fields: Vec<SignatureField>,
    /// There are more than `MAX_SIGNATURES`, or the form has more fields, or deeper ones, than are
    /// looked at: some may have a signature that is not here.
    pub truncated: bool,
    /// The document's Catalog already has `/Perms /DocMDP` (even if no form field points to it).
    pub has_doc_mdp: bool,
}

/// A signature field with a signature in it, as the file has it. Every part is optional: a
/// signature that cannot be read is still one.
pub struct SignatureField {
    /// The signature dictionary (`/V`).
    value: PdfObject,
    /// The field's own name (`/T`).
    pub name: Option<String>,
    /// How the signature is made (`/SubFilter`), a name.
    pub sub_filter: Option<Vec<u8>>,
    /// The four numbers of `/ByteRange`, as the file says.
    pub byte_range: Option<[i32; 4]>,
    /// When the signer says they signed (`/M`), a date as PDF writes it.
    pub claimed_time: Option<String>,
    /// DocMDP's `/P`, if this is the signature that certifies the document (2 if it says none).
    pub certification: Option<i32>,
}

impl SignatureField {
    /// The signature's own bytes (`/Contents`), copied. Read last, once the range has shown that
    /// the file has room for them: a signature dictionary can point at a string as large as the
    /// file.
    pub fn contents(&self) -> Option<Vec<u8>> {
        let contents = self.value.get_dict("Contents").ok()??;
        if !contents.is_string().ok()? {
            return None;
        }
        contents.as_bytes().ok()
    }
}

impl PdfDocument {
    /// The signature fields that have a signature, at most `MAX_SIGNATURES`. A field that cannot
    /// be read is skipped.
    pub fn signature_fields(&self) -> Result<SignatureFields, EngineError> {
        let mut found = SignatureFields {
            has_doc_mdp: self.has_doc_mdp()?,
            ..SignatureFields::default()
        };
        let Some(form) = self.doc.catalog()?.get_dict("AcroForm")? else {
            return Ok(found);
        };
        let Some(top) = form.get_dict("Fields")? else {
            return Ok(found);
        };
        let certifying = self.certifying_signature();
        let mut fields_seen = HashSet::new();
        let mut values_seen = HashSet::new();
        let mut visited = 0;
        // Depth first, in the order of the form: kids go on the stack last to first.
        let mut stack = Vec::new();
        found.truncated |= !push_kids(&mut stack, &top, false, 0, visited);
        while let Some((field, inherited, depth)) = stack.pop() {
            visited += 1;
            if visited > MAX_FORM_FIELDS {
                found.truncated = true;
                break;
            }
            if let Ok(true) = field.is_indirect()
                && !field
                    .as_indirect()
                    .is_ok_and(|number| fields_seen.insert(number))
            {
                continue;
            }
            if !field.is_dict().unwrap_or(false) {
                continue;
            }
            // The type of a field is its own, or the one of the fields above it.
            let is_signature = match field.get_dict("FT").ok().flatten() {
                Some(kind) => kind.as_name().is_ok_and(|name| name == b"Sig"),
                None => inherited,
            };
            if is_signature
                && let Ok(Some(value)) = field.get_dict("V")
                && value.is_dict().unwrap_or(false)
            {
                // One signature that several fields point at is one.
                let new = match value.is_indirect() {
                    Ok(true) => value
                        .as_indirect()
                        .is_ok_and(|number| values_seen.insert(number)),
                    _ => true,
                };
                if new {
                    if found.fields.len() == MAX_SIGNATURES as usize {
                        found.truncated = true;
                        break;
                    }
                    found.fields.push(read_field(&field, value, certifying));
                }
            }
            if let Ok(Some(kids)) = field.get_dict("Kids") {
                found.truncated |= if depth < MAX_FIELD_DEPTH {
                    !push_kids(&mut stack, &kids, is_signature, depth + 1, visited)
                } else {
                    kids.is_array().unwrap_or(false) && kids.len().unwrap_or(0) > 0
                };
            }
        }
        Ok(found)
    }

    /// Whether the document's Catalog already has `/Perms /DocMDP` (direct or indirect). A
    /// reference to an object that is missing or null is no entry (ISO 32000-1, 7.3.10).
    pub fn has_doc_mdp(&self) -> Result<bool, EngineError> {
        let Some(perms) = self.doc.catalog()?.get_dict("Perms")? else {
            return Ok(false);
        };
        if !perms.is_dict()? {
            return Ok(false);
        }
        Ok(match perms.get_dict("DocMDP")? {
            Some(value) => value.is_dict()?,
            None => false,
        })
    }

    /// The object number of the signature that certifies the document, if the form names one
    /// (`/Perms` has a `/DocMDP`): no other signature does, whatever it says.
    fn certifying_signature(&self) -> Option<i32> {
        let perms = self.doc.catalog().ok()?.get_dict("Perms").ok()??;
        let value = perms.get_dict("DocMDP").ok()??;
        if !value.is_indirect().ok()? {
            return None;
        }
        value.as_indirect().ok()
    }

    /// Empty signature fields (`/FT /Sig`, no `/V`, with at least one widget on a page) already in
    /// the document (B9-02, #902), ordered by page index then top-to-bottom on the page, at most
    /// `MAX_EMPTY_SIGNATURE_FIELDS`.
    pub fn empty_signature_fields(&self) -> Result<Vec<EmptySignatureField>, EngineError> {
        Ok(self
            .collect_empty_signature_fields()?
            .into_iter()
            .map(|entry| entry.info)
            .collect())
    }

    /// Finds an empty signature field by its indirect object number `field_number`, returning it
    /// only if it is listed and has no problem (`problem.is_none()`), for signing (B9-02, #902).
    pub(super) fn find_usable_empty_signature_field(
        &self,
        field_number: u32,
    ) -> Result<Option<UsableEmptySignatureField>, EngineError> {
        for entry in self.collect_empty_signature_fields()? {
            if entry.info.field == field_number {
                if entry.info.problem.is_some() {
                    return Ok(None);
                }
                return Ok(Some(UsableEmptySignatureField {
                    field_obj: entry.field_obj,
                    widget_obj: entry.widget_obj,
                    page_index: entry.info.page_index,
                    visible: entry.info.visible,
                    pdf_rect: entry.pdf_rect,
                }));
            }
        }
        Ok(None)
    }

    /// Walks `/AcroForm /Fields` to gather unsigned `/FT /Sig` fields whose widget(s) appear on a
    /// page, sorted by `(page_index, top_y, left_x, field)` and capped at
    /// `MAX_EMPTY_SIGNATURE_FIELDS`.
    fn collect_empty_signature_fields(
        &self,
    ) -> Result<Vec<ListedEmptySignatureField>, EngineError> {
        let Some(form) = self.doc.catalog()?.get_dict("AcroForm")? else {
            return Ok(Vec::new());
        };
        let Some(top) = form.get_dict("Fields")? else {
            return Ok(Vec::new());
        };

        let mut raw_candidates = Vec::new();
        let mut fields_seen = HashSet::new();
        let mut visited = 0usize;
        let mut stack: Vec<EmptyFieldWalk> = Vec::new();
        push_empty_kids(&mut stack, &top, InheritedFieldState::default(), 0, visited);

        while let Some(item) = stack.pop() {
            visited += 1;
            if visited > MAX_FORM_FIELDS {
                break;
            }
            let field = item.object;
            let field_xref = match field.is_indirect() {
                Ok(true) => match field.as_indirect() {
                    Ok(number) if number > 0 => {
                        if !fields_seen.insert(number) {
                            continue;
                        }
                        Some(number)
                    }
                    _ => continue,
                },
                _ => None,
            };
            if !field.is_dict().unwrap_or(false) {
                continue;
            }

            let is_signature = match field.get_dict("FT").ok().flatten() {
                Some(kind) => kind.as_name().is_ok_and(|name| name == b"Sig"),
                None => item.state.is_signature,
            };
            let has_v = item.state.has_v || has_non_null(&field, "V");
            let has_lock = item.state.has_lock || has_non_null(&field, "Lock");
            let has_sv = item.state.has_sv || has_non_null(&field, "SV");
            let full_name = match text_of(&field, "T") {
                Some(part) if !part.is_empty() => {
                    if item.state.prefix.is_empty() {
                        part
                    } else {
                        format!("{}.{part}", item.state.prefix)
                    }
                }
                _ => item.state.prefix.clone(),
            };

            let mut sub_fields = Vec::new();
            let mut widget_kids = Vec::new();
            let mut extra_widget_count = 0usize;
            if let Ok(Some(kids)) = field.get_dict("Kids")
                && kids.is_array().unwrap_or(false)
            {
                let room = MAX_FORM_FIELDS.saturating_sub(visited);
                let count = kids.len().unwrap_or(0).min(room);
                for index in 0..count {
                    let Ok(Some(kid)) = kids.get_array(index as i32) else {
                        continue;
                    };
                    if !kid.is_dict().unwrap_or(false) {
                        continue;
                    }
                    if is_child_field(&kid) {
                        sub_fields.push(kid);
                    } else if is_widget_dict(&kid) {
                        if kid.is_indirect().unwrap_or(false)
                            && kid.as_indirect().is_ok_and(|n| n > 0)
                        {
                            widget_kids.push(kid);
                        } else {
                            // A direct widget still counts towards multiple widgets.
                            extra_widget_count += 1;
                        }
                    }
                }
            }

            if !sub_fields.is_empty() {
                if item.depth < MAX_FIELD_DEPTH {
                    let next_state = InheritedFieldState {
                        is_signature,
                        has_v,
                        has_lock,
                        has_sv,
                        prefix: full_name,
                    };
                    for kid in sub_fields.into_iter().rev() {
                        stack.push(EmptyFieldWalk {
                            object: kid,
                            state: next_state.clone(),
                            depth: item.depth + 1,
                        });
                    }
                }
                continue;
            }

            // Terminal field: only unsigned `/FT /Sig` indirect dictionaries are candidates.
            if !is_signature || has_v {
                continue;
            }
            let Some(xref) = field_xref else {
                continue;
            };
            let Some(field_number) = u32::try_from(xref).ok().filter(|&n| n > 0) else {
                continue;
            };

            let mut widgets = Vec::new();
            if is_widget_dict(&field) {
                widgets.push(field.try_clone()?);
            }
            widgets.extend(widget_kids);
            if widgets.is_empty() {
                continue;
            }
            raw_candidates.push(RawEmptyFieldCandidate {
                field_number,
                field_obj: field,
                full_name,
                has_lock,
                has_sv,
                widgets,
                extra_widget_count,
            });
        }

        if raw_candidates.is_empty() {
            return Ok(Vec::new());
        }

        // Map indirect annotation object numbers -> (first page index, total occurrences across pages).
        let widget_pages = self.widget_page_map()?;
        let mut page_ctms: HashMap<u32, mupdf::Matrix> = HashMap::new();
        let mut listed = Vec::new();

        for candidate in raw_candidates {
            let mut on_page: Vec<(u32, PdfObject)> = Vec::new();
            let mut total_occurrences = 0usize;
            for widget in &candidate.widgets {
                let Ok(xref) = widget.as_indirect() else {
                    continue;
                };
                if let Some(&(page_index, occurrences)) = widget_pages.get(&xref) {
                    total_occurrences += occurrences;
                    on_page.push((page_index, widget.try_clone()?));
                }
            }
            if on_page.is_empty() {
                continue;
            }

            on_page.sort_by_key(|(page_index, _)| *page_index);
            let total_declared = candidate.widgets.len() + candidate.extra_widget_count;
            let multiple_widgets = total_declared > 1 || total_occurrences > 1;
            let problem = if candidate.has_lock {
                Some(SignatureFieldProblem::FieldLock)
            } else if candidate.has_sv {
                Some(SignatureFieldProblem::SeedValue)
            } else if multiple_widgets {
                Some(SignatureFieldProblem::MultipleWidgets)
            } else {
                None
            };

            let (page_index, primary_widget) = on_page.remove(0);
            let flags = primary_widget
                .get_dict("F")
                .ok()
                .flatten()
                .and_then(|f| f.as_int().ok())
                .unwrap_or(0);
            let is_hidden_flag = (flags & HIDDEN_WIDGET_FLAGS) != 0;
            let pdf_rect = normalized_rect_of(&primary_widget);
            let has_room = pdf_rect.is_some_and(|r| {
                (r.x1 - r.x0).min(r.y1 - r.y0) >= super::signing::LEAST_FIELD_SIDE_PT
            });
            let visible = !is_hidden_flag && has_room;

            let (sort_y, sort_x) = match pdf_rect {
                Some(rect) => {
                    let ctm = match page_ctms.get(&page_index) {
                        Some(ctm) => Some(ctm.clone()),
                        None => self
                            .pdf_page(page_index)
                            .ok()
                            .and_then(|page| page.object().page_ctm().ok())
                            .inspect(|ctm| {
                                page_ctms.insert(page_index, ctm.clone());
                            }),
                    };
                    match ctm {
                        Some(ctm) => {
                            let display = rect.transform(&ctm);
                            let y = display.y0.min(display.y1);
                            let x = display.x0.min(display.x1);
                            if y.is_finite() && x.is_finite() {
                                (y, x)
                            } else {
                                (f32::INFINITY, f32::INFINITY)
                            }
                        }
                        None => (f32::INFINITY, f32::INFINITY),
                    }
                }
                None => (f32::INFINITY, f32::INFINITY),
            };

            let name = clean_display_text(&candidate.full_name, MAX_SIGNATURE_TEXT_BYTES as usize);
            listed.push(ListedEmptySignatureField {
                info: EmptySignatureField {
                    field: candidate.field_number,
                    name,
                    page_index,
                    visible,
                    problem,
                },
                field_obj: candidate.field_obj,
                widget_obj: primary_widget,
                pdf_rect,
                sort_y,
                sort_x,
            });
        }

        listed.sort_by(|a, b| {
            a.info
                .page_index
                .cmp(&b.info.page_index)
                .then_with(|| a.sort_y.total_cmp(&b.sort_y))
                .then_with(|| a.sort_x.total_cmp(&b.sort_x))
                .then_with(|| a.info.field.cmp(&b.info.field))
        });
        listed.truncate(MAX_EMPTY_SIGNATURE_FIELDS as usize);
        Ok(listed)
    }

    /// Maps every indirect annotation object referenced in any page's `/Annots` array to its
    /// first 0-based page index and total number of occurrences across all pages.
    fn widget_page_map(&self) -> Result<HashMap<i32, (u32, usize)>, EngineError> {
        let mut map: HashMap<i32, (u32, usize)> = HashMap::new();
        let mut inspected = 0usize;
        for page_index in 0..self.page_count()? {
            if inspected >= MAX_WIDGET_PAGE_ANNOTS {
                break;
            }
            let page = self.pdf_page(page_index)?;
            let Ok(Some(annots)) = page.object().get_dict("Annots") else {
                continue;
            };
            if !annots.is_array().unwrap_or(false) {
                continue;
            }
            let room = MAX_WIDGET_PAGE_ANNOTS.saturating_sub(inspected);
            let count = annots
                .len()
                .unwrap_or(0)
                .min(MAX_FIELDS_PER_PAGE as usize)
                .min(room);
            for index in 0..count {
                inspected += 1;
                let Ok(Some(annot)) = annots.get_array(index as i32) else {
                    continue;
                };
                if annot.is_indirect().unwrap_or(false)
                    && let Ok(xref) = annot.as_indirect()
                    && xref > 0
                {
                    map.entry(xref)
                        .and_modify(|(_, occurrences)| *occurrences += 1)
                        .or_insert((page_index, 1));
                }
            }
        }
        Ok(map)
    }
}

/// An empty signature field that passed every check and is ready to be signed (B9-02, #902).
pub(super) struct UsableEmptySignatureField {
    pub field_obj: PdfObject,
    pub widget_obj: PdfObject,
    pub page_index: u32,
    pub visible: bool,
    pub pdf_rect: Option<mupdf::Rect>,
}

struct ListedEmptySignatureField {
    info: EmptySignatureField,
    field_obj: PdfObject,
    widget_obj: PdfObject,
    pdf_rect: Option<mupdf::Rect>,
    sort_y: f32,
    sort_x: f32,
}

#[derive(Default, Clone)]
struct InheritedFieldState {
    is_signature: bool,
    has_v: bool,
    has_lock: bool,
    has_sv: bool,
    prefix: String,
}

struct EmptyFieldWalk {
    object: PdfObject,
    state: InheritedFieldState,
    depth: usize,
}

struct RawEmptyFieldCandidate {
    field_number: u32,
    field_obj: PdfObject,
    full_name: String,
    has_lock: bool,
    has_sv: bool,
    widgets: Vec<PdfObject>,
    extra_widget_count: usize,
}

fn push_empty_kids(
    stack: &mut Vec<EmptyFieldWalk>,
    list: &PdfObject,
    state: InheritedFieldState,
    depth: usize,
    visited: usize,
) {
    if !list.is_array().unwrap_or(false) {
        return;
    }
    let room = MAX_FORM_FIELDS.saturating_sub(visited);
    let count = list.len().unwrap_or(0).min(room);
    for index in (0..count).rev() {
        if let Ok(Some(kid)) = list.get_array(index as i32) {
            stack.push(EmptyFieldWalk {
                object: kid,
                state: state.clone(),
                depth,
            });
        }
    }
}

fn has_non_null(object: &PdfObject, key: &str) -> bool {
    object
        .get_dict(key)
        .ok()
        .flatten()
        .is_some_and(|val| !val.is_null().unwrap_or(false))
}

fn is_widget_dict(object: &PdfObject) -> bool {
    name_of(object, "Subtype").as_deref() == Some(b"Widget")
}

/// Whether a `/Kids` entry is a child field rather than a widget of the parent field
/// (ISO 32000-1, 12.7.3.1): it has its own partial name `/T` or non-empty `/Kids`.
fn is_child_field(object: &PdfObject) -> bool {
    if has_non_null(object, "T") {
        return true;
    }
    if let Ok(Some(kids)) = object.get_dict("Kids")
        && kids.is_array().unwrap_or(false)
        && kids.len().unwrap_or(0) > 0
    {
        return true;
    }
    false
}

/// Reads and normalizes `/Rect` of a widget dictionary in PDF space, if all 4 numbers are finite.
fn normalized_rect_of(object: &PdfObject) -> Option<mupdf::Rect> {
    let array = object.get_dict("Rect").ok()??;
    if !array.is_array().ok()? || array.len().ok()? != 4 {
        return None;
    }
    let mut coords = [0.0f32; 4];
    for (index, slot) in coords.iter_mut().enumerate() {
        let number = array.get_array(index as i32).ok()??;
        if !number.is_number().ok()? {
            return None;
        }
        let value = number.as_float().ok()?;
        if !value.is_finite() {
            return None;
        }
        *slot = value;
    }
    Some(mupdf::Rect {
        x0: coords[0].min(coords[2]),
        y0: coords[1].min(coords[3]),
        x1: coords[0].max(coords[2]),
        y1: coords[1].max(coords[3]),
    })
}

/// Puts the entries of `list` on the stack, last first, as many as there is room for. Whether
/// there was room for all of them.
fn push_kids(
    stack: &mut Vec<(PdfObject, bool, usize)>,
    list: &PdfObject,
    inherited: bool,
    depth: usize,
    visited: usize,
) -> bool {
    if !list.is_array().unwrap_or(false) {
        return true;
    }
    let room = MAX_FORM_FIELDS.saturating_sub(visited);
    let all = list.len().unwrap_or(0);
    for index in (0..all.min(room)).rev() {
        if let Ok(Some(kid)) = list.get_array(index as i32) {
            stack.push((kid, inherited, depth));
        }
    }
    all <= room
}

fn read_field(field: &PdfObject, value: PdfObject, certifying: Option<i32>) -> SignatureField {
    SignatureField {
        name: text_of(field, "T"),
        sub_filter: name_of(&value, "SubFilter"),
        byte_range: byte_range_of(&value),
        claimed_time: text_of(&value, "M"),
        certification: certification_of(&value, certifying),
        value,
    }
}

fn text_of(object: &PdfObject, key: &str) -> Option<String> {
    let text = object.get_dict(key).ok()??;
    if !text.is_string().ok()? {
        return None;
    }
    text.as_string().ok()
}

fn name_of(object: &PdfObject, key: &str) -> Option<Vec<u8>> {
    let name = object.get_dict(key).ok()??;
    if !name.is_name().ok()? {
        return None;
    }
    name.as_name().ok()
}

fn byte_range_of(value: &PdfObject) -> Option<[i32; 4]> {
    let array = value.get_dict("ByteRange").ok()??;
    if !array.is_array().ok()? || array.len().ok()? != 4 {
        return None;
    }
    let mut range = [0; 4];
    for (index, slot) in range.iter_mut().enumerate() {
        let number = array.get_array(index as i32).ok()??;
        if !number.is_number().ok()? {
            return None;
        }
        *slot = number.as_int().ok()?;
    }
    Some(range)
}

/// DocMDP's `/P` of the signature `value`, if it is the one that certifies the document.
fn certification_of(value: &PdfObject, certifying: Option<i32>) -> Option<i32> {
    if !value.is_indirect().ok()? || value.as_indirect().ok()? != certifying? {
        return None;
    }
    let references = value.get_dict("Reference").ok()??;
    if !references.is_array().ok()? {
        return None;
    }
    // A few entries are plenty: one says DocMDP.
    for index in 0..references.len().ok()?.min(8) {
        let reference = references.get_array(index as i32).ok()??;
        if name_of(&reference, "TransformMethod").as_deref() != Some(b"DocMDP") {
            continue;
        }
        let permission = reference
            .get_dict("TransformParams")
            .ok()
            .flatten()
            .and_then(|params| params.get_dict("P").ok().flatten())
            .and_then(|number| number.as_int().ok());
        return Some(permission.unwrap_or(2));
    }
    None
}
