//! Integration tests for ADR 0038 (#803): post-save redaction check (B2-20) reading
//! object-level alternate text (`/ActualText`, `/Alt`, `/E`, `/T` in named
//! `/Resources /Properties` across every page and all structure elements under
//! `/StructTreeRoot /K` and `/ParentTree`).
//!
//! Inline marked-content dictionaries (`BDC` / `DP` directly in content streams) are not read yet
//! (#803; waiting for the read-only content-filter wrapper in the MuPDF fork).

use ipc_contract::types::{Rect, RedactionCheck};
use mupdf::pdf::{Encryption, PdfDocument as MuPdfDocument, PdfWriteOptions};
use pdf_worker::engine::PdfDocument as WorkerPdfDocument;

#[allow(dead_code)]
mod common;

const SECRET: &str = "SECRET-ALPHA-123";

/// Area covering the line drawn at PDF y = 650 (top-down y ≈ 142).
const AREA: Rect = Rect {
    x0: 60.0,
    y0: 120.0,
    x1: 330.0,
    y1: 150.0,
};

fn redact_page_zero_and_check(pdf: &[u8], password: Option<&str>) -> RedactionCheck {
    let mut doc = WorkerPdfDocument::open(pdf, password).expect("open worker doc");
    doc.add_redaction(0, AREA).expect("mark");
    doc.apply_redactions().expect("apply");
    let mut out = Vec::new();
    let written = doc.save_checked(&mut out).expect("save_checked");
    assert!(!written.incremental, "unsigned document is rewritten whole");
    written.redaction.expect("redaction check present")
}

/// Two-page PDF where page 1 has `page1_secret` at y = 650 (to be redacted), page 2 has only
/// public visible text plus a tagged vector graphic (MCID 0, so MuPDF's text extractor does not
/// emit `/ActualText` into `page_words`), and page 2 carries a structure element under
/// `/StructTreeRoot /K` with `page2_struct_entry` (for example `/Alt (SECRET-ALPHA-123)`).
fn pdf_two_pages_struct_elem(page1_secret: &str, page2_struct_entry: &str) -> Vec<u8> {
    let p1 = format!(
        "BT /F1 18 Tf 72 700 Td (Page one public) Tj ET\n\
         BT /F1 18 Tf 72 650 Td ({page1_secret}) Tj ET\n"
    );
    let p2 = "BT /F1 18 Tf 72 700 Td (Page two public) Tj ET\n\
              /Figure << /MCID 0 >> BDC 0.1 0.3 0.9 rg 280 630 60 30 re f EMC\n";
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 7 0 R >> >> >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R \
         /Resources << /Font << /F1 7 0 R >> >> /StructParents 1 >>"
            .into(),
        format!("<< /Length {} >>\nstream\n{p1}\nendstream", p1.len()),
        format!("<< /Length {} >>\nstream\n{p2}\nendstream", p2.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /StructTreeRoot /K [9 0 R] /ParentTree 10 0 R /ParentTreeNextKey 2 >>".into(),
        format!("<< /Type /StructElem /S /Span /P 8 0 R /Pg 4 0 R /K 0 {page2_struct_entry} >>"),
        "<< /Nums [1 [9 0 R]] >>".into(),
    ])
}

/// (a) Page 1 secret also written in page 2's structure element `/Alt`.
#[test]
fn a_page_two_struct_elem_alt_is_caught() {
    let pdf = pdf_two_pages_struct_elem(SECRET, &format!("/Alt ({SECRET})"));
    let check = redact_page_zero_and_check(&pdf, None);
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 1,
            alt_text_unchecked: false,
        }
    );
}

/// (b) Page 1 secret also written in page 2's structure element `/ActualText`.
#[test]
fn b_page_two_struct_elem_actual_text_is_caught() {
    let pdf = pdf_two_pages_struct_elem(SECRET, &format!("/ActualText ({SECRET})"));
    let check = redact_page_zero_and_check(&pdf, None);
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 1,
            alt_text_unchecked: false,
        }
    );
}

/// Page 2 structure element `/E` and `/T` are also read.
#[test]
fn page_two_struct_elem_e_and_t_are_caught() {
    for key in ["E", "T"] {
        let pdf = pdf_two_pages_struct_elem(SECRET, &format!("/{key} ({SECRET})"));
        let check = redact_page_zero_and_check(&pdf, None);
        assert_eq!(
            check,
            RedactionCheck {
                places: 0,
                alt_text_places: 1,
                alt_text_unchecked: false,
            },
            "struct element /{key} must be checked"
        );
    }
}

/// (c) Page 1 secret also written in page 2's named `/Resources /Properties` `/ActualText`.
#[test]
fn c_page_two_named_property_actual_text_is_caught() {
    let p1 = format!(
        "BT /F1 18 Tf 72 700 Td (Page one public) Tj ET\n\
         BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET\n"
    );
    let p2 = "BT /F1 18 Tf 72 700 Td (Page two public) Tj ET\n\
              /Figure /MC2 BDC 0.1 0.3 0.9 rg 280 630 60 30 re f EMC\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 7 0 R >> >> >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R \
         /Resources << /Font << /F1 7 0 R >> /Properties << /MC2 8 0 R >> >> >>"
            .into(),
        format!("<< /Length {} >>\nstream\n{p1}\nendstream", p1.len()),
        format!("<< /Length {} >>\nstream\n{p2}\nendstream", p2.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!("<< /MCID 0 /ActualText ({SECRET}) >>"),
    ]);

    let check = redact_page_zero_and_check(&pdf, None);
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 1,
            alt_text_unchecked: false,
        }
    );
}

/// (d) Page 1 secret also written in a Form XObject drawn by page 2's `/Resources /Properties`
/// `/Alt`.
#[test]
fn d_page_two_form_xobject_named_property_alt_is_caught() {
    let p1 = format!(
        "BT /F1 18 Tf 72 700 Td (Page one public) Tj ET\n\
         BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET\n"
    );
    let p2 = "BT /F1 18 Tf 72 700 Td (Page two public) Tj ET\n\
              q /Fm2 Do Q\n";
    let fm2 = "/Span /FMC2 BDC BT /F1 18 Tf 72 650 Td (Form visible text) Tj ET EMC\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 7 0 R >> >> >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R \
         /Resources << /Font << /F1 7 0 R >> /XObject << /Fm2 8 0 R >> >> >>"
            .into(),
        format!("<< /Length {} >>\nstream\n{p1}\nendstream", p1.len()),
        format!("<< /Length {} >>\nstream\n{p2}\nendstream", p2.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] \
             /Resources << /Font << /F1 7 0 R >> /Properties << /FMC2 9 0 R >> >> \
             /Length {} >>\nstream\n{fm2}\nendstream",
            fm2.len()
        ),
        format!("<< /MCID 0 /Alt ({SECRET}) >>"),
    ]);

    let check = redact_page_zero_and_check(&pdf, None);
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 1,
            alt_text_unchecked: false,
        }
    );
}

/// (e) Page 1 secret also written in a structure element reachable ONLY via `/ParentTree` (not
/// under `/StructTreeRoot /K`).
#[test]
fn e_parent_tree_only_struct_elem_not_under_k_is_caught() {
    let p1 = format!(
        "BT /F1 18 Tf 72 700 Td (Page one public) Tj ET\n\
         BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET\n"
    );
    let p2 = "BT /F1 18 Tf 72 700 Td (Page two public) Tj ET\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 7 0 R >> >> >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R \
         /Resources << /Font << /F1 7 0 R >> >> /StructParents 1 >>"
            .into(),
        format!("<< /Length {} >>\nstream\n{p1}\nendstream", p1.len()),
        format!("<< /Length {} >>\nstream\n{p2}\nendstream", p2.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        // `/K` does NOT reference object 9; only `/ParentTree` does.
        "<< /Type /StructTreeRoot /K [] /ParentTree 10 0 R /ParentTreeNextKey 2 >>".into(),
        format!("<< /Type /StructElem /S /Span /P 8 0 R /Pg 4 0 R /K 0 /Alt ({SECRET}) >>"),
        "<< /Nums [1 [9 0 R]] >>".into(),
    ]);

    let check = redact_page_zero_and_check(&pdf, None);
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 1,
            alt_text_unchecked: false,
        }
    );
}

/// Removed strings shorter than 4 non-whitespace characters are not matched against alternate text
/// (matching the visible-text `MIN_CHECKED_CHARS` rule).
#[test]
fn short_removed_string_under_four_chars_is_ignored_in_alt_text() {
    let pdf = pdf_two_pages_struct_elem("ABC", "/Alt (ABC appears here)");
    let check = redact_page_zero_and_check(&pdf, None);
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 0,
            alt_text_unchecked: false,
        }
    );
}

/// Grouped redaction marks (two lines) match alternate text after stripping all whitespace, and
/// do not falsely match a different number sharing only one segment.
#[test]
fn grouped_redaction_marks_match_alt_text_without_whitespace() {
    let p1 = "BT /F1 18 Tf 72 700 Td (ends with A1234) Tj ET\n\
              BT /F1 18 Tf 72 650 Td (56789 begins line) Tj ET\n";
    let p2 = "BT /F1 18 Tf 72 700 Td (Page two public) Tj ET\n";

    let build = |alt: &str| {
        common::build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R /MarkInfo << /Marked true >> >>"
                .into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
             /Resources << /Font << /F1 7 0 R >> >> >>"
                .into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R \
             /Resources << /Font << /F1 7 0 R >> >> /StructParents 1 >>"
                .into(),
            format!("<< /Length {} >>\nstream\n{p1}\nendstream", p1.len()),
            format!("<< /Length {} >>\nstream\n{p2}\nendstream", p2.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            "<< /Type /StructTreeRoot /K [9 0 R] /ParentTree 10 0 R /ParentTreeNextKey 2 >>".into(),
            format!("<< /Type /StructElem /S /Span /P 8 0 R /Pg 4 0 R /K 0 /Alt ({alt}) >>"),
            "<< /Nums [1 [9 0 R]] >>".into(),
        ])
    };

    let search_area = |doc: &WorkerPdfDocument, query: &str| -> Rect {
        let hits = doc.search_page(0, query, true, 8).expect("search").hits;
        assert!(!hits.is_empty(), "query '{query}' not found");
        let points: Vec<_> = hits[0]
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
    };

    // Matching combined string (even with spaces inside /Alt) counts as 1 alt-text place.
    let mut doc = WorkerPdfDocument::from_bytes(&build("ID A1234 56789")).expect("open");
    let area1 = search_area(&doc, "A1234");
    let area2 = search_area(&doc, "56789");
    doc.add_redaction_group(0, &[area1, area2]).expect("group");
    doc.apply_redactions().expect("apply");
    let mut out = Vec::new();
    let check = doc
        .save_checked(&mut out)
        .expect("save_checked")
        .redaction
        .expect("check");
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 1,
            alt_text_unchecked: false,
        }
    );

    // Different suffix (only first piece matches) is NOT a match for the group: 0 places.
    let mut clean_doc = WorkerPdfDocument::from_bytes(&build("wrong A123456780")).expect("open");
    let area1 = search_area(&clean_doc, "A1234");
    let area2 = search_area(&clean_doc, "56789");
    clean_doc
        .add_redaction_group(0, &[area1, area2])
        .expect("group");
    clean_doc.apply_redactions().expect("apply");
    let mut clean_out = Vec::new();
    let clean_check = clean_doc
        .save_checked(&mut clean_out)
        .expect("save_checked")
        .redaction
        .expect("check");
    assert_eq!(
        clean_check,
        RedactionCheck {
            places: 0,
            alt_text_places: 0,
            alt_text_unchecked: false,
        }
    );
}

/// When no removed text remains in alternate text, all three fields are clean (0 / 0 / false).
#[test]
fn clean_alt_text_passes_all_fields() {
    let pdf = pdf_two_pages_struct_elem(SECRET, "/Alt (Completely unrelated description)");
    let check = redact_page_zero_and_check(&pdf, None);
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 0,
            alt_text_unchecked: false,
        }
    );
}

/// Encrypted documents are reopened unencrypted in memory and still have their alternate text
/// verified after saving.
#[test]
fn encrypted_document_alt_text_is_checked_after_saving() {
    let plain = pdf_two_pages_struct_elem(SECRET, &format!("/Alt ({SECRET})"));
    let mu = MuPdfDocument::from_bytes(&plain).expect("open plain");
    let mut options = PdfWriteOptions::default();
    options.set_encryption(Encryption::Aes256);
    options.set_owner_password("owner");
    options.set_user_password("user");
    let mut encrypted = Vec::new();
    mu.write_to_with_options(&mut encrypted, options)
        .expect("encrypt");

    // Confirm opening without a password fails (forcing the unencrypted in-memory reread path).
    assert!(WorkerPdfDocument::open(&encrypted, None).is_err());

    let check = redact_page_zero_and_check(&encrypted, Some("user"));
    assert_eq!(
        check,
        RedactionCheck {
            places: 0,
            alt_text_places: 1,
            alt_text_unchecked: false,
        }
    );
}
