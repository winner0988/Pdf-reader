//! Strips and reads alternate text (`/ActualText`, `/Alt`, `/E`, `/T`) from PDF objects for
//! redaction and its post-save check (ADR 0038, Issue #803).
//!
//! Two object-level places carry alternate text:
//! 1. Named property lists in `/Resources /Properties` of a page itself, every ancestor `/Pages`
//!    node along its `/Parent` chain (inherited `/Resources`), and every Form XObject drawn by
//!    those resources (recursively): `/ActualText`, `/Alt`, and `/E` are deleted on redacted pages
//!    while every other key (`/MCID`, `/Lang`, `/OC` and its OCG) stays untouched.
//! 2. Structure elements under `/StructTreeRoot`:
//!    - On apply, elements in `/StructTreeRoot /ParentTree` (walking both `/Kids` and `/Nums`)
//!      referenced by `/StructParents` of redacted pages and their Form XObjects lose
//!      `/ActualText`, `/Alt`, `/E`, and `/T` while `/K`, `/P`, `/S`, and element count stay
//!      unchanged (ADR 0038 option S1).
//!    - On post-save verification (B2-20), every page's named `/Resources /Properties` and every
//!      structure element reachable from `/StructTreeRoot /K` or `/StructTreeRoot /ParentTree` are
//!      read using the same traversal and bounds.
//!
//! Inline marked-content dictionaries (`BDC` / `DP` directly in content streams) are handled
//! separately, in MuPDF's content filter while the page is redacted (`APPLY` in `redaction.rs`
//! turns on the fork's `remove_marked_content_alt_text`). [`inline_alt_text`] reads what is left
//! of them, walking the same content, and is called for every page during post-save verification
//! (B2-20, #803).
//!
//! Every traversal bound fails closed with [`EngineError::TooComplex`]: callers pre-check all
//! marked pages before mutating any page so hitting a limit leaves the document unchanged, the
//! post-redaction strip enforces the same bounds and never truncates silently, and post-save
//! verification marks `alt_text_unchecked = true` instead of failing the save.

use std::collections::HashSet;

use mupdf::pdf::{
    InlineMarkedContentAltText, MarkedContentAltTextLimits, PdfDocument as MuPdfDocument, PdfObject,
};
use zeroize::Zeroizing;

use super::{EngineError, MAX_PAGE_TREE_DEPTH};

/// Maximum Form XObject nesting depth walked from a page's `/Resources`.
pub(super) const MAX_RESOURCE_DEPTH: usize = 32;
/// Maximum number of resource dictionaries, `/Properties` entries, and `/XObject` entries visited
/// across one walk.
pub(super) const MAX_RESOURCE_NODES: usize = 10_000;
/// Maximum depth of `/StructTreeRoot /ParentTree`.
pub(super) const MAX_PARENT_TREE_DEPTH: usize = 64;
/// Maximum number of number-tree nodes visited in `/StructTreeRoot /ParentTree`.
pub(super) const MAX_PARENT_TREE_NODES: usize = 100_000;
/// Maximum number of `/Kids`, `/Nums`, and MCID array entries inspected in `/ParentTree`.
pub(super) const MAX_PARENT_TREE_ITEMS: usize = 1_000_000;
/// Maximum nesting depth of structure elements walked from `/StructTreeRoot /K` or `/ParentTree`.
pub(super) const MAX_STRUCT_TREE_DEPTH: usize = 64;
/// Maximum number of structure elements visited during the post-save verification walk.
pub(super) const MAX_STRUCT_TREE_NODES: usize = 100_000;
/// Maximum number of `/K` entries inspected during the post-save verification walk.
pub(super) const MAX_STRUCT_TREE_ITEMS: usize = 1_000_000;
/// Maximum total UTF-8 bytes of alternate text collected during the post-save verification walk.
pub(super) const MAX_ALT_TEXT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum number of inline `/ActualText`, `/Alt` and `/E` read from one page.
const MAX_INLINE_ALT_TEXTS: u32 = 100_000;

/// The bounds of [`inline_alt_text`]: forms nested and drawn as far as [`ResourceWalk`] goes.
const INLINE_LIMITS: MarkedContentAltTextLimits = MarkedContentAltTextLimits {
    max_form_depth: MAX_RESOURCE_DEPTH as u32,
    max_forms: MAX_RESOURCE_NODES as u32,
    max_entries: MAX_INLINE_ALT_TEXTS,
};

const PROPERTY_ALT_KEYS: &[&str] = &["ActualText", "Alt", "E"];
const STRUCT_ELEM_ALT_KEYS: &[&str] = &["ActualText", "Alt", "E", "T"];

#[derive(Clone, Copy)]
struct Limits {
    max_parent_depth: usize,
    max_resource_depth: usize,
    max_resource_nodes: usize,
    max_parent_tree_depth: usize,
    max_parent_tree_nodes: usize,
    max_parent_tree_items: usize,
    max_struct_tree_depth: usize,
    max_struct_tree_nodes: usize,
    max_struct_tree_items: usize,
    max_alt_text_bytes: usize,
}

const DEFAULT_LIMITS: Limits = Limits {
    max_parent_depth: MAX_PAGE_TREE_DEPTH,
    max_resource_depth: MAX_RESOURCE_DEPTH,
    max_resource_nodes: MAX_RESOURCE_NODES,
    max_parent_tree_depth: MAX_PARENT_TREE_DEPTH,
    max_parent_tree_nodes: MAX_PARENT_TREE_NODES,
    max_parent_tree_items: MAX_PARENT_TREE_ITEMS,
    max_struct_tree_depth: MAX_STRUCT_TREE_DEPTH,
    max_struct_tree_nodes: MAX_STRUCT_TREE_NODES,
    max_struct_tree_items: MAX_STRUCT_TREE_ITEMS,
    max_alt_text_bytes: MAX_ALT_TEXT_BYTES,
};

/// Result of reading alternate text from a saved PDF for the post-save check (B2-20, ADR 0038,
/// #803): named `/Resources /Properties`, inline `BDC`/`DP` content-stream dictionaries (and
/// drawn Form XObjects), and structure elements under `/StructTreeRoot`.
pub(super) struct AltTextScan {
    /// All alternate-text strings collected from named `/Resources /Properties` across every page,
    /// inline `BDC`/`DP` dictionaries across every page (including drawn Form XObjects), and every
    /// structure element under `/StructTreeRoot /K` and `/ParentTree`, separated by spaces. Wiped
    /// on drop.
    pub(super) text: Zeroizing<String>,
    /// Number of redacted pages whose marked-content property lists — named `/Resources
    /// /Properties` (page, inherited `/Parent`, or Form XObjects) or inline `BDC`/`DP`
    /// dictionaries (page content or drawn Form XObjects) — still contain `/ActualText`, `/Alt`,
    /// or `/E` (regardless of value). Counted at most once per redacted page.
    pub(super) redacted_pages_with_property_keys: u32,
    /// True when any resource, inline-scan, structure-tree, `/ParentTree`, or collected-byte
    /// limit was hit, or any read/content error occurred before finishing.
    pub(super) unchecked: bool,
}

struct AltTextCollector {
    text: Zeroizing<String>,
    max_bytes: usize,
    found_property_alt_key: bool,
}

impl AltTextCollector {
    fn new(max_bytes: usize) -> Self {
        Self {
            text: Zeroizing::new(String::new()),
            max_bytes,
            found_property_alt_key: false,
        }
    }

    fn push_text(&mut self, value: &str) -> Result<(), EngineError> {
        if value.is_empty() {
            return Ok(());
        }
        let extra = usize::from(!self.text.is_empty()) + value.len();
        if self.text.len().saturating_add(extra) > self.max_bytes {
            return Err(EngineError::TooComplex);
        }
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(value);
        Ok(())
    }
}

enum Mode<'a> {
    CheckOnly,
    Strip,
    Collect(&'a mut AltTextCollector),
    DetectPropertyAltKey(&'a mut bool),
}

/// Shared state for walking `/Resources` and Form XObjects across pages so indirect objects are
/// visited once and one total node budget bounds the whole pass.
#[derive(Default)]
pub(super) struct ResourceWalk {
    visited_parents: HashSet<i32>,
    visited_resources: HashSet<i32>,
    visited_properties: HashSet<i32>,
    visited_xobjects: HashSet<i32>,
    resource_nodes: usize,
}

impl ResourceWalk {
    /// Strips `/ActualText`, `/Alt`, `/E` from `/Resources /Properties` of `page_index`, its
    /// `/Parent` ancestors, and all Form XObjects reachable from them, collecting `/StructParents`
    /// keys into `struct_parents`. Fails closed with [`EngineError::TooComplex`] if any bound is
    /// exceeded.
    pub(super) fn strip_page(
        &mut self,
        doc: &MuPdfDocument,
        page_index: u32,
        struct_parents: &mut HashSet<i32>,
    ) -> Result<(), EngineError> {
        let mut mode = Mode::Strip;
        self.walk_page(
            doc,
            page_index,
            Some(struct_parents),
            DEFAULT_LIMITS,
            &mut mode,
        )
    }

    fn walk_page(
        &mut self,
        doc: &MuPdfDocument,
        page_index: u32,
        mut struct_parents: Option<&mut HashSet<i32>>,
        limits: Limits,
        mode: &mut Mode<'_>,
    ) -> Result<(), EngineError> {
        let index =
            i32::try_from(page_index).map_err(|_| EngineError::PageOutOfRange(page_index))?;
        let page = doc.load_pdf_page(index)?;
        let page_obj = page.object();

        if let Some(sp) = page_obj.get_dict("StructParents")?
            && sp.is_int()?
            && let Some(set) = struct_parents.as_deref_mut()
        {
            set.insert(sp.as_int()?);
        }

        let mut stack: Vec<(PdfObject, usize)> = Vec::new();
        if let Some(resources) = page_obj.get_dict("Resources")? {
            stack.push((resources, 0));
        }

        // Also walk inherited `/Resources` along the `/Parent` chain so shared `/Pages /Resources`
        // dictionaries are checked, stripped, and verified even after `pdf_redact_page`
        // materializes a page-local `/Resources` dictionary.
        let mut seen_in_chain = HashSet::new();
        if let Some(num) = indirect_num(&page_obj)? {
            seen_in_chain.insert(num);
        }
        let mut cursor = page_obj.get_dict("Parent")?;
        let mut parent_steps = 0usize;
        while let Some(parent) = cursor {
            if let Some(num) = indirect_num(&parent)?
                && (!seen_in_chain.insert(num) || !self.visited_parents.insert(num))
            {
                break;
            }
            parent_steps = parent_steps.saturating_add(1);
            if parent_steps > limits.max_parent_depth {
                return Err(EngineError::TooComplex);
            }
            if let Some(resources) = parent.get_dict("Resources")? {
                stack.push((resources, 0));
            }
            cursor = parent.get_dict("Parent")?;
        }

        while let Some((resources, depth)) = stack.pop() {
            if depth > limits.max_resource_depth {
                return Err(EngineError::TooComplex);
            }
            self.resource_nodes = self.resource_nodes.saturating_add(1);
            if self.resource_nodes > limits.max_resource_nodes {
                return Err(EngineError::TooComplex);
            }
            if let Some(num) = indirect_num(&resources)?
                && !self.visited_resources.insert(num)
            {
                continue;
            }
            if !resources.is_dict()? {
                continue;
            }

            if let Some(props) = resources.get_dict("Properties")?
                && props.is_dict()?
            {
                let visit_props = match indirect_num(&props)? {
                    Some(num) => self.visited_properties.insert(num),
                    None => true,
                };
                if visit_props {
                    for entry in props.dict_iter()? {
                        self.resource_nodes = self.resource_nodes.saturating_add(1);
                        if self.resource_nodes > limits.max_resource_nodes {
                            return Err(EngineError::TooComplex);
                        }
                        let (_, mut value) = entry?;
                        if !value.is_dict()? {
                            continue;
                        }
                        match mode {
                            Mode::CheckOnly => {}
                            Mode::Strip => {
                                for &key in PROPERTY_ALT_KEYS {
                                    value.dict_delete(key)?;
                                }
                            }
                            Mode::Collect(collector) => {
                                for &key in PROPERTY_ALT_KEYS {
                                    if let Some(obj) = value.get_dict(key)? {
                                        collector.found_property_alt_key = true;
                                        if obj.is_string()? {
                                            let text = Zeroizing::new(obj.as_string()?);
                                            collector.push_text(&text)?;
                                        }
                                    }
                                }
                            }
                            Mode::DetectPropertyAltKey(found) => {
                                for &key in PROPERTY_ALT_KEYS {
                                    if value.get_dict(key)?.is_some() {
                                        **found = true;
                                        return Ok(());
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(xobjects) = resources.get_dict("XObject")?
                && xobjects.is_dict()?
            {
                for entry in xobjects.dict_iter()? {
                    self.resource_nodes = self.resource_nodes.saturating_add(1);
                    if self.resource_nodes > limits.max_resource_nodes {
                        return Err(EngineError::TooComplex);
                    }
                    let (_, xobj) = entry?;
                    if let Some(num) = indirect_num(&xobj)?
                        && !self.visited_xobjects.insert(num)
                    {
                        continue;
                    }
                    if !xobj.is_dict()? {
                        continue;
                    }
                    let is_form = match xobj.get_dict("Subtype")? {
                        Some(sub) if sub.is_name()? => sub.as_name()?.as_slice() == b"Form",
                        _ => false,
                    };
                    if !is_form {
                        continue;
                    }
                    if depth >= limits.max_resource_depth {
                        return Err(EngineError::TooComplex);
                    }
                    if let Some(sp) = xobj.get_dict("StructParents")?
                        && sp.is_int()?
                        && let Some(set) = struct_parents.as_deref_mut()
                    {
                        set.insert(sp.as_int()?);
                    }
                    if let Some(form_resources) = xobj.get_dict("Resources")? {
                        stack.push((form_resources, depth + 1));
                    }
                }
            }
        }

        Ok(())
    }
}

/// Counts every resource node, Form XObject nesting depth, and `/ParentTree` node/item reachable
/// from `marked_pages` without modifying the document. Returns the collected `/StructParents` keys
/// so Form XObjects removed during redaction still have their structure elements stripped.
///
/// Fails closed with [`EngineError::TooComplex`] if any limit is exceeded, leaving the document
/// completely untouched.
pub(super) fn check_alt_text_limits(
    doc: &MuPdfDocument,
    marked_pages: &[u32],
) -> Result<HashSet<i32>, EngineError> {
    check_alt_text_limits_with(doc, marked_pages, DEFAULT_LIMITS)
}

fn check_alt_text_limits_with(
    doc: &MuPdfDocument,
    marked_pages: &[u32],
    limits: Limits,
) -> Result<HashSet<i32>, EngineError> {
    let mut walk = ResourceWalk::default();
    let mut struct_parents = HashSet::new();
    let mut mode = Mode::CheckOnly;
    for &page_index in marked_pages {
        walk.walk_page(
            doc,
            page_index,
            Some(&mut struct_parents),
            limits,
            &mut mode,
        )?;
    }
    let mut action = ParentTreeAction::CheckOnly;
    walk_parent_tree(doc, Some(&struct_parents), limits, &mut action)?;
    Ok(struct_parents)
}

/// Strips `/ActualText`, `/Alt`, `/E`, `/T` from every structure element whose key in
/// `/StructTreeRoot /ParentTree` is in `struct_parents`. Fails closed with
/// [`EngineError::TooComplex`] if any bound is exceeded.
pub(super) fn strip_parent_tree(
    doc: &MuPdfDocument,
    struct_parents: &HashSet<i32>,
) -> Result<(), EngineError> {
    let mut action = ParentTreeAction::Strip {
        visited_elems: HashSet::new(),
    };
    walk_parent_tree(doc, Some(struct_parents), DEFAULT_LIMITS, &mut action)
}

/// Reads alternate text across `doc` for the post-save redaction check (B2-20, ADR 0038, #803):
/// 1. Named `/Resources /Properties` of every page (`0..page_count`), inherited `/Parent`
///    resources, and Form XObjects (recursively) using [`ResourceWalk`] in `Mode::Collect`.
/// 2. Inline `BDC`/`DP` marked-content dictionaries of every page (`0..page_count`) and the Form
///    XObjects they draw via [`inline_alt_text`].
/// 3. Redacted pages (`redacted_pages`) that still have `/ActualText`, `/Alt`, or `/E` in any
///    named `/Resources /Properties` or inline `BDC`/`DP` dictionary (regardless of value),
///    counted at most once per redacted page.
/// 4. All structure elements reachable from `/StructTreeRoot /K` and every entry in
///    `/StructTreeRoot /ParentTree`.
///
/// Hitting any traversal or collected-byte limit, or any read error, sets `unchecked = true`
/// without failing the save, preserving everything already collected. When [`inline_alt_text`]
/// fails on a page (`TooComplex` or another error), `unchecked` is set and scanning continues with
/// the next page; hitting `max_alt_text_bytes` stops collecting immediately.
pub(super) fn collect_alt_text(
    doc: &MuPdfDocument,
    page_count: u32,
    redacted_pages: &[u32],
) -> Result<AltTextScan, EngineError> {
    collect_alt_text_with(doc, page_count, redacted_pages, DEFAULT_LIMITS)
}

fn collect_alt_text_with(
    doc: &MuPdfDocument,
    page_count: u32,
    redacted_pages: &[u32],
    limits: Limits,
) -> Result<AltTextScan, EngineError> {
    let mut collector = AltTextCollector::new(limits.max_alt_text_bytes);
    let mut unchecked = false;
    let redacted_set: HashSet<u32> = redacted_pages.iter().copied().collect();
    let mut redacted_pages_with_keys: HashSet<u32> = HashSet::new();

    // 1. Collect alternate-text strings from named `/Resources /Properties` across every page.
    let mut walk = ResourceWalk::default();
    let mut resource_walk_complete = true;
    for page_index in 0..page_count {
        let mut mode = Mode::Collect(&mut collector);
        match walk.walk_page(doc, page_index, None, limits, &mut mode) {
            Ok(()) => {}
            Err(_) => {
                unchecked = true;
                resource_walk_complete = false;
                break;
            }
        }
    }

    // 2. Check each redacted page for any remaining `/ActualText`, `/Alt`, or `/E` key in its
    //    named `/Resources /Properties` (page, inherited `/Parent`, or Form XObjects).
    if !redacted_pages.is_empty() && (collector.found_property_alt_key || !resource_walk_complete) {
        let mut detect_nodes = 0usize;
        for &page_index in redacted_pages {
            let mut page_walk = ResourceWalk {
                resource_nodes: detect_nodes,
                ..ResourceWalk::default()
            };
            let mut found = false;
            let mut mode = Mode::DetectPropertyAltKey(&mut found);
            match page_walk.walk_page(doc, page_index, None, limits, &mut mode) {
                Ok(()) => {
                    detect_nodes = page_walk.resource_nodes;
                    if found {
                        redacted_pages_with_keys.insert(page_index);
                    }
                }
                Err(_) => {
                    unchecked = true;
                    break;
                }
            }
        }
    }

    // 3. Collect inline marked-content alternate text (`BDC` / `DP` dictionaries in content
    //    streams and drawn Form XObjects) across every page. On error, record `unchecked = true`
    //    and continue with the next page; hitting the collector's byte limit stops immediately.
    for page_index in 0..page_count {
        match inline_alt_text(doc, page_index) {
            Ok(entries) => {
                if !entries.is_empty() && redacted_set.contains(&page_index) {
                    redacted_pages_with_keys.insert(page_index);
                }
                let mut byte_limit_hit = false;
                for entry in entries {
                    if let Some(text) = entry.text {
                        let text = Zeroizing::new(text);
                        if collector.push_text(&text).is_err() {
                            unchecked = true;
                            byte_limit_hit = true;
                            break;
                        }
                    }
                }
                if byte_limit_hit {
                    break;
                }
            }
            Err(_) => {
                unchecked = true;
            }
        }
    }

    // 4. Collect alternate-text strings from all structure elements under `/StructTreeRoot /K`
    //    and `/StructTreeRoot /ParentTree`.
    if collect_struct_tree_alt_text(doc, limits, &mut collector) {
        unchecked = true;
    }

    let redacted_pages_with_property_keys =
        u32::try_from(redacted_pages_with_keys.len()).unwrap_or(u32::MAX);

    Ok(AltTextScan {
        text: collector.text,
        redacted_pages_with_property_keys,
        unchecked,
    })
}

fn collect_struct_tree_alt_text(
    doc: &MuPdfDocument,
    limits: Limits,
    collector: &mut AltTextCollector,
) -> bool {
    let Ok(catalog) = doc.catalog() else {
        return true;
    };
    let struct_root = match catalog.get_dict("StructTreeRoot") {
        Ok(Some(root)) => root,
        Ok(None) => return false,
        Err(_) => return true,
    };
    match struct_root.is_dict() {
        Ok(true) => {}
        Ok(false) => return false,
        Err(_) => return true,
    }

    let mut unchecked = false;
    let mut visited_elems = HashSet::new();
    let mut struct_nodes = 0usize;
    let mut struct_items = 0usize;

    // Walk `/StructTreeRoot /K` downward through the structure tree.
    let mut initial_roots = Vec::new();
    match struct_root.get_dict("K") {
        Ok(Some(k)) => match (k.is_array(), k.is_dict()) {
            (Ok(true), _) => match k.array_iter() {
                Ok(iter) => {
                    for item in iter {
                        struct_items = struct_items.saturating_add(1);
                        if struct_items > limits.max_struct_tree_items {
                            unchecked = true;
                            break;
                        }
                        match item {
                            Ok(elem) => {
                                if matches!(elem.is_dict(), Ok(true)) {
                                    initial_roots.push(elem);
                                }
                            }
                            Err(_) => {
                                unchecked = true;
                                break;
                            }
                        }
                    }
                }
                Err(_) => unchecked = true,
            },
            (Ok(false), Ok(true)) => {
                struct_items = struct_items.saturating_add(1);
                if struct_items > limits.max_struct_tree_items {
                    unchecked = true;
                } else {
                    initial_roots.push(k);
                }
            }
            (Ok(false), Ok(false)) => {}
            _ => unchecked = true,
        },
        Ok(None) => {}
        Err(_) => unchecked = true,
    }

    if walk_struct_elems(
        initial_roots,
        limits,
        &mut visited_elems,
        &mut struct_nodes,
        &mut struct_items,
        collector,
    )
    .is_err()
    {
        unchecked = true;
    }

    // Also walk every value in `/StructTreeRoot /ParentTree` so structure elements reachable only
    // via `/ParentTree` (not under `/StructTreeRoot /K`) are read as well.
    let mut action = ParentTreeAction::Collect {
        visited_elems: &mut visited_elems,
        struct_nodes: &mut struct_nodes,
        struct_items: &mut struct_items,
        collector,
    };
    if walk_parent_tree(doc, None, limits, &mut action).is_err() {
        unchecked = true;
    }

    unchecked
}

fn walk_struct_elems(
    roots: Vec<PdfObject>,
    limits: Limits,
    visited_elems: &mut HashSet<i32>,
    struct_nodes: &mut usize,
    struct_items: &mut usize,
    collector: &mut AltTextCollector,
) -> Result<(), EngineError> {
    let mut stack: Vec<(PdfObject, usize)> = roots.into_iter().map(|elem| (elem, 0)).collect();
    while let Some((elem, depth)) = stack.pop() {
        *struct_nodes = struct_nodes.saturating_add(1);
        if *struct_nodes > limits.max_struct_tree_nodes {
            return Err(EngineError::TooComplex);
        }
        if let Some(num) = indirect_num(&elem)?
            && !visited_elems.insert(num)
        {
            continue;
        }
        if depth > limits.max_struct_tree_depth {
            return Err(EngineError::TooComplex);
        }
        if !elem.is_dict()? || is_mcr_or_objr(&elem)? {
            continue;
        }
        for &key in STRUCT_ELEM_ALT_KEYS {
            if let Some(obj) = elem.get_dict(key)?
                && obj.is_string()?
            {
                let text = Zeroizing::new(obj.as_string()?);
                collector.push_text(&text)?;
            }
        }
        if let Some(k) = elem.get_dict("K")? {
            if k.is_array()? {
                for item in k.array_iter()? {
                    *struct_items = struct_items.saturating_add(1);
                    if *struct_items > limits.max_struct_tree_items {
                        return Err(EngineError::TooComplex);
                    }
                    let child = item?;
                    if child.is_dict()? && !is_mcr_or_objr(&child)? {
                        stack.push((child, depth + 1));
                    }
                }
            } else if k.is_dict()? {
                *struct_items = struct_items.saturating_add(1);
                if *struct_items > limits.max_struct_tree_items {
                    return Err(EngineError::TooComplex);
                }
                if !is_mcr_or_objr(&k)? {
                    stack.push((k, depth + 1));
                }
            }
        }
    }
    Ok(())
}

fn is_mcr_or_objr(obj: &PdfObject) -> Result<bool, mupdf::Error> {
    Ok(match obj.get_dict("Type")? {
        Some(ty) if ty.is_name()? => matches!(ty.as_name()?.as_slice(), b"MCR" | b"OBJR"),
        _ => false,
    })
}

enum ParentTreeAction<'a> {
    CheckOnly,
    Strip {
        visited_elems: HashSet<i32>,
    },
    Collect {
        visited_elems: &'a mut HashSet<i32>,
        struct_nodes: &'a mut usize,
        struct_items: &'a mut usize,
        collector: &'a mut AltTextCollector,
    },
}

fn walk_parent_tree(
    doc: &MuPdfDocument,
    target_keys: Option<&HashSet<i32>>,
    limits: Limits,
    action: &mut ParentTreeAction<'_>,
) -> Result<(), EngineError> {
    if let Some(keys) = target_keys
        && keys.is_empty()
    {
        return Ok(());
    }
    let Some(struct_root) = doc.catalog()?.get_dict("StructTreeRoot")? else {
        return Ok(());
    };
    let Some(parent_tree) = struct_root.get_dict("ParentTree")? else {
        return Ok(());
    };

    let mut visited_nodes = HashSet::new();
    let mut total_nodes = 0usize;
    let mut total_items = 0usize;
    let mut stack = vec![(parent_tree, 0usize)];

    while let Some((node, depth)) = stack.pop() {
        total_nodes = total_nodes.saturating_add(1);
        if total_nodes > limits.max_parent_tree_nodes {
            return Err(EngineError::TooComplex);
        }
        if let Some(num) = indirect_num(&node)?
            && !visited_nodes.insert(num)
        {
            continue;
        }
        if depth > limits.max_parent_tree_depth {
            return Err(EngineError::TooComplex);
        }
        if !node.is_dict()? {
            continue;
        }

        if let Some(kids) = node.get_dict("Kids")?
            && kids.is_array()?
        {
            for kid in kids.array_iter()? {
                total_items = total_items.saturating_add(1);
                if total_items > limits.max_parent_tree_items {
                    return Err(EngineError::TooComplex);
                }
                stack.push((kid?, depth + 1));
            }
        }

        if let Some(nums) = node.get_dict("Nums")?
            && nums.is_array()?
        {
            let mut iter = nums.array_iter()?;
            while let Some(key_res) = iter.next() {
                total_items = total_items.saturating_add(2);
                if total_items > limits.max_parent_tree_items {
                    return Err(EngineError::TooComplex);
                }
                let Some(val_res) = iter.next() else {
                    break;
                };
                let key = key_res?;
                let val = val_res?;
                if let Some(keys) = target_keys
                    && (!key.is_int()? || !keys.contains(&key.as_int()?))
                {
                    continue;
                }
                if val.is_array()? {
                    for item in val.array_iter()? {
                        total_items = total_items.saturating_add(1);
                        if total_items > limits.max_parent_tree_items {
                            return Err(EngineError::TooComplex);
                        }
                        handle_parent_tree_elem(item?, limits, action)?;
                    }
                } else {
                    handle_parent_tree_elem(val, limits, action)?;
                }
            }
        }
    }
    Ok(())
}

fn handle_parent_tree_elem(
    mut elem: PdfObject,
    limits: Limits,
    action: &mut ParentTreeAction<'_>,
) -> Result<(), EngineError> {
    match action {
        ParentTreeAction::CheckOnly => Ok(()),
        ParentTreeAction::Strip { visited_elems } => {
            strip_struct_elem(&mut elem, visited_elems)?;
            Ok(())
        }
        ParentTreeAction::Collect {
            visited_elems,
            struct_nodes,
            struct_items,
            collector,
        } => {
            if !elem.is_dict()? {
                return Ok(());
            }
            if let Some(num) = indirect_num(&elem)?
                && visited_elems.contains(&num)
            {
                return Ok(());
            }
            walk_struct_elems(
                vec![elem],
                limits,
                visited_elems,
                struct_nodes,
                struct_items,
                collector,
            )
        }
    }
}

fn strip_struct_elem(elem: &mut PdfObject, visited: &mut HashSet<i32>) -> Result<(), mupdf::Error> {
    if let Some(num) = indirect_num(elem)?
        && !visited.insert(num)
    {
        return Ok(());
    }
    if elem.is_dict()? {
        for &key in STRUCT_ELEM_ALT_KEYS {
            elem.dict_delete(key)?;
        }
    }
    Ok(())
}

/// Reads the `/ActualText`, `/Alt` and `/E` left in the inline property lists of `BDC` and `DP`
/// (`/Span <</ActualText (...)>> BDC`) on page `page_index`: in its content and in the Form
/// XObjects it draws, which is the content the redaction rewrites without them. Named property
/// lists are [`ResourceWalk`]'s. Nothing in the document changes. Called by [`collect_alt_text`]
/// during the post-save check (B2-20).
///
/// Fails closed with [`EngineError::TooComplex`] rather than return a list that may be short:
/// forms nested deeper than [`MAX_RESOURCE_DEPTH`] or entered more than [`MAX_RESOURCE_NODES`]
/// times, more than [`MAX_INLINE_ALT_TEXTS`] found, or content MuPDF skipped as unreadable.
// `fz_error_type` is `c_int` with MSVC but may be `c_uint` elsewhere (as in `serve.rs`).
#[allow(clippy::unnecessary_cast)]
pub(super) fn inline_alt_text(
    doc: &MuPdfDocument,
    page_index: u32,
) -> Result<Vec<InlineMarkedContentAltText>, EngineError> {
    let index = i32::try_from(page_index).map_err(|_| EngineError::PageOutOfRange(page_index))?;
    let page = doc.load_pdf_page(index)?;
    let scan = match page.inline_marked_content_alt_text(INLINE_LIMITS) {
        Ok(scan) => scan,
        Err(mupdf::Error::MuPdf(error)) if error.code == mupdf_sys::FZ_ERROR_LIMIT as i32 => {
            return Err(EngineError::TooComplex);
        }
        Err(error) => return Err(error.into()),
    };
    if scan.content_errors > 0 {
        return Err(EngineError::TooComplex);
    }
    Ok(scan.entries)
}

fn indirect_num(obj: &PdfObject) -> Result<Option<i32>, mupdf::Error> {
    if obj.is_indirect()? {
        let num = obj.as_indirect()?;
        if num > 0 {
            return Ok(Some(num));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use ipc_contract::types::Rect;
    use mupdf::pdf::{MarkedContentAltTextKey, PdfDocument as MuPdfDocument};

    use super::{
        DEFAULT_LIMITS, Limits, MAX_RESOURCE_DEPTH, Mode, ParentTreeAction, ResourceWalk,
        check_alt_text_limits_with, collect_alt_text, collect_alt_text_with, inline_alt_text,
        walk_parent_tree,
    };
    use crate::engine::redaction::count_removed_text_matches;
    use crate::engine::{EngineError, PdfDocument};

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

    #[test]
    fn strip_mode_also_fails_closed_when_limits_are_exceeded() {
        let bytes = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Properties << /MC0 5 0 R /MC1 5 0 R /MC2 5 0 R >> >> /StructParents 0 >>"
                .into(),
            "<< /Length 0 >>\nstream\n\nendstream".into(),
            "<< /MCID 0 /ActualText (SECRET) >>".into(),
            "<< /Type /StructTreeRoot /K [7 0 R] /ParentTree 8 0 R >>".into(),
            "<< /Type /StructElem /S /Span /P 6 0 R /Pg 3 0 R /K 0 /Alt (SECRET) >>".into(),
            "<< /Kids [9 0 R] >>".into(),
            "<< /Nums [0 [7 0 R]] >>".into(),
        ]);

        // Resource node limit fails closed in both CheckOnly and Strip modes.
        let tight_resources = Limits {
            max_resource_nodes: 2,
            ..DEFAULT_LIMITS
        };
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");
        assert!(matches!(
            check_alt_text_limits_with(&doc, &[0], tight_resources),
            Err(EngineError::TooComplex)
        ));
        let mut walk = ResourceWalk::default();
        let mut sp = HashSet::new();
        let mut strip_mode = Mode::Strip;
        assert!(matches!(
            walk.walk_page(&doc, 0, Some(&mut sp), tight_resources, &mut strip_mode),
            Err(EngineError::TooComplex)
        ));

        // ParentTree node and item limits fail closed in both CheckOnly and Strip modes.
        let tight_pt_nodes = Limits {
            max_parent_tree_nodes: 1,
            ..DEFAULT_LIMITS
        };
        let keys = HashSet::from([0]);
        assert!(matches!(
            walk_parent_tree(
                &doc,
                Some(&keys),
                tight_pt_nodes,
                &mut ParentTreeAction::CheckOnly
            ),
            Err(EngineError::TooComplex)
        ));
        assert!(matches!(
            walk_parent_tree(
                &doc,
                Some(&keys),
                tight_pt_nodes,
                &mut ParentTreeAction::Strip {
                    visited_elems: HashSet::new(),
                }
            ),
            Err(EngineError::TooComplex)
        ));

        let tight_pt_items = Limits {
            max_parent_tree_items: 2,
            ..DEFAULT_LIMITS
        };
        assert!(matches!(
            walk_parent_tree(
                &doc,
                Some(&keys),
                tight_pt_items,
                &mut ParentTreeAction::CheckOnly
            ),
            Err(EngineError::TooComplex)
        ));
        assert!(matches!(
            walk_parent_tree(
                &doc,
                Some(&keys),
                tight_pt_items,
                &mut ParentTreeAction::Strip {
                    visited_elems: HashSet::new(),
                }
            ),
            Err(EngineError::TooComplex)
        ));
    }

    #[test]
    fn redacted_page_with_remaining_property_alt_key_counts_as_one_place() {
        // Hand-crafted PDF (not passed through apply_redactions) where a redacted page's named
        // `/Properties` still has `/Alt`, even with an unrelated/empty value.
        let bytes = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Properties << /MC0 5 0 R /MC1 6 0 R >> >> >>"
                .into(),
            "<< /Length 0 >>\nstream\n\nendstream".into(),
            "<< /MCID 0 /Alt (unrelated description) >>".into(),
            "<< /MCID 1 /ActualText () >>".into(),
        ]);
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");
        let scan = collect_alt_text(&doc, 1, &[0]).expect("collect");
        assert_eq!(scan.redacted_pages_with_property_keys, 1);
        assert!(!scan.unchecked);

        // When page 0 is not listed as redacted, its property keys are not counted as leftover
        // redacted-page keys (only their text is collected).
        let unredacted = collect_alt_text(&doc, 1, &[]).expect("collect");
        assert_eq!(unredacted.redacted_pages_with_property_keys, 0);
        assert!(unredacted.text.contains("unrelated description"));
    }

    #[test]
    fn struct_tree_limits_set_unchecked_without_failing() {
        // Three nested structure elements: Elem 1 -> Elem 2 -> Elem 3.
        let bytes = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 5 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".into(),
            "<< /Length 0 >>\nstream\n\nendstream".into(),
            "<< /Type /StructTreeRoot /K [6 0 R] >>".into(),
            "<< /Type /StructElem /S /Sect /P 5 0 R /K [7 0 R] /Alt (FIRST-SECRET) >>".into(),
            "<< /Type /StructElem /S /P /P 6 0 R /K [8 0 R] /Alt (SECOND-SECRET) >>".into(),
            "<< /Type /StructElem /S /Span /P 7 0 R /K 0 /Alt (THIRD-SECRET) >>".into(),
        ]);
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");

        // Node limit exceeded: unchecked is true, and already-collected text is kept.
        let tight_nodes = Limits {
            max_struct_tree_nodes: 2,
            ..DEFAULT_LIMITS
        };
        let scan = collect_alt_text_with(&doc, 1, &[], tight_nodes).expect("collect");
        assert!(scan.unchecked, "exceeding struct node limit sets unchecked");
        assert!(
            scan.text.contains("FIRST-SECRET"),
            "text collected before limit is preserved: {:?}",
            scan.text.as_str()
        );

        // Depth limit exceeded: unchecked is true, and text collected at shallower depths is kept.
        let tight_depth = Limits {
            max_struct_tree_depth: 1,
            ..DEFAULT_LIMITS
        };
        let scan = collect_alt_text_with(&doc, 1, &[], tight_depth).expect("collect");
        assert!(
            scan.unchecked,
            "exceeding struct depth limit sets unchecked"
        );
        assert!(scan.text.contains("FIRST-SECRET"));
        assert!(scan.text.contains("SECOND-SECRET"));

        // Byte limit exceeded: unchecked is true, and earlier text is kept.
        let tight_bytes = Limits {
            max_alt_text_bytes: 16,
            ..DEFAULT_LIMITS
        };
        let scan = collect_alt_text_with(&doc, 1, &[], tight_bytes).expect("collect");
        assert!(scan.unchecked, "exceeding byte limit sets unchecked");
        assert!(scan.text.contains("FIRST-SECRET"));

        // Resource node limit and ParentTree node limit also set unchecked without failing.
        let prop_pt_bytes = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Properties << /MC0 5 0 R /MC1 5 0 R /MC2 5 0 R >> >> /StructParents 0 >>"
                .into(),
            "<< /Length 0 >>\nstream\n\nendstream".into(),
            "<< /MCID 0 /ActualText (PROP-SECRET) >>".into(),
            "<< /Type /StructTreeRoot /K [] /ParentTree 7 0 R >>".into(),
            "<< /Kids [8 0 R] >>".into(),
            "<< /Nums [0 [9 0 R]] >>".into(),
            "<< /Type /StructElem /S /Span /P 6 0 R /Pg 3 0 R /K 0 /Alt (PT-SECRET) >>".into(),
        ]);
        let prop_pt_doc = MuPdfDocument::from_bytes(&prop_pt_bytes).expect("open");
        let tight_res = Limits {
            max_resource_nodes: 2,
            ..DEFAULT_LIMITS
        };
        let scan = collect_alt_text_with(&prop_pt_doc, 1, &[], tight_res).expect("collect");
        assert!(
            scan.unchecked,
            "exceeding resource node limit sets unchecked"
        );
        // Structure tree is still walked even when resource walk hits its limit.
        assert!(scan.text.contains("PT-SECRET"));

        let tight_pt = Limits {
            max_parent_tree_nodes: 1,
            ..DEFAULT_LIMITS
        };
        let scan = collect_alt_text_with(&prop_pt_doc, 1, &[], tight_pt).expect("collect");
        assert!(
            scan.unchecked,
            "exceeding ParentTree node limit sets unchecked"
        );
        assert!(scan.text.contains("PROP-SECRET"));
    }

    #[test]
    fn cyclic_struct_tree_k_pointing_to_ancestor_terminates() {
        // Elem 6 -> Elem 7 -> Elem 6 (cycle back to ancestor).
        let bytes = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 5 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".into(),
            "<< /Length 0 >>\nstream\n\nendstream".into(),
            "<< /Type /StructTreeRoot /K [6 0 R] >>".into(),
            "<< /Type /StructElem /S /Sect /P 5 0 R /K [7 0 R] /Alt (ANCESTOR-ALT) >>".into(),
            "<< /Type /StructElem /S /Span /P 6 0 R /K [6 0 R] /ActualText (CHILD-ACTUAL) >>"
                .into(),
        ]);
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");
        let scan = collect_alt_text(&doc, 1, &[]).expect("collect");
        assert!(!scan.unchecked);
        assert!(scan.text.contains("ANCESTOR-ALT"));
        assert!(scan.text.contains("CHILD-ACTUAL"));
    }

    fn stream(dict: &str, content: &str) -> String {
        format!(
            "<< {dict} /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        )
    }

    /// A Letter page with `content`, Helvetica as `/F1` (object 5), `resources`, and `more` as
    /// objects 6, 7, ...
    fn page_pdf(content: &str, resources: &str, more: &[String]) -> Vec<u8> {
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
                 /Resources << /Font << /F1 5 0 R >> {resources} >> >>"
            ),
            stream("", content),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        objects.extend_from_slice(more);
        pdf(&objects)
    }

    fn form(content: &str, resources: &str) -> String {
        stream(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << {resources} >>"
            ),
            content,
        )
    }

    /// `depth` forms, each drawing the next; the last has one inline `/Alt`.
    fn nested_forms_pdf(depth: usize) -> Vec<u8> {
        let forms: Vec<String> = (0..depth)
            .map(|level| {
                if level + 1 < depth {
                    form(
                        "q /Next Do Q",
                        &format!("/XObject << /Next {} 0 R >>", 7 + level),
                    )
                } else {
                    form("/Span << /Alt (DEEP-SECRET) >> DP", "")
                }
            })
            .collect();
        page_pdf("q /Fm1 Do Q", "/XObject << /Fm1 6 0 R >>", &forms)
    }

    fn read(doc: &PdfDocument) -> Vec<(MarkedContentAltTextKey, Option<String>, u32)> {
        inline_alt_text(&doc.doc, 0)
            .expect("read")
            .into_iter()
            .map(|found| (found.key, found.text, found.form_depth))
            .collect()
    }

    /// What the reader finds before applying the areas, and that nothing of it is left after:
    /// the redaction and the reader cover the same content. A named property list is neither the
    /// reader's nor the content filter's (it is [`ResourceWalk`]'s).
    #[test]
    fn inline_alt_text_is_read_before_applying_and_none_is_left_after() {
        let content = "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
             /Span << /MCID 0 /ActualText (PAGE-SECRET) /Lang (en) >> BDC \
             BT /F1 18 Tf 72 650 Td (Covered words) Tj ET EMC\n\
             /Span /MC0 BDC EMC\n\
             q /Fm1 Do Q\n";
        let bytes = page_pdf(
            content,
            "/Properties << /MC0 6 0 R >> /XObject << /Fm1 7 0 R >>",
            &[
                "<< /ActualText (NAMED-SECRET) >>".to_owned(),
                form("/Span << /MCID 1 /Alt (FORM-SECRET) >> DP", ""),
            ],
        );
        let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert_eq!(
            read(&doc),
            vec![
                (
                    MarkedContentAltTextKey::ActualText,
                    Some("PAGE-SECRET".to_owned()),
                    0
                ),
                (
                    MarkedContentAltTextKey::Alt,
                    Some("FORM-SECRET".to_owned()),
                    1
                ),
            ]
        );

        doc.add_redaction(
            0,
            Rect {
                x0: 60.0,
                y0: 120.0,
                x1: 330.0,
                y1: 150.0,
            },
        )
        .expect("mark");
        doc.apply_redactions().expect("apply");
        assert!(read(&doc).is_empty());
    }

    #[test]
    fn inline_alt_text_fails_closed_past_its_limits_and_on_unreadable_content() {
        let at_limit =
            PdfDocument::from_bytes(&nested_forms_pdf(MAX_RESOURCE_DEPTH)).expect("open");
        let depth = u32::try_from(MAX_RESOURCE_DEPTH).expect("depth");
        assert_eq!(
            read(&at_limit),
            vec![(
                MarkedContentAltTextKey::Alt,
                Some("DEEP-SECRET".to_owned()),
                depth
            )]
        );

        let too_deep =
            PdfDocument::from_bytes(&nested_forms_pdf(MAX_RESOURCE_DEPTH + 1)).expect("open");
        assert!(matches!(
            inline_alt_text(&too_deep.doc, 0),
            Err(EngineError::TooComplex)
        ));

        // `/Missing` is not in the resources: MuPDF skips it, so what follows may not be all.
        let unreadable = PdfDocument::from_bytes(&page_pdf(
            "/Missing Do /Span << /Alt (AFTER) >> DP",
            "",
            &[],
        ))
        .expect("open");
        assert!(matches!(
            inline_alt_text(&unreadable.doc, 0),
            Err(EngineError::TooComplex)
        ));
    }

    fn multi_page_pdf(page_contents: &[&str]) -> Vec<u8> {
        let count = page_contents.len();
        let font_num = 3 + 2 * count;
        let kids = (0..count)
            .map(|i| format!("{} 0 R", 3 + i))
            .collect::<Vec<_>>()
            .join(" ");
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>"),
        ];
        for i in 0..count {
            let content_num = 3 + count + i;
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_num} 0 R \
                 /Resources << /Font << /F1 {font_num} 0 R >> >> >>"
            ));
        }
        for content in page_contents {
            objects.push(stream("", content));
        }
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
        pdf(&objects)
    }

    #[test]
    fn page_two_inline_actual_text_is_collected_and_matched() {
        let bytes = multi_page_pdf(&[
            "BT /F1 18 Tf 72 700 Td (Page one public) Tj ET\n",
            "BT /F1 18 Tf 72 700 Td (Page two public) Tj ET\n\
             /Span << /MCID 0 /ActualText (INLINE-SECRET-99) >> BDC \
             0.1 0.3 0.9 rg 280 630 60 30 re f EMC\n",
        ]);
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");
        let scan = collect_alt_text(&doc, 2, &[0]).expect("collect");
        assert!(!scan.unchecked);
        assert_eq!(scan.redacted_pages_with_property_keys, 0);
        assert_eq!(
            count_removed_text_matches(&scan.text, &["INLINE-SECRET-99"]),
            1,
            "inline /ActualText on unredacted page 2 must match removed text: {:?}",
            scan.text.as_str()
        );
    }

    #[test]
    fn redacted_page_with_remaining_inline_alt_key_counts_as_one_place() {
        // Unrelated inline `/Alt` left on a redacted page counts as 1 place.
        let bytes = page_pdf(
            "/Span << /MCID 0 /Alt (unrelated inline description) >> BDC \
             0.1 0.3 0.9 rg 280 630 60 30 re f EMC\n",
            "",
            &[],
        );
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");
        let scan = collect_alt_text(&doc, 1, &[0]).expect("collect");
        assert!(!scan.unchecked);
        assert_eq!(scan.redacted_pages_with_property_keys, 1);
        assert_eq!(
            count_removed_text_matches(&scan.text, &["DIFFERENT-SECRET"]),
            0
        );

        // Non-string inline `/Alt` (entry.text is None) on a redacted page still counts as 1 place.
        let non_string_bytes = page_pdf("/Span << /Alt 42 >> DP\n", "", &[]);
        let non_string_doc = MuPdfDocument::from_bytes(&non_string_bytes).expect("open");
        let non_string_scan = collect_alt_text(&non_string_doc, 1, &[0]).expect("collect");
        assert!(!non_string_scan.unchecked);
        assert_eq!(non_string_scan.redacted_pages_with_property_keys, 1);

        // A redacted page with BOTH a remaining named `/Properties` key and a remaining inline
        // `BDC` key still counts as 1 place (deduplicated per page).
        let both_bytes = page_pdf(
            "/Span << /MCID 0 /Alt (inline alt) >> BDC EMC\n/Span /MC0 BDC EMC\n",
            "/Properties << /MC0 6 0 R >>",
            &["<< /MCID 1 /ActualText (named actual) >>".to_owned()],
        );
        let both_doc = MuPdfDocument::from_bytes(&both_bytes).expect("open");
        let both_scan = collect_alt_text(&both_doc, 1, &[0]).expect("collect");
        assert!(!both_scan.unchecked);
        assert_eq!(both_scan.redacted_pages_with_property_keys, 1);
    }

    #[test]
    fn inline_syntax_error_on_page_two_sets_unchecked_and_still_reads_page_three() {
        let bytes = multi_page_pdf(&[
            "BT /F1 18 Tf 72 700 Td (Page one clean) Tj ET\n",
            // Unclosed dictionary `<<` causes a content-stream syntax error on page 2.
            "/Span << /MCID 0 /Alt (BROKEN\n",
            "BT /F1 18 Tf 72 700 Td (Page three clean) Tj ET\n\
             /Span << /MCID 0 /ActualText (PAGE3-SECRET-77) >> BDC \
             0.1 0.3 0.9 rg 280 630 60 30 re f EMC\n",
        ]);
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");
        let scan = collect_alt_text(&doc, 3, &[0]).expect("collect");
        assert!(
            scan.unchecked,
            "syntax error on page 2 must mark scan unchecked"
        );
        assert_eq!(scan.redacted_pages_with_property_keys, 0);
        assert_eq!(
            count_removed_text_matches(&scan.text, &["PAGE3-SECRET-77"]),
            1,
            "reading must continue after page 2 error and collect page 3 inline alt text: {:?}",
            scan.text.as_str()
        );
    }

    #[test]
    fn inline_alt_text_byte_limit_sets_unchecked_and_stops() {
        let bytes = multi_page_pdf(&[
            "/Span << /ActualText (FIRST-INLINE-SECRET) >> DP\n",
            "/Span << /ActualText (SECOND-INLINE-SECRET) >> DP\n",
        ]);
        let doc = MuPdfDocument::from_bytes(&bytes).expect("open");
        let tight_bytes = Limits {
            max_alt_text_bytes: 20,
            ..DEFAULT_LIMITS
        };
        let scan = collect_alt_text_with(&doc, 2, &[], tight_bytes).expect("collect");
        assert!(scan.unchecked);
        assert!(scan.text.contains("FIRST-INLINE-SECRET"));
        assert!(!scan.text.contains("SECOND-INLINE-SECRET"));
    }
}
