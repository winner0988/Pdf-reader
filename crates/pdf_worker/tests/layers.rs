//! Worker integration tests for optional content groups / layers (B5-05, Issue #442)
//! and empirical checks of how MuPDF treats hidden layers during text extraction, search,
//! personal-data scanning, redaction, image export, and OCR rendering.

use std::path::Path;

use ipc_contract::limits::{MAX_LAYER_NAME_CHARS, MAX_LAYER_OCG_INSPECT, MAX_LAYERS};
use ipc_contract::types::{FindPersonalDataQuery, LayerEntryKind, PersonalDataCategory, Rect};
use ipc_contract::validate::Validate;
use pdf_worker::engine::{EngineError, PdfDocument, write_identifier};

fn corpus_bytes(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn open_corpus(name: &str) -> PdfDocument {
    PdfDocument::from_bytes(&corpus_bytes(name)).expect("open corpus pdf")
}

/// RGBA pixel at `(x, y)` (top-left origin) from a `render(0, 1.0, 0)` buffer.
fn pixel_at(doc: &PdfDocument, x: u32, y: u32) -> [u8; 3] {
    let rendered = doc.render(0, 1.0, 0).expect("render");
    let offset = ((y * rendered.width + x) * 4) as usize;
    [
        rendered.rgba[offset],
        rendered.rgba[offset + 1],
        rendered.rgba[offset + 2],
    ]
}

const WHITE: [u8; 3] = [255, 255, 255];

/// Builds a minimal valid PDF with `total_ocgs` OCGs in `/OCGs`, all in `/D /Order`,
/// and `hidden_count` of them placed in `/D /OFF`.
fn build_many_layers_pdf(total_ocgs: usize, hidden_count: usize, omit_order: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");
    let mut offsets: Vec<usize> = vec![0];

    let mut add_obj = |body: &str| -> usize {
        let id = offsets.len();
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        id
    };

    // Reserve IDs: 1 = Catalog, 2 = Pages, 3 = Page, 4 = Contents, 5.. = OCGs
    // Instead build OCGs starting at 5 by writing 1..4 at the end? Simpler: write OCGs first.
    let mut ocg_ids = Vec::with_capacity(total_ocgs);
    for i in 0..total_ocgs {
        let id = add_obj(&format!("<< /Type /OCG /Name (Layer {i}) >>"));
        ocg_ids.push(id);
    }

    let ocgs_str: String = ocg_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    let off_str: String = ocg_ids
        .iter()
        .take(hidden_count)
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    let order_part = if omit_order {
        String::new()
    } else {
        format!(" /Order [{ocgs_str}]")
    };

    let content_id = add_obj("<< /Length 0 >>\nstream\n\nendstream");
    let pages_id = content_id + 2;
    let page_id = add_obj(&format!(
        "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 200 200] /Contents {content_id} 0 R >>"
    ));
    let actual_pages_id = add_obj(&format!(
        "<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"
    ));
    assert_eq!(actual_pages_id, pages_id);

    let catalog_id = add_obj(&format!(
        "<< /Type /Catalog /Pages {pages_id} 0 R /OCProperties << /OCGs [{ocgs_str}] /D << /BaseState /ON /OFF [{off_str}]{order_part} >> >> >>"
    ));

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {catalog_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

#[test]
fn lists_layers_counts_hidden_cleans_controls_and_truncates_names() {
    let doc = open_corpus("benign/layers-panel.pdf");

    let summary = doc.oc_properties_summary();
    assert_eq!(summary.hidden_layer_count, 3);
    assert_eq!(summary.unlisted_hidden_count, 1);
    assert!(!summary.scan_truncated);

    let layers = doc.layers().expect("layers");
    layers.validate().expect("valid layers result");
    assert!(!layers.truncated);
    assert!(!layers.scan_truncated);
    assert_eq!(layers.unlisted_hidden_count, 1);
    assert_eq!(layers.entries.len(), 9);

    // 0: Label "Layers Group" (depth 0)
    assert_eq!(layers.entries[0].index, 0);
    assert_eq!(layers.entries[0].name, "Layers Group");
    assert_eq!(layers.entries[0].kind, LayerEntryKind::Label);
    assert!(!layers.entries[0].visible);
    assert!(layers.entries[0].locked);

    // 1: Visible Layer (nested under sub-array -> deeper than top-level entries)
    assert_eq!(layers.entries[1].name, "Visible Layer");
    assert_eq!(layers.entries[1].kind, LayerEntryKind::Checkbox);
    assert!(layers.entries[1].visible);
    assert!(!layers.entries[1].locked);
    assert!(layers.entries[1].depth > layers.entries[0].depth);

    // 2: Hidden Layer (default OFF)
    assert_eq!(layers.entries[2].name, "Hidden Layer");
    assert_eq!(layers.entries[2].kind, LayerEntryKind::Checkbox);
    assert!(!layers.entries[2].visible);
    assert!(!layers.entries[2].locked);
    assert_eq!(layers.entries[2].depth, layers.entries[1].depth);

    // 3 & 4: Radio group
    assert_eq!(layers.entries[3].name, "Radio Option A");
    assert_eq!(layers.entries[3].kind, LayerEntryKind::Radiobox);
    assert!(layers.entries[3].visible);
    assert_eq!(layers.entries[4].name, "Radio Option B");
    assert_eq!(layers.entries[4].kind, LayerEntryKind::Radiobox);
    assert!(!layers.entries[4].visible);

    // 5: Locked layer
    assert_eq!(layers.entries[5].name, "Locked Layer");
    assert_eq!(layers.entries[5].kind, LayerEntryKind::Checkbox);
    assert!(layers.entries[5].visible);
    assert!(layers.entries[5].locked);

    // 6: Traditional Chinese name
    assert_eq!(layers.entries[6].name, "中文圖層");

    // 7: Control & bidi characters stripped
    assert_eq!(layers.entries[7].name, "Ctrl Name");
    assert!(
        !layers.entries[7]
            .name
            .chars()
            .any(|c| c.is_control() || c == '\u{202E}'),
        "control and bidi characters must be removed"
    );

    // 8: Long name truncated to MAX_LAYER_NAME_CHARS
    assert_eq!(
        layers.entries[8].name.chars().count(),
        MAX_LAYER_NAME_CHARS as usize
    );
    assert_eq!(
        layers.entries[8].name,
        "L".repeat(MAX_LAYER_NAME_CHARS as usize)
    );
}

#[test]
fn document_without_layers_or_without_order_reports_expected_counts() {
    let plain = open_corpus("benign/single-page.pdf");
    let summary = plain.oc_properties_summary();
    assert_eq!(summary.hidden_layer_count, 0);
    assert_eq!(summary.unlisted_hidden_count, 0);
    assert!(!summary.scan_truncated);
    let layers = plain.layers().expect("layers");
    assert!(layers.entries.is_empty());
    assert!(!layers.truncated);
    assert_eq!(layers.unlisted_hidden_count, 0);

    // BaseState /OFF corpus sample
    let base_off = open_corpus("benign/layers-base-off.pdf");
    let summary = base_off.oc_properties_summary();
    assert_eq!(summary.hidden_layer_count, 1);
    assert_eq!(summary.unlisted_hidden_count, 0);

    // Document with hidden OCGs and NO /Order at all -> all hidden OCGs are unlisted
    let no_order_bytes = build_many_layers_pdf(4, 2, true);
    let no_order = PdfDocument::from_bytes(&no_order_bytes).expect("open no-order pdf");
    let summary = no_order.oc_properties_summary();
    assert_eq!(summary.hidden_layer_count, 2);
    assert_eq!(summary.unlisted_hidden_count, 2);
    let layers = no_order.layers().expect("layers");
    assert!(layers.entries.is_empty());
    assert_eq!(layers.unlisted_hidden_count, 2);
}

#[test]
fn enforces_ui_list_limit_and_ocg_scan_limit() {
    // 1. More than MAX_LAYERS (1000) entries in /Order -> truncated flag set & excess omitted.
    let over_ui = (MAX_LAYERS as usize) + 5;
    let bytes = build_many_layers_pdf(over_ui, 3, false);
    let mut doc = PdfDocument::from_bytes(&bytes).expect("open over-ui pdf");
    let layers = doc.layers().expect("layers");
    layers.validate().expect("valid");
    assert_eq!(layers.entries.len(), MAX_LAYERS as usize);
    assert!(layers.truncated);
    assert!(!layers.scan_truncated);

    // Toggling an index at or past MAX_LAYERS is rejected as out of range.
    assert!(matches!(
        doc.toggle_layer(MAX_LAYERS),
        Err(EngineError::InvalidLayerIndex(idx)) if idx == MAX_LAYERS
    ));

    // 2. More than MAX_LAYER_OCG_INSPECT (10000) OCGs -> scan_truncated flag set & bounded count.
    let over_scan = (MAX_LAYER_OCG_INSPECT as usize) + 5;
    let bytes = build_many_layers_pdf(over_scan, over_scan, true);
    let doc = PdfDocument::from_bytes(&bytes).expect("open over-scan pdf");
    let summary = doc.oc_properties_summary();
    assert!(summary.scan_truncated);
    assert_eq!(summary.hidden_layer_count, MAX_LAYER_OCG_INSPECT);
    assert_eq!(summary.unlisted_hidden_count, MAX_LAYER_OCG_INSPECT);
}

#[test]
fn toggling_updates_rendering_radio_group_locked_and_refuses_out_of_range() {
    let mut doc = open_corpus("benign/layers-panel.pdf");

    // Coordinates (72 dpi, top-left origin on 612x792 page):
    // Hidden Layer red square: PDF (320, 350, 180, 180) -> centre PDF (410, 440) -> top-left (410, 352)
    // Radio A green square: PDF (100, 120, 120, 120) -> centre PDF (160, 180) -> top-left (160, 612)
    // Radio B yellow square: PDF (260, 120, 120, 120) -> centre PDF (320, 180) -> top-left (320, 612)
    // Locked grey square: PDF (420, 120, 80, 80) -> centre PDF (460, 160) -> top-left (460, 632)
    let hidden_px = (410, 352);
    let radio_a_px = (160, 612);
    let radio_b_px = (320, 612);
    let locked_px = (460, 632);

    assert_eq!(pixel_at(&doc, hidden_px.0, hidden_px.1), WHITE);
    assert_ne!(pixel_at(&doc, radio_a_px.0, radio_a_px.1), WHITE);
    assert_eq!(pixel_at(&doc, radio_b_px.0, radio_b_px.1), WHITE);
    let locked_before = pixel_at(&doc, locked_px.0, locked_px.1);
    assert_ne!(locked_before, WHITE);

    // Toggle Hidden Layer (index 2) ON -> red square appears!
    let after = doc.toggle_layer(2).expect("toggle hidden layer");
    assert!(after.entries[2].visible);
    assert_eq!(pixel_at(&doc, hidden_px.0, hidden_px.1), [255, 0, 0]);

    // Toggle Radio Option B (index 4) ON -> Radio Option A (index 3) turns OFF!
    let after = doc.toggle_layer(4).expect("toggle radio B");
    assert!(!after.entries[3].visible, "radio A must turn off");
    assert!(after.entries[4].visible, "radio B must turn on");
    assert_eq!(pixel_at(&doc, radio_a_px.0, radio_a_px.1), WHITE);
    assert_ne!(pixel_at(&doc, radio_b_px.0, radio_b_px.1), WHITE);

    // Toggle Locked Layer (index 5) -> no effect!
    let after = doc.toggle_layer(5).expect("toggle locked layer");
    assert!(after.entries[5].visible);
    assert!(after.entries[5].locked);
    assert_eq!(pixel_at(&doc, locked_px.0, locked_px.1), locked_before);

    // Out-of-range index is an error.
    assert!(matches!(
        doc.toggle_layer(9),
        Err(EngineError::InvalidLayerIndex(9))
    ));
    assert!(matches!(
        doc.toggle_layer(u32::MAX),
        Err(EngineError::InvalidLayerIndex(u32::MAX))
    ));
}

#[test]
fn toggling_never_persists_across_full_or_incremental_save() {
    let original = corpus_bytes("benign/layers-panel.pdf");
    let mut doc = PdfDocument::from_bytes(&original).expect("open");

    // Toggle Hidden Layer ON and Radio Option B ON.
    let toggled = doc.toggle_layer(2).expect("toggle hidden");
    assert!(toggled.entries[2].visible);
    let toggled = doc.toggle_layer(4).expect("toggle radio B");
    assert!(toggled.entries[4].visible);
    assert!(!toggled.entries[3].visible);

    // 1. Full rewrite save: reopened copy still has file's original defaults.
    let mut full_saved = Vec::new();
    let (_bytes, incremental) = doc.save(&mut full_saved).expect("full save");
    assert!(!incremental);
    let reopened = PdfDocument::from_bytes(&full_saved).expect("reopen full save");
    let layers = reopened.layers().expect("layers");
    assert!(!layers.entries[2].visible, "hidden layer stays default OFF");
    assert!(layers.entries[3].visible, "radio A stays default ON");
    assert!(!layers.entries[4].visible, "radio B stays default OFF");
    assert_eq!(pixel_at(&reopened, 410, 352), WHITE);

    // 2. Incremental save (append identifier via write_identifier on the original bytes,
    //    and also verify MuPDF incremental save of an edited doc after toggling).
    let mut inc_out = Vec::new();
    write_identifier(&original, None, Some(&[0x42; 16]), &mut inc_out).expect("incremental save");
    let reopened_inc = PdfDocument::from_bytes(&inc_out).expect("reopen incremental");
    let layers_inc = reopened_inc.layers().expect("layers");
    assert!(!layers_inc.entries[2].visible);
    assert!(layers_inc.entries[3].visible);
    assert!(!layers_inc.entries[4].visible);

    // Incremental save directly from MuPDF after toggling + making an unrelated annotation edit:
    let mut raw_doc = mupdf::pdf::PdfDocument::from_bytes(&original).expect("open raw");
    raw_doc.toggle_layer_config_ui(2).expect("toggle");
    let mut inc_buf = Vec::new();
    let mut opts = mupdf::pdf::PdfWriteOptions::default();
    opts.set_incremental(true);
    raw_doc
        .write_to_with_options(&mut inc_buf, opts)
        .expect("incremental write");
    let reopened_raw = PdfDocument::from_bytes(&inc_buf).expect("reopen raw incremental");
    let layers_raw = reopened_raw.layers().expect("layers");
    assert!(!layers_raw.entries[2].visible);
    assert_eq!(pixel_at(&reopened_raw, 410, 352), WHITE);
}

#[test]
fn toggle_clears_text_cache_and_verifies_hidden_layer_feature_behavior() {
    let mut doc = open_corpus("benign/layers-panel.pdf");

    // Populate the worker's text cache BEFORE toggling Hidden Layer (index 2).
    let search_before = doc
        .search_page(0, "HiddenLayerSecretText", true, 10)
        .expect("search before");
    let page_text_before = doc.page_text(0, 100_000).expect("page_text before");
    let joined_before: String = page_text_before
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let pd_before = doc
        .find_personal_data(&FindPersonalDataQuery {
            categories: vec![PersonalDataCategory::Keyword],
            keyword: Some("HiddenLayerSecretText".to_owned()),
        })
        .expect("find_personal_data before");
    let png_before = doc.render_png(0, 1.0).expect("render_png before");
    let jpeg_before = doc.render_jpeg(0, 1.0).expect("render_jpeg before");
    let (ocr_pic_before, _, _) = doc.ocr_picture(0).expect("ocr_picture before");

    // Verify default hidden layer text is NOT returned by MuPDF structured text / search / personal data:
    assert!(
        search_before.hits.is_empty(),
        "hidden layer text is not found by search while hidden"
    );
    assert!(
        !joined_before.contains("HiddenLayerSecretText"),
        "hidden layer text is not in page_text while hidden"
    );
    assert!(
        joined_before.contains("VisibleLayerText"),
        "visible layer text is in page_text"
    );
    assert!(
        pd_before.matches.is_empty(),
        "hidden layer text is not found by find_personal_data while hidden"
    );

    // Toggle Hidden Layer ON -> text cache MUST be cleared so search & page_text see it now!
    doc.toggle_layer(2).expect("toggle hidden layer ON");
    assert_eq!(
        doc.text_cache_len(),
        0,
        "text cache must be cleared after toggle_layer"
    );

    let search_after = doc
        .search_page(0, "HiddenLayerSecretText", true, 10)
        .expect("search after");
    let page_text_after = doc.page_text(0, 100_000).expect("page_text after");
    let joined_after: String = page_text_after
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let pd_after = doc
        .find_personal_data(&FindPersonalDataQuery {
            categories: vec![PersonalDataCategory::Keyword],
            keyword: Some("HiddenLayerSecretText".to_owned()),
        })
        .expect("find_personal_data after");
    let png_after = doc.render_png(0, 1.0).expect("render_png after");
    let jpeg_after = doc.render_jpeg(0, 1.0).expect("render_jpeg after");
    let (ocr_pic_after, _, _) = doc.ocr_picture(0).expect("ocr_picture after");

    assert_eq!(
        search_after.hits.len(),
        1,
        "hidden layer text MUST be found by search after toggling ON"
    );
    assert!(
        joined_after.contains("HiddenLayerSecretText"),
        "hidden layer text MUST appear in page_text after toggling ON"
    );
    assert_eq!(
        pd_after.matches.len(),
        1,
        "hidden layer text MUST be found by find_personal_data after toggling ON"
    );
    assert_ne!(png_before, png_after, "render_png follows layer toggle");
    assert_ne!(jpeg_before, jpeg_after, "render_jpeg follows layer toggle");
    assert_ne!(
        ocr_pic_before.grey, ocr_pic_after.grey,
        "OCR grayscale rendering follows layer toggle"
    );
}

#[test]
fn verifies_whether_redaction_removes_content_in_a_hidden_layer() {
    // Open with Hidden Layer and Unlisted Hidden OFF (default), apply a redaction covering
    // the entire page, save, and inspect BOTH raw content stream bytes AND text/pixels after
    // toggling Hidden Layer ON.
    let mut doc = open_corpus("benign/layers-panel.pdf");
    doc.add_redaction(
        0,
        Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 612.0,
            y1: 792.0,
        },
    )
    .expect("add redaction");
    doc.apply_redactions().expect("apply redactions");

    let mut saved = Vec::new();
    doc.save(&mut saved).expect("save redacted");

    let mut reopened = PdfDocument::from_bytes(&saved).expect("reopen redacted");
    reopened.toggle_layer(2).expect("toggle hidden ON");
    let text = reopened.page_text(0, 100_000).expect("page_text");
    let joined: String = text
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let raw_doc = mupdf::pdf::PdfDocument::from_bytes(&saved).expect("raw open");
    let raw_page = raw_doc.load_pdf_page(0).expect("raw page");
    let mut stream_bytes = Vec::new();
    if let Some(contents) = raw_page.contents().expect("contents") {
        if contents.is_array().unwrap_or(false) {
            for part in contents.array_iter().expect("array") {
                stream_bytes.extend_from_slice(&part.expect("part").read_stream().expect("stream"));
            }
        } else {
            stream_bytes.extend_from_slice(&contents.read_stream().expect("stream"));
        }
    }
    let stream_str = String::from_utf8_lossy(&stream_bytes);

    assert!(
        !stream_str.contains("VisibleLayerText"),
        "visible layer text must be removed from redacted content stream"
    );
    assert!(
        !stream_str.contains("HiddenLayerSecretText"),
        "hidden layer text must be removed from redacted content stream even while hidden"
    );
    assert!(
        !stream_str.contains("UnlistedHiddenSecret"),
        "unlisted hidden layer text must be removed from redacted content stream"
    );
    assert!(
        !stream_str.contains("1 0 0 rg"),
        "hidden layer graphics must be removed from redacted content stream"
    );
    assert!(
        joined.trim().is_empty(),
        "no text should remain when toggling hidden layer ON after redaction, got {joined:?}"
    );
}
