//! Read-only PDF accessibility check (B8-04, Issue #834, docs/architecture/accessibility-check.md).
//!
//! Runs ten automated, read-only checks on the document currently held in memory (including unsaved
//! edits) without modifying any PDF object or cached state:
//! 1. Tagged PDF (`/StructTreeRoot` and `/MarkInfo /Marked == true`).
//! 2. Document title (Info `/Title` or XMP `dc:title`, plus `/ViewerPreferences /DisplayDocTitle == true`).
//! 3. Document language (catalog `/Lang` is a non-empty string).
//! 4. Extractable text (pages that are scans, using [`PdfDocument::is_scan_page`]).
//! 5. Figure alt text (`/Figure` structure elements lacking both `/Alt` and `/ActualText`).
//! 6. Bookmarks (documents with more than 20 pages lacking an outline).
//! 7. Accessibility permissions (encrypted documents forbidding `/P` bit 10 content extraction).
//! 8. Form field descriptions (visible form fields lacking `/TU` tooltip).
//! 9. Tab order (pages with annotations or form fields whose `/Tabs` is not `/S`).
//! 10. Table headers (`/Table` structure elements containing no `/TH` descendant).
//!
//! Every report carries only statuses, counts, and bounded 0-based page numbers — never any title,
//! alt text, language code, field name, or page text from the document.
//!
//! Structure-tree traversal follows the bounds and cycle-protection design of
//! `redaction_alt_text.rs` (`MAX_STRUCT_TREE_DEPTH`, `MAX_STRUCT_TREE_NODES`,
//! `MAX_STRUCT_TREE_ITEMS`, and indirect-object `visited` sets), plus a per-check time budget.
//! Exceeding a limit marks only the affected check(s) [`AccessibilityStatus::Unchecked`] while the
//! remaining checks still run to completion.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use ipc_contract::limits::MAX_ACCESSIBILITY_PAGES;
use ipc_contract::types::{
    AccessibilityCheckId, AccessibilityCheckItem, AccessibilityReport, AccessibilityStatus,
};
use mupdf::pdf::PdfObject;

use super::redaction_alt_text::{
    MAX_STRUCT_TREE_DEPTH, MAX_STRUCT_TREE_ITEMS, MAX_STRUCT_TREE_NODES,
};
use super::{EngineError, PdfDocument};

/// Documents with more than this many pages require bookmarks (Check 6).
const BOOKMARK_PAGE_THRESHOLD: u32 = 20;

/// Maximum hops when resolving custom structure types through `/StructTreeRoot /RoleMap`.
const MAX_ROLE_MAP_DEPTH: usize = 16;

/// Maximum `/Parent` hops when looking up inherited `/TU` on a form field.
const MAX_FIELD_PARENT_DEPTH: usize = 64;

/// Maximum entries inspected in a single page's `/Annots` array.
const MAX_ANNOTS_PER_PAGE: usize = 10_000;

/// Maximum annotation entries inspected across the whole document for form field checks.
const MAX_TOTAL_ANNOTS: usize = 200_000;

/// Maximum nesting depth when walking `/AcroForm /Fields`.
const MAX_ACROFORM_DEPTH: usize = 64;

/// Maximum nodes visited when walking `/AcroForm /Fields`.
const MAX_ACROFORM_NODES: usize = 100_000;

/// Maximum array items inspected when walking `/AcroForm /Fields`.
const MAX_ACROFORM_ITEMS: usize = 500_000;

/// Maximum decoded bytes read from `/Catalog /Metadata` XMP stream when checking for `dc:title`.
const MAX_XMP_BYTES: usize = 2 * 1024 * 1024;

/// Per-check time budget in milliseconds so a huge document cannot exceed the worker timeout.
const MAX_CHECK_TIME_MILLIS: u64 = 4_000;

/// PDF annotation flags (ISO 32000-1 Table 165): Invisible (bit 1), Hidden (bit 2), NoView (bit 6).
const HIDDEN_ANNOT_FLAGS: i32 = 1 | 2 | 32;

/// Traversal and resource limits for [`PdfDocument::accessibility_check`].
#[derive(Clone, Copy, Debug)]
struct AccessibilityLimits {
    max_struct_tree_depth: usize,
    max_struct_tree_nodes: usize,
    max_struct_tree_items: usize,
    max_role_map_depth: usize,
    max_field_parent_depth: usize,
    max_annots_per_page: usize,
    max_total_annots: usize,
    max_acroform_depth: usize,
    max_acroform_nodes: usize,
    max_acroform_items: usize,
    max_xmp_bytes: usize,
    max_check_time: Duration,
    max_listed_pages: usize,
}

const DEFAULT_LIMITS: AccessibilityLimits = AccessibilityLimits {
    max_struct_tree_depth: MAX_STRUCT_TREE_DEPTH,
    max_struct_tree_nodes: MAX_STRUCT_TREE_NODES,
    max_struct_tree_items: MAX_STRUCT_TREE_ITEMS,
    max_role_map_depth: MAX_ROLE_MAP_DEPTH,
    max_field_parent_depth: MAX_FIELD_PARENT_DEPTH,
    max_annots_per_page: MAX_ANNOTS_PER_PAGE,
    max_total_annots: MAX_TOTAL_ANNOTS,
    max_acroform_depth: MAX_ACROFORM_DEPTH,
    max_acroform_nodes: MAX_ACROFORM_NODES,
    max_acroform_items: MAX_ACROFORM_ITEMS,
    max_xmp_bytes: MAX_XMP_BYTES,
    max_check_time: Duration::from_millis(MAX_CHECK_TIME_MILLIS),
    max_listed_pages: MAX_ACCESSIBILITY_PAGES as usize,
};

/// Keeps the lowest `max_pages` distinct ascending 0-based page numbers and notes truncation.
struct PageSet {
    pages: BTreeSet<u32>,
    max_pages: usize,
    truncated: bool,
}

impl PageSet {
    fn new(max_pages: usize) -> Self {
        Self {
            pages: BTreeSet::new(),
            max_pages,
            truncated: false,
        }
    }

    fn record(&mut self, page: u32) {
        if self.pages.contains(&page) {
            return;
        }
        if self.max_pages == 0 {
            self.truncated = true;
            return;
        }
        if self.pages.len() < self.max_pages {
            self.pages.insert(page);
        } else {
            self.truncated = true;
            if let Some(&last) = self.pages.last()
                && page < last
            {
                self.pages.pop_last();
                self.pages.insert(page);
            }
        }
    }

    fn into_parts(self) -> (Vec<u32>, bool) {
        (self.pages.into_iter().collect(), self.truncated)
    }
}

fn pass(id: AccessibilityCheckId) -> AccessibilityCheckItem {
    AccessibilityCheckItem {
        id,
        status: AccessibilityStatus::Pass,
        count: 0,
        pages: Vec::new(),
        pages_truncated: false,
    }
}

fn not_applicable(id: AccessibilityCheckId) -> AccessibilityCheckItem {
    AccessibilityCheckItem {
        id,
        status: AccessibilityStatus::NotApplicable,
        count: 0,
        pages: Vec::new(),
        pages_truncated: false,
    }
}

fn unchecked(id: AccessibilityCheckId) -> AccessibilityCheckItem {
    AccessibilityCheckItem {
        id,
        status: AccessibilityStatus::Unchecked,
        count: 0,
        pages: Vec::new(),
        pages_truncated: false,
    }
}

fn fail_doc(id: AccessibilityCheckId) -> AccessibilityCheckItem {
    AccessibilityCheckItem {
        id,
        status: AccessibilityStatus::Fail,
        count: 1,
        pages: Vec::new(),
        pages_truncated: false,
    }
}

fn fail_with_pages(id: AccessibilityCheckId, count: u32, pages: PageSet) -> AccessibilityCheckItem {
    let (pages, pages_truncated) = pages.into_parts();
    AccessibilityCheckItem {
        id,
        status: AccessibilityStatus::Fail,
        count,
        pages,
        pages_truncated,
    }
}

fn indirect_num(obj: &PdfObject) -> Result<Option<i32>, mupdf::Error> {
    if obj.is_indirect()? {
        let num = obj.as_indirect()?;
        Ok((num > 0).then_some(num))
    } else {
        Ok(None)
    }
}

fn is_mcr_or_objr(obj: &PdfObject) -> Result<bool, mupdf::Error> {
    Ok(match obj.get_dict("Type")? {
        Some(ty) if ty.is_name()? => matches!(ty.as_name()?.as_slice(), b"MCR" | b"OBJR"),
        _ => false,
    })
}

fn has_non_empty_string(dict: &PdfObject, key: &str) -> Result<bool, mupdf::Error> {
    let Some(val) = dict.get_dict(key)? else {
        return Ok(false);
    };
    if !val.is_string()? {
        return Ok(false);
    }
    Ok(!val.as_string()?.trim().is_empty())
}

/// Checks whether raw XMP XML bytes contain a non-empty `dc:title` element or attribute.
/// Returns only a boolean; title text is never kept or returned.
fn xmp_has_title(bytes: &[u8]) -> bool {
    let xml = String::from_utf8_lossy(bytes);

    // 1. Element form: <dc:title ...> ... </dc:title>
    let mut search = xml.as_ref();
    while let Some(start) = search.find("<dc:title") {
        let after_tag = &search[start + "<dc:title".len()..];
        let next_char = after_tag.as_bytes().first().copied();
        let valid_boundary = matches!(next_char, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n'));
        if !valid_boundary {
            search = after_tag;
            continue;
        }
        let Some(open_end) = after_tag.find('>') else {
            break;
        };
        if open_end > 0 && after_tag.as_bytes()[open_end - 1] == b'/' {
            // Self-closing <dc:title/>
            search = &after_tag[open_end + 1..];
            continue;
        }
        let body = &after_tag[open_end + 1..];
        let Some(close_idx) = body.find("</dc:title>") else {
            break;
        };
        let inner = &body[..close_idx];
        if xml_inner_has_non_whitespace_text(inner) {
            return true;
        }
        search = &body[close_idx + "</dc:title>".len()..];
    }

    // 2. Attribute form: dc:title="..." or dc:title='...'
    let mut attr_search = xml.as_ref();
    while let Some(idx) = attr_search.find("dc:title=") {
        let after = &attr_search[idx + "dc:title=".len()..];
        if let Some(quote) = after.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
            let rest = &after[1..];
            if let Some(end) = rest.find(quote as char) {
                if !rest[..end].trim().is_empty() {
                    return true;
                }
                attr_search = &rest[end + 1..];
                continue;
            }
        }
        attr_search = after;
    }

    false
}

/// Strips XML tags (`<...>`) and comments (`<!--...-->`) from `inner` and reports whether any
/// non-whitespace character remains.
fn xml_inner_has_non_whitespace_text(inner: &str) -> bool {
    let mut in_tag = false;
    for c in inner.chars() {
        if in_tag {
            if c == '>' {
                in_tag = false;
            }
        } else if c == '<' {
            in_tag = true;
        } else if !c.is_whitespace() {
            return true;
        }
    }
    false
}

/// Resolves a PDF structure element's `/S` name through `/StructTreeRoot /RoleMap` with bounded
/// hops and cycle detection.
fn resolve_role(
    name: &[u8],
    role_map: Option<&PdfObject>,
    max_depth: usize,
) -> Result<Vec<u8>, mupdf::Error> {
    if matches!(name, b"Figure" | b"Table" | b"TH") {
        return Ok(name.to_vec());
    }
    let Some(map) = role_map else {
        return Ok(name.to_vec());
    };
    let mut current = name.to_vec();
    let mut seen: Vec<Vec<u8>> = Vec::with_capacity(4);
    seen.push(current.clone());
    for _ in 0..max_depth {
        let Ok(key) = std::str::from_utf8(&current) else {
            break;
        };
        let Some(mapped) = map.get_dict(key)? else {
            break;
        };
        if !mapped.is_name()? {
            break;
        }
        let next = mapped.as_name()?;
        if matches!(next.as_slice(), b"Figure" | b"Table" | b"TH") {
            return Ok(next);
        }
        if seen.iter().any(|s| s == &next) {
            break;
        }
        seen.push(next.clone());
        current = next;
    }
    Ok(current)
}

fn page_index_of(obj: &PdfObject, page_map: &HashMap<i32, u32>) -> Option<u32> {
    indirect_num(obj)
        .ok()?
        .and_then(|n| page_map.get(&n).copied())
}

/// Inspects direct `/K` children (such as `/MCR` or `/OBJR` dicts) to find a `/Pg` page index when
/// the structure element itself has none.
fn first_k_page(elem: &PdfObject, page_map: &HashMap<i32, u32>, max_scan: usize) -> Option<u32> {
    let k = elem.get_dict("K").ok()??;
    if k.is_dict().ok()? {
        return k
            .get_dict("Pg")
            .ok()?
            .and_then(|pg| page_index_of(&pg, page_map));
    }
    if k.is_array().ok()? {
        for item in k.array_iter().ok()?.take(max_scan) {
            let Ok(child) = item else { continue };
            if child.is_dict().unwrap_or(false)
                && let Ok(Some(pg)) = child.get_dict("Pg")
                && let Some(p) = page_index_of(&pg, page_map)
            {
                return Some(p);
            }
        }
    }
    None
}

enum LimitOrErr {
    Exceeded,
    MuPdf,
}

impl From<mupdf::Error> for LimitOrErr {
    fn from(_value: mupdf::Error) -> Self {
        Self::MuPdf
    }
}

struct TableState {
    has_th: bool,
    page: Option<u32>,
}

impl PdfDocument {
    /// Runs the ten read-only accessibility checks on this document as currently held in memory
    /// (B8-04, Issue #834).
    pub fn accessibility_check(&self) -> Result<AccessibilityReport, EngineError> {
        self.accessibility_check_with(DEFAULT_LIMITS)
    }

    fn accessibility_check_with(
        &self,
        limits: AccessibilityLimits,
    ) -> Result<AccessibilityReport, EngineError> {
        let page_count = self.page_count()?;
        let catalog = self.doc.catalog()?;

        let struct_root = match catalog.get_dict("StructTreeRoot") {
            Ok(Some(root)) if root.is_dict().unwrap_or(false) => Some(root),
            _ => None,
        };

        // 1. Tagged PDF
        let check_tagged = check_tagged(&catalog, struct_root.is_some());

        // 2. Document title
        let check_title = self.check_title(&catalog, limits);

        // 3. Document language
        let check_language = check_language(&catalog);

        // 4. Extractable text (scan pages)
        let check_extractable = self.check_extractable_text(page_count, limits);

        // Build indirect page object -> 0-based page index map once for checks 5, 8, 10.
        let page_map = self.build_page_map(page_count, limits);

        // 5. Figure alt text & 10. Table headers (single bounded walk of /StructTreeRoot)
        let (check_figures, check_tables) = match (&struct_root, &page_map) {
            (None, _) => (
                not_applicable(AccessibilityCheckId::FigureAltText),
                not_applicable(AccessibilityCheckId::TableHeaders),
            ),
            (Some(_), None) => (
                unchecked(AccessibilityCheckId::FigureAltText),
                unchecked(AccessibilityCheckId::TableHeaders),
            ),
            (Some(root), Some(map)) => check_structure_tree(root, map, limits),
        };

        // 6. Bookmarks
        let check_bookmarks = check_bookmarks(&catalog, page_count);

        // 7. Accessibility permissions (/P bit 10)
        let check_permissions = self.check_accessibility_permissions();

        // 8. Form field descriptions (/TU)
        let check_fields = match &page_map {
            Some(map) => self.check_form_field_descriptions(&catalog, page_count, map, limits),
            None => unchecked(AccessibilityCheckId::FormFieldDescriptions),
        };

        // 9. Tab order (/Tabs /S on pages with annotations or fields)
        let check_tab_order = self.check_tab_order(page_count, limits);

        Ok(AccessibilityReport {
            items: vec![
                check_tagged,
                check_title,
                check_language,
                check_extractable,
                check_figures,
                check_bookmarks,
                check_permissions,
                check_fields,
                check_tab_order,
                check_tables,
            ],
        })
    }

    fn build_page_map(
        &self,
        page_count: u32,
        limits: AccessibilityLimits,
    ) -> Option<HashMap<i32, u32>> {
        let start = Instant::now();
        let mut map = HashMap::with_capacity(page_count.min(4096) as usize);
        for index in 0..page_count {
            if index & 63 == 0 && start.elapsed() > limits.max_check_time {
                return None;
            }
            if let Ok(page_obj) = self.doc.find_page(index as i32)
                && let Ok(Some(num)) = indirect_num(&page_obj)
            {
                map.insert(num, index);
            }
        }
        Some(map)
    }

    fn check_title(
        &self,
        catalog: &PdfObject,
        limits: AccessibilityLimits,
    ) -> AccessibilityCheckItem {
        let display_doc_title = catalog
            .get_dict("ViewerPreferences")
            .ok()
            .flatten()
            .filter(|vp| vp.is_dict().unwrap_or(false))
            .and_then(|vp| vp.get_dict("DisplayDocTitle").ok().flatten())
            .and_then(|val| {
                if val.is_bool().unwrap_or(false) {
                    val.as_bool().ok()
                } else {
                    None
                }
            })
            .unwrap_or(false);

        if !display_doc_title {
            return fail_doc(AccessibilityCheckId::Title);
        }

        // Check Info dictionary /Title directly first.
        let info_has_title = self
            .doc
            .trailer()
            .ok()
            .and_then(|t| t.get_dict("Info").ok().flatten())
            .filter(|info| info.is_dict().unwrap_or(false))
            .is_some_and(|info| has_non_empty_string(&info, "Title").unwrap_or(false));

        if info_has_title {
            return pass(AccessibilityCheckId::Title);
        }

        // Fallback to MuPDF's metadata lookup (covers Info encodings).
        if self
            .doc
            .metadata(mupdf::MetadataName::Title)
            .ok()
            .is_some_and(|title| !title.trim().is_empty())
        {
            return pass(AccessibilityCheckId::Title);
        }

        // Check XMP metadata stream (/Catalog /Metadata) for dc:title with bounded read.
        match catalog.get_dict("Metadata") {
            Ok(Some(meta)) if meta.is_stream().unwrap_or(false) => {
                if let Ok(Some(length)) = meta.get_dict("Length")
                    && let Ok(length) = length.as_int()
                    && usize::try_from(length).is_ok_and(|n| n > limits.max_xmp_bytes)
                {
                    return unchecked(AccessibilityCheckId::Title);
                }
                match meta.read_stream() {
                    Ok(bytes) => {
                        if bytes.len() > limits.max_xmp_bytes {
                            unchecked(AccessibilityCheckId::Title)
                        } else if xmp_has_title(&bytes) {
                            pass(AccessibilityCheckId::Title)
                        } else {
                            fail_doc(AccessibilityCheckId::Title)
                        }
                    }
                    Err(_) => unchecked(AccessibilityCheckId::Title),
                }
            }
            Ok(_) => fail_doc(AccessibilityCheckId::Title),
            Err(_) => unchecked(AccessibilityCheckId::Title),
        }
    }

    fn check_extractable_text(
        &self,
        page_count: u32,
        limits: AccessibilityLimits,
    ) -> AccessibilityCheckItem {
        let start = Instant::now();
        let mut count = 0u32;
        let mut pages = PageSet::new(limits.max_listed_pages);

        for page_index in 0..page_count {
            if start.elapsed() > limits.max_check_time {
                return unchecked(AccessibilityCheckId::ExtractableText);
            }
            match self.is_scan_page(page_index) {
                Ok(true) => {
                    count = count.saturating_add(1);
                    pages.record(page_index);
                }
                Ok(false) => {}
                Err(_) => return unchecked(AccessibilityCheckId::ExtractableText),
            }
        }

        if count == 0 {
            pass(AccessibilityCheckId::ExtractableText)
        } else {
            fail_with_pages(AccessibilityCheckId::ExtractableText, count, pages)
        }
    }

    fn check_accessibility_permissions(&self) -> AccessibilityCheckItem {
        let trailer = match self.doc.trailer() {
            Ok(t) => t,
            Err(_) => return unchecked(AccessibilityCheckId::Permissions),
        };
        let encrypt = match trailer.get_dict("Encrypt") {
            Ok(Some(e)) if e.is_dict().unwrap_or(false) => e,
            Ok(_) => return pass(AccessibilityCheckId::Permissions),
            Err(_) => return unchecked(AccessibilityCheckId::Permissions),
        };
        let p = encrypt
            .get_dict("P")
            .ok()
            .flatten()
            .and_then(|v| v.as_int().ok());
        let r = encrypt
            .get_dict("R")
            .ok()
            .flatten()
            .and_then(|v| v.as_int().ok());

        let Some(p) = p else {
            return unchecked(AccessibilityCheckId::Permissions);
        };
        // ISO 32000-2 Table 22 (1-based bit numbering):
        // Bit 10 (1 << 9): extract text and graphics for accessibility (revision 3+).
        // Bit 5 (1 << 4): copy or otherwise extract text and graphics (governs revision 2).
        let bit10 = (p & (1 << 9)) != 0;
        let bit5 = (p & (1 << 4)) != 0;
        let allowed = if r.is_some_and(|rev| rev < 3) {
            bit5 && bit10
        } else {
            bit10
        };
        if allowed {
            pass(AccessibilityCheckId::Permissions)
        } else {
            fail_doc(AccessibilityCheckId::Permissions)
        }
    }

    fn check_form_field_descriptions(
        &self,
        catalog: &PdfObject,
        page_count: u32,
        page_map: &HashMap<i32, u32>,
        limits: AccessibilityLimits,
    ) -> AccessibilityCheckItem {
        match self.walk_form_fields(catalog, page_count, page_map, limits) {
            Ok((0, _, _)) => not_applicable(AccessibilityCheckId::FormFieldDescriptions),
            Ok((_, 0, _)) => pass(AccessibilityCheckId::FormFieldDescriptions),
            Ok((_, missing, pages)) => {
                fail_with_pages(AccessibilityCheckId::FormFieldDescriptions, missing, pages)
            }
            Err(_) => unchecked(AccessibilityCheckId::FormFieldDescriptions),
        }
    }

    fn walk_form_fields(
        &self,
        catalog: &PdfObject,
        page_count: u32,
        page_map: &HashMap<i32, u32>,
        limits: AccessibilityLimits,
    ) -> Result<(u32, u32, PageSet), LimitOrErr> {
        let start = Instant::now();
        let mut total_fields = 0u32;
        let mut missing_tu = 0u32;
        let mut pages = PageSet::new(limits.max_listed_pages);
        let mut seen_widgets = HashSet::new();
        let mut total_annots = 0usize;

        // Pass 1: page /Annots widgets (gives exact page numbers).
        for page_index in 0..page_count {
            if start.elapsed() > limits.max_check_time {
                return Err(LimitOrErr::Exceeded);
            }
            let page_obj = self.doc.find_page(page_index as i32)?;
            let Some(annots) = page_obj.get_dict("Annots")? else {
                continue;
            };
            if !annots.is_array()? {
                continue;
            }
            if annots.len()? > limits.max_annots_per_page {
                return Err(LimitOrErr::Exceeded);
            }
            for item in annots.array_iter()? {
                total_annots = total_annots.saturating_add(1);
                if total_annots > limits.max_total_annots {
                    return Err(LimitOrErr::Exceeded);
                }
                if total_annots & 255 == 0 && start.elapsed() > limits.max_check_time {
                    return Err(LimitOrErr::Exceeded);
                }
                let annot = item?;
                if !annot.is_dict()? {
                    continue;
                }
                let is_widget = matches!(
                    annot.get_dict("Subtype")?,
                    Some(sub) if sub.is_name()? && sub.as_name()?.as_slice() == b"Widget"
                );
                if !is_widget {
                    continue;
                }
                if is_hidden_annotation(&annot)? {
                    continue;
                }
                if let Some(num) = indirect_num(&annot)?
                    && !seen_widgets.insert(num)
                {
                    continue;
                }
                total_fields = total_fields.saturating_add(1);
                if !field_has_tooltip(&annot, limits.max_field_parent_depth)? {
                    missing_tu = missing_tu.saturating_add(1);
                    pages.record(page_index);
                }
            }
        }

        // Pass 2: /AcroForm /Fields for any leaf fields not already seen on pages.
        if let Some(acro) = catalog.get_dict("AcroForm")?
            && acro.is_dict()?
            && let Some(fields) = acro.get_dict("Fields")?
            && fields.is_array()?
        {
            let mut stack: Vec<(PdfObject, usize)> = Vec::new();
            let mut visited_nodes = HashSet::new();
            let mut nodes = 0usize;
            let mut items = 0usize;

            for item in fields.array_iter()? {
                items = items.saturating_add(1);
                if items > limits.max_acroform_items {
                    return Err(LimitOrErr::Exceeded);
                }
                let field = item?;
                if field.is_dict()? {
                    stack.push((field, 0));
                }
            }

            while let Some((node, depth)) = stack.pop() {
                if nodes & 255 == 0 && start.elapsed() > limits.max_check_time {
                    return Err(LimitOrErr::Exceeded);
                }
                nodes = nodes.saturating_add(1);
                if nodes > limits.max_acroform_nodes || depth > limits.max_acroform_depth {
                    return Err(LimitOrErr::Exceeded);
                }
                if let Some(num) = indirect_num(&node)?
                    && (seen_widgets.contains(&num) || !visited_nodes.insert(num))
                {
                    continue;
                }
                if !node.is_dict()? {
                    continue;
                }
                let mut has_kids = false;
                if let Some(kids) = node.get_dict("Kids")?
                    && kids.is_array()?
                    && kids.len()? > 0
                {
                    has_kids = true;
                    for kid in kids.array_iter()? {
                        items = items.saturating_add(1);
                        if items > limits.max_acroform_items {
                            return Err(LimitOrErr::Exceeded);
                        }
                        let kid = kid?;
                        if kid.is_dict()? {
                            stack.push((kid, depth + 1));
                        }
                    }
                }
                if has_kids {
                    continue;
                }
                if is_hidden_annotation(&node)? {
                    continue;
                }
                total_fields = total_fields.saturating_add(1);
                if !field_has_tooltip(&node, limits.max_field_parent_depth)? {
                    missing_tu = missing_tu.saturating_add(1);
                    if let Some(pg) = node.get_dict("P")?
                        && let Some(p) = page_index_of(&pg, page_map)
                    {
                        pages.record(p);
                    }
                }
            }
        }

        Ok((total_fields, missing_tu, pages))
    }

    fn check_tab_order(
        &self,
        page_count: u32,
        limits: AccessibilityLimits,
    ) -> AccessibilityCheckItem {
        let start = Instant::now();
        let mut pages_with_annots = 0u32;
        let mut bad_tabs = 0u32;
        let mut pages = PageSet::new(limits.max_listed_pages);

        for page_index in 0..page_count {
            if start.elapsed() > limits.max_check_time {
                return unchecked(AccessibilityCheckId::TabOrder);
            }
            let Ok(page_obj) = self.doc.find_page(page_index as i32) else {
                return unchecked(AccessibilityCheckId::TabOrder);
            };
            let has_annots = match page_has_annotations(&page_obj, limits.max_annots_per_page) {
                Ok(v) => v,
                Err(_) => return unchecked(AccessibilityCheckId::TabOrder),
            };
            if !has_annots {
                continue;
            }
            pages_with_annots = pages_with_annots.saturating_add(1);
            let tabs_is_structure = match page_obj.get_dict("Tabs") {
                Ok(Some(tabs)) => {
                    tabs.is_name().unwrap_or(false)
                        && tabs.as_name().is_ok_and(|n| n.as_slice() == b"S")
                }
                Ok(None) => false,
                Err(_) => return unchecked(AccessibilityCheckId::TabOrder),
            };
            if !tabs_is_structure {
                bad_tabs = bad_tabs.saturating_add(1);
                pages.record(page_index);
            }
        }

        if pages_with_annots == 0 {
            not_applicable(AccessibilityCheckId::TabOrder)
        } else if bad_tabs == 0 {
            pass(AccessibilityCheckId::TabOrder)
        } else {
            fail_with_pages(AccessibilityCheckId::TabOrder, bad_tabs, pages)
        }
    }
}

fn check_tagged(catalog: &PdfObject, has_struct_tree: bool) -> AccessibilityCheckItem {
    let marked = catalog
        .get_dict("MarkInfo")
        .ok()
        .flatten()
        .filter(|m| m.is_dict().unwrap_or(false))
        .and_then(|m| m.get_dict("Marked").ok().flatten())
        .and_then(|v| {
            if v.is_bool().unwrap_or(false) {
                v.as_bool().ok()
            } else {
                None
            }
        })
        .unwrap_or(false);

    if has_struct_tree && marked {
        pass(AccessibilityCheckId::Tagged)
    } else {
        fail_doc(AccessibilityCheckId::Tagged)
    }
}

fn check_language(catalog: &PdfObject) -> AccessibilityCheckItem {
    match has_non_empty_string(catalog, "Lang") {
        Ok(true) => pass(AccessibilityCheckId::Language),
        Ok(false) => fail_doc(AccessibilityCheckId::Language),
        Err(_) => unchecked(AccessibilityCheckId::Language),
    }
}

fn check_bookmarks(catalog: &PdfObject, page_count: u32) -> AccessibilityCheckItem {
    let has_outline = catalog
        .get_dict("Outlines")
        .ok()
        .flatten()
        .filter(|outlines| outlines.is_dict().unwrap_or(false))
        .and_then(|outlines| outlines.get_dict("First").ok().flatten())
        .is_some_and(|first| first.is_dict().unwrap_or(false));

    if has_outline {
        pass(AccessibilityCheckId::Bookmarks)
    } else if page_count > BOOKMARK_PAGE_THRESHOLD {
        fail_doc(AccessibilityCheckId::Bookmarks)
    } else {
        not_applicable(AccessibilityCheckId::Bookmarks)
    }
}

fn is_hidden_annotation(obj: &PdfObject) -> Result<bool, mupdf::Error> {
    let Some(flags) = obj.get_dict("F")? else {
        return Ok(false);
    };
    if !flags.is_int()? {
        return Ok(false);
    }
    Ok((flags.as_int()? & HIDDEN_ANNOT_FLAGS) != 0)
}

fn field_has_tooltip(widget: &PdfObject, max_depth: usize) -> Result<bool, LimitOrErr> {
    if has_non_empty_string(widget, "TU")? {
        return Ok(true);
    }
    let mut visited = HashSet::new();
    if let Some(num) = indirect_num(widget)? {
        visited.insert(num);
    }
    let mut current = widget.get_dict("Parent")?;
    let mut depth = 0usize;
    while let Some(parent) = current {
        depth = depth.saturating_add(1);
        if depth > max_depth {
            return Err(LimitOrErr::Exceeded);
        }
        if let Some(num) = indirect_num(&parent)?
            && !visited.insert(num)
        {
            break;
        }
        if !parent.is_dict()? {
            break;
        }
        if has_non_empty_string(&parent, "TU")? {
            return Ok(true);
        }
        current = parent.get_dict("Parent")?;
    }
    Ok(false)
}

fn page_has_annotations(page_obj: &PdfObject, max_scan: usize) -> Result<bool, LimitOrErr> {
    let Some(annots) = page_obj.get_dict("Annots")? else {
        return Ok(false);
    };
    if !annots.is_array()? {
        return Ok(false);
    }
    let mut scanned = 0usize;
    for item in annots.array_iter()? {
        scanned = scanned.saturating_add(1);
        if scanned > max_scan {
            return Err(LimitOrErr::Exceeded);
        }
        let annot = item?;
        if annot.is_dict()? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Walks `/StructTreeRoot /K` in a single bounded, cycle-safe iterative pass for Check 5
/// (`FigureAltText`) and Check 10 (`TableHeaders`).
fn check_structure_tree(
    struct_root: &PdfObject,
    page_map: &HashMap<i32, u32>,
    limits: AccessibilityLimits,
) -> (AccessibilityCheckItem, AccessibilityCheckItem) {
    match walk_structure_tree(struct_root, page_map, limits) {
        Ok(outcome) => outcome,
        Err(_) => (
            unchecked(AccessibilityCheckId::FigureAltText),
            unchecked(AccessibilityCheckId::TableHeaders),
        ),
    }
}

fn walk_structure_tree(
    struct_root: &PdfObject,
    page_map: &HashMap<i32, u32>,
    limits: AccessibilityLimits,
) -> Result<(AccessibilityCheckItem, AccessibilityCheckItem), LimitOrErr> {
    let start = Instant::now();
    let role_map = struct_root
        .get_dict("RoleMap")?
        .filter(|rm| rm.is_dict().unwrap_or(false));

    let mut visited = HashSet::new();
    let mut struct_nodes = 0usize;
    let mut struct_items = 0usize;

    let mut total_figures = 0u32;
    let mut missing_alt = 0u32;
    let mut figure_pages = PageSet::new(limits.max_listed_pages);
    let mut tables: Vec<TableState> = Vec::new();

    // Stack frame: (element, depth, inherited_page, enclosing_table_index)
    let mut stack: Vec<(PdfObject, usize, Option<u32>, Option<usize>)> = Vec::new();

    if let Some(k) = struct_root.get_dict("K")? {
        if k.is_array()? {
            let mut roots = Vec::new();
            for item in k.array_iter()? {
                struct_items = struct_items.saturating_add(1);
                if struct_items > limits.max_struct_tree_items {
                    return Err(LimitOrErr::Exceeded);
                }
                let child = item?;
                if child.is_dict()? && !is_mcr_or_objr(&child)? {
                    roots.push(child);
                }
            }
            for child in roots.into_iter().rev() {
                stack.push((child, 0, None, None));
            }
        } else if k.is_dict()? {
            struct_items = struct_items.saturating_add(1);
            if struct_items > limits.max_struct_tree_items {
                return Err(LimitOrErr::Exceeded);
            }
            if !is_mcr_or_objr(&k)? {
                stack.push((k, 0, None, None));
            }
        }
    }

    while let Some((elem, depth, inherited_page, current_table)) = stack.pop() {
        if struct_nodes & 255 == 0 && start.elapsed() > limits.max_check_time {
            return Err(LimitOrErr::Exceeded);
        }
        struct_nodes = struct_nodes.saturating_add(1);
        if struct_nodes > limits.max_struct_tree_nodes {
            return Err(LimitOrErr::Exceeded);
        }
        if let Some(num) = indirect_num(&elem)?
            && !visited.insert(num)
        {
            continue;
        }
        if depth > limits.max_struct_tree_depth {
            return Err(LimitOrErr::Exceeded);
        }
        if !elem.is_dict()? || is_mcr_or_objr(&elem)? {
            continue;
        }

        let elem_page = elem
            .get_dict("Pg")?
            .and_then(|pg| page_index_of(&pg, page_map))
            .or(inherited_page);

        let role = match elem.get_dict("S")? {
            Some(s) if s.is_name()? => {
                resolve_role(&s.as_name()?, role_map.as_ref(), limits.max_role_map_depth)?
            }
            _ => Vec::new(),
        };

        if role.as_slice() == b"Figure" {
            total_figures = total_figures.saturating_add(1);
            let has_alt = has_non_empty_string(&elem, "Alt")?;
            let has_actual_text = has_non_empty_string(&elem, "ActualText")?;
            if !has_alt && !has_actual_text {
                missing_alt = missing_alt.saturating_add(1);
                let fig_page = elem_page.or_else(|| first_k_page(&elem, page_map, 64));
                if let Some(p) = fig_page {
                    figure_pages.record(p);
                }
            }
        }

        let mut next_table = current_table;
        if role.as_slice() == b"Table" {
            let tid = tables.len();
            let table_page = elem_page.or_else(|| first_k_page(&elem, page_map, 64));
            tables.push(TableState {
                has_th: false,
                page: table_page,
            });
            next_table = Some(tid);
        } else if role.as_slice() == b"TH"
            && let Some(tid) = current_table
        {
            tables[tid].has_th = true;
        }

        if let Some(tid) = current_table
            && tables[tid].page.is_none()
            && let Some(p) = elem_page
        {
            tables[tid].page = Some(p);
        }

        if let Some(k) = elem.get_dict("K")? {
            if k.is_array()? {
                let mut children = Vec::new();
                for item in k.array_iter()? {
                    struct_items = struct_items.saturating_add(1);
                    if struct_items > limits.max_struct_tree_items {
                        return Err(LimitOrErr::Exceeded);
                    }
                    let child = item?;
                    if child.is_dict()? && !is_mcr_or_objr(&child)? {
                        children.push(child);
                    }
                }
                for child in children.into_iter().rev() {
                    stack.push((child, depth + 1, elem_page, next_table));
                }
            } else if k.is_dict()? {
                struct_items = struct_items.saturating_add(1);
                if struct_items > limits.max_struct_tree_items {
                    return Err(LimitOrErr::Exceeded);
                }
                if !is_mcr_or_objr(&k)? {
                    stack.push((k, depth + 1, elem_page, next_table));
                }
            }
        }
    }

    let check_figures = if total_figures == 0 {
        not_applicable(AccessibilityCheckId::FigureAltText)
    } else if missing_alt == 0 {
        pass(AccessibilityCheckId::FigureAltText)
    } else {
        fail_with_pages(
            AccessibilityCheckId::FigureAltText,
            missing_alt,
            figure_pages,
        )
    };

    let check_tables = if tables.is_empty() {
        not_applicable(AccessibilityCheckId::TableHeaders)
    } else {
        let mut missing_tables = 0u32;
        let mut table_pages = PageSet::new(limits.max_listed_pages);
        for table in tables {
            if !table.has_th {
                missing_tables = missing_tables.saturating_add(1);
                if let Some(p) = table.page {
                    table_pages.record(p);
                }
            }
        }
        if missing_tables == 0 {
            pass(AccessibilityCheckId::TableHeaders)
        } else {
            fail_with_pages(
                AccessibilityCheckId::TableHeaders,
                missing_tables,
                table_pages,
            )
        }
    };

    Ok((check_figures, check_tables))
}

#[cfg(test)]
mod tests {
    use mupdf::pdf::{InsertImageOptions, PageImageSource, PdfDocument as MuPdfDocument};
    use mupdf::{Colorspace, Pixmap, Rect};

    use super::*;

    /// Minimal raw PDF builder for deterministic unit-test documents.
    struct RawPdf {
        objects: Vec<String>,
    }

    impl RawPdf {
        fn new() -> Self {
            Self {
                objects: Vec::new(),
            }
        }

        fn reserve(&mut self) -> usize {
            self.objects.push(String::new());
            self.objects.len()
        }

        fn set(&mut self, num: usize, body: impl Into<String>) -> usize {
            self.objects[num - 1] = body.into();
            num
        }

        fn add(&mut self, body: impl Into<String>) -> usize {
            let num = self.reserve();
            self.set(num, body)
        }

        fn build(&self, root: usize, info: Option<usize>) -> Vec<u8> {
            let mut out = Vec::from(&b"%PDF-1.7\n"[..]);
            let mut offsets = Vec::with_capacity(self.objects.len());
            for (idx, body) in self.objects.iter().enumerate() {
                offsets.push(out.len());
                out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", idx + 1, body).as_bytes());
            }
            let xref = out.len();
            out.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
            out.extend_from_slice(b"0000000000 65535 f \n");
            for offset in offsets {
                out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
            }
            let info_part = info.map_or_else(String::new, |i| format!(" /Info {i} 0 R"));
            out.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root {root} 0 R{info_part} >>\nstartxref\n{xref}\n%%EOF\n",
                    self.objects.len() + 1
                )
                .as_bytes(),
            );
            out
        }
    }

    fn item(report: &AccessibilityReport, id: AccessibilityCheckId) -> &AccessibilityCheckItem {
        report
            .items
            .iter()
            .find(|it| it.id == id)
            .expect("check item present")
    }

    fn simple_text_pdf(
        page_count: usize,
        catalog_extra: &str,
        info_title: Option<&str>,
        page_extra_fn: impl Fn(usize, &mut RawPdf, usize) -> String,
    ) -> Vec<u8> {
        let mut pdf = RawPdf::new();
        let catalog = pdf.reserve();
        let pages_root = pdf.reserve();
        let font = pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
        let page_nums: Vec<usize> = (0..page_count).map(|_| pdf.reserve()).collect();
        for (i, &page_num) in page_nums.iter().enumerate() {
            let content_text = format!("BT /F1 12 Tf 72 720 Td (Page {}) Tj ET", i + 1);
            let content = pdf.add(format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content_text.len(),
                content_text
            ));
            let extra = page_extra_fn(i, &mut pdf, page_num);
            pdf.set(
                page_num,
                format!(
                    "<< /Type /Page /Parent {pages_root} 0 R /MediaBox [0 0 612 792] \
                     /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R{extra} >>"
                ),
            );
        }
        let kids = page_nums
            .iter()
            .map(|n| format!("{n} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        pdf.set(
            pages_root,
            format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>"),
        );
        pdf.set(
            catalog,
            format!("<< /Type /Catalog /Pages {pages_root} 0 R{catalog_extra} >>"),
        );
        let info = info_title.map(|t| pdf.add(format!("<< /Title ({t}) >>")));
        pdf.build(catalog, info)
    }

    #[test]
    fn check_1_tagged_pass_and_fail() {
        // Untaggd: fails
        let untagged = simple_text_pdf(1, "", None, |_, _, _| String::new());
        let doc = PdfDocument::from_bytes(&untagged).unwrap();
        let report = doc.accessibility_check().unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Tagged).status,
            AccessibilityStatus::Fail
        );
        assert_eq!(
            item(&report, AccessibilityCheckId::TableHeaders).status,
            AccessibilityStatus::NotApplicable
        );

        // Has /StructTreeRoot but /MarkInfo /Marked is false: fails
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let st = pdf.add("<< /Type /StructTreeRoot /K [] >>");
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R /MarkInfo << /Marked false >> >>"));
        let doc = PdfDocument::from_bytes(&pdf.build(cat, None)).unwrap();
        let report = doc.accessibility_check().unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Tagged).status,
            AccessibilityStatus::Fail
        );

        // Both present and /Marked true: passes
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let st = pdf.add("<< /Type /StructTreeRoot /K [] >>");
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R /MarkInfo << /Marked true >> >>"));
        let doc = PdfDocument::from_bytes(&pdf.build(cat, None)).unwrap();
        let report = doc.accessibility_check().unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Tagged).status,
            AccessibilityStatus::Pass
        );
    }

    #[test]
    fn check_2_title_info_xmp_and_display_doc_title() {
        // Info title + DisplayDocTitle true -> Pass
        let bytes = simple_text_pdf(
            1,
            " /ViewerPreferences << /DisplayDocTitle true >>",
            Some("My Accessible Doc"),
            |_, _, _| String::new(),
        );
        let report = PdfDocument::from_bytes(&bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Title).status,
            AccessibilityStatus::Pass
        );

        // Info title without DisplayDocTitle -> Fail
        let bytes = simple_text_pdf(1, "", Some("My Doc"), |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Title).status,
            AccessibilityStatus::Fail
        );

        // DisplayDocTitle true but no title -> Fail
        let bytes = simple_text_pdf(
            1,
            " /ViewerPreferences << /DisplayDocTitle true >>",
            None,
            |_, _, _| String::new(),
        );
        let report = PdfDocument::from_bytes(&bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Title).status,
            AccessibilityStatus::Fail
        );

        // XMP dc:title only + DisplayDocTitle true -> Pass
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title><rdf:Alt><rdf:li xml:lang="x-default">XMP Title</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let meta = pdf.add(format!(
            "<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n{xmp}\nendstream",
            xmp.len()
        ));
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf.set(
            cat,
            format!("<< /Type /Catalog /Pages {pages} 0 R /Metadata {meta} 0 R /ViewerPreferences << /DisplayDocTitle true >> >>"),
        );
        let report = PdfDocument::from_bytes(&pdf.build(cat, None))
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Title).status,
            AccessibilityStatus::Pass
        );
    }

    #[test]
    fn check_3_language_pass_and_fail() {
        let pass_bytes = simple_text_pdf(1, " /Lang (zh-TW)", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&pass_bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Language).status,
            AccessibilityStatus::Pass
        );

        let empty_bytes = simple_text_pdf(1, " /Lang (   )", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&empty_bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Language).status,
            AccessibilityStatus::Fail
        );

        let missing_bytes = simple_text_pdf(1, "", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&missing_bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Language).status,
            AccessibilityStatus::Fail
        );
    }

    #[test]
    fn check_4_extractable_text_detects_scan_pages() {
        // Page 0: full-page image without text (scan); Page 1: blank (not scan).
        let mut doc = MuPdfDocument::new();
        let mut page0 = doc.new_page((612.0, 792.0)).unwrap();
        let mut img = Pixmap::new_with_w_h(&Colorspace::device_gray(), 40, 40, false).unwrap();
        img.clear_with(240).unwrap();
        page0
            .insert_image(
                &mut doc,
                Rect {
                    x0: 0.0,
                    y0: 0.0,
                    x1: 612.0,
                    y1: 792.0,
                },
                PageImageSource::Pixmap(&img),
                InsertImageOptions::default(),
            )
            .unwrap();
        drop(page0);
        let _page1 = doc.new_page((612.0, 792.0)).unwrap();
        drop(_page1);
        let mut bytes = Vec::new();
        doc.write_to(&mut bytes).unwrap();

        let pdf_doc = PdfDocument::from_bytes(&bytes).unwrap();
        let report = pdf_doc.accessibility_check().unwrap();
        let check = item(&report, AccessibilityCheckId::ExtractableText);
        assert_eq!(check.status, AccessibilityStatus::Fail);
        assert_eq!(check.count, 1);
        assert_eq!(check.pages, vec![0]);

        // Text-only document passes.
        let text_bytes = simple_text_pdf(2, "", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&text_bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::ExtractableText).status,
            AccessibilityStatus::Pass
        );
    }

    #[test]
    fn check_5_figure_alt_and_actual_text_and_pages() {
        // Three figures: one with /Alt (pass), one with /ActualText (pass), one with neither on page 1 (fail).
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let p1 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let f_alt = pdf.add(format!(
            "<< /Type /StructElem /S /Figure /Pg {p0} 0 R /Alt (Chart) >>"
        ));
        let f_actual = pdf.add(format!(
            "<< /Type /StructElem /S /Figure /Pg {p0} 0 R /ActualText (Logo) >>"
        ));
        let f_missing = pdf.add(format!("<< /Type /StructElem /S /Figure /Pg {p1} 0 R >>"));
        let doc_elem = pdf.add(format!(
            "<< /Type /StructElem /S /Document /K [{f_alt} 0 R {f_actual} 0 R {f_missing} 0 R] >>"
        ));
        let st = pdf.add(format!("<< /Type /StructTreeRoot /K {doc_elem} 0 R >>"));
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R {p1} 0 R] /Count 2 >>"),
        );
        pdf.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R /MarkInfo << /Marked true >> >>"));

        let doc = PdfDocument::from_bytes(&pdf.build(cat, None)).unwrap();
        let report = doc.accessibility_check().unwrap();
        let fig = item(&report, AccessibilityCheckId::FigureAltText);
        assert_eq!(fig.status, AccessibilityStatus::Fail);
        assert_eq!(fig.count, 1);
        assert_eq!(fig.pages, vec![1]);

        // Only a figure with /ActualText -> Pass!
        let mut pdf2 = RawPdf::new();
        let cat = pdf2.reserve();
        let pages = pdf2.reserve();
        let p0 = pdf2.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let f_actual = pdf2.add(format!(
            "<< /Type /StructElem /S /Figure /Pg {p0} 0 R /ActualText (Logo text) >>"
        ));
        let st = pdf2.add(format!("<< /Type /StructTreeRoot /K {f_actual} 0 R >>"));
        pdf2.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf2.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R /MarkInfo << /Marked true >> >>"));
        let doc2 = PdfDocument::from_bytes(&pdf2.build(cat, None)).unwrap();
        let report2 = doc2.accessibility_check().unwrap();
        assert_eq!(
            item(&report2, AccessibilityCheckId::FigureAltText).status,
            AccessibilityStatus::Pass,
            "/Figure with /ActualText must pass Check 5"
        );
    }

    #[test]
    fn check_6_bookmarks_threshold_20_pages() {
        // 20 pages without outline -> NotApplicable
        let bytes20 = simple_text_pdf(20, "", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&bytes20)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Bookmarks).status,
            AccessibilityStatus::NotApplicable
        );

        // 21 pages without outline -> Fail
        let bytes21 = simple_text_pdf(21, "", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&bytes21)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Bookmarks).status,
            AccessibilityStatus::Fail
        );

        // 21 pages with outline -> Pass
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p_nums: Vec<usize> = (0..21)
            .map(|_| {
                pdf.add(format!(
                    "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
                ))
            })
            .collect();
        let outlines = pdf.reserve();
        let first = pdf.add(format!(
            "<< /Title (Chapter 1) /Parent {outlines} 0 R /Dest [{} 0 R /Fit] >>",
            p_nums[0]
        ));
        pdf.set(
            outlines,
            format!("<< /Type /Outlines /First {first} 0 R /Last {first} 0 R /Count 1 >>"),
        );
        let kids = p_nums
            .iter()
            .map(|n| format!("{n} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{kids}] /Count 21 >>"),
        );
        pdf.set(
            cat,
            format!("<< /Type /Catalog /Pages {pages} 0 R /Outlines {outlines} 0 R >>"),
        );
        let report = PdfDocument::from_bytes(&pdf.build(cat, None))
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Bookmarks).status,
            AccessibilityStatus::Pass
        );
    }

    #[test]
    fn check_7_permissions_encrypted_bit10() {
        // Unencrypted -> Pass
        let plain = simple_text_pdf(1, "", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&plain)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::Permissions).status,
            AccessibilityStatus::Pass
        );

        // Encrypted corpus file with bit 10 set (ALL_PERMISSIONS) -> Pass
        let corpus_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus");
        let allow_bytes =
            std::fs::read(corpus_dir.join("benign/restricted-no-copy-no-print.pdf")).unwrap();
        let allow_doc = PdfDocument::open(&allow_bytes, None).unwrap();
        let allow_report = allow_doc.accessibility_check().unwrap();
        assert_eq!(
            item(&allow_report, AccessibilityCheckId::Permissions).status,
            AccessibilityStatus::Pass
        );

        // Encrypted with bit 10 cleared: write encrypted copy via MuPDF or inspect our generated corpus.
        // Build an encrypted PDF with /P having bit 10 cleared using MuPDF's encrypt option.
        let mut mu = MuPdfDocument::new();
        let _p = mu.new_page((612.0, 792.0)).unwrap();
        drop(_p);
        let mut enc_bytes = Vec::new();
        let mut opts = mupdf::pdf::PdfWriteOptions::default();
        opts.set_encryption(mupdf::pdf::Encryption::Aes256);
        opts.set_owner_password("owner-test-pw");
        opts.set_user_password("");
        // Permission::empty() clears bit 10 (Accessibility)
        opts.set_permissions(mupdf::pdf::Permission::empty());
        crate::engine::write_limited(&mu, &mut enc_bytes, opts).unwrap();

        let enc_doc = PdfDocument::open(&enc_bytes, None).unwrap();
        let enc_report = enc_doc.accessibility_check().unwrap();
        assert_eq!(
            item(&enc_report, AccessibilityCheckId::Permissions).status,
            AccessibilityStatus::Fail
        );
    }

    #[test]
    fn check_8_and_9_form_field_tu_and_tab_order() {
        // Document with no fields and no annotations -> both NotApplicable
        let bare = simple_text_pdf(1, "", None, |_, _, _| String::new());
        let report = PdfDocument::from_bytes(&bare)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::FormFieldDescriptions).status,
            AccessibilityStatus::NotApplicable
        );
        assert_eq!(
            item(&report, AccessibilityCheckId::TabOrder).status,
            AccessibilityStatus::NotApplicable
        );

        // Two pages:
        // Page 0: Widget WITH /TU, /Tabs /S -> passes both
        // Page 1: Widget WITHOUT /TU, /Tabs /R -> fails both on page 1
        let bytes = simple_text_pdf(2, "", None, |i, pdf, page_num| {
            if i == 0 {
                let w = pdf.add(format!(
                    "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /TU (Full name) /Rect [72 700 200 720] /P {page_num} 0 R >>"
                ));
                format!(" /Annots [{w} 0 R] /Tabs /S")
            } else {
                let w = pdf.add(format!(
                    "<< /Type /Annot /Subtype /Widget /FT /Tx /T (email) /Rect [72 700 200 720] /P {page_num} 0 R >>"
                ));
                format!(" /Annots [{w} 0 R] /Tabs /R")
            }
        });
        let report = PdfDocument::from_bytes(&bytes)
            .unwrap()
            .accessibility_check()
            .unwrap();
        let f = item(&report, AccessibilityCheckId::FormFieldDescriptions);
        assert_eq!(f.status, AccessibilityStatus::Fail);
        assert_eq!(f.count, 1);
        assert_eq!(f.pages, vec![1]);

        let t = item(&report, AccessibilityCheckId::TabOrder);
        assert_eq!(t.status, AccessibilityStatus::Fail);
        assert_eq!(t.count, 1);
        assert_eq!(t.pages, vec![1]);

        // Page with inherited /TU on /Parent field and /Tabs /S -> both Pass!
        let bytes_pass = simple_text_pdf(1, "", None, |_, pdf, page_num| {
            let parent = pdf.reserve();
            let widget = pdf.add(format!(
                "<< /Type /Annot /Subtype /Widget /Parent {parent} 0 R /Rect [72 700 200 720] /P {page_num} 0 R >>"
            ));
            pdf.set(
                parent,
                format!("<< /FT /Tx /T (group) /TU (Inherited tooltip) /Kids [{widget} 0 R] >>"),
            );
            format!(" /Annots [{widget} 0 R] /Tabs /S")
        });
        let report = PdfDocument::from_bytes(&bytes_pass)
            .unwrap()
            .accessibility_check()
            .unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::FormFieldDescriptions).status,
            AccessibilityStatus::Pass
        );
        assert_eq!(
            item(&report, AccessibilityCheckId::TabOrder).status,
            AccessibilityStatus::Pass
        );
    }

    #[test]
    fn check_10_table_headers_pass_and_fail() {
        // Two tables: Table 1 on page 0 has /TH (pass); Table 2 on page 1 has only /TD (fail).
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let p1 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));

        let th = pdf.add(format!("<< /Type /StructElem /S /TH /Pg {p0} 0 R >>"));
        let tr1 = pdf.add(format!("<< /Type /StructElem /S /TR /K [{th} 0 R] >>"));
        let t1 = pdf.add(format!(
            "<< /Type /StructElem /S /Table /Pg {p0} 0 R /K [{tr1} 0 R] >>"
        ));

        let td = pdf.add(format!("<< /Type /StructElem /S /TD /Pg {p1} 0 R >>"));
        let tr2 = pdf.add(format!("<< /Type /StructElem /S /TR /K [{td} 0 R] >>"));
        let t2 = pdf.add(format!(
            "<< /Type /StructElem /S /Table /Pg {p1} 0 R /K [{tr2} 0 R] >>"
        ));

        let root_elem = pdf.add(format!(
            "<< /Type /StructElem /S /Document /K [{t1} 0 R {t2} 0 R] >>"
        ));
        let st = pdf.add(format!("<< /Type /StructTreeRoot /K {root_elem} 0 R >>"));
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R {p1} 0 R] /Count 2 >>"),
        );
        pdf.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R /MarkInfo << /Marked true >> >>"));

        let report = PdfDocument::from_bytes(&pdf.build(cat, None))
            .unwrap()
            .accessibility_check()
            .unwrap();
        let tbl = item(&report, AccessibilityCheckId::TableHeaders);
        assert_eq!(tbl.status, AccessibilityStatus::Fail);
        assert_eq!(tbl.count, 1);
        assert_eq!(tbl.pages, vec![1]);
    }

    #[test]
    fn cyclic_structure_tree_terminates_via_visited_without_hitting_limits() {
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let a = pdf.reserve();
        let b = pdf.reserve();
        // Cycle: a -> b -> a, with a valid /Figure carrying /Alt on b.
        pdf.set(
            a,
            format!("<< /Type /StructElem /S /Document /K [{b} 0 R] >>"),
        );
        pdf.set(
            b,
            format!(
                "<< /Type /StructElem /S /Figure /Pg {p0} 0 R /Alt (Cycle fig) /K [{a} 0 R] >>"
            ),
        );
        let st = pdf.add(format!("<< /Type /StructTreeRoot /K {a} 0 R >>"));
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R /MarkInfo << /Marked true >> >>"));

        let doc = PdfDocument::from_bytes(&pdf.build(cat, None)).unwrap();
        let report = doc.accessibility_check().unwrap();
        assert_eq!(
            item(&report, AccessibilityCheckId::FigureAltText).status,
            AccessibilityStatus::Pass,
            "cyclic structure tree must finish cleanly with visited set rather than hitting depth/node limits"
        );
    }

    #[test]
    fn exceeding_struct_tree_limits_marks_only_struct_checks_unchecked() {
        // Chain of 6 nested elements with max_struct_tree_depth = 3.
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let mut child = pdf.add(format!("<< /Type /StructElem /S /Figure /Pg {p0} 0 R >>"));
        for _ in 0..6 {
            child = pdf.add(format!("<< /Type /StructElem /S /Sect /K {child} 0 R >>"));
        }
        let st = pdf.add(format!("<< /Type /StructTreeRoot /K {child} 0 R >>"));
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf.set(
            cat,
            format!(
                "<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R \
                 /MarkInfo << /Marked true >> /Lang (en) /ViewerPreferences << /DisplayDocTitle true >> >>"
            ),
        );
        let info = pdf.add("<< /Title (Deep Doc) >>");

        let doc = PdfDocument::from_bytes(&pdf.build(cat, Some(info))).unwrap();
        let tight = AccessibilityLimits {
            max_struct_tree_depth: 3,
            ..DEFAULT_LIMITS
        };
        let report = doc.accessibility_check_with(tight).unwrap();
        // Structure-tree checks hit the limit -> Unchecked
        assert_eq!(
            item(&report, AccessibilityCheckId::FigureAltText).status,
            AccessibilityStatus::Unchecked
        );
        assert_eq!(
            item(&report, AccessibilityCheckId::TableHeaders).status,
            AccessibilityStatus::Unchecked
        );
        // Other checks still finish cleanly!
        assert_eq!(
            item(&report, AccessibilityCheckId::Tagged).status,
            AccessibilityStatus::Pass
        );
        assert_eq!(
            item(&report, AccessibilityCheckId::Title).status,
            AccessibilityStatus::Pass
        );
        assert_eq!(
            item(&report, AccessibilityCheckId::Language).status,
            AccessibilityStatus::Pass
        );
        assert_eq!(
            item(&report, AccessibilityCheckId::Permissions).status,
            AccessibilityStatus::Pass
        );
    }

    #[test]
    fn report_contains_no_document_content_and_does_not_mutate_bytes() {
        let sentinel_title = "SECRET_TITLE_SENTINEL_834";
        let sentinel_lang = "zh-Hant-TW-SECRET";
        let sentinel_alt = "SECRET_ALT_SENTINEL_834";
        let sentinel_field = "SECRET_FIELD_SENTINEL_834";

        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let font = pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
        let p0 = pdf.reserve();
        let widget = pdf.add(format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T ({sentinel_field}) /TU (SECRET_TOOLTIP_834) /Rect [72 600 200 620] /P {p0} 0 R >>"
        ));
        let content_str = "BT /F1 12 Tf 72 720 Td (SECRET_BODY_TEXT_834) Tj ET";
        let content = pdf.add(format!(
            "<< /Length {} >>\nstream\n{content_str}\nendstream",
            content_str.len()
        ));
        pdf.set(
            p0,
            format!(
                "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R \
                 /Annots [{widget} 0 R] /Tabs /S >>"
            ),
        );
        let fig = pdf.add(format!(
            "<< /Type /StructElem /S /Figure /Pg {p0} 0 R /Alt ({sentinel_alt}) >>"
        ));
        let st = pdf.add(format!("<< /Type /StructTreeRoot /K {fig} 0 R >>"));
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf.set(
            cat,
            format!(
                "<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R \
                 /MarkInfo << /Marked true >> /Lang ({sentinel_lang}) \
                 /ViewerPreferences << /DisplayDocTitle true >> >>"
            ),
        );
        let info = pdf.add(format!("<< /Title ({sentinel_title}) >>"));

        let bytes = pdf.build(cat, Some(info));
        let doc = PdfDocument::from_bytes(&bytes).unwrap();

        // Save bytes before check
        let mut before = Vec::new();
        doc.doc.write_to(&mut before).unwrap();

        let report = doc.accessibility_check().unwrap();

        // Save bytes after check: must be identical (read-only!)
        let mut after = Vec::new();
        doc.doc.write_to(&mut after).unwrap();
        assert_eq!(
            before, after,
            "accessibility_check must not mutate any PDF object"
        );

        // Serialized report must not contain any document content
        let json = serde_json::to_string(&report).unwrap();
        for secret in [
            sentinel_title,
            sentinel_lang,
            sentinel_alt,
            sentinel_field,
            "SECRET_TOOLTIP_834",
            "SECRET_BODY_TEXT_834",
        ] {
            assert!(
                !json.contains(secret),
                "accessibility report leaked document content: found {secret} in {json}"
            );
        }
    }

    #[test]
    fn role_map_and_page_cap_and_unsaved_edits() {
        // RoleMap maps /MyFig -> /Figure, /MyTbl -> /Table, /MyHdr -> /TH
        let mut pdf = RawPdf::new();
        let cat = pdf.reserve();
        let pages = pdf.reserve();
        let p0 = pdf.add(format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] >>"
        ));
        let fig = pdf.add(format!("<< /Type /StructElem /S /MyFig /Pg {p0} 0 R >>"));
        let hdr = pdf.add(format!("<< /Type /StructElem /S /MyHdr /Pg {p0} 0 R >>"));
        let tr = pdf.add(format!("<< /Type /StructElem /S /TR /K [{hdr} 0 R] >>"));
        let tbl = pdf.add(format!(
            "<< /Type /StructElem /S /MyTbl /Pg {p0} 0 R /K [{tr} 0 R] >>"
        ));
        let doc_elem = pdf.add(format!(
            "<< /Type /StructElem /S /Document /K [{fig} 0 R {tbl} 0 R] >>"
        ));
        let st = pdf.add(format!(
            "<< /Type /StructTreeRoot /RoleMap << /MyFig /Figure /MyTbl /Table /MyHdr /TH >> /K {doc_elem} 0 R >>"
        ));
        pdf.set(
            pages,
            format!("<< /Type /Pages /Kids [{p0} 0 R] /Count 1 >>"),
        );
        pdf.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /StructTreeRoot {st} 0 R /MarkInfo << /Marked true >> >>"));
        let doc = PdfDocument::from_bytes(&pdf.build(cat, None)).unwrap();
        let report = doc.accessibility_check().unwrap();
        let f = item(&report, AccessibilityCheckId::FigureAltText);
        assert_eq!(f.status, AccessibilityStatus::Fail);
        assert_eq!(f.count, 1);
        assert_eq!(f.pages, vec![0]);
        assert_eq!(
            item(&report, AccessibilityCheckId::TableHeaders).status,
            AccessibilityStatus::Pass
        );

        // Page list cap: 5 pages with bad /Tabs, max_listed_pages = 3
        let bytes5 = simple_text_pdf(5, "", None, |_, pdf, page_num| {
            let annot = pdf.add(format!(
                "<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /P {page_num} 0 R >>"
            ));
            format!(" /Annots [{annot} 0 R]")
        });
        let doc5 = PdfDocument::from_bytes(&bytes5).unwrap();
        let tight = AccessibilityLimits {
            max_listed_pages: 3,
            ..DEFAULT_LIMITS
        };
        let report5 = doc5.accessibility_check_with(tight).unwrap();
        let tab = item(&report5, AccessibilityCheckId::TabOrder);
        assert_eq!(tab.status, AccessibilityStatus::Fail);
        assert_eq!(tab.count, 5);
        assert_eq!(tab.pages, vec![0, 1, 2]);
        assert!(tab.pages_truncated);

        // Unsaved in-memory edit: 21 pages without bookmarks fails Check 6; adding a bookmark in
        // memory makes Check 6 pass immediately before saving.
        let bytes21 = simple_text_pdf(21, "", None, |_, _, _| String::new());
        let mut doc21 = PdfDocument::from_bytes(&bytes21).unwrap();
        assert_eq!(
            item(
                &doc21.accessibility_check().unwrap(),
                AccessibilityCheckId::Bookmarks
            )
            .status,
            AccessibilityStatus::Fail
        );
        doc21.add_bookmark(None, 0, "Chapter 1", 0).unwrap();
        assert_eq!(
            item(
                &doc21.accessibility_check().unwrap(),
                AccessibilityCheckId::Bookmarks
            )
            .status,
            AccessibilityStatus::Pass
        );
    }
}
