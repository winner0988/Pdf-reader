//! PDF optional content groups (layers, OCG) listing, default-hidden counting, and
//! view-only toggling (B5-05, Issue #442).
//!
//! Uses only `mupdf`'s safe wrappers (`count_layer_config_ui`, `layer_config_ui_info`,
//! `toggle_layer_config_ui`) and safe `PdfObject` inspection; no `unsafe` code.
//!
//! Toggling changes only MuPDF's in-memory OCG state and clears the worker's text cache;
//! the underlying PDF objects are never modified, so saving keeps the file's original defaults.

use std::collections::{HashMap, HashSet};

use ipc_contract::limits::{
    MAX_LAYER_DEPTH, MAX_LAYER_NAME_CHARS, MAX_LAYER_OCG_INSPECT, MAX_LAYERS,
};
use ipc_contract::text::clean_layer_name;
use ipc_contract::types::{LayerEntry, LayerEntryKind, LayersResult};
use mupdf::pdf::{
    Encryption, LayerConfigUiType, PdfDocument as MuPdfDocument, PdfObject, PdfWriteOptions,
};

use super::{EngineError, PdfDocument, write_limited};

/// Default-hidden OCG counts obtained by reading `/OCProperties` directly from the catalog
/// before (or independently of) any in-memory toggle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OcPropertiesSummary {
    /// Default-hidden OCGs across `/OCProperties /OCGs` (both listed and unlisted in `/Order`).
    pub hidden_layer_count: u32,
    /// Default-hidden OCGs that do not appear in `/D /Order`.
    pub unlisted_hidden_count: u32,
    /// True when inspecting `/OCGs`, `/D /ON`, `/D /OFF`, or `/D /Order` hit
    /// `MAX_LAYER_OCG_INSPECT` or `MAX_LAYER_DEPTH`, or stopped on a malformed object.
    pub scan_truncated: bool,
}

impl PdfDocument {
    /// Reads `/OCProperties /OCGs` and `/D` (`/BaseState`, `/ON`, `/OFF`, `/Order`) to count
    /// default-hidden OCGs and unlisted default-hidden OCGs, bounded by `MAX_LAYER_OCG_INSPECT`
    /// and `MAX_LAYER_DEPTH`.
    pub fn oc_properties_summary(&self) -> OcPropertiesSummary {
        inspect_oc_properties(&self.doc, MAX_LAYER_OCG_INSPECT as usize)
    }

    /// Lists the document's layer configuration UI entries (up to `MAX_LAYERS`), cleaning and
    /// bounding each name, plus the count of default-hidden OCGs absent from `/Order`.
    pub fn layers(&self) -> Result<LayersResult, EngineError> {
        let total = self.doc.count_layer_config_ui()?;
        let limit = MAX_LAYERS as usize;
        let count = total.min(limit);
        let truncated = total > limit;

        let mut entries = Vec::with_capacity(count);
        for index in 0..count {
            let info = self.doc.layer_config_ui_info(index)?;
            let kind = match info.kind {
                LayerConfigUiType::Label => LayerEntryKind::Label,
                LayerConfigUiType::Checkbox => LayerEntryKind::Checkbox,
                LayerConfigUiType::Radiobox => LayerEntryKind::Radiobox,
            };
            let name = clean_layer_name(&info.text, MAX_LAYER_NAME_CHARS as usize);
            let depth = info.depth.min(MAX_LAYER_DEPTH);
            let (visible, locked) = match kind {
                LayerEntryKind::Label => (false, true),
                LayerEntryKind::Checkbox | LayerEntryKind::Radiobox => (info.selected, info.locked),
            };
            entries.push(LayerEntry {
                index: index as u32,
                name,
                depth,
                kind,
                visible,
                locked,
            });
        }

        let summary = self.oc_properties_summary();
        Ok(LayersResult {
            entries,
            truncated,
            unlisted_hidden_count: summary.unlisted_hidden_count,
            scan_truncated: summary.scan_truncated,
        })
    }

    /// Toggles layer UI entry `index` in MuPDF's in-memory state only (not an edit), clears the
    /// worker's extracted text cache, and returns the updated layer list.
    pub fn toggle_layer(&mut self, index: u32) -> Result<LayersResult, EngineError> {
        let total = self.doc.count_layer_config_ui()?;
        let allowed = total.min(MAX_LAYERS as usize);
        let idx = usize::try_from(index).unwrap_or(usize::MAX);
        if idx >= allowed {
            return Err(EngineError::InvalidLayerIndex(index));
        }
        self.doc.toggle_layer_config_ui(idx)?;
        self.clear_text_cache();
        self.layers()
    }

    /// Shows and hides the layers as in `before`, the same document opened earlier.
    pub(super) fn show_layers_of(&mut self, before: &Self) -> Result<(), EngineError> {
        let total = self.doc.count_layer_config_ui()?;
        if total != before.doc.count_layer_config_ui()? {
            return Ok(());
        }
        // Shown first: of a group of radio buttons that hides the others. What is left is hidden.
        for shown in [true, false] {
            for index in 0..total.min(MAX_LAYERS as usize) {
                let wanted = before.doc.layer_config_ui_info(index)?;
                if !matches!(wanted.kind, LayerConfigUiType::Label)
                    && wanted.selected == shown
                    && self.doc.layer_config_ui_info(index)?.selected != shown
                {
                    self.doc.toggle_layer_config_ui(index)?;
                }
            }
        }
        self.clear_text_cache();
        Ok(())
    }

    /// Returns an in-memory copy of this document with catalog `/OCProperties` removed, rewritten,
    /// and reopened so MuPDF's structured text extraction sees text in every layer (including
    /// default-hidden, unlisted, locked, radio-group, `/OCMD`, and `/Usage` layers) without
    /// modifying `self` or the user's in-memory layer toggles (Issue #825).
    ///
    /// Returns `Ok(None)` when the document defines no layers (`!self.has_layers()`). Any failure
    /// (including exceeding `MAX_DOCUMENT_BYTES`) is returned as an error rather than falling back
    /// to `self`.
    pub(super) fn without_layers(&self) -> Result<Option<PdfDocument>, EngineError> {
        if !self.has_layers() {
            return Ok(None);
        }
        let mut options = PdfWriteOptions::default();
        options.set_encryption(Encryption::None);

        let mut mem = Vec::new();
        self.before_rewrite()?;
        self.write_open_unencrypted(&mut mem, options)?;
        let copy = PdfDocument::open(&mem, None)?;
        drop(mem);

        copy.doc.catalog()?.dict_delete("OCProperties")?;

        let mut stripped = Vec::new();
        write_limited(&copy.doc, &mut stripped, options)?;
        drop(copy);

        Ok(Some(PdfDocument::open(&stripped, None)?))
    }
}

/// Inspects `/OCProperties` with an explicit item budget `max_items` per array/walk and
/// nesting depth bound `MAX_LAYER_DEPTH`.
pub(crate) fn inspect_oc_properties(doc: &MuPdfDocument, max_items: usize) -> OcPropertiesSummary {
    match inspect_oc_properties_inner(doc, max_items) {
        Ok(summary) => summary,
        Err(_) => OcPropertiesSummary {
            hidden_layer_count: 0,
            unlisted_hidden_count: 0,
            scan_truncated: true,
        },
    }
}

fn inspect_oc_properties_inner(
    doc: &MuPdfDocument,
    max_items: usize,
) -> Result<OcPropertiesSummary, mupdf::Error> {
    let catalog = doc.catalog()?;
    let Some(props) = catalog.get_dict("OCProperties")? else {
        return Ok(OcPropertiesSummary::default());
    };
    if !props.is_dict()? {
        return Ok(OcPropertiesSummary::default());
    }
    let Some(ocgs_obj) = props.get_dict("OCGs")? else {
        return Ok(OcPropertiesSummary::default());
    };
    if !ocgs_obj.is_array()? {
        return Ok(OcPropertiesSummary::default());
    }

    let mut scan_truncated = false;
    let mut ocg_nums: Vec<i32> = Vec::new();
    let mut ocg_seen: HashSet<i32> = HashSet::new();

    for (seen_count, item) in ocgs_obj.array_iter()?.enumerate() {
        if seen_count >= max_items {
            scan_truncated = true;
            break;
        }
        let Ok(item) = item else {
            scan_truncated = true;
            continue;
        };
        if item.is_indirect().unwrap_or(false)
            && let Ok(num) = item.as_indirect()
            && num > 0
            && ocg_seen.insert(num)
        {
            ocg_nums.push(num);
        }
    }

    if ocg_nums.is_empty() {
        return Ok(OcPropertiesSummary {
            hidden_layer_count: 0,
            unlisted_hidden_count: 0,
            scan_truncated,
        });
    }

    let Some(default_cfg) = props.get_dict("D")? else {
        return Ok(OcPropertiesSummary {
            hidden_layer_count: 0,
            unlisted_hidden_count: 0,
            scan_truncated,
        });
    };
    if !default_cfg.is_dict()? {
        return Ok(OcPropertiesSummary {
            hidden_layer_count: 0,
            unlisted_hidden_count: 0,
            scan_truncated,
        });
    }

    // Match MuPDF's `pdf_select_layer_config` (pdf-layer.c):
    // 1. Default every OCG to ON (or OFF if /BaseState is /OFF).
    // 2. Apply /ON array.
    // 3. Apply /OFF array.
    let base_off = default_cfg
        .get_dict("BaseState")?
        .and_then(|obj| {
            if obj.is_name().ok()? {
                Some(obj.as_name().ok()? == b"OFF")
            } else {
                None
            }
        })
        .unwrap_or(false);

    let mut visible: HashMap<i32, bool> = ocg_nums.iter().map(|&n| (n, !base_off)).collect();

    if let Some(on_arr) = default_cfg.get_dict("ON")?
        && on_arr.is_array()?
    {
        apply_state_array(&on_arr, &mut visible, true, max_items, &mut scan_truncated)?;
    }
    if let Some(off_arr) = default_cfg.get_dict("OFF")?
        && off_arr.is_array()?
    {
        apply_state_array(
            &off_arr,
            &mut visible,
            false,
            max_items,
            &mut scan_truncated,
        )?;
    }

    let mut listed: HashSet<i32> = HashSet::new();
    if let Some(order) = default_cfg.get_dict("Order")?
        && order.is_array()?
    {
        collect_listed_ocgs(
            order,
            &visible,
            &mut listed,
            max_items,
            MAX_LAYER_DEPTH as usize,
            &mut scan_truncated,
        )?;
    }

    let mut hidden_layer_count: u32 = 0;
    let mut unlisted_hidden_count: u32 = 0;
    for (&num, &is_visible) in &visible {
        if !is_visible {
            hidden_layer_count = hidden_layer_count.saturating_add(1);
            if !listed.contains(&num) {
                unlisted_hidden_count = unlisted_hidden_count.saturating_add(1);
            }
        }
    }

    Ok(OcPropertiesSummary {
        hidden_layer_count,
        unlisted_hidden_count,
        scan_truncated,
    })
}

fn apply_state_array(
    array: &PdfObject,
    visible: &mut HashMap<i32, bool>,
    state: bool,
    max_items: usize,
    scan_truncated: &mut bool,
) -> Result<(), mupdf::Error> {
    for (seen_count, item) in array.array_iter()?.enumerate() {
        if seen_count >= max_items {
            *scan_truncated = true;
            break;
        }
        let Ok(item) = item else {
            *scan_truncated = true;
            continue;
        };
        if item.is_indirect().unwrap_or(false)
            && let Ok(num) = item.as_indirect()
            && let Some(slot) = visible.get_mut(&num)
        {
            *slot = state;
        }
    }
    Ok(())
}

fn collect_listed_ocgs(
    order: PdfObject,
    known_ocgs: &HashMap<i32, bool>,
    listed: &mut HashSet<i32>,
    max_items: usize,
    max_depth: usize,
    scan_truncated: &mut bool,
) -> Result<(), mupdf::Error> {
    let mut stack: Vec<(PdfObject, usize)> = vec![(order, 0)];
    let mut seen_arrays: HashSet<i32> = HashSet::new();
    let mut visited: usize = 0;

    while let Some((arr, depth)) = stack.pop() {
        if arr.is_indirect().unwrap_or(false)
            && let Ok(num) = arr.as_indirect()
            && !seen_arrays.insert(num)
        {
            continue;
        }
        if !arr.is_array().unwrap_or(false) {
            continue;
        }
        let Ok(iter) = arr.array_iter() else {
            *scan_truncated = true;
            continue;
        };
        for item in iter {
            visited += 1;
            if visited > max_items {
                *scan_truncated = true;
                return Ok(());
            }
            let Ok(item) = item else {
                *scan_truncated = true;
                continue;
            };
            if item.is_array().unwrap_or(false) {
                if depth >= max_depth {
                    *scan_truncated = true;
                } else {
                    stack.push((item, depth + 1));
                }
            } else if item.is_indirect().unwrap_or(false)
                && let Ok(num) = item.as_indirect()
                && known_ocgs.contains_key(&num)
            {
                listed.insert(num);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::engine::PdfDocument;

    #[test]
    fn without_layers_returns_none_for_layerless_document() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/single-page.pdf");
        let bytes = std::fs::read(path).expect("corpus");
        let doc = PdfDocument::open(&bytes, None).expect("open");
        assert!(!doc.has_layers());
        assert!(doc.without_layers().expect("without_layers").is_none());
    }

    #[test]
    fn without_layers_strips_oc_properties_in_reopened_copy_without_mutating_original() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/layers-panel.pdf");
        let bytes = std::fs::read(path).expect("corpus");
        let doc = PdfDocument::open(&bytes, None).expect("open");
        assert!(doc.has_layers());

        let copy = doc
            .without_layers()
            .expect("without_layers")
            .expect("copy for layered doc");
        assert!(!copy.has_layers());
        assert!(doc.has_layers());
    }
}
