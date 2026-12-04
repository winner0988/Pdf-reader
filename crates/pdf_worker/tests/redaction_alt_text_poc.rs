//! POC for ADR 0038 (#803): removing alternate text (`/ActualText`, `/Alt`, `/E`, `/T`) on
//! redacted pages.
//!
//! Nothing here modifies production code (`crates/pdf_worker/src/`).
//! - Part A locks down what MuPDF leaves behind after `PdfDocument::apply_redactions` + save
//!   across inline BDC/DP properties, named `/Resources /Properties`, Form XObjects, tagged
//!   figures (image & vector), and inherited `/Pages /Resources`, together with B2-20's `places`.
//! - Part B proves an object-level helper (run after applying redactions and before saving) that
//!   strips `/ActualText`, `/Alt`, `/E` from `/Resources /Properties` (page + Form XObjects) and
//!   `/ActualText`, `/Alt`, `/E`, `/T` from structure elements reached via `/StructParents` and
//!   `/StructTreeRoot /ParentTree` (handling both `/Nums` and `/Kids` with bounds).
//! - Part C inspects the rewritten content streams (dictionaries, whitespace, inline images, and
//!   Form XObject instancing) to inform the choice between worker stream rewriting vs. a MuPDF
//!   content-filter option.

use std::collections::HashSet;

use ipc_contract::types::Rect;
use mupdf::pdf::{
    PdfDocument as MuPdfDocument, PdfObject, PdfPage, PdfRedactImageMethod, PdfRedactLineArtMethod,
    PdfRedactOptions, PdfRedactTextMethod, PdfWriteOptions,
};
use pdf_worker::engine::PdfDocument as WorkerPdfDocument;

// Shared with the other test crates, which use helpers this one does not.
#[allow(dead_code)]
mod common;

const SECRET: &str = "SECRET-ALPHA-123";

/// Area covering the line drawn at PDF y = 650 (top-down y ≈ 142), and reaching into the sample
/// image (PDF x 250..370, y 560..680 -> top-down y 112..232) and vector rectangle (PDF x 280..340,
/// y 630..660 -> top-down y 132..162).
const AREA: Rect = Rect {
    x0: 60.0,
    y0: 120.0,
    x1: 330.0,
    y1: 150.0,
};

const MUPDF_AREA: mupdf::Rect = mupdf::Rect {
    x0: AREA.x0,
    y0: AREA.y0,
    x1: AREA.x1,
    y1: AREA.y1,
};

/// Same redaction options as `crates/pdf_worker/src/engine/redaction.rs` (`APPLY`).
const OPTIONS: PdfRedactOptions = PdfRedactOptions {
    black_boxes: true,
    image_method: PdfRedactImageMethod::Pixels,
    line_art: PdfRedactLineArtMethod::RemoveIfTouched,
    text: PdfRedactTextMethod::Remove,
};

fn has(bytes: &[u8], needle: &str) -> bool {
    bytes
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn content_text(page: &PdfPage) -> String {
    let Some(contents) = page.contents().expect("contents") else {
        return String::new();
    };
    let mut bytes = Vec::new();
    if contents.is_array().expect("is_array") {
        for item in contents.array_iter().expect("array_iter") {
            let part = item.expect("content part");
            bytes.extend_from_slice(&part.read_stream().expect("read_stream"));
        }
    } else {
        bytes = contents.read_stream().expect("read_stream");
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn text_of_worker(doc: &WorkerPdfDocument, page: u32) -> String {
    doc.page_text(page, 100_000)
        .expect("page_text")
        .lines
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn text_of_mupdf(doc: &MuPdfDocument, page: i32) -> String {
    doc.load_page(page)
        .expect("load_page")
        .to_text_page(mupdf::TextPageFlags::empty())
        .expect("to_text_page")
        .to_text()
        .expect("to_text")
}

/// Applies redactions on page 0 through the worker's `PdfDocument`, saves with B2-20 check, and
/// returns `(saved_bytes, places)`.
fn worker_redact_and_save(pdf: &[u8]) -> (Vec<u8>, u32) {
    let mut doc = WorkerPdfDocument::from_bytes(pdf).expect("open worker doc");
    doc.add_redaction(0, AREA).expect("mark");
    doc.apply_redactions().expect("apply");
    let mut out = Vec::new();
    let written = doc.save_checked(&mut out).expect("save_checked");
    assert!(!written.incremental, "unsigned document is rewritten whole");
    let check = written.redaction.expect("redaction check present");
    (out, check.places)
}

fn rewrite_mupdf(doc: &MuPdfDocument) -> Vec<u8> {
    let mut options = PdfWriteOptions::default();
    options.set_garbage(true);
    let mut bytes = Vec::new();
    doc.write_to_with_options(&mut bytes, options)
        .expect("write_to_with_options");
    bytes
}

// ---------------------------------------------------------------------------
// Sample PDF builders for Scenarios 1-7
// ---------------------------------------------------------------------------

/// Scenario 1: inline marked-content property dictionary in page content stream:
/// `/Span << /MCID 0 /<key> (SECRET-ALPHA-123) >> BDC ... EMC`.
fn pdf_inline_bdc(key: &str) -> Vec<u8> {
    let content = format!(
        "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
         /Span << /MCID 0 /{key} ({SECRET}) >> BDC BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n\
         BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n"
    );
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> /StructParents 0 >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /StructTreeRoot /K [7 0 R] /ParentTree 8 0 R /ParentTreeNextKey 1 >>".into(),
        "<< /Type /StructElem /S /Span /P 6 0 R /Pg 3 0 R /K 0 >>".into(),
        "<< /Nums [0 [7 0 R]] >>".into(),
    ])
}

/// Scenario 2: named property list in `/Resources /Properties`:
/// `/Span /MC0 BDC ... EMC` with `/Properties << /MC0 6 0 R /OC0 7 0 R >>`.
/// `/OC0` is referenced by `/OC /OC0 BDC ... EMC` so MuPDF's resource sanitizer keeps it.
fn pdf_named_properties() -> Vec<u8> {
    let content = format!(
        "/OC /OC0 BDC BT /F1 18 Tf 72 700 Td (Public line one) Tj ET EMC\n\
         /Span /MC0 BDC BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n\
         BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n"
    );
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> /Properties << /MC0 6 0 R /OC0 7 0 R >> >> \
         /StructParents 0 >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /MCID 0 /ActualText ({SECRET}) /Alt ({SECRET} alt) /E ({SECRET} exp) /Lang (en) >>"
        ),
        "<< /Type /OCG /Name (KeepLayer) >>".into(),
        "<< /Type /StructTreeRoot /K [9 0 R] /ParentTree 10 0 R /ParentTreeNextKey 1 >>".into(),
        "<< /Type /StructElem /S /Span /P 8 0 R /Pg 3 0 R /K 0 >>".into(),
        "<< /Nums [0 [9 0 R]] >>".into(),
    ])
}

/// Scenario 3: Form XObject drawn by page `Do`, containing `BDC` with inline `/ActualText`.
fn pdf_form_xobject_inline_bdc() -> Vec<u8> {
    let page_content = "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
                        q /Fm1 Do Q\n\
                        BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n";
    let form_content = format!(
        "/Span << /MCID 0 /ActualText ({SECRET}) >> BDC \
         BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n"
    );
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{page_content}\nendstream",
            page_content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] \
             /Resources << /Font << /F1 5 0 R >> >> /Length {} >>\nstream\n{form_content}\nendstream",
            form_content.len()
        ),
    ])
}

/// Scenario 4: tagged image — `/Figure` structure element with `/Alt` whose MCID wraps `/Im1 Do`,
/// with the redaction area covering part of the image.
fn pdf_tagged_image() -> Vec<u8> {
    let content = "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
                   /Figure << /MCID 0 >> BDC q 120 0 0 120 250 560 cm /Im1 Do Q EMC\n\
                   BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n";
    let image = "@".repeat(16);
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 7 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /StructParents 0 >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceGray \
             /BitsPerComponent 8 /Length 16 >>\nstream\n{image}\nendstream"
        ),
        "<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 9 0 R /ParentTreeNextKey 1 >>".into(),
        format!("<< /Type /StructElem /S /Figure /P 7 0 R /Pg 3 0 R /K 0 /Alt ({SECRET}) >>"),
        "<< /Nums [0 [8 0 R]] >>".into(),
    ])
}

/// Scenario 5: tagged vector graphics — `/Figure` structure element with `/Alt` (plus `/E` and
/// `/T`) whose MCID wraps a filled rectangle touched by `AREA`, using a `/ParentTree` with
/// `/Kids` -> leaf `/Nums` to exercise multi-level number tree traversal in Part B.
fn pdf_tagged_vector_rect() -> Vec<u8> {
    let content = "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
                   /Figure << /MCID 0 >> BDC 0.1 0.3 0.9 rg 280 630 60 30 re f EMC\n\
                   BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n";
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> /StructParents 0 >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /StructTreeRoot /K [7 0 R] /ParentTree 8 0 R /ParentTreeNextKey 1 >>".into(),
        format!(
            "<< /Type /StructElem /S /Figure /P 6 0 R /Pg 3 0 R /K 0 \
             /Alt ({SECRET}) /E ({SECRET} exp) /T ({SECRET} title) >>"
        ),
        "<< /Kids [9 0 R] >>".into(),
        "<< /Limits [0 0] /Nums [0 [7 0 R]] >>".into(),
    ])
}

/// Scenario 6: `DP` operator with inline properties dictionary `<< /ActualText (...) >>`.
fn pdf_inline_dp() -> Vec<u8> {
    let content = format!(
        "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
         /Span << /ActualText ({SECRET}) >> DP\n\
         BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET\n\
         BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n"
    );
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

/// Scenario 7: two pages sharing the same `/Properties` dictionary (object 8) via `/Resources`
/// inherited from `/Pages`; only page 1 (index 0) is redacted.
/// Page 1 references `/MC0` (with the secret), and page 2 references `/MC1` (whose `/ActualText`
/// matches its visible text so stripping alt keys keeps page 2's text extraction identical).
fn pdf_two_pages_shared_inherited_properties() -> Vec<u8> {
    let page1_content = format!(
        "BT /F1 18 Tf 72 700 Td (Page one public) Tj ET\n\
         /Span /MC0 BDC BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n"
    );
    let page2_content = "BT /F1 18 Tf 72 700 Td (Page two public) Tj ET\n\
                         /Span /MC1 BDC BT /F1 18 Tf 72 650 Td (Page two visible) Tj ET EMC\n";
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 11 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 \
         /Resources << /Font << /F1 7 0 R >> /Properties 8 0 R >> >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /StructParents 0 >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R /StructParents 1 >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{page1_content}\nendstream",
            page1_content.len()
        ),
        format!(
            "<< /Length {} >>\nstream\n{page2_content}\nendstream",
            page2_content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /MC0 9 0 R /MC1 10 0 R >>".into(),
        format!(
            "<< /MCID 0 /ActualText ({SECRET}) /Alt ({SECRET} alt) /E ({SECRET} exp) /Lang (en) >>"
        ),
        "<< /MCID 0 /ActualText (Page two visible) /Alt (Page two alt) /E (Page two exp) /Lang (en) >>"
            .into(),
        "<< /Type /StructTreeRoot /K [12 0 R 13 0 R] /ParentTree 14 0 R /ParentTreeNextKey 2 >>"
            .into(),
        "<< /Type /StructElem /S /Span /P 11 0 R /Pg 3 0 R /K 0 >>".into(),
        "<< /Type /StructElem /S /Span /P 11 0 R /Pg 4 0 R /K 0 /Alt (Page two kept alt) >>".into(),
        "<< /Nums [0 [12 0 R] 1 [13 0 R]] >>".into(),
    ])
}

// ---------------------------------------------------------------------------
// Part A: what MuPDF currently leaves behind (same in 1.28.6 and 1.28.7)
// ---------------------------------------------------------------------------

#[test]
fn a1a_inline_bdc_actual_text_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_inline_bdc("ActualText"));
    assert_eq!(places, 0, "B2-20 currently misses inline /ActualText");
    let reopened = WorkerPdfDocument::from_bytes(&bytes).expect("reopen worker");
    let text = text_of_worker(&reopened, 0);
    assert!(!text.contains(SECRET), "visible text removed: {text}");
    assert!(text.contains("Public line one") && text.contains("Public line two"));

    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let stream = content_text(&mu.load_pdf_page(0).expect("page"));
    assert!(
        stream.contains("/ActualText") && stream.contains(SECRET),
        "inline /ActualText stays in rewritten stream: {stream}"
    );
    assert!(has(&bytes, SECRET));
}

#[test]
fn a1b_inline_bdc_alt_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_inline_bdc("Alt"));
    assert_eq!(places, 0, "B2-20 currently misses inline /Alt");
    let reopened = WorkerPdfDocument::from_bytes(&bytes).expect("reopen worker");
    let text = text_of_worker(&reopened, 0);
    assert!(!text.contains(SECRET), "visible text removed: {text}");
    assert!(text.contains("Public line one") && text.contains("Public line two"));

    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let stream = content_text(&mu.load_pdf_page(0).expect("page"));
    assert!(
        stream.contains("/Alt") && stream.contains(SECRET),
        "inline /Alt stays in rewritten stream: {stream}"
    );
    assert!(has(&bytes, SECRET));
}

#[test]
fn a1c_inline_bdc_expansion_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_inline_bdc("E"));
    assert_eq!(places, 0, "B2-20 currently misses inline /E");
    let reopened = WorkerPdfDocument::from_bytes(&bytes).expect("reopen worker");
    let text = text_of_worker(&reopened, 0);
    assert!(!text.contains(SECRET), "visible text removed: {text}");
    assert!(text.contains("Public line one") && text.contains("Public line two"));

    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let stream = content_text(&mu.load_pdf_page(0).expect("page"));
    assert!(
        stream.contains("/E") && stream.contains(SECRET),
        "inline /E stays in rewritten stream: {stream}"
    );
    assert!(has(&bytes, SECRET));
}

#[test]
fn a2_named_properties_alt_text_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_named_properties());
    assert_eq!(
        places, 0,
        "B2-20 currently misses named /Properties alt text"
    );
    let reopened = WorkerPdfDocument::from_bytes(&bytes).expect("reopen worker");
    let text = text_of_worker(&reopened, 0);
    assert!(!text.contains(SECRET), "visible text removed: {text}");
    assert!(text.contains("Public line one") && text.contains("Public line two"));

    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let page = mu.load_pdf_page(0).expect("page");
    let mc0 = page
        .object()
        .get_dict_inheritable("Resources")
        .expect("Resources")
        .expect("Resources")
        .get_dict("Properties")
        .expect("Properties")
        .expect("Properties")
        .get_dict("MC0")
        .expect("MC0")
        .expect("MC0");
    assert_eq!(
        mc0.get_dict("ActualText")
            .unwrap()
            .unwrap()
            .as_string()
            .unwrap(),
        SECRET
    );
    assert_eq!(
        mc0.get_dict("Alt").unwrap().unwrap().as_string().unwrap(),
        format!("{SECRET} alt")
    );
    assert_eq!(
        mc0.get_dict("E").unwrap().unwrap().as_string().unwrap(),
        format!("{SECRET} exp")
    );
    assert!(has(&bytes, SECRET));
}

#[test]
fn a3_form_xobject_inline_bdc_actual_text_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_form_xobject_inline_bdc());
    assert_eq!(
        places, 0,
        "B2-20 currently misses inline /ActualText inside Form XObject"
    );
    let reopened = WorkerPdfDocument::from_bytes(&bytes).expect("reopen worker");
    let text = text_of_worker(&reopened, 0);
    assert!(
        !text.contains(SECRET),
        "visible text in form removed: {text}"
    );
    assert!(text.contains("Public line one") && text.contains("Public line two"));

    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let page = mu.load_pdf_page(0).expect("page");
    let form = page
        .object()
        .get_dict_inheritable("Resources")
        .expect("Resources")
        .expect("Resources")
        .get_dict("XObject")
        .expect("XObject")
        .expect("XObject")
        .get_dict("Fm1")
        .expect("Fm1")
        .expect("Fm1");
    let form_stream =
        String::from_utf8_lossy(&form.read_stream().expect("form stream")).into_owned();
    assert!(
        form_stream.contains("/ActualText") && form_stream.contains(SECRET),
        "inline /ActualText stays in rewritten Form XObject stream: {form_stream}"
    );
    assert!(has(&bytes, SECRET));
}

#[test]
fn a4_tagged_image_figure_alt_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_tagged_image());
    assert_eq!(places, 0, "B2-20 currently misses image /Figure /Alt");
    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    // Confirm the image itself was actually redacted (pixels changed).
    let page = mu.load_pdf_page(0).expect("page");
    let image = page
        .object()
        .get_dict_inheritable("Resources")
        .unwrap()
        .unwrap()
        .get_dict("XObject")
        .unwrap()
        .unwrap()
        .get_dict("Im1")
        .unwrap()
        .unwrap();
    assert_ne!(
        image.read_stream().unwrap(),
        vec![b'@'; 16],
        "image pixels in redacted area were modified"
    );

    let figure = mu
        .catalog()
        .unwrap()
        .get_dict("StructTreeRoot")
        .unwrap()
        .unwrap()
        .get_dict("K")
        .unwrap()
        .unwrap()
        .get_array(0)
        .unwrap()
        .unwrap();
    let alt = figure
        .get_dict("Alt")
        .unwrap()
        .map(|v| v.as_string().unwrap());
    assert_eq!(alt.as_deref(), Some(SECRET));
    assert!(has(&bytes, SECRET));
}

#[test]
fn a5_tagged_vector_figure_alt_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_tagged_vector_rect());
    assert_eq!(places, 0, "B2-20 currently misses vector /Figure /Alt");
    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let page = mu.load_pdf_page(0).expect("page");
    // Confirm the touched vector rectangle was actually removed.
    let stream = content_text(&page);
    assert!(
        !stream.contains("280 630 60 30 re"),
        "vector rectangle was removed: {stream}"
    );

    let figure = mu
        .catalog()
        .unwrap()
        .get_dict("StructTreeRoot")
        .unwrap()
        .unwrap()
        .get_dict("K")
        .unwrap()
        .unwrap()
        .get_array(0)
        .unwrap()
        .unwrap();
    let alt = figure
        .get_dict("Alt")
        .unwrap()
        .map(|v| v.as_string().unwrap());
    let exp = figure
        .get_dict("E")
        .unwrap()
        .map(|v| v.as_string().unwrap());
    let title = figure
        .get_dict("T")
        .unwrap()
        .map(|v| v.as_string().unwrap());
    assert_eq!(alt.as_deref(), Some(SECRET));
    assert_eq!(exp.as_deref(), Some(&format!("{SECRET} exp")[..]));
    assert_eq!(title.as_deref(), Some(&format!("{SECRET} title")[..]));
    assert!(has(&bytes, SECRET));
}

#[test]
fn a6_inline_dp_actual_text_stays_after_redaction() {
    let (bytes, places) = worker_redact_and_save(&pdf_inline_dp());
    assert_eq!(places, 0, "B2-20 currently misses inline DP /ActualText");
    let reopened = WorkerPdfDocument::from_bytes(&bytes).expect("reopen worker");
    let text = text_of_worker(&reopened, 0);
    assert!(!text.contains(SECRET), "visible text removed: {text}");
    assert!(text.contains("Public line one") && text.contains("Public line two"));

    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let stream = content_text(&mu.load_pdf_page(0).expect("page"));
    assert!(
        stream.contains("/ActualText") && stream.contains(SECRET) && stream.contains("DP"),
        "inline DP /ActualText stays in rewritten stream: {stream}"
    );
    assert!(has(&bytes, SECRET));
}

#[test]
fn a7_shared_inherited_properties_stays_after_redacting_page_one() {
    let (bytes, places) = worker_redact_and_save(&pdf_two_pages_shared_inherited_properties());
    assert_eq!(
        places, 0,
        "B2-20 currently misses shared inherited /Properties alt text"
    );
    let reopened = WorkerPdfDocument::from_bytes(&bytes).expect("reopen worker");
    let p1_text = text_of_worker(&reopened, 0);
    let p2_text = text_of_worker(&reopened, 1);
    assert!(
        !p1_text.contains(SECRET),
        "page 1 secret removed: {p1_text}"
    );
    assert!(p1_text.contains("Page one public"));
    assert!(p2_text.contains("Page two public") && p2_text.contains("Page two visible"));

    let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen mupdf");
    let p1 = mu.load_pdf_page(0).expect("page 1");
    let mc0 = p1
        .object()
        .get_dict_inheritable("Resources")
        .unwrap()
        .unwrap()
        .get_dict("Properties")
        .unwrap()
        .unwrap()
        .get_dict("MC0")
        .unwrap()
        .unwrap();
    assert_eq!(
        mc0.get_dict("ActualText")
            .unwrap()
            .unwrap()
            .as_string()
            .unwrap(),
        SECRET
    );
    assert!(has(&bytes, SECRET));
}

// ---------------------------------------------------------------------------
// Part B: object-level stripping helper (test-only POC, not production code)
// ---------------------------------------------------------------------------

const MAX_RESOURCE_DEPTH: usize = 32;
const MAX_RESOURCE_NODES: usize = 10_000;
const MAX_PARENT_TREE_DEPTH: usize = 64;
const MAX_PARENT_TREE_NODES: usize = 100_000;
const MAX_PARENT_TREE_ITEMS: usize = 1_000_000;

const PROPERTY_ALT_KEYS: &[&str] = &["ActualText", "Alt", "E"];
const STRUCT_ELEM_ALT_KEYS: &[&str] = &["ActualText", "Alt", "E", "T"];

fn indirect_num(obj: &PdfObject) -> Result<Option<i32>, mupdf::Error> {
    if obj.is_indirect()? {
        let num = obj.as_indirect()?;
        if num > 0 {
            return Ok(Some(num));
        }
    }
    Ok(None)
}

/// Strips `/ActualText`, `/Alt`, `/E` from every named dictionary under `/Resources /Properties`
/// of `redacted_pages` and their Form XObjects (recursively, bounded), and strips `/ActualText`,
/// `/Alt`, `/E`, `/T` from structure elements referenced by their `/StructParents` entries in
/// `/StructTreeRoot /ParentTree`.
fn strip_alt_text_objects(doc: &MuPdfDocument, redacted_pages: &[i32]) -> Result<(), mupdf::Error> {
    let mut struct_parents = HashSet::new();
    let mut visited_resources = HashSet::new();
    let mut visited_xobjects = HashSet::new();
    let mut resource_nodes = 0usize;

    let mut stack: Vec<(PdfObject, usize)> = Vec::new();
    for &page_index in redacted_pages {
        let page = doc.load_pdf_page(page_index)?;
        let page_obj = page.object();
        if let Some(sp) = page_obj.get_dict("StructParents")?
            && sp.is_int()?
        {
            struct_parents.insert(sp.as_int()?);
        }
        // Check both the page's own /Resources (which pdf_redact_page materializes onto the page)
        // and any inherited /Resources along its /Parent chain so shared /Pages /Resources
        // dictionaries are stripped as well.
        if let Some(resources) = page_obj.get_dict_inheritable("Resources")? {
            stack.push((resources, 0));
        }
        let mut seen_parents = HashSet::new();
        let mut cursor = page_obj.get_dict("Parent")?;
        for _ in 0..MAX_RESOURCE_DEPTH {
            let Some(parent) = cursor else {
                break;
            };
            if let Some(num) = indirect_num(&parent)?
                && !seen_parents.insert(num)
            {
                break;
            }
            if let Some(resources) = parent.get_dict("Resources")? {
                stack.push((resources, 0));
            }
            cursor = parent.get_dict("Parent")?;
        }
    }

    while let Some((resources, depth)) = stack.pop() {
        if depth > MAX_RESOURCE_DEPTH || resource_nodes >= MAX_RESOURCE_NODES {
            break;
        }
        resource_nodes += 1;

        if let Some(num) = indirect_num(&resources)?
            && !visited_resources.insert(num)
        {
            continue;
        }
        if !resources.is_dict()? {
            continue;
        }

        if let Some(props) = resources.get_dict("Properties")?
            && props.is_dict()?
        {
            for entry in props.dict_iter()?.take(MAX_RESOURCE_NODES) {
                let (_, mut value) = entry?;
                if value.is_dict()? {
                    for &key in PROPERTY_ALT_KEYS {
                        value.dict_delete(key)?;
                    }
                }
            }
        }

        if let Some(xobjects) = resources.get_dict("XObject")?
            && xobjects.is_dict()?
        {
            for entry in xobjects.dict_iter()?.take(MAX_RESOURCE_NODES) {
                let (_, xobj) = entry?;
                if let Some(num) = indirect_num(&xobj)?
                    && !visited_xobjects.insert(num)
                {
                    continue;
                }
                if !xobj.is_dict()? {
                    continue;
                }
                let is_form = xobj.get_dict("Subtype")?.is_some_and(|sub| {
                    sub.is_name().unwrap_or(false) && sub.as_name().ok().as_deref() == Some(b"Form")
                });
                if !is_form {
                    continue;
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

    if struct_parents.is_empty() {
        return Ok(());
    }

    let Some(struct_root) = doc.catalog()?.get_dict("StructTreeRoot")? else {
        return Ok(());
    };
    let Some(parent_tree) = struct_root.get_dict("ParentTree")? else {
        return Ok(());
    };

    strip_parent_tree(&parent_tree, &struct_parents)
}

/// Walks a PDF number tree (`/ParentTree`, supporting `/Kids` and `/Nums` with depth/node/item
/// limits) and strips `/ActualText`, `/Alt`, `/E`, `/T` from structure elements whose key is in
/// `target_keys`.
fn strip_parent_tree(root: &PdfObject, target_keys: &HashSet<i32>) -> Result<(), mupdf::Error> {
    let mut visited_nodes = HashSet::new();
    let mut visited_elems = HashSet::new();
    let mut total_nodes = 0usize;
    let mut total_items = 0usize;
    let mut stack = vec![(root.clone(), 0usize)];

    while let Some((node, depth)) = stack.pop() {
        total_nodes = total_nodes.saturating_add(1);
        if total_nodes > MAX_PARENT_TREE_NODES || depth > MAX_PARENT_TREE_DEPTH {
            break;
        }
        if let Some(num) = indirect_num(&node)?
            && !visited_nodes.insert(num)
        {
            continue;
        }
        if !node.is_dict()? {
            continue;
        }

        if let Some(kids) = node.get_dict("Kids")?
            && kids.is_array()?
        {
            for kid in kids.array_iter()? {
                total_items = total_items.saturating_add(1);
                if total_items > MAX_PARENT_TREE_ITEMS {
                    return Ok(());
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
                if total_items > MAX_PARENT_TREE_ITEMS {
                    return Ok(());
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
                        if total_items > MAX_PARENT_TREE_ITEMS {
                            return Ok(());
                        }
                        let mut elem = item?;
                        strip_struct_elem(&mut elem, &mut visited_elems)?;
                    }
                } else {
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

/// Snapshot of a structure tree's shape: every element's `/S` tag and a canonical representation
/// of its `/K` (MCIDs, MCR/OBJR types, and child element tags).
#[derive(Debug, PartialEq, Eq)]
struct StructTreeShape {
    element_count: usize,
    elements: Vec<(Option<Vec<u8>>, Vec<String>)>,
}

fn struct_tree_shape(doc: &MuPdfDocument) -> StructTreeShape {
    let Some(root) = doc
        .catalog()
        .expect("catalog")
        .get_dict("StructTreeRoot")
        .expect("StructTreeRoot")
    else {
        return StructTreeShape {
            element_count: 0,
            elements: Vec::new(),
        };
    };

    let mut elements = Vec::new();
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    if let Some(k) = root.get_dict("K").expect("root /K") {
        if k.is_array().expect("is_array") {
            for item in k.array_iter().expect("array_iter") {
                stack.push(item.expect("root kid"));
            }
        } else {
            stack.push(k);
        }
    }

    while let Some(node) = stack.pop() {
        if let Some(num) = indirect_num(&node).expect("indirect_num")
            && !visited.insert(num)
        {
            continue;
        }
        if !node.is_dict().expect("is_dict") {
            continue;
        }
        let tag = node
            .get_dict("S")
            .expect("/S")
            .and_then(|s| s.as_name().ok());
        let mut k_repr = Vec::new();
        if let Some(k) = node.get_dict("K").expect("/K") {
            let items: Vec<PdfObject> = if k.is_array().expect("is_array") {
                k.array_iter()
                    .expect("array_iter")
                    .map(|r| r.expect("kid"))
                    .collect()
            } else {
                vec![k]
            };
            for item in items {
                if item.is_int().expect("is_int") {
                    k_repr.push(format!("MCID:{}", item.as_int().expect("as_int")));
                } else if item.is_dict().expect("is_dict") {
                    let ty = item
                        .get_dict("Type")
                        .expect("Type")
                        .and_then(|t| t.as_name().ok());
                    if matches!(ty.as_deref(), Some(b"MCR" | b"OBJR")) {
                        let mcid = item
                            .get_dict("MCID")
                            .expect("MCID")
                            .and_then(|m| m.as_int().ok());
                        k_repr.push(format!(
                            "{}:{mcid:?}",
                            String::from_utf8_lossy(ty.as_deref().unwrap_or_default())
                        ));
                    } else {
                        let child_s = item
                            .get_dict("S")
                            .expect("child /S")
                            .and_then(|s| s.as_name().ok());
                        k_repr.push(format!(
                            "Elem:{}",
                            String::from_utf8_lossy(child_s.as_deref().unwrap_or_default())
                        ));
                        stack.push(item);
                    }
                }
            }
        }
        elements.push((tag, k_repr));
    }

    StructTreeShape {
        element_count: elements.len(),
        elements,
    }
}

/// Applies MuPDF redaction on page 0, optionally runs the Part B helper before saving, and
/// returns the rewritten bytes.
fn redact_mupdf_and_save(pdf: &[u8], strip_alt: bool) -> Vec<u8> {
    let doc = MuPdfDocument::from_bytes(pdf).expect("open mupdf");
    {
        let mut page = doc.load_pdf_page(0).expect("page 0");
        page.add_redact_annotation(MUPDF_AREA).expect("mark");
        assert!(page.redact_with_options(OPTIONS).expect("redact"));
    }
    if strip_alt {
        strip_alt_text_objects(&doc, &[0]).expect("strip_alt_text_objects");
    }
    rewrite_mupdf(&doc)
}

fn assert_part_b_proof(label: &str, pdf: &[u8], page_count: i32) {
    let orig_doc = MuPdfDocument::from_bytes(pdf).expect("open orig");
    let orig_shape = struct_tree_shape(&orig_doc);

    let without_strip = redact_mupdf_and_save(pdf, false);
    assert!(
        has(&without_strip, SECRET),
        "{label}: negative control — without helper, secret stays in file"
    );
    let doc_without = MuPdfDocument::from_bytes(&without_strip).expect("reopen without");
    let expected_texts: Vec<String> = (0..page_count)
        .map(|p| text_of_mupdf(&doc_without, p))
        .collect();

    let with_strip = redact_mupdf_and_save(pdf, true);
    common::check_qpdf_bytes(&with_strip);
    assert!(
        !has(&with_strip, SECRET),
        "{label}: secret must not appear anywhere in saved bytes after Part B helper"
    );

    let doc_with = MuPdfDocument::from_bytes(&with_strip).expect("reopen with");
    let actual_texts: Vec<String> = (0..page_count)
        .map(|p| text_of_mupdf(&doc_with, p))
        .collect();
    assert_eq!(
        actual_texts, expected_texts,
        "{label}: page text extraction must be unchanged"
    );

    let after_shape = struct_tree_shape(&doc_with);
    assert_eq!(
        after_shape, orig_shape,
        "{label}: structure tree shape (element count and every /K) must be unchanged"
    );
    assert!(
        after_shape.element_count > 0,
        "{label}: test sample must have structure elements"
    );
}

#[test]
fn b2_object_level_strip_removes_named_properties_alt_text() {
    let pdf = pdf_named_properties();
    assert_part_b_proof("Scenario 2 (named /Properties)", &pdf, 1);

    // Non-alt keys (`/MCID`, `/Lang`) and unrelated `/Properties` entries (`/OC0`) stay intact.
    let bytes = redact_mupdf_and_save(&pdf, true);
    let doc = MuPdfDocument::from_bytes(&bytes).expect("reopen");
    let props = doc
        .load_pdf_page(0)
        .unwrap()
        .object()
        .get_dict_inheritable("Resources")
        .unwrap()
        .unwrap()
        .get_dict("Properties")
        .unwrap()
        .unwrap();
    let mc0 = props.get_dict("MC0").unwrap().unwrap();
    for &key in PROPERTY_ALT_KEYS {
        assert!(
            mc0.get_dict(key).unwrap().is_none(),
            "{key} must be deleted"
        );
    }
    assert_eq!(mc0.get_dict("MCID").unwrap().unwrap().as_int().unwrap(), 0);
    assert_eq!(
        mc0.get_dict("Lang").unwrap().unwrap().as_string().unwrap(),
        "en"
    );
    let oc0 = props.get_dict("OC0").unwrap().expect("/OC0 stays");
    assert_eq!(
        oc0.get_dict("Name").unwrap().unwrap().as_string().unwrap(),
        "KeepLayer"
    );
}

#[test]
fn b4_object_level_strip_removes_tagged_image_figure_alt() {
    assert_part_b_proof("Scenario 4 (tagged image)", &pdf_tagged_image(), 1);
}

#[test]
fn b5_object_level_strip_removes_tagged_vector_figure_alt_via_kids_parent_tree() {
    assert_part_b_proof(
        "Scenario 5 (tagged vector with /Kids ParentTree)",
        &pdf_tagged_vector_rect(),
        1,
    );
}

#[test]
fn b7_object_level_strip_removes_shared_inherited_properties_and_affects_page_two() {
    let pdf = pdf_two_pages_shared_inherited_properties();
    assert_part_b_proof("Scenario 7 (shared inherited /Properties)", &pdf, 2);

    let bytes = redact_mupdf_and_save(&pdf, true);
    let doc = MuPdfDocument::from_bytes(&bytes).expect("reopen");

    // Page 2 shares the inherited /Pages /Resources /Properties dictionary, so both /MC0 and
    // page 2's own /MC1 lose their alt keys (accepted trade-off in ADR 0038), while keeping
    // /MCID and /Lang.
    let p2_props = doc
        .load_pdf_page(1)
        .unwrap()
        .object()
        .get_dict_inheritable("Resources")
        .unwrap()
        .unwrap()
        .get_dict("Properties")
        .unwrap()
        .unwrap();
    for entry_name in ["MC0", "MC1"] {
        let entry = p2_props.get_dict(entry_name).unwrap().unwrap();
        for &key in PROPERTY_ALT_KEYS {
            assert!(
                entry.get_dict(key).unwrap().is_none(),
                "page 2 also loses shared {entry_name}/{key}"
            );
        }
        assert_eq!(
            entry
                .get_dict("Lang")
                .unwrap()
                .unwrap()
                .as_string()
                .unwrap(),
            "en"
        );
    }

    // Page 2's own structure element (StructParents = 1) was NOT redacted, so its /Alt stays.
    let p2_elem = doc
        .catalog()
        .unwrap()
        .get_dict("StructTreeRoot")
        .unwrap()
        .unwrap()
        .get_dict("K")
        .unwrap()
        .unwrap()
        .get_array(1)
        .unwrap()
        .unwrap();
    assert_eq!(
        p2_elem
            .get_dict("Alt")
            .unwrap()
            .unwrap()
            .as_string()
            .unwrap(),
        "Page two kept alt"
    );
}

#[test]
fn b_form_xobject_named_properties_and_struct_parents_are_stripped() {
    let page_content = "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
                        q /Fm1 Do Q\n\
                        BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n";
    let form_content = format!("/Span /FMC0 BDC BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n");
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R /MarkInfo << /Marked true >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{page_content}\nendstream",
            page_content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] /StructParents 1 \
             /Resources << /Font << /F1 5 0 R >> /Properties << /FMC0 7 0 R >> >> \
             /Length {} >>\nstream\n{form_content}\nendstream",
            form_content.len()
        ),
        format!("<< /MCID 0 /ActualText ({SECRET}) /Alt ({SECRET} alt) /E ({SECRET} exp) >>"),
        "<< /Type /StructTreeRoot /K [9 0 R] /ParentTree 10 0 R /ParentTreeNextKey 2 >>".into(),
        format!(
            "<< /Type /StructElem /S /Figure /P 8 0 R /Pg 3 0 R /K 0 \
             /Alt ({SECRET} elem) /T ({SECRET} title) >>"
        ),
        "<< /Nums [1 [9 0 R]] >>".into(),
    ]);

    assert_part_b_proof("Form XObject /Properties + /StructParents", &pdf, 1);
}

// ---------------------------------------------------------------------------
// Part C: inspect rewritten content streams (inline dicts, inline images, Form XObject copying)
// ---------------------------------------------------------------------------

/// A page with an inline image (`BI ... ID ... EI`) next to redacted text, to observe how MuPDF
/// rewrites inline images during `pdf_redact_page`.
fn pdf_with_inline_image() -> Vec<u8> {
    let content = format!(
        "BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n\
         /Span << /MCID 0 /ActualText ({SECRET}) >> BDC BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n\
         q 40 0 0 40 72 500 cm BI /W 2 /H 2 /CS /G /BPC 8 ID @@@@ EI Q\n"
    );
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

/// Two pages sharing the same Form XObject `/Fm1` (object 7), only page 1 is redacted, to confirm
/// whether MuPDF instances (copies) `/Fm1` to a new object.
fn pdf_two_pages_shared_form() -> Vec<u8> {
    let page_content = "q /Fm1 Do Q\n";
    let form_content = format!(
        "/Span << /MCID 0 /ActualText ({SECRET}) >> BDC \
         BT /F1 18 Tf 72 650 Td ({SECRET}) Tj ET EMC\n"
    );
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 6 0 R >> /XObject << /Fm1 7 0 R >> >> >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 6 0 R >> /XObject << /Fm1 7 0 R >> >> >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{page_content}\nendstream",
            page_content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 612 792] \
             /Resources << /Font << /F1 6 0 R >> >> /Length {} >>\nstream\n{form_content}\nendstream",
            form_content.len()
        ),
    ])
}

#[test]
fn c_inspect_rewritten_content_streams() {
    // 1. Scenarios 1a, 1b, 1c: tight dictionary formatting without spaces around << >> /Key (Val).
    for key in ["ActualText", "Alt", "E"] {
        let (bytes, _) = worker_redact_and_save(&pdf_inline_bdc(key));
        let mu = MuPdfDocument::from_bytes(&bytes).expect("reopen");
        let stream = content_text(&mu.load_pdf_page(0).expect("page"));
        assert!(
            stream.contains(&format!("/Span<</MCID 0/{key}({SECRET})>>BDC EMC")),
            "unexpected rewritten BDC stream for {key}: {stream}"
        );
    }

    // 2. Scenario 3 (single-page Form XObject): MuPDF copies /Fm1 to a new indirect object.
    let form_pdf = pdf_form_xobject_inline_bdc();
    let orig_mu = MuPdfDocument::from_bytes(&form_pdf).expect("open orig");
    let orig_fm1_xref = orig_mu
        .load_pdf_page(0)
        .unwrap()
        .object()
        .get_dict("Resources")
        .unwrap()
        .unwrap()
        .get_dict("XObject")
        .unwrap()
        .unwrap()
        .get_dict("Fm1")
        .unwrap()
        .unwrap()
        .as_indirect()
        .unwrap();

    let after_doc = MuPdfDocument::from_bytes(&form_pdf).expect("open");
    {
        let mut page = after_doc.load_pdf_page(0).unwrap();
        page.add_redact_annotation(MUPDF_AREA).unwrap();
        assert!(page.redact_with_options(OPTIONS).unwrap());
    }
    let after_fm1 = after_doc
        .load_pdf_page(0)
        .unwrap()
        .object()
        .get_dict("Resources")
        .unwrap()
        .unwrap()
        .get_dict("XObject")
        .unwrap()
        .unwrap()
        .get_dict("Fm1")
        .unwrap()
        .unwrap();
    let after_fm1_xref = after_fm1.as_indirect().unwrap();
    let after_fm1_stream = String::from_utf8_lossy(&after_fm1.read_stream().unwrap()).into_owned();
    assert_ne!(
        orig_fm1_xref, after_fm1_xref,
        "MuPDF copies /Fm1 into a new indirect object even on a single-page document"
    );
    assert!(
        after_fm1_stream.contains(&format!("/Span<</MCID 0/ActualText({SECRET})>>BDC")),
        "unexpected rewritten Form XObject stream: {after_fm1_stream}"
    );

    // 3. Shared Form XObject across two pages: page 1 gets a new copy, page 2 keeps original.
    let shared_form_pdf = pdf_two_pages_shared_form();
    let shared_doc = MuPdfDocument::from_bytes(&shared_form_pdf).expect("open shared");
    {
        let mut page = shared_doc.load_pdf_page(0).unwrap();
        page.add_redact_annotation(MUPDF_AREA).unwrap();
        assert!(page.redact_with_options(OPTIONS).unwrap());
    }
    let p1_fm1_xref = shared_doc
        .load_pdf_page(0)
        .unwrap()
        .object()
        .get_dict("Resources")
        .unwrap()
        .unwrap()
        .get_dict("XObject")
        .unwrap()
        .unwrap()
        .get_dict("Fm1")
        .unwrap()
        .unwrap()
        .as_indirect()
        .unwrap();
    let p2_fm1_xref = shared_doc
        .load_pdf_page(1)
        .unwrap()
        .object()
        .get_dict("Resources")
        .unwrap()
        .unwrap()
        .get_dict("XObject")
        .unwrap()
        .unwrap()
        .get_dict("Fm1")
        .unwrap()
        .unwrap()
        .as_indirect()
        .unwrap();
    assert_ne!(
        p1_fm1_xref, p2_fm1_xref,
        "MuPDF instances Form XObjects (instance_forms=1) so page 1 gets a new Form XObject"
    );

    // 4. Scenario 6 (DP): tight formatting without spaces around << >> /ActualText (Val).
    let (dp_bytes, _) = worker_redact_and_save(&pdf_inline_dp());
    let dp_mu = MuPdfDocument::from_bytes(&dp_bytes).expect("reopen dp");
    let dp_stream = content_text(&dp_mu.load_pdf_page(0).expect("page"));
    assert!(
        dp_stream.contains(&format!("/Span<</ActualText({SECRET})>>DP")),
        "unexpected rewritten DP stream: {dp_stream}"
    );

    // 5. Inline image (BI ... ID ... EI): pdf_redact_page sets filter_opts.ascii = 1, so MuPDF
    // rewrites inline images with ASCIIHex encoding (/F/AHx ... > EI).
    let (ii_bytes, _) = worker_redact_and_save(&pdf_with_inline_image());
    let ii_mu = MuPdfDocument::from_bytes(&ii_bytes).expect("reopen ii");
    let ii_stream = content_text(&ii_mu.load_pdf_page(0).expect("page"));
    assert!(
        ii_stream.contains("BI /W 2/H 2/BPC 8/CS/G/D[0 1]/F/AHx ID 40404040> EI"),
        "unexpected rewritten inline image stream: {ii_stream:?}"
    );
}
