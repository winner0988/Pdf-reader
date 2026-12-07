//! Strips alternate text (`/ActualText`, `/Alt`, `/E`, `/T`) from PDF objects on redacted pages
//! (ADR 0038, Issue #803).
//!
//! Two object-level places carry alternate text on a redacted page:
//! 1. Named property lists in `/Resources /Properties` of the page itself, every ancestor `/Pages`
//!    node along its `/Parent` chain (inherited `/Resources`), and every Form XObject drawn by
//!    those resources (recursively): `/ActualText`, `/Alt`, and `/E` are deleted while every other
//!    key (`/MCID`, `/Lang`, `/OC` and its OCG) stays untouched.
//! 2. Structure elements in `/StructTreeRoot /ParentTree` (walking both `/Kids` and `/Nums`)
//!    referenced by `/StructParents` of the page and its Form XObjects: `/ActualText`, `/Alt`,
//!    `/E`, and `/T` are deleted while `/K`, `/P`, `/S`, and element count stay unchanged
//!    (ADR 0038 option S1).
//!
//! Inline marked-content dictionaries (`BDC` / `DP` directly in content streams) are handled
//! separately in MuPDF's content filter.
//!
//! Every traversal bound fails closed with [`EngineError::TooComplex`]: callers pre-check all
//! marked pages before mutating any page so hitting a limit leaves the document unchanged, and the
//! post-redaction strip enforces the same bounds and never truncates silently.

use std::collections::HashSet;

use mupdf::pdf::{PdfDocument as MuPdfDocument, PdfObject};

use super::{EngineError, MAX_PAGE_TREE_DEPTH};

/// Maximum Form XObject nesting depth walked from a page's `/Resources`.
pub(super) const MAX_RESOURCE_DEPTH: usize = 32;
/// Maximum number of resource dictionaries, `/Properties` entries, and `/XObject` entries visited
/// across all redacted pages of one apply operation.
pub(super) const MAX_RESOURCE_NODES: usize = 10_000;
/// Maximum depth of `/StructTreeRoot /ParentTree`.
pub(super) const MAX_PARENT_TREE_DEPTH: usize = 64;
/// Maximum number of number-tree nodes visited in `/StructTreeRoot /ParentTree`.
pub(super) const MAX_PARENT_TREE_NODES: usize = 100_000;
/// Maximum number of `/Kids`, `/Nums`, and MCID array entries inspected in `/ParentTree`.
pub(super) const MAX_PARENT_TREE_ITEMS: usize = 1_000_000;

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
}

const DEFAULT_LIMITS: Limits = Limits {
    max_parent_depth: MAX_PAGE_TREE_DEPTH,
    max_resource_depth: MAX_RESOURCE_DEPTH,
    max_resource_nodes: MAX_RESOURCE_NODES,
    max_parent_tree_depth: MAX_PARENT_TREE_DEPTH,
    max_parent_tree_nodes: MAX_PARENT_TREE_NODES,
    max_parent_tree_items: MAX_PARENT_TREE_ITEMS,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    CheckOnly,
    Strip,
}

/// Shared state for walking `/Resources` and Form XObjects across the redacted pages of one apply
/// operation so indirect objects are visited once and one total node budget bounds the whole pass.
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
        self.walk_page(doc, page_index, struct_parents, DEFAULT_LIMITS, Mode::Strip)
    }

    fn walk_page(
        &mut self,
        doc: &MuPdfDocument,
        page_index: u32,
        struct_parents: &mut HashSet<i32>,
        limits: Limits,
        mode: Mode,
    ) -> Result<(), EngineError> {
        let index =
            i32::try_from(page_index).map_err(|_| EngineError::PageOutOfRange(page_index))?;
        let page = doc.load_pdf_page(index)?;
        let page_obj = page.object();

        if let Some(sp) = page_obj.get_dict("StructParents")?
            && sp.is_int()?
        {
            struct_parents.insert(sp.as_int()?);
        }

        let mut stack: Vec<(PdfObject, usize)> = Vec::new();
        if let Some(resources) = page_obj.get_dict("Resources")? {
            stack.push((resources, 0));
        }

        // Also walk inherited `/Resources` along the `/Parent` chain so shared `/Pages /Resources`
        // dictionaries are checked and stripped even after `pdf_redact_page` materializes a
        // page-local `/Resources` dictionary.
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
                        if mode == Mode::Strip && value.is_dict()? {
                            for &key in PROPERTY_ALT_KEYS {
                                value.dict_delete(key)?;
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
                    {
                        struct_parents.insert(sp.as_int()?);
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
    for &page_index in marked_pages {
        walk.walk_page(
            doc,
            page_index,
            &mut struct_parents,
            limits,
            Mode::CheckOnly,
        )?;
    }
    walk_parent_tree(doc, &struct_parents, limits, Mode::CheckOnly)?;
    Ok(struct_parents)
}

/// Strips `/ActualText`, `/Alt`, `/E`, `/T` from every structure element whose key in
/// `/StructTreeRoot /ParentTree` is in `struct_parents`. Fails closed with
/// [`EngineError::TooComplex`] if any bound is exceeded.
pub(super) fn strip_parent_tree(
    doc: &MuPdfDocument,
    struct_parents: &HashSet<i32>,
) -> Result<(), EngineError> {
    walk_parent_tree(doc, struct_parents, DEFAULT_LIMITS, Mode::Strip)
}

fn walk_parent_tree(
    doc: &MuPdfDocument,
    target_keys: &HashSet<i32>,
    limits: Limits,
    mode: Mode,
) -> Result<(), EngineError> {
    if target_keys.is_empty() {
        return Ok(());
    }
    let Some(struct_root) = doc.catalog()?.get_dict("StructTreeRoot")? else {
        return Ok(());
    };
    let Some(parent_tree) = struct_root.get_dict("ParentTree")? else {
        return Ok(());
    };

    let mut visited_nodes = HashSet::new();
    let mut visited_elems = HashSet::new();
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
                if !key.is_int()? || !target_keys.contains(&key.as_int()?) {
                    continue;
                }
                if val.is_array()? {
                    for item in val.array_iter()? {
                        total_items = total_items.saturating_add(1);
                        if total_items > limits.max_parent_tree_items {
                            return Err(EngineError::TooComplex);
                        }
                        let mut elem = item?;
                        if mode == Mode::Strip {
                            strip_struct_elem(&mut elem, &mut visited_elems)?;
                        }
                    }
                } else if mode == Mode::Strip {
                    let mut elem = val;
                    strip_struct_elem(&mut elem, &mut visited_elems)?;
                }
            }
        }
    }
    Ok(())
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

    use mupdf::pdf::PdfDocument as MuPdfDocument;

    use super::{
        DEFAULT_LIMITS, Limits, Mode, ResourceWalk, check_alt_text_limits_with, walk_parent_tree,
    };
    use crate::engine::EngineError;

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
        assert!(matches!(
            walk.walk_page(&doc, 0, &mut sp, tight_resources, Mode::Strip),
            Err(EngineError::TooComplex)
        ));

        // ParentTree node and item limits fail closed in both CheckOnly and Strip modes.
        let tight_pt_nodes = Limits {
            max_parent_tree_nodes: 1,
            ..DEFAULT_LIMITS
        };
        let keys = HashSet::from([0]);
        assert!(matches!(
            walk_parent_tree(&doc, &keys, tight_pt_nodes, Mode::CheckOnly),
            Err(EngineError::TooComplex)
        ));
        assert!(matches!(
            walk_parent_tree(&doc, &keys, tight_pt_nodes, Mode::Strip),
            Err(EngineError::TooComplex)
        ));

        let tight_pt_items = Limits {
            max_parent_tree_items: 2,
            ..DEFAULT_LIMITS
        };
        assert!(matches!(
            walk_parent_tree(&doc, &keys, tight_pt_items, Mode::CheckOnly),
            Err(EngineError::TooComplex)
        ));
        assert!(matches!(
            walk_parent_tree(&doc, &keys, tight_pt_items, Mode::Strip),
            Err(EngineError::TooComplex)
        ));
    }
}
