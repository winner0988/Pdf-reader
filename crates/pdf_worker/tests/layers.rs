//! Worker integration tests for optional content groups / layers (B5-05, Issue #442)
//! and empirical checks of how MuPDF treats hidden layers during text extraction, search,
//! personal-data scanning, redaction, image export, and OCR rendering.

use std::path::Path;

use ipc_contract::limits::{MAX_LAYER_NAME_CHARS, MAX_LAYER_OCG_INSPECT, MAX_LAYERS};
use ipc_contract::types::{
    FindPersonalDataQuery, LayerEntryKind, PersonalDataCategory, Rect, Restrictions,
};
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
    let tiff_before = doc.render_tiff(0, 1.0).expect("render_tiff before");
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
    assert_eq!(
        pd_before.matches.len(),
        1,
        "hidden layer text MUST be found by find_personal_data even while hidden (#825)"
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
    let tiff_after = doc.render_tiff(0, 1.0).expect("render_tiff after");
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
    assert_ne!(tiff_before, tiff_after, "render_tiff follows layer toggle");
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

const NORMAL_ID: &str = "A123456789";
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

fn pii_query() -> FindPersonalDataQuery {
    FindPersonalDataQuery {
        categories: vec![
            PersonalDataCategory::TaiwanId,
            PersonalDataCategory::MobilePhone,
            PersonalDataCategory::Email,
        ],
        keyword: None,
    }
}

fn finish_pdf(out: &mut Vec<u8>, offsets: &[usize], catalog_id: usize) {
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
}

/// Builds a 1-page PDF with three PII lines:
/// 1. Normal text outside any OCG (`A123456789`)
/// 2. Default-hidden OCG listed in `/D /Order` (`0912345678`)
/// 3. Default-hidden OCG omitted from `/D /Order` (`poc@example.com`)
fn build_hidden_layer_pii_pdf() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");
    let mut offsets: Vec<usize> = vec![0];

    let mut add_obj = |body: &str| -> usize {
        let id = offsets.len();
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        id
    };

    let font_id = add_obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let ocg_vis_id = add_obj("<< /Type /OCG /Name (Visible Layer) >>");
    let ocg_hid_listed_id = add_obj("<< /Type /OCG /Name (Hidden Listed Layer) >>");
    let ocg_hid_unlisted_id = add_obj("<< /Type /OCG /Name (Hidden Unlisted Layer) >>");

    let stream = format!(
        "BT /F1 14 Tf 72 700 Td (Normal ID {NORMAL_ID}) Tj ET\n\
         q /OC /OCHidListed BDC\nBT /F1 14 Tf 72 620 Td (Listed hidden {HIDDEN_LISTED_PHONE}) Tj ET\nEMC Q\n\
         q /OC /OCHidUnlisted BDC\nBT /F1 14 Tf 72 540 Td (Unlisted hidden {HIDDEN_UNLISTED_EMAIL}) Tj ET\nEMC Q\n"
    );
    let content_id = add_obj(&format!(
        "<< /Length {} >>\nstream\n{stream}endstream",
        stream.len()
    ));
    let pages_id = content_id + 2;
    let page_id = add_obj(&format!(
        "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R \
         /Resources << /Font << /F1 {font_id} 0 R >> \
         /Properties << /OCVis {ocg_vis_id} 0 R /OCHidListed {ocg_hid_listed_id} 0 R \
         /OCHidUnlisted {ocg_hid_unlisted_id} 0 R >> >> >>"
    ));
    let actual_pages_id = add_obj(&format!(
        "<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"
    ));
    assert_eq!(actual_pages_id, pages_id);

    let catalog_id = add_obj(&format!(
        "<< /Type /Catalog /Pages {pages_id} 0 R /OCProperties << \
         /OCGs [{ocg_vis_id} 0 R {ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] \
         /D << /BaseState /ON /OFF [{ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] \
         /Order [{ocg_vis_id} 0 R {ocg_hid_listed_id} 0 R] >> >> >>"
    ));

    finish_pdf(&mut out, &offsets, catalog_id);
    out
}

/// Builds a 1-page PDF with duplicate copies across visible and hidden layers.
fn build_duplicate_across_layers_pdf() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");
    let mut offsets: Vec<usize> = vec![0];

    let mut add_obj = |body: &str| -> usize {
        let id = offsets.len();
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        id
    };

    let font_id = add_obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let ocg_hid_listed_id = add_obj("<< /Type /OCG /Name (Hidden Listed Layer) >>");
    let ocg_hid_unlisted_id = add_obj("<< /Type /OCG /Name (Hidden Unlisted Layer) >>");

    let stream = format!(
        "BT /F1 14 Tf 72 700 Td ({NORMAL_ID}) Tj ET\n\
         q /OC /OCHidListed BDC\nBT /F1 14 Tf 72 620 Td ({HIDDEN_LISTED_PHONE}) Tj ET\nEMC Q\n\
         q /OC /OCHidUnlisted BDC\nBT /F1 14 Tf 72 300 Td ({NORMAL_ID}) Tj ET\nEMC Q\n\
         BT /F1 14 Tf 72 220 Td ({HIDDEN_LISTED_PHONE}) Tj ET\n"
    );
    let content_id = add_obj(&format!(
        "<< /Length {} >>\nstream\n{stream}endstream",
        stream.len()
    ));
    let pages_id = content_id + 2;
    let page_id = add_obj(&format!(
        "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R \
         /Resources << /Font << /F1 {font_id} 0 R >> \
         /Properties << /OCHidListed {ocg_hid_listed_id} 0 R \
         /OCHidUnlisted {ocg_hid_unlisted_id} 0 R >> >> >>"
    ));
    let actual_pages_id = add_obj(&format!(
        "<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"
    ));
    assert_eq!(actual_pages_id, pages_id);

    let catalog_id = add_obj(&format!(
        "<< /Type /Catalog /Pages {pages_id} 0 R /OCProperties << \
         /OCGs [{ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] \
         /D << /BaseState /ON /OFF [{ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] \
         /Order [{ocg_hid_listed_id} 0 R] >> >> >>"
    ));

    finish_pdf(&mut out, &offsets, catalog_id);
    out
}

/// Builds a 1-page PDF exercising edge-case OCG constructs:
/// - Locked default-OFF OCG in `/Order` (`locked@example.com`)
/// - Radio button group `/RBGroups`: A ON (`radio-a@example.com`), B OFF (`radio-b@example.com`)
/// - OCMD with `/P /AllOff` referencing a visible OCG (`ocmd@example.com`)
/// - OCG with `/Usage << /View << /ViewState /OFF >> >>` (`usage@example.com`)
/// - Form XObject translated by `(+150, +200)` via `cm` inside a hidden OCG (`form@example.com`)
fn build_edge_case_ocg_pdf() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");
    let mut offsets: Vec<usize> = vec![0];

    let mut add_obj = |body: &str| -> usize {
        let id = offsets.len();
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        id
    };

    let font_id = add_obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let ocg_vis_id = add_obj("<< /Type /OCG /Name (Visible Base) >>");
    let ocg_locked_off_id = add_obj("<< /Type /OCG /Name (Locked Hidden) >>");
    let ocg_radio_a_id = add_obj("<< /Type /OCG /Name (Radio A) >>");
    let ocg_radio_b_id = add_obj("<< /Type /OCG /Name (Radio B) >>");
    let ocg_usage_off_id =
        add_obj("<< /Type /OCG /Name (Usage View Off) /Usage << /View << /ViewState /OFF >> >> >>");
    let ocmd_all_off_id = add_obj(&format!(
        "<< /Type /OCMD /OCGs [{ocg_vis_id} 0 R] /P /AllOff >>"
    ));

    let form_stream = "BT /F1 14 Tf 72 300 Td (form@example.com) Tj ET\n";
    let form_id = add_obj(&format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] \
         /Resources << /Font << /F1 {font_id} 0 R >> >> /Length {} >>\nstream\n{form_stream}endstream",
        form_stream.len()
    ));

    let stream = "\
        q /OC /OCLock BDC\nBT /F1 14 Tf 72 700 Td (locked@example.com) Tj ET\nEMC Q\n\
        q /OC /OCRadA BDC\nBT /F1 14 Tf 72 640 Td (radio-a@example.com) Tj ET\nEMC Q\n\
        q /OC /OCRadB BDC\nBT /F1 14 Tf 72 580 Td (radio-b@example.com) Tj ET\nEMC Q\n\
        q /OC /OCMDAllOff BDC\nBT /F1 14 Tf 72 520 Td (ocmd@example.com) Tj ET\nEMC Q\n\
        q /OC /OCUsage BDC\nBT /F1 14 Tf 72 460 Td (usage@example.com) Tj ET\nEMC Q\n\
        q /OC /OCLock BDC\n1 0 0 1 150 200 cm /Fm1 Do\nEMC Q\n";
    let content_id = add_obj(&format!(
        "<< /Length {} >>\nstream\n{stream}endstream",
        stream.len()
    ));

    let pages_id = content_id + 2;
    let page_id = add_obj(&format!(
        "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R \
         /Resources << /Font << /F1 {font_id} 0 R >> /XObject << /Fm1 {form_id} 0 R >> \
         /Properties << /OCVis {ocg_vis_id} 0 R /OCLock {ocg_locked_off_id} 0 R \
         /OCRadA {ocg_radio_a_id} 0 R /OCRadB {ocg_radio_b_id} 0 R \
         /OCUsage {ocg_usage_off_id} 0 R /OCMDAllOff {ocmd_all_off_id} 0 R >> >> >>"
    ));
    let actual_pages_id = add_obj(&format!(
        "<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"
    ));
    assert_eq!(actual_pages_id, pages_id);

    let catalog_id = add_obj(&format!(
        "<< /Type /Catalog /Pages {pages_id} 0 R /OCProperties << \
         /OCGs [{ocg_vis_id} 0 R {ocg_locked_off_id} 0 R {ocg_radio_a_id} 0 R {ocg_radio_b_id} 0 R {ocg_usage_off_id} 0 R] \
         /D << /BaseState /ON /OFF [{ocg_locked_off_id} 0 R {ocg_radio_b_id} 0 R] \
         /Order [{ocg_vis_id} 0 R {ocg_locked_off_id} 0 R {ocg_radio_a_id} 0 R {ocg_radio_b_id} 0 R {ocg_usage_off_id} 0 R] \
         /RBGroups [[{ocg_radio_a_id} 0 R {ocg_radio_b_id} 0 R]] \
         /Locked [{ocg_locked_off_id} 0 R] >> >> >>"
    ));

    finish_pdf(&mut out, &offsets, catalog_id);
    out
}

#[test]
fn find_personal_data_reads_hidden_listed_unlisted_and_edge_case_layers() {
    let bytes = build_hidden_layer_pii_pdf();
    let doc = PdfDocument::open(&bytes, None).expect("open sample");

    let summary = doc.oc_properties_summary();
    assert_eq!(summary.hidden_layer_count, 2);
    assert_eq!(summary.unlisted_hidden_count, 1);

    let found = doc.find_personal_data(&pii_query()).expect("find");
    assert_eq!(
        found.matches.len(),
        3,
        "must find normal, listed-hidden, and unlisted-hidden personal data"
    );
    assert_eq!(found.matches[0].category, PersonalDataCategory::TaiwanId);
    assert_eq!(found.matches[0].preview, "A12****789");
    assert_eq!(found.matches[1].category, PersonalDataCategory::MobilePhone);
    assert_eq!(found.matches[1].preview, "0912****78");
    assert_eq!(found.matches[2].category, PersonalDataCategory::Email);
    assert_eq!(found.matches[2].preview, "p***c@example.com");

    // Edge cases: /Locked default OFF, both /RBGroups entries, /OCMD /AllOff,
    // /Usage /ViewState /OFF, and Form XObject translated via `cm` in a hidden layer.
    let edge_bytes = build_edge_case_ocg_pdf();
    let edge_doc = PdfDocument::open(&edge_bytes, None).expect("open edge");
    let edge_found = edge_doc
        .find_personal_data(&FindPersonalDataQuery {
            categories: vec![PersonalDataCategory::Email],
            keyword: None,
        })
        .expect("find edge");
    let previews: Vec<&str> = edge_found
        .matches
        .iter()
        .map(|m| m.preview.as_str())
        .collect();
    for expected in [
        "l***d@example.com",
        "r***a@example.com",
        "r***b@example.com",
        "o***d@example.com",
        "u***e@example.com",
        "f***m@example.com",
    ] {
        assert!(
            previews.contains(&expected),
            "edge-case OCG scan must find {expected}, got {previews:?}"
        );
    }
    assert_eq!(edge_found.matches.len(), 6);

    // Form XObject draws at (72, 300) in form space, translated by (+150, +200) -> (222, 500) in
    // PDF space -> top-left page space x0 ~= 222, baseline y ~= 792 - 500 = 292.
    let form_match = edge_found
        .matches
        .iter()
        .find(|m| m.preview == "f***m@example.com")
        .expect("form email match");
    assert_eq!(form_match.page, 0);
    assert_eq!(form_match.rects.len(), 1);
    let rect = form_match.rects[0];
    assert!(
        rect.x0 > 200.0 && rect.x0 < 240.0 && rect.y0 > 265.0 && rect.y1 < 310.0,
        "Form XObject match rect must be in page coordinates after cm translation, got {rect:?}"
    );
}

#[test]
fn find_personal_data_leaves_original_document_layer_state_text_and_save_unchanged() {
    let bytes = build_hidden_layer_pii_pdf();
    let mut doc = PdfDocument::open(&bytes, None).expect("open sample");

    // 1. Default layer state before vs after `find_personal_data`.
    let layers_before = doc.layers().expect("layers before");
    let text_before = doc.page_text(0, 100_000).expect("page_text before");
    let mut saved_before = Vec::new();
    doc.save(&mut saved_before).expect("save before");

    let found = doc.find_personal_data(&pii_query()).expect("find");
    assert_eq!(found.matches.len(), 3);

    assert_eq!(doc.layers().expect("layers after"), layers_before);
    assert_eq!(
        doc.page_text(0, 100_000).expect("page_text after"),
        text_before
    );
    let mut saved_after = Vec::new();
    doc.save(&mut saved_after).expect("save after");
    assert_eq!(
        saved_after, saved_before,
        "find_personal_data must not alter saved bytes"
    );

    // 2. After user manually toggles Hidden Listed Layer (index 1) ON.
    let layers_toggled = doc.toggle_layer(1).expect("toggle layer 1 ON");
    assert!(layers_toggled.entries[1].visible);
    let text_toggled = doc.page_text(0, 100_000).expect("page_text toggled");
    let mut saved_toggled_before = Vec::new();
    doc.save(&mut saved_toggled_before)
        .expect("save toggled before");

    let found_toggled = doc.find_personal_data(&pii_query()).expect("find toggled");
    assert_eq!(found_toggled.matches.len(), 3);

    assert_eq!(
        doc.layers().expect("layers after toggled"),
        layers_toggled,
        "user's layer toggle must stay unchanged"
    );
    assert_eq!(
        doc.page_text(0, 100_000).expect("page_text after toggled"),
        text_toggled
    );
    let mut saved_toggled_after = Vec::new();
    doc.save(&mut saved_toggled_after)
        .expect("save toggled after");
    assert_eq!(
        saved_toggled_after, saved_toggled_before,
        "find_personal_data must not alter saved bytes after user toggle"
    );
}

#[test]
fn encrypted_document_with_hidden_layers_finds_personal_data_and_checks_after_saving() {
    let plain_bytes = build_hidden_layer_pii_pdf();
    let plain = PdfDocument::open(&plain_bytes, None).expect("open plain");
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
        .expect("encrypt sample");

    assert!(matches!(
        PdfDocument::open(&enc_bytes, None),
        Err(EngineError::Encrypted)
    ));

    // User password opens the file, finds all 3 segments including hidden layers, and leaves
    // encryption and content intact on subsequent saves.
    let user_doc = PdfDocument::open(&enc_bytes, Some("open-pw-825")).expect("open user");
    let found_user = user_doc
        .find_personal_data(&pii_query())
        .expect("find user");
    assert_eq!(found_user.matches.len(), 3);
    assert!(
        user_doc.is_encrypted(),
        "find_personal_data must not strip encryption from the open document"
    );
    let mut saved_after_find = Vec::new();
    user_doc
        .save(&mut saved_after_find)
        .expect("save after find");
    assert!(matches!(
        PdfDocument::open(&saved_after_find, None),
        Err(EngineError::Encrypted)
    ));
    let reopened_after_find =
        PdfDocument::open(&saved_after_find, Some("open-pw-825")).expect("reopen after find");
    assert_eq!(
        reopened_after_find
            .find_personal_data(&pii_query())
            .expect("find reopened")
            .matches
            .len(),
        3,
        "saved encrypted file after find_personal_data must keep all content intact"
    );

    // Redacting all 3 segments on an encrypted document passes post-save check, stays encrypted,
    // and remains encrypted on a second save too.
    let mut owner_doc = PdfDocument::open(&enc_bytes, Some("owner-pw-825")).expect("open owner");
    for area in [RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED] {
        owner_doc.add_redaction(0, area).expect("mark");
    }
    owner_doc.apply_redactions().expect("apply");
    let mut saved_enc = Vec::new();
    let written = owner_doc
        .save_checked(&mut saved_enc)
        .expect("save_checked encrypted");
    assert_eq!(written.redaction.expect("check").places, 0);
    assert!(matches!(
        PdfDocument::open(&saved_enc, None),
        Err(EngineError::Encrypted)
    ));
    let reopened_redacted =
        PdfDocument::open(&saved_enc, Some("owner-pw-825")).expect("reopen redacted");
    assert!(
        reopened_redacted
            .find_personal_data(&pii_query())
            .expect("find redacted")
            .matches
            .is_empty()
    );
    let mut saved_enc_twice = Vec::new();
    let written_twice = owner_doc
        .save_checked(&mut saved_enc_twice)
        .expect("second save_checked encrypted");
    assert_eq!(written_twice.redaction.expect("check twice").places, 0);
    assert!(matches!(
        PdfDocument::open(&saved_enc_twice, None),
        Err(EngineError::Encrypted)
    ));

    // Duplicate across layers on an encrypted document: post-save check must catch both duplicates.
    let dup_plain =
        PdfDocument::open(&build_duplicate_across_layers_pdf(), None).expect("open dup plain");
    let mut dup_enc = Vec::new();
    dup_plain
        .encrypted_copy(
            Some("open-pw-825"),
            "owner-pw-825",
            Restrictions {
                print: false,
                copy: false,
                modify: false,
            },
            &mut dup_enc,
        )
        .expect("encrypt dup");
    let mut dup_doc = PdfDocument::open(&dup_enc, Some("owner-pw-825")).expect("open dup enc");
    dup_doc.add_redaction(0, RECT_NORMAL).expect("mark normal");
    dup_doc
        .add_redaction(0, RECT_HIDDEN_LISTED)
        .expect("mark hidden listed");
    dup_doc.apply_redactions().expect("apply dup");
    let mut dup_saved = Vec::new();
    let dup_written = dup_doc
        .save_checked(&mut dup_saved)
        .expect("save_checked dup enc");
    assert!(
        dup_written.redaction.expect("check").places > 0,
        "encrypted post-save check must catch remaining copies across visible and hidden layers"
    );
}
