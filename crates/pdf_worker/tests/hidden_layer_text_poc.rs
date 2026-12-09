//! POC for Issue #825: measuring which safe `mupdf` API approaches can read text in hidden
//! layers (both listed in `/D /Order` and unlisted) for `find_personal_data` and the post-save
//! redaction check, without changing product behavior, fork code, or using `unsafe` / `mupdf_sys`.

use std::time::Instant;

use ipc_contract::types::{FindPersonalDataQuery, PersonalDataCategory, Rect};
use mupdf::TextPageFlags;
use mupdf::pdf::{
    Encryption, InsertPdfOptions, LayerConfigUiType, PdfDocument as MuPdfDocument, PdfPage,
    PdfRedactImageMethod, PdfRedactLineArtMethod, PdfRedactOptions, PdfRedactTextMethod,
    PdfWriteOptions, TextFilterAction, TextFilterOptions,
};
use pdf_worker::engine::PdfDocument;

const NORMAL_ID: &str = "A123456789";
const HIDDEN_LISTED_PHONE: &str = "0912345678";
const HIDDEN_UNLISTED_EMAIL: &str = "poc@example.com";

// Page-space (top-left origin on 612x792 page) rectangles covering the three PII lines.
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

/// Builds a synthetic `page_count`-page PDF where every page has:
/// 1. Normal text outside any OCG containing `A123456789`
/// 2. Default-hidden OCG listed in `/D /Order` containing `0912345678`
/// 3. Default-hidden OCG omitted from `/D /Order` containing `poc@example.com`
///
/// When `extra_body_lines > 0`, adds ordinary non-PII lines to each page for realistic
/// multi-page text extraction benchmarks. When `padding_bytes_per_page > 0`, attaches an
/// extra binary stream resource to each page to simulate larger real-world PDFs.
fn build_hidden_layer_pii_pdf(
    page_count: usize,
    extra_body_lines: usize,
    padding_bytes_per_page: usize,
) -> Vec<u8> {
    assert!(page_count >= 1);
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");
    let mut offsets: Vec<usize> = vec![0];

    let mut add_obj = |body: &[u8]| -> usize {
        let id = offsets.len();
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
        id
    };

    let font_id = add_obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let ocg_vis_id = add_obj(b"<< /Type /OCG /Name (Visible Layer) >>");
    let ocg_hid_listed_id = add_obj(b"<< /Type /OCG /Name (Hidden Listed Layer) >>");
    let ocg_hid_unlisted_id = add_obj(b"<< /Type /OCG /Name (Hidden Unlisted Layer) >>");

    // Reserve Pages object id by putting pages after streams, or pre-compute Pages id.
    let mut content_ids = Vec::with_capacity(page_count);
    let mut xobj_ids = Vec::with_capacity(page_count);
    for page_idx in 0..page_count {
        let mut stream = String::new();
        stream.push_str(&format!(
            "BT /F1 14 Tf 72 700 Td (Page {page_idx} normal ID {NORMAL_ID}) Tj ET\n"
        ));
        stream.push_str(&format!(
            "q /OC /OCHidListed BDC\nBT /F1 14 Tf 72 620 Td (Page {page_idx} listed hidden {HIDDEN_LISTED_PHONE}) Tj ET\nEMC Q\n"
        ));
        stream.push_str(&format!(
            "q /OC /OCHidUnlisted BDC\nBT /F1 14 Tf 72 540 Td (Page {page_idx} unlisted hidden {HIDDEN_UNLISTED_EMAIL}) Tj ET\nEMC Q\n"
        ));
        for line in 0..extra_body_lines {
            let y = 480_i32.saturating_sub((line as i32) * 18);
            stream.push_str(&format!(
                "BT /F1 11 Tf 72 {y} Td (Ordinary body paragraph line {line} on page {page_idx} without personal data.) Tj ET\n"
            ));
        }
        let body = format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len());
        content_ids.push(add_obj(body.as_bytes()));

        if padding_bytes_per_page > 0 {
            let payload = vec![b'X'; padding_bytes_per_page];
            let mut xobj = format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 1 1] /Length {} >>\nstream\n",
                payload.len()
            )
            .into_bytes();
            xobj.extend_from_slice(&payload);
            xobj.extend_from_slice(b"\nendstream");
            xobj_ids.push(add_obj(&xobj));
        }
    }

    let last_pre_page_id = xobj_ids
        .last()
        .or_else(|| content_ids.last())
        .copied()
        .expect("at least one page");
    let pages_id = last_pre_page_id + 1 + page_count;
    let mut page_ids = Vec::with_capacity(page_count);
    for (idx, &content_id) in content_ids.iter().enumerate() {
        let xobj_res = if padding_bytes_per_page > 0 {
            format!(" /XObject << /Pad {} 0 R >>", xobj_ids[idx])
        } else {
            String::new()
        };
        let page_dict = format!(
            "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> /Properties << /OCVis {ocg_vis_id} 0 R /OCHidListed {ocg_hid_listed_id} 0 R /OCHidUnlisted {ocg_hid_unlisted_id} 0 R >>{xobj_res} >> >>"
        );
        page_ids.push(add_obj(page_dict.as_bytes()));
    }

    let kids: String = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    let actual_pages_id =
        add_obj(format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").as_bytes());
    assert_eq!(actual_pages_id, pages_id);

    let catalog_id = add_obj(
        format!(
            "<< /Type /Catalog /Pages {pages_id} 0 R /OCProperties << /OCGs [{ocg_vis_id} 0 R {ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] /D << /BaseState /ON /OFF [{ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] /Order [{ocg_vis_id} 0 R {ocg_hid_listed_id} 0 R] >> >> >>"
        )
        .as_bytes(),
    );

    finish_pdf(&mut out, &offsets, catalog_id);
    out
}

/// Builds a 1-page PDF with duplicate copies across visible and hidden layers to test
/// `PdfDocument::save_checked`'s whole-document removed-words verification directly.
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

    // Top half (redacted areas):
    //   y=700 (RECT_NORMAL): normal A123456789
    //   y=620 (RECT_HIDDEN_LISTED): hidden listed 0912345678
    // Bottom half (NOT redacted):
    //   y=300: hidden unlisted copy of A123456789
    //   y=220: normal visible copy of 0912345678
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
        "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> /Properties << /OCHidListed {ocg_hid_listed_id} 0 R /OCHidUnlisted {ocg_hid_unlisted_id} 0 R >> >> >>"
    ));
    let actual_pages_id = add_obj(&format!(
        "<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"
    ));
    assert_eq!(actual_pages_id, pages_id);

    let catalog_id = add_obj(&format!(
        "<< /Type /Catalog /Pages {pages_id} 0 R /OCProperties << /OCGs [{ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] /D << /BaseState /ON /OFF [{ocg_hid_listed_id} 0 R {ocg_hid_unlisted_id} 0 R] /Order [{ocg_hid_listed_id} 0 R] >> >> >>"
    ));

    finish_pdf(&mut out, &offsets, catalog_id);
    out
}

/// Builds a 1-page PDF exercising tricky OCG constructs beyond simple listed/unlisted checkboxes:
/// - Locked default-OFF OCG in `/Order` (`locked@example.com`)
/// - Radio button group `/RBGroups`: option A ON (`radio-a@example.com`), option B OFF (`radio-b@example.com`)
/// - OCMD with `/P /AllOff` referencing a visible OCG (`ocmd@example.com`)
/// - OCG with `/Usage << /View << /ViewState /OFF >> >>` (`usage@example.com`)
/// - Form XObject drawn inside a hidden OCG (`form@example.com`)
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

    // Draw the Form XObject with a translation of (+150, +200) so we can verify whether
    // each approach transforms Form XObject glyph quads into page space.
    let form_stream = "BT /F1 14 Tf 72 300 Td (form@example.com) Tj ET\n";
    let form_id = add_obj(&format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 {font_id} 0 R >> >> /Length {} >>\nstream\n{form_stream}endstream",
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

fn to_mupdf_rect(r: Rect) -> mupdf::Rect {
    mupdf::Rect::new(r.x0, r.y0, r.x1, r.y1)
}

/// Mirrors `redaction.rs::text_in_areas` using only safe `mupdf` APIs.
fn text_in_areas(page: &PdfPage, areas: &[Rect]) -> Vec<String> {
    let text_page = page
        .to_text_page(TextPageFlags::empty())
        .expect("to_text_page");
    let mut found: Vec<String> = vec![String::new(); areas.len()];
    for block in text_page.blocks() {
        for line in block.lines() {
            let mut in_line = vec![false; areas.len()];
            for ch in line.chars() {
                let Some(c) = ch.char() else {
                    continue;
                };
                let quad = ch.quad();
                let x = (quad.ul.x + quad.ur.x + quad.ll.x + quad.lr.x) / 4.0;
                let y = (quad.ul.y + quad.ur.y + quad.ll.y + quad.lr.y) / 4.0;
                for (index, area) in areas.iter().enumerate() {
                    if area.x0 <= x && x <= area.x1 && area.y0 <= y && y <= area.y1 {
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
    found
}

/// Extracts all text from a `mupdf::pdf::PdfDocument` via `to_text_page`, counting how many
/// occurrences of each of the 3 target PII strings are seen across all pages.
fn extract_all_text_stext(doc: &MuPdfDocument) -> String {
    let count = doc.page_count().expect("page_count");
    let mut all = String::new();
    for i in 0..count {
        let page = doc.load_pdf_page(i).expect("load_pdf_page");
        let tp = page
            .to_text_page(TextPageFlags::empty())
            .expect("to_text_page");
        for block in tp.blocks() {
            for line in block.lines() {
                for ch in line.chars() {
                    if let Some(c) = ch.char() {
                        all.push(c);
                    }
                }
                all.push('\n');
            }
        }
    }
    all
}

fn count_targets(text: &str) -> (usize, usize, usize) {
    (
        text.matches(NORMAL_ID).count(),
        text.matches(HIDDEN_LISTED_PHONE).count(),
        text.matches(HIDDEN_UNLISTED_EMAIL).count(),
    )
}

/// Produces a cover-only redacted PDF (using `PdfRedactTextMethod::None`, the same negative
/// control as `redaction.rs`'s `ONLY_COVER`) covering all 3 PII areas on page 0.
fn build_cover_only_redacted_bytes(input: &[u8]) -> Vec<u8> {
    let doc = MuPdfDocument::from_bytes(input).expect("open raw");
    let mut page = doc.load_pdf_page(0).expect("load page 0");
    for area in [RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED] {
        let mut mark = page
            .add_redact_annotation(to_mupdf_rect(area))
            .expect("add redact");
        mark.update().expect("update mark");
    }
    let cover_only = PdfRedactOptions {
        black_boxes: true,
        image_method: PdfRedactImageMethod::Pixels,
        line_art: PdfRedactLineArtMethod::RemoveIfTouched,
        text: PdfRedactTextMethod::None,
        remove_marked_content_alt_text: true,
    };
    page.redact_with_options(cover_only).expect("redact");
    let mut out = Vec::new();
    let mut opts = PdfWriteOptions::default();
    opts.set_garbage(true);
    doc.write_to_with_options(&mut out, opts)
        .expect("write cover-only");
    out
}

/// Approach (a) helper: toggles every non-locked, non-selected checkbox/radiobox entry in
/// `layer_config_ui_info` ON, runs `f`, then restores toggled entries back to their original state.
fn with_ui_layers_temporarily_on<R>(
    doc: &mut MuPdfDocument,
    f: impl FnOnce(&MuPdfDocument) -> R,
) -> R {
    let total = doc.count_layer_config_ui().expect("count_layer_config_ui");
    let mut toggled = Vec::new();
    for i in 0..total {
        let info = doc.layer_config_ui_info(i).expect("layer_config_ui_info");
        if matches!(
            info.kind,
            LayerConfigUiType::Checkbox | LayerConfigUiType::Radiobox
        ) && !info.locked
            && !info.selected
        {
            doc.toggle_layer_config_ui(i).expect("toggle on");
            toggled.push(i);
        }
    }
    let result = f(doc);
    for i in toggled.into_iter().rev() {
        doc.toggle_layer_config_ui(i).expect("toggle restore");
    }
    result
}

/// Approach (b) literal helper: writes `src` to memory, opens the copy, removes catalog
/// `/OCProperties`, writes that stripped copy to memory, and reopens it.
fn strip_oc_properties_write_reopen(src: &MuPdfDocument) -> Vec<u8> {
    let mut opts = PdfWriteOptions::default();
    opts.set_encryption(Encryption::None);

    let mut mem = Vec::new();
    src.write_to_with_options(&mut mem, opts)
        .expect("write copy");
    let tmp = MuPdfDocument::from_bytes(&mem).expect("open copy");
    tmp.catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete OCProperties");
    let mut stripped = Vec::new();
    tmp.write_to_with_options(&mut stripped, opts)
        .expect("write stripped");
    stripped
}

/// Approach (d1) helper: writes `src` to memory ONCE, opens the copy, and immediately deletes
/// catalog `/OCProperties` BEFORE calling `to_text_page` or any OCG query (MuPDF lazily reads
/// `doc->ocg` on first use in `pdf_read_ocg`).
fn strip_oc_properties_lazy_single_write(src: &MuPdfDocument) -> MuPdfDocument {
    let mut opts = PdfWriteOptions::default();
    opts.set_encryption(Encryption::None);

    let mut mem = Vec::new();
    src.write_to_with_options(&mut mem, opts)
        .expect("write copy");
    let tmp = MuPdfDocument::from_bytes(&mem).expect("open copy");
    tmp.catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete OCProperties");
    tmp
}

/// Approach (d2) helper: creates a blank `MuPdfDocument` (no `/OCProperties` in catalog) and
/// grafts all pages from `src` in memory via `insert_pdf`, without serializing PDF bytes.
fn clone_pages_via_insert_pdf(src: &MuPdfDocument) -> MuPdfDocument {
    let mut dst = MuPdfDocument::new();
    dst.insert_pdf(src, InsertPdfOptions::default())
        .expect("insert_pdf");
    dst
}

/// Approach (d3) helper: reads raw glyphs from every page via `PdfPage::filter_text` with
/// `no_update: true`, which visits glyphs in the content stream regardless of OCG visibility.
fn extract_all_text_filter_text(doc: &MuPdfDocument, options: TextFilterOptions) -> String {
    let count = doc.page_count().expect("page_count");
    let mut out = String::new();
    for i in 0..count {
        let mut page = doc.load_pdf_page(i).expect("load_pdf_page");
        page.filter_text(options, |glyph| {
            for &ch in glyph.unicode() {
                out.push(ch);
            }
            TextFilterAction::Keep
        })
        .expect("filter_text");
        out.push('\n');
    }
    out
}

/// Requirement 1 & 2: measures the current behavior of `find_personal_data` and the post-save
/// redaction check on the 3-segment hidden-layer sample.
#[test]
fn poc_current_behavior_personal_data_and_post_save_check() {
    let bytes = build_hidden_layer_pii_pdf(1, 0, 0);
    let mut doc = PdfDocument::from_bytes(&bytes).expect("open sample");

    // Verify fixture structure: 2 default-hidden OCGs, 1 of them unlisted in /Order.
    let summary = doc.oc_properties_summary();
    assert_eq!(summary.hidden_layer_count, 2);
    assert_eq!(summary.unlisted_hidden_count, 1);

    // 1. Current `find_personal_data`: finds ONLY the normal visible Taiwan ID (1 of 3).
    let found = doc.find_personal_data(&pii_query()).expect("find");
    assert_eq!(
        found.matches.len(),
        1,
        "current find_personal_data only finds visible text"
    );
    assert_eq!(found.matches[0].category, PersonalDataCategory::TaiwanId);
    assert_eq!(found.matches[0].preview, "A12****789");

    // 2. Real `apply_redactions` + `save_checked` covering all 3 segments:
    // MuPDF's `pdf_redact_page` actually removes all 3 segments from the content stream,
    // and `save_checked` reports 0 remaining places.
    for area in [RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED] {
        doc.add_redaction(0, area).expect("add redaction");
    }
    doc.apply_redactions().expect("apply redactions");
    let mut saved = Vec::new();
    let written = doc.save_checked(&mut saved).expect("save_checked");
    assert_eq!(written.redaction.expect("redaction check").places, 0);

    // Independently confirm all 3 segments really were stripped from the saved file even when
    // `/OCProperties` is removed.
    let raw_saved = MuPdfDocument::from_bytes(&saved).expect("open saved");
    raw_saved
        .catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete OCProperties");
    assert_eq!(
        count_targets(&extract_all_text_stext(&raw_saved)),
        (0, 0, 0),
        "real apply_redactions removes text in normal, listed-hidden, and unlisted-hidden layers"
    );

    // 3. Negative control: cover-only redaction (simulating text left behind in all 3 areas).
    // Current post-save check opens `saved` with default OCGs, so it ONLY sees the normal area
    // and is completely blind to both hidden-layer areas.
    let cover_only_saved = build_cover_only_redacted_bytes(&bytes);
    let default_reopened = MuPdfDocument::from_bytes(&cover_only_saved).expect("reopen default");
    let default_page = default_reopened.load_pdf_page(0).expect("page 0");
    let seen_in_areas = text_in_areas(
        &default_page,
        &[RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED],
    );
    assert!(
        seen_in_areas[0].contains(NORMAL_ID),
        "current check sees normal text: {:?}",
        seen_in_areas[0]
    );
    assert!(
        seen_in_areas[1].is_empty(),
        "current check is blind to listed hidden layer text, got {:?}",
        seen_in_areas[1]
    );
    assert!(
        seen_in_areas[2].is_empty(),
        "current check is blind to unlisted hidden layer text, got {:?}",
        seen_in_areas[2]
    );
    assert_eq!(
        count_targets(&extract_all_text_stext(&default_reopened)),
        (1, 0, 0)
    );

    // 4. Real `PdfDocument::save_checked` blindness on duplicate copies across layers:
    // - Copy 1 of NORMAL_ID is redacted, Copy 2 remains in an unlisted hidden layer -> `places == 0` (missed!).
    // - Copy 1 of HIDDEN_LISTED_PHONE is redacted while layer is OFF, Copy 2 remains in normal
    //   visible text -> `before` captured empty string, so `places == 0` (missed!).
    let dup_bytes = build_duplicate_across_layers_pdf();
    let mut dup_doc = PdfDocument::from_bytes(&dup_bytes).expect("open dup");
    dup_doc.add_redaction(0, RECT_NORMAL).expect("mark normal");
    dup_doc
        .add_redaction(0, RECT_HIDDEN_LISTED)
        .expect("mark hidden listed");
    dup_doc.apply_redactions().expect("apply");
    let mut dup_saved = Vec::new();
    let dup_written = dup_doc
        .save_checked(&mut dup_saved)
        .expect("save_checked dup");
    assert_eq!(
        dup_written.redaction.expect("check").places,
        0,
        "current save_checked misses both: (1) remaining copy in hidden layer, and (2) visible copy of words removed from a hidden layer because `before` was empty"
    );
}

/// Requirement 3(a): temporarily turning ON every OFF entry in `layer_config_ui_info` via the
/// fork's safe UI layer API, then restoring.
#[test]
fn poc_approach_a_toggle_layer_config_ui() {
    let bytes = build_hidden_layer_pii_pdf(1, 0, 0);

    // 1. On `PdfDocument::find_personal_data` using `layers()` / `toggle_layer()`:
    let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
    let before_layers = doc.layers().expect("layers before");
    let before_render = doc.render(0, 1.0, 0).expect("render before");

    let mut toggled_indices = Vec::new();
    for entry in &before_layers.entries {
        if !entry.locked && !entry.visible {
            doc.toggle_layer(entry.index).expect("toggle on");
            toggled_indices.push(entry.index);
        }
    }
    let found = doc.find_personal_data(&pii_query()).expect("find");
    for index in toggled_indices.into_iter().rev() {
        doc.toggle_layer(index).expect("toggle restore");
    }

    // Sees normal + listed hidden (2 of 3), CANNOT see unlisted hidden (not in /Order).
    assert_eq!(found.matches.len(), 2);
    assert_eq!(found.matches[0].category, PersonalDataCategory::TaiwanId);
    assert_eq!(found.matches[1].category, PersonalDataCategory::MobilePhone);
    assert!(
        found
            .matches
            .iter()
            .all(|m| m.category != PersonalDataCategory::Email),
        "approach (a) cannot reach unlisted hidden layers omitted from /Order"
    );

    // User layer state & rendering are restored; saved file keeps original defaults.
    assert_eq!(doc.layers().expect("layers after"), before_layers);
    assert_eq!(doc.render(0, 1.0, 0).expect("render after"), before_render);

    // 2. On cover-only post-save check:
    let cover_only_saved = build_cover_only_redacted_bytes(&bytes);
    let mut reopened = MuPdfDocument::from_bytes(&cover_only_saved).expect("open");
    let seen = with_ui_layers_temporarily_on(&mut reopened, |d| {
        let page = d.load_pdf_page(0).expect("page 0");
        text_in_areas(
            &page,
            &[RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED],
        )
    });
    assert!(seen[0].contains(NORMAL_ID));
    assert!(seen[1].contains(HIDDEN_LISTED_PHONE));
    assert!(
        seen[2].is_empty(),
        "approach (a) still misses unlisted hidden layer in post-save check"
    );
    assert!(!reopened.has_unsaved_changes());

    // 3. Edge cases: locked default-OFF, radio groups, OCMD /AllOff, /Usage /ViewState /OFF.
    let edge_bytes = build_edge_case_ocg_pdf();
    let mut edge_doc = MuPdfDocument::from_bytes(&edge_bytes).expect("open edge");
    let edge_text = with_ui_layers_temporarily_on(&mut edge_doc, extract_all_text_stext);
    assert!(
        !edge_text.contains("locked@example.com"),
        "(a) cannot toggle a /Locked hidden layer"
    );
    assert!(
        !edge_text.contains("radio-a@example.com") && edge_text.contains("radio-b@example.com"),
        "(a) toggling Radio B ON turned Radio A OFF, so single-pass misses Radio A!"
    );
    assert!(
        !edge_text.contains("ocmd@example.com"),
        "(a) cannot reveal /OCMD /AllOff"
    );
    assert!(
        !edge_text.contains("usage@example.com"),
        "(a) cannot override /Usage /ViewState /OFF"
    );
    assert!(
        !edge_text.contains("form@example.com"),
        "(a) misses Form XObject inside locked hidden layer"
    );
    // Note also: toggling Radio B back OFF did NOT turn Radio A back ON!
    // Radio A was originally ON (index 2), and toggling index 3 (Radio B) twice left Radio A OFF!
    assert!(
        !edge_doc
            .layer_config_ui_info(2)
            .expect("radio A info")
            .selected,
        "naive toggle-and-reverse corrupts radio group state: Radio A stays OFF after restoring Radio B!"
    );
}

/// Requirement 3(b): write current document to memory, delete catalog `/OCProperties` in THAT
/// copy, reopen, and read text. Original document and user layer state stay completely untouched.
#[test]
fn poc_approach_b_strip_oc_properties_and_reopen() {
    let bytes = build_hidden_layer_pii_pdf(1, 0, 0);

    // 1. Verify original `PdfDocument` (including custom user toggle state) stays untouched.
    let mut live_doc = PdfDocument::from_bytes(&bytes).expect("open live");
    // Simulate user having toggled Listed Hidden Layer (index 1) ON in the UI:
    live_doc
        .toggle_layer(1)
        .expect("user toggles listed layer ON");
    let user_layers_before = live_doc.layers().expect("layers before");
    let user_render_before = live_doc.render(0, 1.0, 0).expect("render before");
    assert!(user_layers_before.entries[1].visible);

    // Write current document to memory, open that copy, remove catalog /OCProperties, write and
    // reopen to read text with real `PdfDocument::find_personal_data`.
    let mut mem = Vec::new();
    live_doc.save(&mut mem).expect("write live to memory");
    let copy = MuPdfDocument::from_bytes(&mem).expect("open copy");
    copy.catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete OCProperties");
    let mut stripped_bytes = Vec::new();
    let mut opts = PdfWriteOptions::default();
    opts.set_encryption(Encryption::None);
    copy.write_to_with_options(&mut stripped_bytes, opts)
        .expect("write stripped");
    let scan_doc = PdfDocument::from_bytes(&stripped_bytes).expect("reopen stripped");

    let found = scan_doc.find_personal_data(&pii_query()).expect("find");
    assert_eq!(
        found.matches.len(),
        3,
        "approach (b) finds ALL 3 segments (normal, listed hidden, unlisted hidden)"
    );
    assert_eq!(found.matches[0].category, PersonalDataCategory::TaiwanId);
    assert_eq!(found.matches[0].preview, "A12****789");
    assert_eq!(found.matches[1].category, PersonalDataCategory::MobilePhone);
    assert_eq!(found.matches[1].preview, "0912****78");
    assert_eq!(found.matches[2].category, PersonalDataCategory::Email);
    assert_eq!(found.matches[2].preview, "p***c@example.com");

    // Original document's user layer state, rendered image, and saved `/OCProperties` are untouched.
    assert_eq!(live_doc.layers().expect("layers after"), user_layers_before);
    assert_eq!(
        live_doc.render(0, 1.0, 0).expect("render after"),
        user_render_before
    );
    let mut saved_live = Vec::new();
    live_doc.save(&mut saved_live).expect("save live");
    let reopened_live = PdfDocument::from_bytes(&saved_live).expect("reopen live");
    let saved_summary = reopened_live.oc_properties_summary();
    assert_eq!(saved_summary.hidden_layer_count, 2);
    assert_eq!(saved_summary.unlisted_hidden_count, 1);

    // 2. Also verify ALL tricky edge cases (locked OFF, BOTH radio options simultaneously,
    // /OCMD /AllOff, /Usage /ViewState /OFF, Form XObject inside hidden layer):
    let edge_raw = MuPdfDocument::from_bytes(&build_edge_case_ocg_pdf()).expect("open edge");
    let edge_stripped = strip_oc_properties_write_reopen(&edge_raw);
    let edge_reopened = MuPdfDocument::from_bytes(&edge_stripped).expect("reopen edge");
    let edge_text = extract_all_text_stext(&edge_reopened);
    for expected in [
        "locked@example.com",
        "radio-a@example.com",
        "radio-b@example.com",
        "ocmd@example.com",
        "usage@example.com",
        "form@example.com",
    ] {
        assert!(
            edge_text.contains(expected),
            "approach (b) must find {expected}, got: {edge_text:?}"
        );
    }
    assert!(!edge_raw.has_unsaved_changes());
}

/// Requirement 3(c): post-save check applying (b) on its own reopened document (both literal
/// write-reopen and lazy single-open deletion before first OCG access).
#[test]
fn poc_approach_c_post_save_check_with_stripped_oc_properties() {
    let bytes = build_hidden_layer_pii_pdf(1, 0, 0);
    let cover_only_saved = build_cover_only_redacted_bytes(&bytes);

    // Variant (c-reopen): open `saved` -> delete /OCProperties -> write -> reopen -> check areas.
    let reread = MuPdfDocument::from_bytes(&cover_only_saved).expect("reopen");
    reread
        .catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete OCProperties");
    let mut stripped_bytes = Vec::new();
    let mut opts = PdfWriteOptions::default();
    opts.set_encryption(Encryption::None);
    reread
        .write_to_with_options(&mut stripped_bytes, opts)
        .expect("write stripped");
    let reread2 = MuPdfDocument::from_bytes(&stripped_bytes).expect("reopen stripped");
    let page = reread2.load_pdf_page(0).expect("page 0");
    let seen = text_in_areas(
        &page,
        &[RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED],
    );
    assert!(seen[0].contains(NORMAL_ID));
    assert!(seen[1].contains(HIDDEN_LISTED_PHONE));
    assert!(seen[2].contains(HIDDEN_UNLISTED_EMAIL));
    assert_eq!(count_targets(&extract_all_text_stext(&reread2)), (1, 1, 1));

    // Variant (c-lazy): open `saved` -> `page_count()` -> IMMEDIATELY delete `/OCProperties`
    // BEFORE reading any page or OCG -> check areas directly (ZERO extra write, ZERO extra reopen).
    let reread_lazy = MuPdfDocument::from_bytes(&cover_only_saved).expect("reopen lazy");
    assert_eq!(reread_lazy.page_count().expect("page_count"), 1);
    reread_lazy
        .catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete OCProperties");
    let lazy_page = reread_lazy.load_pdf_page(0).expect("page 0");
    let seen_lazy = text_in_areas(
        &lazy_page,
        &[RECT_NORMAL, RECT_HIDDEN_LISTED, RECT_HIDDEN_UNLISTED],
    );
    assert!(seen_lazy[0].contains(NORMAL_ID));
    assert!(seen_lazy[1].contains(HIDDEN_LISTED_PHONE));
    assert!(seen_lazy[2].contains(HIDDEN_UNLISTED_EMAIL));
    assert_eq!(
        count_targets(&extract_all_text_stext(&reread_lazy)),
        (1, 1, 1)
    );

    // Also confirm `c-lazy` works on the duplicate-across-layers file after real redaction:
    // Copy 2 of NORMAL_ID sitting in the unlisted hidden layer IS now caught!
    let dup_bytes = build_duplicate_across_layers_pdf();
    let mut dup_doc = PdfDocument::from_bytes(&dup_bytes).expect("open dup");
    dup_doc.add_redaction(0, RECT_NORMAL).expect("mark normal");
    dup_doc.apply_redactions().expect("apply");
    let mut dup_saved = Vec::new();
    dup_doc.save(&mut dup_saved).expect("save dup");
    let dup_reread = MuPdfDocument::from_bytes(&dup_saved).expect("reopen dup");
    dup_reread
        .catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete OCProperties");
    assert!(
        extract_all_text_stext(&dup_reread).contains(NORMAL_ID),
        "post-save check with /OCProperties stripped now catches the unredacted copy in the unlisted hidden layer"
    );
}

/// Requirement 3(d): other safe approaches available in the `mupdf` fork without modifying the
/// fork, without `unsafe`, and without `mupdf_sys`.
#[test]
fn poc_approach_d_other_safe_mupdf_apis() {
    let bytes = build_hidden_layer_pii_pdf(1, 0, 0);
    let edge_bytes = build_edge_case_ocg_pdf();

    // --- (d1) Single write to memory + open + lazy `catalog().dict_delete("OCProperties")` ---
    // Avoids the second write & second reopen of literal (b) by deleting `/OCProperties` before
    // MuPDF lazily calls `pdf_read_ocg`.
    let live = MuPdfDocument::from_bytes(&bytes).expect("open live");
    // Force `live`'s own `doc->ocg` to be populated first (as happens in normal viewing):
    assert_eq!(count_targets(&extract_all_text_stext(&live)), (1, 0, 0));
    let d1_doc = strip_oc_properties_lazy_single_write(&live);
    assert_eq!(count_targets(&extract_all_text_stext(&d1_doc)), (1, 1, 1));
    // Original doc untouched:
    assert_eq!(count_targets(&extract_all_text_stext(&live)), (1, 0, 0));
    assert!(!live.has_unsaved_changes());

    // Verify edge cases for (d1):
    let edge_live = MuPdfDocument::from_bytes(&edge_bytes).expect("open edge live");
    let edge_d1 = strip_oc_properties_lazy_single_write(&edge_live);
    let edge_d1_text = extract_all_text_stext(&edge_d1);
    for expected in [
        "locked@example.com",
        "radio-a@example.com",
        "radio-b@example.com",
        "ocmd@example.com",
        "usage@example.com",
        "form@example.com",
    ] {
        assert!(edge_d1_text.contains(expected), "(d1) must find {expected}");
    }

    // Critical invariant check for (d1)/(c-lazy): if `doc->ocg` WAS already populated before
    // `dict_delete("OCProperties")`, MuPDF keeps its cached `doc->ocg` and still hides layers!
    let already_loaded = MuPdfDocument::from_bytes(&bytes).expect("open already_loaded");
    let _ = already_loaded
        .count_layer_config_ui()
        .expect("triggers pdf_read_ocg");
    already_loaded
        .catalog()
        .expect("catalog")
        .dict_delete("OCProperties")
        .expect("delete after read_ocg");
    assert_eq!(
        count_targets(&extract_all_text_stext(&already_loaded)),
        (1, 0, 0),
        "deleting /OCProperties AFTER pdf_read_ocg has no effect because MuPDF caches doc->ocg"
    );

    // --- (d2) `PdfDocument::new()` + `insert_pdf` (graft pages into a fresh catalog with NO
    // `/OCProperties`, avoiding PDF serialization & re-parsing completely) ---
    let d2_doc = clone_pages_via_insert_pdf(&live);
    assert_eq!(count_targets(&extract_all_text_stext(&d2_doc)), (1, 1, 1));
    assert_eq!(count_targets(&extract_all_text_stext(&live)), (1, 0, 0));
    assert!(!live.has_unsaved_changes());

    let edge_d2 = clone_pages_via_insert_pdf(&edge_live);
    let edge_d2_text = extract_all_text_stext(&edge_d2);
    for expected in [
        "locked@example.com",
        "radio-a@example.com",
        "radio-b@example.com",
        "ocmd@example.com",
        "usage@example.com",
        "form@example.com",
    ] {
        assert!(edge_d2_text.contains(expected), "(d2) must find {expected}");
    }

    // --- (d3) `PdfPage::filter_text` with `no_update: true` (content sanitize filter from #748) ---
    // Runs directly on the live document with zero copy/write/reopen!
    let live_d3 = MuPdfDocument::from_bytes(&bytes).expect("open live_d3");
    let objs_before = live_d3.count_objects().expect("count_objects before");
    let no_forms_opts = TextFilterOptions {
        recurse: false,
        instance_forms: false,
        ascii: false,
        no_update: true,
        newlines: false,
    };
    let d3_text = extract_all_text_filter_text(&live_d3, no_forms_opts);
    assert_eq!(
        count_targets(&d3_text),
        (1, 1, 1),
        "(d3) filter_text(no_update: true, instance_forms: false) reads all 3 segments directly on live doc"
    );
    assert!(!live_d3.has_unsaved_changes());
    assert_eq!(
        live_d3.count_objects().expect("count_objects after"),
        objs_before
    );

    // Check Form XObject behavior & side effects of `filter_text`:
    let edge_d3_no_forms = MuPdfDocument::from_bytes(&edge_bytes).expect("open edge d3");
    let edge_d3_no_forms_text = extract_all_text_filter_text(&edge_d3_no_forms, no_forms_opts);
    for expected in [
        "locked@example.com",
        "radio-a@example.com",
        "radio-b@example.com",
        "ocmd@example.com",
        "usage@example.com",
    ] {
        assert!(
            edge_d3_no_forms_text.contains(expected),
            "(d3) without forms sees {expected}"
        );
    }
    assert!(
        !edge_d3_no_forms_text.contains("form@example.com"),
        "(d3) with instance_forms: false misses text inside Form XObjects"
    );

    // With `instance_forms: true, no_update: true`: DOES see Form XObjects,
    // BUT mutates the live document by adding unreferenced form copies to xref!
    let edge_d3_forms = MuPdfDocument::from_bytes(&edge_bytes).expect("open edge d3 forms");
    let edge_objs_before = edge_d3_forms.count_objects().expect("objs before");
    let with_forms_opts = TextFilterOptions {
        recurse: false,
        instance_forms: true,
        ascii: false,
        no_update: true,
        newlines: false,
    };
    let edge_d3_forms_text = extract_all_text_filter_text(&edge_d3_forms, with_forms_opts);
    assert!(
        edge_d3_forms_text.contains("form@example.com"),
        "(d3) with instance_forms: true sees Form XObjects"
    );
    let edge_objs_after = edge_d3_forms.count_objects().expect("objs after");
    assert!(
        edge_objs_after > edge_objs_before || edge_d3_forms.has_unsaved_changes(),
        "(d3) with instance_forms: true dirties the live document (objs {edge_objs_before} -> {edge_objs_after}, dirty={})",
        edge_d3_forms.has_unsaved_changes()
    );

    // With `recurse: true, instance_forms: false, no_update: true`: sees Form XObjects without
    // dirtying the live document, BUT delivers Form XObject glyphs in form-local coordinates
    // (ignoring the `1 0 0 1 150 200 cm` placement), so redaction boxes would be misplaced!
    let edge_d3_recurse = MuPdfDocument::from_bytes(&edge_bytes).expect("open edge d3 recurse");
    let recurse_objs_before = edge_d3_recurse.count_objects().expect("objs before");
    let recurse_opts = TextFilterOptions {
        recurse: true,
        instance_forms: false,
        ascii: false,
        no_update: true,
        newlines: false,
    };
    let mut recurse_form_x0 = None;
    let mut recurse_text = String::new();
    {
        let mut page = edge_d3_recurse.load_pdf_page(0).expect("page 0");
        page.filter_text(recurse_opts, |glyph| {
            for &ch in glyph.unicode() {
                if glyph.in_form_xobject() && recurse_form_x0.is_none() {
                    recurse_form_x0 = Some(glyph.bounds().x0);
                }
                recurse_text.push(ch);
            }
            TextFilterAction::Keep
        })
        .expect("filter_text recurse");
    }
    assert!(
        recurse_text.contains("form@example.com"),
        "(d3) with recurse: true sees Form XObjects"
    );
    assert_eq!(
        edge_d3_recurse.count_objects().expect("objs after"),
        recurse_objs_before
    );
    assert!(!edge_d3_recurse.has_unsaved_changes());
    // Compare form glyph x0: in page space it is at 72 + 150 = 222, whereas `recurse: true`
    // reports form-local x0 ~ 72!
    let stext_form_x0 = {
        let p = edge_d1.load_pdf_page(0).expect("d1 page 0");
        let tp = p.to_text_page(TextPageFlags::empty()).expect("tp");
        let mut found_x0 = None;
        'outer: for block in tp.blocks() {
            for line in block.lines() {
                let mut s = String::new();
                let mut first_x0 = None;
                for ch in line.chars() {
                    if let Some(c) = ch.char() {
                        if first_x0.is_none() {
                            first_x0 = Some(ch.quad().ul.x);
                        }
                        s.push(c);
                    }
                }
                if s.contains("form@example.com") {
                    found_x0 = first_x0;
                    break 'outer;
                }
            }
        }
        found_x0.expect("form@example.com in d1 stext")
    };
    let recurse_x0 = recurse_form_x0.expect("form glyph in recurse");
    assert!(
        (stext_form_x0 - 222.0).abs() < 5.0,
        "stext places translated Form XObject at page x0 ~ 222, got {stext_form_x0}"
    );
    assert!(
        (recurse_x0 - 72.0).abs() < 5.0,
        "filter_text(recurse: true) reports form-local x0 ~ 72 instead of page x0 ~ 222, got {recurse_x0}"
    );

    // Also demonstrate why `filter_text` cannot replace `stext` directly for PII regex matching:
    // two strings positioned with `Td` and no space glyph are concatenated with no separator.
    let td_pdf = {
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
        let stream = format!(
            "BT /F1 14 Tf 72 700 Td ({NORMAL_ID}) Tj 150 0 Td ({HIDDEN_LISTED_PHONE}) Tj ET\n"
        );
        let content_id = add_obj(&format!(
            "<< /Length {} >>\nstream\n{stream}endstream",
            stream.len()
        ));
        let pages_id = content_id + 2;
        let page_id = add_obj(&format!(
            "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >> >>"
        ));
        assert_eq!(
            add_obj(&format!(
                "<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>"
            )),
            pages_id
        );
        let catalog_id = add_obj(&format!("<< /Type /Catalog /Pages {pages_id} 0 R >>"));
        finish_pdf(&mut out, &offsets, catalog_id);
        out
    };
    let td_raw = MuPdfDocument::from_bytes(&td_pdf).expect("open td_pdf");
    let td_filter_text = extract_all_text_filter_text(&td_raw, no_forms_opts);
    assert!(
        td_filter_text.contains(&format!("{NORMAL_ID}{HIDDEN_LISTED_PHONE}")),
        "filter_text concatenates Td-separated words without inserting a space: {td_filter_text:?}"
    );
    let td_stext = extract_all_text_stext(&td_raw);
    assert!(
        !td_stext.contains(&format!("{NORMAL_ID}{HIDDEN_LISTED_PHONE}"))
            && td_stext.contains(NORMAL_ID)
            && td_stext.contains(HIDDEN_LISTED_PHONE),
        "stext inserts space/line separation between Td-positioned words: {td_stext:?}"
    );
}

fn median_ms(mut samples: [f64; 3]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[1]
}

fn bench_median_ms(mut f: impl FnMut()) -> f64 {
    // 1 warmup + 3 measured runs, return median in milliseconds.
    f();
    let mut samples = [0.0; 3];
    for slot in &mut samples {
        let t0 = Instant::now();
        f();
        *slot = t0.elapsed().as_secs_f64() * 1000.0;
    }
    median_ms(samples)
}

/// Requirement 3 timing benchmark: measures all approaches on a 100-page PDF (text-only ~148 KB,
/// plus a 100-page PDF with ~5 MB of stream payload to show file-size scaling).
#[test]
fn poc_benchmark_100_pages() {
    for (label, padding_per_page) in [("100p text-only", 0usize), ("100p + 5MB streams", 50_000)] {
        let bytes = build_hidden_layer_pii_pdf(100, 10, padding_per_page);
        let size_kb = bytes.len() / 1024;

        let base_worker = PdfDocument::from_bytes(&bytes).expect("open baseline");
        let ms_base_find = bench_median_ms(|| {
            let found = base_worker.find_personal_data(&pii_query()).expect("find");
            assert_eq!(found.matches.len(), 100);
        });

        let mut live = MuPdfDocument::from_bytes(&bytes).expect("open live");
        let ms_base_stext = bench_median_ms(|| {
            assert_eq!(count_targets(&extract_all_text_stext(&live)), (100, 0, 0));
        });

        // (a) Toggle UI layers ON -> stext -> restore
        let ms_a = bench_median_ms(|| {
            let counts = with_ui_layers_temporarily_on(&mut live, |d| {
                count_targets(&extract_all_text_stext(d))
            });
            assert_eq!(counts, (100, 100, 0));
        });

        // (b) Write to memory -> open -> delete /OCProperties -> write -> reopen -> stext
        let ms_b = bench_median_ms(|| {
            let stripped = strip_oc_properties_write_reopen(&live);
            let reopened = MuPdfDocument::from_bytes(&stripped).expect("reopen b");
            assert_eq!(
                count_targets(&extract_all_text_stext(&reopened)),
                (100, 100, 100)
            );
        });

        // (b) running full `PdfDocument::find_personal_data` on the reopened copy
        let ms_b_find = bench_median_ms(|| {
            let stripped = strip_oc_properties_write_reopen(&live);
            let worker = PdfDocument::from_bytes(&stripped).expect("reopen worker b");
            let found = worker.find_personal_data(&pii_query()).expect("find b");
            assert_eq!(found.matches.len(), 300);
        });

        // (c) Baseline post-save check (open `bytes` + stext without touching /OCProperties)
        let ms_c_base = bench_median_ms(|| {
            let c_base = MuPdfDocument::from_bytes(&bytes).expect("c base open");
            assert_eq!(count_targets(&extract_all_text_stext(&c_base)), (100, 0, 0));
        });

        // (c-reopen) Post-save check: open -> delete /OCProperties -> write -> reopen -> stext
        let ms_c_reopen = bench_median_ms(|| {
            let c_reread = MuPdfDocument::from_bytes(&bytes).expect("c open");
            c_reread
                .catalog()
                .expect("catalog")
                .dict_delete("OCProperties")
                .expect("delete OCProperties");
            let mut c_stripped = Vec::new();
            let mut c_opts = PdfWriteOptions::default();
            c_opts.set_encryption(Encryption::None);
            c_reread
                .write_to_with_options(&mut c_stripped, c_opts)
                .expect("c write stripped");
            let c_reopened = MuPdfDocument::from_bytes(&c_stripped).expect("c reopen");
            assert_eq!(
                count_targets(&extract_all_text_stext(&c_reopened)),
                (100, 100, 100)
            );
        });

        // (c-lazy) Post-save check: open -> immediate dict_delete -> stext
        let ms_c_lazy = bench_median_ms(|| {
            let c_lazy = MuPdfDocument::from_bytes(&bytes).expect("c lazy open");
            c_lazy
                .catalog()
                .expect("catalog")
                .dict_delete("OCProperties")
                .expect("delete OCProperties");
            assert_eq!(
                count_targets(&extract_all_text_stext(&c_lazy)),
                (100, 100, 100)
            );
        });

        // (d1) Single write to memory -> open -> immediate dict_delete -> stext
        let ms_d1_prep = bench_median_ms(|| {
            let _ = strip_oc_properties_lazy_single_write(&live);
        });
        let ms_d1 = bench_median_ms(|| {
            let d1_doc = strip_oc_properties_lazy_single_write(&live);
            assert_eq!(
                count_targets(&extract_all_text_stext(&d1_doc)),
                (100, 100, 100)
            );
        });

        // (d2) `PdfDocument::new()` + `insert_pdf` -> stext (zero serialization)
        let ms_d2 = bench_median_ms(|| {
            let d2_doc = clone_pages_via_insert_pdf(&live);
            assert_eq!(
                count_targets(&extract_all_text_stext(&d2_doc)),
                (100, 100, 100)
            );
        });

        // (d3) `PdfPage::filter_text` (`no_update: true, instance_forms: false`) on live doc
        let no_forms_opts = TextFilterOptions {
            recurse: false,
            instance_forms: false,
            ascii: false,
            no_update: true,
            newlines: false,
        };
        let ms_d3 = bench_median_ms(|| {
            assert_eq!(
                count_targets(&extract_all_text_filter_text(&live, no_forms_opts)),
                (100, 100, 100)
            );
        });

        println!(
            "\n=== Benchmark (median of 3): {label} ({size_kb} KB, 100 pages, 300 PII items) ===\n\
             baseline find_personal_data (100/300): {:>8.2} ms\n\
             baseline stext              (100/300): {:>8.2} ms\n\
             (a) toggle UI + stext       (200/300): {:>8.2} ms\n\
             (b) write+del+write+reopen  (300/300): {:>8.2} ms (with find_personal_data: {:.2} ms)\n\
             (c) baseline open+stext     (100/300): {:>8.2} ms\n\
             (c-reopen) open+del+w+open  (300/300): {:>8.2} ms\n\
             (c-lazy)   open+del+stext   (300/300): {:>8.2} ms\n\
             (d1) 1x write+open+del      (300/300): {:>8.2} ms (prep only: {:.2} ms)\n\
             (d2) new+insert_pdf+stext   (300/300): {:>8.2} ms\n\
             (d3) filter_text no_update  (300/300): {:>8.2} ms",
            ms_base_find,
            ms_base_stext,
            ms_a,
            ms_b,
            ms_b_find,
            ms_c_base,
            ms_c_reopen,
            ms_c_lazy,
            ms_d1,
            ms_d1_prep,
            ms_d2,
            ms_d3,
        );
    }
}
