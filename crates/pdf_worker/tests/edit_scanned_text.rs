//! Editing a line of text on a scanned page that has an invisible `3 Tr` text layer
//! (B7-14, Issue #751, ADR 0036) through the real sandboxed worker (`WorkerHost`).
#![cfg(windows)]

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};

use ipc_contract::types::{
    DocumentId, EditableLine, EditableLineFont, EditableLineRefusal, EditableLinesPage,
    EditableLinesUnusable, PageText, RecognisedWordsPage, Rotation, SearchHit, TextLine,
};
use ipc_contract::worker::{
    EditableLineCheck, FontData, OcrPageState, TextBoxModel, WorkerEdit, WorkerErrorCode,
    WorkerRequest, WorkerResponse,
};
use mupdf::pdf::PdfDocument as MuPdfDocument;
use pdf_worker::engine::is_app_glyphless_font;
use worker_host::{HostConfig, HostError, WorkerHost};

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn new_host() -> WorkerHost {
    WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    )
}

fn droid() -> FontData {
    FontData {
        bytes: mupdf_fonts_droid::find_by_name("Droid Sans Fallback", false, false)
            .expect("the bundled font")
            .data
            .to_vec(),
        face: 0,
        name: "Droid Sans Fallback".to_owned(),
    }
}

fn open(host: &mut WorkerHost, path: &Path) -> DocumentId {
    host.open(path).expect("open").0
}

fn lines_page(host: &mut WorkerHost, doc: DocumentId, page_index: u32) -> EditableLinesPage {
    match host
        .request(|request| WorkerRequest::GetEditableLines {
            request,
            doc,
            page_index,
        })
        .expect("GetEditableLines")
    {
        WorkerResponse::EditableLines {
            page_index: answered,
            result,
            ..
        } => {
            assert_eq!(answered, page_index);
            result
        }
        other => panic!("unexpected response: {other:?}"),
    }
}

fn lines(host: &mut WorkerHost, doc: DocumentId, page_index: u32) -> Vec<EditableLine> {
    match lines_page(host, doc, page_index) {
        EditableLinesPage::Usable { lines, .. } => lines,
        EditableLinesPage::Unusable { reason } => panic!("page {page_index}: {reason:?}"),
    }
}

fn line(lines: &[EditableLine], text: &str) -> EditableLine {
    lines
        .iter()
        .find(|line| line.text == text)
        .unwrap_or_else(|| {
            panic!(
                "no line {text:?} in {:?}",
                lines.iter().map(|l| &l.text).collect::<Vec<_>>()
            )
        })
        .clone()
}

fn check(
    host: &mut WorkerHost,
    doc: DocumentId,
    page_index: u32,
    line: &EditableLine,
    text: &str,
) -> Result<EditableLineCheck, HostError> {
    match host.request(|request| WorkerRequest::CheckEditableLine {
        request,
        doc,
        page_index,
        line: line.id,
        expected: line.text.clone(),
        text: text.to_owned(),
    })? {
        WorkerResponse::EditableLineChecked { check, .. } => Ok(check),
        other => panic!("unexpected response: {other:?}"),
    }
}

fn edit(
    host: &mut WorkerHost,
    doc: DocumentId,
    page: u32,
    line: &EditableLine,
    text: &str,
    model: Option<TextBoxModel>,
) -> Result<(), HostError> {
    edit_with_ocr(host, doc, page, line, text, model, None)
}

fn edit_with_ocr(
    host: &mut WorkerHost,
    doc: DocumentId,
    page: u32,
    line: &EditableLine,
    text: &str,
    model: Option<TextBoxModel>,
    ocr_lines: Option<Vec<TextLine>>,
) -> Result<(), HostError> {
    let edit = WorkerEdit::EditTextLine {
        page,
        line: line.id,
        expected: line.text.clone(),
        text: text.to_owned(),
        model,
        ocr_lines,
    };
    match host.request(|request| WorkerRequest::Edit { request, doc, edit })? {
        WorkerResponse::Edited { .. } => Ok(()),
        other => panic!("unexpected response: {other:?}"),
    }
}

fn ocr_page_text(host: &mut WorkerHost, doc: DocumentId, page_index: u32) -> Option<PageText> {
    match host
        .request(|request| WorkerRequest::GetOcrPageText {
            request,
            doc,
            page_index,
        })
        .expect("GetOcrPageText")
    {
        WorkerResponse::OcrPageText {
            page_index: answered,
            text,
            ..
        } => {
            assert_eq!(answered, page_index);
            text
        }
        other => panic!("unexpected GetOcrPageText response: {other:?}"),
    }
}

fn load_eng_ocr(host: &mut WorkerHost) {
    let eng_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/resources/tessdata/eng.traineddata");
    let eng_data = std::fs::read(&eng_path).expect("read eng.traineddata");
    match host
        .request(|request| WorkerRequest::OcrLoad {
            request,
            language: "eng".to_owned(),
            data: eng_data,
        })
        .expect("OcrLoad")
    {
        WorkerResponse::OcrLoaded { .. } => {}
        other => panic!("unexpected OcrLoad response: {other:?}"),
    }
}

fn recognise_page(host: &mut WorkerHost, doc: DocumentId, page_index: u32, max_millis: u32) {
    match host
        .request(|request| WorkerRequest::OcrPage {
            request,
            doc,
            page_index,
            max_millis,
        })
        .expect("OcrPage")
    {
        WorkerResponse::OcrChecked {
            state: OcrPageState::Queued,
            ..
        } => {}
        other => panic!("unexpected OcrPage response: {other:?}"),
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        match host
            .request(|request| WorkerRequest::OcrPoll { request })
            .expect("OcrPoll")
        {
            WorkerResponse::OcrPolled {
                finished, waiting, ..
            } => {
                if !finished.is_empty() || waiting == 0 {
                    break;
                }
            }
            other => panic!("unexpected OcrPoll response: {other:?}"),
        }
        assert!(std::time::Instant::now() < deadline, "OCR timed out");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn prepared(host: &mut WorkerHost, text: &str) -> TextBoxModel {
    match host
        .request(|request| WorkerRequest::PrepareTextBox {
            request,
            font: droid(),
            text: text.to_owned(),
        })
        .expect("prepare")
    {
        WorkerResponse::TextBoxPrepared { model, .. } => model,
        other => panic!("{other:?}"),
    }
}

fn search(host: &mut WorkerHost, doc: DocumentId, page_index: u32, query: &str) -> Vec<SearchHit> {
    match host
        .request(|request| WorkerRequest::SearchPage {
            request,
            doc,
            page_index,
            query: query.to_owned(),
            case_sensitive: true,
            max_hits: 100,
        })
        .expect("search")
    {
        WorkerResponse::PageSearched { hits, .. } => hits,
        other => panic!("unexpected search response: {other:?}"),
    }
}

fn link_count(host: &mut WorkerHost, doc: DocumentId, page_index: u32) -> usize {
    match host
        .request(|request| WorkerRequest::GetPageLinks {
            request,
            doc,
            page_index,
        })
        .expect("links")
    {
        WorkerResponse::PageLinks { links, .. } => links.len(),
        other => panic!("unexpected links response: {other:?}"),
    }
}

fn annotation_count(host: &mut WorkerHost, doc: DocumentId, page_index: u32) -> usize {
    match host
        .request(|request| WorkerRequest::GetPageAnnotations {
            request,
            doc,
            page_index,
        })
        .expect("annotations")
    {
        WorkerResponse::PageAnnotations { annotations, .. } => annotations.len(),
        other => panic!("unexpected annotations response: {other:?}"),
    }
}

fn saved(host: &mut WorkerHost, doc: DocumentId, tag: &str) -> common::TempFileGuard {
    let guard = common::temp_pdf(tag, &[]);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&*guard)
        .expect("open output file");
    match host.save(doc, &file).expect("save") {
        WorkerResponse::Saved { .. } => {}
        other => panic!("unexpected save response: {other:?}"),
    }
    drop(file);
    common::qpdf::check_qpdf(&guard);
    guard
}

fn refused(result: Result<(), HostError>) -> WorkerErrorCode {
    match result {
        Err(HostError::Worker(error)) => error.code,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn blank_font() -> EditableLineFont {
    EditableLineFont {
        name: String::new(),
        bold: false,
        italic: false,
        serif: false,
        monospaced: false,
    }
}

/// Reads the single image XObject on `page_index` of `path`: `(obj_num, filter_name, raw_bytes, decoded_bytes, width, height)`.
fn page_image(
    path: &Path,
    page_index: i32,
) -> (i32, Option<String>, Vec<u8>, Vec<u8>, usize, usize) {
    let bytes = std::fs::read(path).expect("read pdf");
    let doc = MuPdfDocument::from_bytes(&bytes).expect("open mupdf");
    let page = doc.load_pdf_page(page_index).expect("page");
    let res = page
        .object()
        .get_dict("Resources")
        .expect("res")
        .expect("has res");
    let xobjs = res.get_dict("XObject").expect("xobj").expect("has xobj");
    for item in xobjs.dict_iter().expect("iter") {
        let (_, obj) = item.expect("entry");
        if obj
            .get_dict("Subtype")
            .ok()
            .flatten()
            .and_then(|v| v.as_name().ok())
            .as_deref()
            == Some(b"Image")
        {
            let num = obj.as_indirect().expect("indirect");
            let filter = obj
                .get_dict("Filter")
                .ok()
                .flatten()
                .and_then(|v| v.as_name().ok())
                .map(|n| String::from_utf8_lossy(&n).into_owned());
            let width = obj.get_dict("Width").unwrap().unwrap().as_int().unwrap() as usize;
            let height = obj.get_dict("Height").unwrap().unwrap().as_int().unwrap() as usize;
            let raw = obj.read_raw_stream().expect("raw stream");
            let decoded = obj.read_stream().expect("decoded stream");
            return (num, filter, raw, decoded, width, height);
        }
    }
    panic!("no image XObject on page {page_index}");
}

/// Builds a minimal PDF from raw object bodies (which may contain binary stream payloads).
fn build_pdf_bytes(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::from(&b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n"[..]);
    let mut offsets = vec![0usize];
    for (at, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", at + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in &offsets[1..] {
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

fn bin_stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

const HELVETICA: &[u8] =
    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

/// Builds a 1-page PDF with an arbitrary image XObject dictionary/stream and page content stream.
fn single_scan_pdf(
    img_dict: &str,
    img_data: &[u8],
    content: &str,
    extra_objs: &[Vec<u8>],
    page_extra: &str,
    extra_xobj_res: &str,
) -> Vec<u8> {
    // 1: Catalog, 2: Pages, 3: Page, 4: Font F1, 5: Content, 6: Im1, 7..: extra
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 6 0 R {extra_xobj_res} >> >> \
             /Contents 5 0 R {page_extra} >>"
        )
        .into_bytes(),
        HELVETICA.to_vec(),
        bin_stream("", content.as_bytes()),
        bin_stream(img_dict, img_data),
    ];
    objs.extend_from_slice(extra_objs);
    build_pdf_bytes(&objs)
}

#[test]
fn edits_beige_jpeg_scanned_page_preserving_outside_pixels_and_search() {
    let sample = corpus("benign/scanned-text-layer-jpeg.pdf");
    let before_size = std::fs::metadata(&sample).expect("stat").len();
    let (_, _, _, orig_decoded, w, h) = page_image(&sample, 0);
    assert_eq!((w, h), (1224, 1584));

    let mut host = new_host();
    let doc = open(&mut host, &sample);
    let listed = lines(&mut host, doc, 0);
    assert_eq!(listed.len(), 2, "{listed:?}");

    let first = line(&listed, "Invoice 2026");
    assert!(first.scanned, "should be marked as a scanned line");
    assert_eq!(first.refusal, None);
    assert_eq!(first.font, blank_font());

    let second = line(&listed, "Total due 100");
    assert!(second.scanned);
    assert_eq!(second.refusal, None);
    assert_eq!(second.font, blank_font());

    // Check never uses the invisible font as original font.
    let checked = check(&mut host, doc, 0, &first, "Invoice 2027").expect("check");
    assert!(!checked.original);
    assert_eq!(checked.width, None);
    assert_eq!(checked.font, blank_font());

    // Applying without a prepared model must be refused.
    assert_eq!(
        refused(edit(&mut host, doc, 0, &first, "Invoice 2027", None)),
        WorkerErrorCode::InvalidRequest
    );

    let model = prepared(&mut host, "Invoice 2027");
    edit(
        &mut host,
        doc,
        0,
        &first,
        "Invoice 2027",
        Some(model.clone()),
    )
    .expect("edit");

    // Search finds the new text, does not find the old text, and still finds the untouched line.
    assert_eq!(search(&mut host, doc, 0, "Invoice 2027").len(), 1);
    assert!(search(&mut host, doc, 0, "Invoice 2026").is_empty());
    assert_eq!(search(&mut host, doc, 0, "Total due 100").len(), 1);

    let out = saved(&mut host, doc, "scanned-jpeg-edited");
    let after_size = std::fs::metadata(&*out).expect("stat").len();
    eprintln!("JPEG corpus edit size: {before_size} -> {after_size} bytes");

    let (_, filter, raw1, new_decoded, nw, nh) = page_image(&out, 0);
    assert_eq!(filter.as_deref(), Some("DCTDecode"));
    assert_eq!((nw, nh), (w, h));
    assert_eq!(new_decoded.len(), orig_decoded.len());

    // Outside the edited line's padded pixel box (line 1 rect: x 144..371, y 181..236; +4 px slack),
    // pixels must be nearly identical (measured: 0.00000 MAD on corpus, 0.00298 on 200dpi Q90).
    let mut outside_diff_sum: u64 = 0;
    let mut outside_samples: u64 = 0;
    for y in 0..h {
        for x in 0..w {
            if (177..242).contains(&y) && (140..377).contains(&x) {
                continue;
            }
            let at = (y * w + x) * 3;
            for c in 0..3 {
                outside_diff_sum += u64::from(new_decoded[at + c].abs_diff(orig_decoded[at + c]));
                outside_samples += 1;
            }
        }
    }
    let mean_diff = outside_diff_sum as f64 / outside_samples as f64;
    assert!(
        mean_diff < 0.05,
        "outside pixels changed too much: mean_diff = {mean_diff:.5}"
    );

    // Inside the old dark blocks of line 1 (y 200..224, x 144..368), no dark ink pixel remains.
    for y in 200..224 {
        for x in 144..368 {
            let at = (y * w + x) * 3;
            let luma = (u32::from(new_decoded[at])
                + u32::from(new_decoded[at + 1])
                + u32::from(new_decoded[at + 2]))
                / 3;
            assert!(
                luma > 200,
                "dark ink pixel left behind at ({x}, {y}): rgb=({},{},{})",
                new_decoded[at],
                new_decoded[at + 1],
                new_decoded[at + 2]
            );
        }
    }

    // Replaying the same edit produces byte-for-byte identical image stream bytes.
    let doc2 = open(&mut host, &sample);
    let listed2 = lines(&mut host, doc2, 0);
    let first2 = line(&listed2, "Invoice 2026");
    edit(&mut host, doc2, 0, &first2, "Invoice 2027", Some(model)).expect("replay");
    let out2 = saved(&mut host, doc2, "scanned-jpeg-replay");
    let (_, _, raw2, _, _, _) = page_image(&out2, 0);
    assert_eq!(
        raw1, raw2,
        "replaying the same edit must produce identical image bytes"
    );
}

#[test]
fn edits_1bit_flate_scanned_page_losslessly_outside_box() {
    let sample = corpus("benign/scanned-text-layer-1bit.pdf");
    let before_size = std::fs::metadata(&sample).expect("stat").len();
    let (_, _, _, orig_decoded, w, h) = page_image(&sample, 0);
    assert_eq!((w, h), (1224, 1584));
    let row_bytes = w.div_ceil(8);

    let mut host = new_host();
    let doc = open(&mut host, &sample);
    let listed = lines(&mut host, doc, 0);
    assert_eq!(listed.len(), 2, "{listed:?}");

    let first = line(&listed, "PRIVACY FIRST");
    assert!(first.scanned);
    assert_eq!(first.refusal, None);
    assert_eq!(first.font, blank_font());

    let model = prepared(&mut host, "PUBLIC NOTICE");
    edit(&mut host, doc, 0, &first, "PUBLIC NOTICE", Some(model)).expect("edit");

    assert_eq!(search(&mut host, doc, 0, "PUBLIC NOTICE").len(), 1);
    assert!(search(&mut host, doc, 0, "PRIVACY FIRST").is_empty());
    assert_eq!(search(&mut host, doc, 0, "SECRET PAPER").len(), 1);

    let out = saved(&mut host, doc, "scanned-1bit-edited");
    let after_size = std::fs::metadata(&*out).expect("stat").len();
    eprintln!("1-bit corpus edit size: {before_size} -> {after_size} bytes");
    let (_, filter, _, new_decoded, nw, nh) = page_image(&out, 0);
    assert_eq!(filter.as_deref(), Some("FlateDecode"));
    assert_eq!((nw, nh), (w, h));
    assert_eq!(new_decoded.len(), orig_decoded.len());

    // Outside the edit box (y 180..250, x 120..480), every single pixel must be identical.
    for y in 0..h {
        for x in 0..w {
            if (180..250).contains(&y) && (120..480).contains(&x) {
                continue;
            }
            let mask = 0x80u8 >> (x % 8);
            let old_bit = orig_decoded[y * row_bytes + x / 8] & mask;
            let new_bit = new_decoded[y * row_bytes + x / 8] & mask;
            assert_eq!(
                old_bit, new_bit,
                "outside 1-bit pixel changed at ({x}, {y})"
            );
        }
    }

    // Inside the old text region (y 200..228, x 144..452), every pixel must be white (bit 1).
    for y in 200..228 {
        for x in 144..452 {
            let mask = 0x80u8 >> (x % 8);
            let bit = new_decoded[y * row_bytes + x / 8] & mask;
            assert_ne!(bit, 0, "black ink pixel left behind at ({x}, {y})");
        }
    }

    // Reopening the saved PDF preserves search and lists the edited line as normal text,
    // while the second line remains an editable scanned line.
    let reopened = open(&mut host, &out);
    assert_eq!(search(&mut host, reopened, 0, "PUBLIC NOTICE").len(), 1);
    assert!(search(&mut host, reopened, 0, "PRIVACY FIRST").is_empty());
    assert_eq!(search(&mut host, reopened, 0, "SECRET PAPER").len(), 1);
    let relisted = lines(&mut host, reopened, 0);
    assert!(!line(&relisted, "PUBLIC NOTICE").scanned);
    assert!(line(&relisted, "SECRET PAPER").scanned);
}

#[test]
fn preserves_links_annotations_and_shared_image_on_other_pages() {
    // 2-page PDF sharing one 8-bit RGB uncompressed/Flate image XObject (306 x 396 -> 0.5 px/pt).
    // Use 1-bit raw image here for simplicity, plus link & Square annotation over the edited line.
    let w = 612usize;
    let h = 792usize;
    let row_bytes = w.div_ceil(8);
    let mut raw = vec![0xFFu8; row_bytes * h];
    // Draw dark ink in line 1 area: page y 96..118, x 72..220
    for y in 98..116 {
        for x in 72..210 {
            if (x / 4) % 2 == 0 {
                raw[y * row_bytes + x / 8] &= !(0x80 >> (x % 8));
            }
        }
    }
    let content = "q 612 0 0 792 0 0 cm /Im1 Do Q\n\
                   BT /F1 18 Tf 3 Tr 72 680 Td (Hello Scan) Tj ET\n\
                   BT /F1 18 Tf 3 Tr 72 600 Td (Second Scan) Tj ET\n";

    // Build a 2-page PDF sharing /Im1 (object 7) and having a link (8) and Square annot (9) on page 0.
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
           /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 7 0 R >> >> \
           /Contents 6 0 R /Annots [8 0 R 9 0 R] >>"
            .to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
           /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 7 0 R >> >> \
           /Contents 6 0 R >>"
            .to_vec(),
        HELVETICA.to_vec(),
        bin_stream("", content.as_bytes()),
        bin_stream(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &raw,
        ),
        b"<< /Type /Annot /Subtype /Link /Rect [60 670 250 705] /A << /S /URI /URI (https://example.com) >> >>"
            .to_vec(),
        b"<< /Type /Annot /Subtype /Square /Rect [60 670 250 705] /C [1 0 0] >>".to_vec(),
    ];
    let guard = common::temp_pdf("scanned-shared-annots", &build_pdf_bytes(&objs));
    let (orig_p1_num, _, _, orig_p1_pixels, _, _) = page_image(&guard, 1);

    let mut host = new_host();
    let doc = open(&mut host, &guard);
    assert_eq!(link_count(&mut host, doc, 0), 1);
    assert_eq!(annotation_count(&mut host, doc, 0), 1);

    let listed = lines(&mut host, doc, 0);
    let target = line(&listed, "Hello Scan");
    assert!(target.scanned);
    let model = prepared(&mut host, "Hello Edit");
    edit(&mut host, doc, 0, &target, "Hello Edit", Some(model)).expect("edit");

    // Link and annotation overlapping the edited region must stay.
    assert_eq!(link_count(&mut host, doc, 0), 1);
    assert_eq!(annotation_count(&mut host, doc, 0), 1);

    let out = saved(&mut host, doc, "scanned-shared-annots-saved");
    let (p0_num, p0_filter, _, p0_pixels, _, _) = page_image(&out, 0);
    let (p1_num, _, _, p1_pixels, _, _) = page_image(&out, 1);
    assert_eq!(p0_filter.as_deref(), Some("FlateDecode"));
    assert_ne!(
        p0_num, p1_num,
        "edited page must point to a new image object, not share with page 1"
    );
    assert_eq!(
        p1_pixels, orig_p1_pixels,
        "page 1's shared image pixels must be completely unchanged"
    );
    assert_ne!(
        p0_pixels, orig_p1_pixels,
        "page 0's image pixels must reflect the erased text"
    );
    let _ = orig_p1_num;
}

#[test]
fn refuses_unsupported_scan_formats_layouts_skew_and_oversized_images() {
    let valid_1bit_row = vec![0xFFu8; 77 * 792];
    let base_content =
        "q 612 0 0 792 0 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Scan Line) Tj ET\n";

    // Helper: check refusal of "Scan Line" on a synthetic PDF.
    let check_refusal = |tag: &str, pdf: Vec<u8>, expected: EditableLineRefusal| {
        let guard = common::temp_pdf(tag, &pdf);
        let mut host = new_host();
        let doc = open(&mut host, &guard);
        let listed = lines(&mut host, doc, 0);
        let l = line(&listed, "Scan Line");
        assert_eq!(l.refusal, Some(expected), "{tag}: {l:?}");
        assert!(
            !l.scanned,
            "{tag}: refused line should not be editable scanned"
        );
        let model = prepared(&mut host, "Replaced");
        assert_eq!(
            refused(edit(&mut host, doc, 0, &l, "Replaced", Some(model))),
            WorkerErrorCode::InvalidRequest,
            "{tag}: editing refused line must fail"
        );
    };

    // 1. Format refusals: /SMask, /Mask, /ImageMask, non-default /Decode, Indexed, CMYK, Lab,
    // 16-bit, RunLengthDecode.
    let smask = bin_stream(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &vec![255u8; 612 * 792],
    );
    check_refusal(
        "refuse-smask",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1 /SMask 7 0 R",
            &valid_1bit_row,
            base_content,
            &[smask],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-mask",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1 /Mask [0 0]",
            &valid_1bit_row,
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-imagemask",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ImageMask true /BitsPerComponent 1",
            &valid_1bit_row,
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-decode",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1 /Decode [1 0]",
            &valid_1bit_row,
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-indexed",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace [/Indexed /DeviceRGB 1 <000000FFFFFF>] /BitsPerComponent 8",
            &[1u8; 64],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-cmyk",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceCMYK /BitsPerComponent 8",
            &[0u8; 64 * 4],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-lab",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace [/Lab << /WhitePoint [1 1 1] >>] /BitsPerComponent 8",
            &[0u8; 64 * 3],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-16bit",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 16",
            &[255u8; 64 * 2],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-rle",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /RunLengthDecode",
            &[249, 0xFF, 128],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );

    // 1b. Additional format refusals: JBIG2Decode, CCITTFaxDecode, JPXDecode.
    check_refusal(
        "refuse-jbig2",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
            &[0u8; 8],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    check_refusal(
        "refuse-ccitt",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode",
            &[0u8; 8],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );
    // Use the real JPX stream from `benign/jpx-image.pdf` so MuPDF loads the image block.
    let (_, _, jpx_stream, _, jpx_w, jpx_h) = page_image(&corpus("benign/jpx-image.pdf"), 0);
    check_refusal(
        "refuse-jpx",
        single_scan_pdf(
            &format!(
                "/Type /XObject /Subtype /Image /Width {jpx_w} /Height {jpx_h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode"
            ),
            &jpx_stream,
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageFormat,
    );

    // 2. Layout refusals: 2 images, Form XObject, image drawn twice, rotated 15 deg, sheared.
    let second_img = bin_stream(
        "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 1",
        &[0xFFu8; 8],
    );
    check_refusal(
        "refuse-two-images",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &valid_1bit_row,
            base_content,
            &[second_img],
            "",
            "/Im2 7 0 R",
        ),
        EditableLineRefusal::ScanImageLayout,
    );
    let form_xobj = bin_stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10]", b"");
    check_refusal(
        "refuse-form-xobj",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &valid_1bit_row,
            base_content,
            &[form_xobj],
            "",
            "/Fm1 7 0 R",
        ),
        EditableLineRefusal::ScanImageLayout,
    );
    check_refusal(
        "refuse-drawn-twice",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &valid_1bit_row,
            "q 612 0 0 396 0 396 cm /Im1 Do Q\nq 612 0 0 396 0 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Scan Line) Tj ET\n",
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageLayout,
    );
    check_refusal(
        "refuse-rotated-image",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &valid_1bit_row,
            // ~15 deg rotation covering the line at (72, 680)
            "q 591 158 -205 765 100 -50 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Scan Line) Tj ET\n",
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageLayout,
    );
    check_refusal(
        "refuse-sheared-image",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &valid_1bit_row,
            "q 612 0 100 792 -50 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Scan Line) Tj ET\n",
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageLayout,
    );

    // 3. Skewed line refusal.
    check_refusal(
        "refuse-skewed-line",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &valid_1bit_row,
            "q 612 0 0 792 0 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 0.966 0.259 -0.259 0.966 72 680 Tm (Scan Line) Tj ET\n",
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanLineSkewed,
    );

    // 4. Oversized image refusals: > 36M pixels and > 65535 side length.
    check_refusal(
        "refuse-too-large",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 10000 /Height 5000 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &[0xFFu8; 64],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageTooLarge,
    );
    check_refusal(
        "refuse-side-too-large",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 70000 /Height 10 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &[0xFFu8; 64],
            base_content,
            &[],
            "",
            "",
        ),
        EditableLineRefusal::ScanImageTooLarge,
    );

    // 5. 3 Tr line outside the image keeps RenderMode.
    check_refusal(
        "outside-image-stays-render-mode",
        single_scan_pdf(
            "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 1",
            &vec![0xFFu8; 8 * 64],
            "q 100 0 0 100 0 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Scan Line) Tj ET\n",
            &[],
            "",
            "",
        ),
        EditableLineRefusal::RenderMode,
    );
}

#[test]
fn searchable_copy_page_exposes_unsplit_editable_scanned_lines() {
    let eng_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/resources/tessdata/eng.traineddata");
    let eng_data = std::fs::read(&eng_path).expect("read eng.traineddata");

    // Take the 1-bit scan bitmap from benign/scanned-text.pdf and put it in a 1-bit Flate PDF
    // with NO text layer, so after OCR we can also verify saving as a searchable copy works.
    let (_, _, _, raw_1bit, w, h) = page_image(&corpus("benign/scanned-text.pdf"), 0);
    let flate_1bit = flate_bytes(&raw_1bit);
    let scan_only_pdf = single_scan_pdf(
        &format!(
            "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode"
        ),
        &flate_1bit,
        "q 612 0 0 792 0 0 cm /Im1 Do Q\n",
        &[],
        "",
        "",
    );
    let scan_guard = common::temp_pdf("scanned-ocr-memory-only", &scan_only_pdf);

    let mut host = new_host();
    let doc = open(&mut host, &scan_guard);

    // Load OCR language and recognise page 0 into worker memory only.
    match host
        .request(|request| WorkerRequest::OcrLoad {
            request,
            language: "eng".to_owned(),
            data: eng_data,
        })
        .expect("OcrLoad")
    {
        WorkerResponse::OcrLoaded { .. } => {}
        other => panic!("unexpected OcrLoad response: {other:?}"),
    }
    match host
        .request(|request| WorkerRequest::OcrPage {
            request,
            doc,
            page_index: 0,
            max_millis: 60_000,
        })
        .expect("OcrPage")
    {
        WorkerResponse::OcrChecked {
            state: OcrPageState::Queued,
            ..
        } => {}
        other => panic!("unexpected OcrPage response: {other:?}"),
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        match host
            .request(|request| WorkerRequest::OcrPoll { request })
            .expect("OcrPoll")
        {
            WorkerResponse::OcrPolled {
                finished, waiting, ..
            } => {
                if !finished.is_empty() || waiting == 0 {
                    break;
                }
            }
            other => panic!("unexpected OcrPoll response: {other:?}"),
        }
        assert!(std::time::Instant::now() < deadline, "OCR timed out");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    // With only in-memory OCR text, GetEditableLines lists scanned lines with memory_ocr = true (ADR 0037).
    match lines_page(&mut host, doc, 0) {
        EditableLinesPage::Usable { lines, memory_ocr } => {
            assert!(memory_ocr, "expected memory_ocr = true");
            assert!(
                lines
                    .iter()
                    .any(|l| l.scanned && l.refusal.is_none() && l.text.contains("PRIVACY")),
                "expected editable scanned OCR line, got {lines:?}"
            );
        }
        other => panic!("expected Usable memory-OCR lines, got {other:?}"),
    }

    // Saving as a searchable copy writes a GlyphLessFont 3 Tr text layer (per-char Tz);
    // opening that copy must expose unsplit editable scanned lines that can be edited.
    let copy_guard = common::temp_pdf("scanned-ocr-searchable", &[]);
    let copy_file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&*copy_guard)
        .expect("open searchable copy file");
    match host
        .searchable_copy(doc, &copy_file)
        .expect("searchable_copy")
    {
        WorkerResponse::Searchable { .. } => {}
        other => panic!("unexpected SearchableCopy response: {other:?}"),
    }
    drop(copy_file);
    common::qpdf::check_qpdf(&copy_guard);

    let copy_doc = open(&mut host, &copy_guard);
    let copy_lines = lines(&mut host, copy_doc, 0);
    let first_ocr = copy_lines
        .iter()
        .find(|l| l.scanned && l.refusal.is_none() && l.text.contains("PRIVACY"))
        .unwrap_or_else(|| {
            panic!(
                "expected editable scanned line from searchable copy, got {:?}",
                copy_lines
                    .iter()
                    .map(|l| (&l.text, l.scanned, l.refusal))
                    .collect::<Vec<_>>()
            )
        })
        .clone();
    let model = prepared(&mut host, "PUBLIC NOTICE");
    edit(
        &mut host,
        copy_doc,
        0,
        &first_ocr,
        "PUBLIC NOTICE",
        Some(model),
    )
    .expect("edit searchable copy scanned line");
    assert_eq!(search(&mut host, copy_doc, 0, "PUBLIC NOTICE").len(), 1);
    assert!(search(&mut host, copy_doc, 0, &first_ocr.text).is_empty());
    let _edited_copy = saved(&mut host, copy_doc, "scanned-ocr-searchable-edited");
    let _ = Rotation::None;
}

/// Deflates `raw` into PDF `/FlateDecode` bytes via a scratch MuPDF document.
fn flate_bytes(raw: &[u8]) -> Vec<u8> {
    let mut doc = MuPdfDocument::new();
    let s = doc
        .add_stream(&mupdf::Buffer::from_bytes(raw).unwrap(), None, false)
        .unwrap();
    let num = s.as_indirect().unwrap();
    let mut opts = mupdf::pdf::PdfWriteOptions::default();
    opts.set_compress(true);
    let mut pdf = Vec::new();
    doc.write_to_with_options(&mut pdf, opts).unwrap();
    let reopened =
        MuPdfDocument::try_from(mupdf::Document::from_bytes(&pdf, "application/pdf").unwrap())
            .unwrap();
    reopened
        .new_indirect(num, 0)
        .unwrap()
        .read_raw_stream()
        .unwrap()
}

#[test]
fn edits_8bit_flate_rgb_gray_and_iccbased_scans_pixel_exact_outside_box() {
    // 612 x 792 px (1 px/pt), beige RGB with a dark line at y 96..114, x 72..166 AND a textured
    // horizontal rule just below (y 132..136) so doubling the fill box would visibly damage it.
    let (w, h) = (612usize, 792usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let is_ink = (98..112).contains(&y) && (72..162).contains(&x) && ((x / 4) % 2 == 0);
            let is_rule = (130..134).contains(&y) && (60..220).contains(&x);
            let px = if is_ink {
                [24u8, 20, 18]
            } else if is_rule {
                [80u8, 120, 180]
            } else {
                [242u8, 234, 214]
            };
            rgb.extend_from_slice(&px);
        }
    }
    let flate_rgb = flate_bytes(&rgb);
    let content =
        "q 612 0 0 792 0 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Hello Scan) Tj ET\n";

    // 8-bit RGB Flate
    let pdf_rgb = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
        &flate_rgb,
        content,
        &[],
        "",
        "",
    );
    let guard_rgb = common::temp_pdf("scanned-flate-rgb", &pdf_rgb);
    let mut host = new_host();
    let doc = open(&mut host, &guard_rgb);
    let listed = lines(&mut host, doc, 0);
    let target = line(&listed, "Hello Scan");
    assert!(target.scanned);
    let model = prepared(&mut host, "Edited RGB");
    edit(&mut host, doc, 0, &target, "Edited RGB", Some(model)).expect("edit rgb flate");
    let out = saved(&mut host, doc, "scanned-flate-rgb-saved");
    let (_, filter, _, after, _, _) = page_image(&out, 0);
    assert_eq!(filter.as_deref(), Some("FlateDecode"));
    // Outside line box (y 88..122, x 68..175) must be pixel-for-pixel identical (including the rule at y 130..134!).
    for y in 0..h {
        for x in 0..w {
            if (88..122).contains(&y) && (68..175).contains(&x) {
                continue;
            }
            let at = (y * w + x) * 3;
            assert_eq!(
                &after[at..at + 3],
                &rgb[at..at + 3],
                "outside Flate RGB pixel changed at ({x}, {y})"
            );
        }
    }
    // Inside ink region must now be beige paper.
    for y in 98..112 {
        for x in 72..162 {
            let at = (y * w + x) * 3;
            assert_eq!(
                &after[at..at + 3],
                &[242, 234, 214],
                "ink left at ({x}, {y})"
            );
        }
    }

    // 8-bit Gray Flate + ICCBased (N=1)
    let mut gray = vec![235u8; w * h];
    for y in 98..112 {
        for x in 72..162 {
            if (x / 4) % 2 == 0 {
                gray[y * w + x] = 20;
            }
        }
    }
    let flate_gray = flate_bytes(&gray);
    let icc_profile = bin_stream("/N 1 /Alternate /DeviceGray", b"dummy-icc");
    let pdf_icc = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace [/ICCBased 7 0 R] /BitsPerComponent 8 /Filter /FlateDecode",
        &flate_gray,
        content,
        &[icc_profile],
        "",
        "",
    );
    let guard_icc = common::temp_pdf("scanned-flate-icc1", &pdf_icc);
    let doc_icc = open(&mut host, &guard_icc);
    let target_icc = line(&lines(&mut host, doc_icc, 0), "Hello Scan");
    assert!(target_icc.scanned);
    let model_icc = prepared(&mut host, "Edited ICC");
    edit(
        &mut host,
        doc_icc,
        0,
        &target_icc,
        "Edited ICC",
        Some(model_icc),
    )
    .expect("edit icc1");
    let out_icc = saved(&mut host, doc_icc, "scanned-flate-icc1-saved");
    let (_, filter_icc, _, after_icc, _, _) = page_image(&out_icc, 0);
    assert_eq!(filter_icc.as_deref(), Some("FlateDecode"));
    for y in 0..h {
        for x in 0..w {
            if (88..122).contains(&y) && (68..175).contains(&x) {
                continue;
            }
            assert_eq!(
                after_icc[y * w + x],
                gray[y * w + x],
                "outside gray pixel changed at ({x}, {y})"
            );
        }
    }
}

#[test]
fn handles_page_rotate_90_flipped_image_and_90_deg_rotated_image() {
    let mut host = new_host();

    // Case 1: Vertically flipped image (`612 0 0 -792 0 792 cm`):
    // Page top (y_page = 100) maps to BOTTOM of image buffer (row = 792 - 100 = 692)!
    let (w, h) = (612usize, 792usize);
    let mut flipped = vec![240u8; w * h];
    for y in (792 - 114)..(792 - 96) {
        for x in 72..162 {
            flipped[y * w + x] = 15;
        }
    }
    let pdf_flip = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &flate_bytes(&flipped),
        "q 612 0 0 -792 0 792 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Hello Scan) Tj ET\n",
        &[],
        "",
        "",
    );
    let guard_flip = common::temp_pdf("scanned-flipped", &pdf_flip);
    let doc = open(&mut host, &guard_flip);
    let target = line(&lines(&mut host, doc, 0), "Hello Scan");
    assert!(target.scanned);
    let model = prepared(&mut host, "Flipped OK");
    edit(&mut host, doc, 0, &target, "Flipped OK", Some(model)).expect("edit flipped");
    assert_eq!(search(&mut host, doc, 0, "Flipped OK").len(), 1);
    let out = saved(&mut host, doc, "scanned-flipped-saved");
    let (_, _, _, after, _, _) = page_image(&out, 0);
    // Ink at bottom rows (792-114..792-96) must be erased, while top rows stay untouched!
    for y in (792 - 114)..(792 - 96) {
        for x in 72..162 {
            assert_eq!(after[y * w + x], 240, "flipped ink left at ({x}, {y})");
        }
    }
    for y in 0..600 {
        for x in 0..w {
            assert_eq!(
                after[y * w + x],
                240,
                "wrong end of flipped image touched at ({x}, {y})"
            );
        }
    }

    // Case 2: Page with `/Rotate 90` and image drawn with `612 0 0 792 0 0 cm`:
    // `0 1 -1 0 500 100 Tm` writes along PDF +y (y_pdf 100..180 -> row 612..692) with ascenders
    // along PDF -x (x_pdf 485..504 -> col 485..504).
    let mut rot_img = vec![240u8; w * h];
    for y in 615..688 {
        for x in 488..500 {
            rot_img[y * w + x] = 15;
        }
    }
    let pdf_rot = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &flate_bytes(&rot_img),
        "q 612 0 0 792 0 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 0 1 -1 0 500 100 Tm (Hello Scan) Tj ET\n",
        &[],
        "/Rotate 90",
        "",
    );
    let guard_rot = common::temp_pdf("scanned-rotate90", &pdf_rot);
    let doc_rot = open(&mut host, &guard_rot);
    let target_rot = line(&lines(&mut host, doc_rot, 0), "Hello Scan");
    assert!(target_rot.scanned);
    let model_rot = prepared(&mut host, "Rotate OK");
    edit(
        &mut host,
        doc_rot,
        0,
        &target_rot,
        "Rotate OK",
        Some(model_rot),
    )
    .expect("edit rotate90");
    assert_eq!(search(&mut host, doc_rot, 0, "Rotate OK").len(), 1);
    let out_rot = saved(&mut host, doc_rot, "scanned-rotate90-saved");
    let (_, _, _, after_rot, _, _) = page_image(&out_rot, 0);
    for y in 615..688 {
        for x in 488..500 {
            assert_eq!(after_rot[y * w + x], 240, "rotate90 ink left at ({x}, {y})");
        }
    }

    // Case 3: Image itself rotated 90 deg (`0 792 -612 0 612 0 cm`) on a `/Rotate 0` page:
    // Image buffer is 792 wide x 612 tall; PDF (x, y) maps to u = y/792 (col = y), v = x/612 (row = x)
    // because image_ctm maps (u, v) -> PDF (612*(1-v), 792*u) -> page (612*(1-v), 792*(1-u))?
    // Let's place ink across the exact pixels mapped from the line rect and verify both clearing
    // and preservation of pixels outside.
    let (rw, rh) = (792usize, 612usize);
    let mut img90 = vec![240u8; rw * rh];
    // For `0 792 -612 0 612 0 cm`: PDF image unit (0,0)->(612,0), (1,0)->(612,792), (0,1)->(0,0).
    // Top-down image (u, v) = PDF image (u, 1-v) -> PDF (612*v, 792*u) -> page (612*v, 792*(1-u)).
    // So line at page x in 72..162, y in 96..114 -> v in 72/612..162/612 (row 72..162),
    // u in (792-114)/792..(792-96)/792 (col 678..696).
    for y in 74..158 {
        for x in 680..694 {
            img90[y * rw + x] = 15;
        }
    }
    let pdf_img90 = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 792 /Height 612 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &flate_bytes(&img90),
        "q 0 792 -612 0 612 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (Hello Scan) Tj ET\n",
        &[],
        "",
        "",
    );
    let guard_img90 = common::temp_pdf("scanned-img-rot90", &pdf_img90);
    let doc_img90 = open(&mut host, &guard_img90);
    let target_img90 = line(&lines(&mut host, doc_img90, 0), "Hello Scan");
    assert!(target_img90.scanned);
    let model_img90 = prepared(&mut host, "Img90 OK");
    edit(
        &mut host,
        doc_img90,
        0,
        &target_img90,
        "Img90 OK",
        Some(model_img90),
    )
    .expect("edit 90deg image");
    assert_eq!(search(&mut host, doc_img90, 0, "Img90 OK").len(), 1);
    let out_img90 = saved(&mut host, doc_img90, "scanned-img-rot90-saved");
    let (_, _, _, after_img90, _, _) = page_image(&out_img90, 0);
    for y in 74..158 {
        for x in 680..694 {
            assert_eq!(after_img90[y * rw + x], 240, "img90 ink left at ({x}, {y})");
        }
    }
}

#[test]
fn edits_realistic_200dpi_jpeg_scan_within_tight_outside_error_bound() {
    // Realistic 200 dpi scan: MuPDF renders Helvetica 12pt lines, tints beige + deterministic noise,
    // encodes with jpeg-encoder Q90, embeds with aligned 3 Tr text layer.
    let pdf_src = "%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n\
4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> endobj\n\
5 0 obj << /Length 120 >> stream\n\
BT /F1 12 Tf 72 700 Td (Alpha Corp Agreement) Tj 0 -24 Td (Beta LLC Addendum) Tj ET\n\
endstream endobj\n\
xref\n0 6\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \n0000000241 00000 n \n0000000334 00000 n \n\
trailer << /Size 6 /Root 1 0 R >>\nstartxref\n505\n%%EOF\n";
    let src_doc = mupdf::Document::from_bytes(pdf_src.as_bytes(), "application/pdf").unwrap();
    let src_page = src_doc.load_page(0).unwrap();
    let scale = 200.0f32 / 72.0;
    let pix = src_page
        .to_pixmap(
            &mupdf::Matrix::new_scale(scale, scale),
            &mupdf::Colorspace::device_rgb(),
            false,
            false,
        )
        .unwrap();
    let (w, h, stride) = (
        pix.width() as usize,
        pix.height() as usize,
        pix.stride() as usize,
    );
    let src = pix.samples();
    let mut seed = 0x1357_9bdfu32;
    let mut noise = move || -> i32 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed % 11) as i32 - 5
    };
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let row = &src[y * stride..y * stride + w * 3];
        for x in 0..w {
            let n = noise();
            for (c, (ink_c, paper_c)) in [(28.0f32, 242.0f32), (24.0, 234.0), (20.0, 214.0)]
                .into_iter()
                .enumerate()
            {
                let t = f32::from(row[x * 3 + c]) / 255.0;
                let v = (ink_c + t * (paper_c - ink_c)).round() as i32 + n;
                rgb.push(v.clamp(0, 255) as u8);
            }
        }
    }
    let mut orig_jpeg = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut orig_jpeg, 90);
    enc.set_optimized_huffman_tables(true);
    enc.set_chroma_subsampling_method(jpeg_encoder::ChromaSubsamplingMethod::Average);
    enc.encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .unwrap();

    let scan_pdf = single_scan_pdf(
        &format!(
            "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode"
        ),
        &orig_jpeg,
        "q 612 0 0 792 0 0 cm /Im1 Do Q\n\
         BT /F1 12 Tf 3 Tr 72 700 Td (Alpha Corp Agreement) Tj ET\n\
         BT /F1 12 Tf 3 Tr 72 676 Td (Beta LLC Addendum) Tj ET\n",
        &[],
        "",
        "",
    );
    let guard = common::temp_pdf("scanned-realistic-200dpi", &scan_pdf);
    let (_, _, _, orig_decoded, _, _) = page_image(&guard, 0);

    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    let target = line(&listed, "Alpha Corp Agreement");
    assert!(target.scanned);
    let model = prepared(&mut host, "Delta Corp Agreement");
    edit(
        &mut host,
        doc,
        0,
        &target,
        "Delta Corp Agreement",
        Some(model),
    )
    .expect("edit 200dpi");
    assert_eq!(search(&mut host, doc, 0, "Delta Corp Agreement").len(), 1);
    assert!(search(&mut host, doc, 0, "Alpha Corp Agreement").is_empty());
    assert_eq!(search(&mut host, doc, 0, "Beta LLC Addendum").len(), 1);

    let out = saved(&mut host, doc, "scanned-realistic-200dpi-saved");
    let (_, filter, _, new_decoded, _, _) = page_image(&out, 0);
    assert_eq!(filter.as_deref(), Some("DCTDecode"));

    // Compute exact line 1 exclusion box (rect mapped to px + 4 px slack).
    let ex_x0 = ((target.rect.x0 * scale).floor() as usize).saturating_sub(4);
    let ex_y0 = ((target.rect.y0 * scale).floor() as usize).saturating_sub(4);
    let ex_x1 = (((target.rect.x1 * scale).ceil() as usize) + 4).min(w);
    let ex_y1 = (((target.rect.y1 * scale).ceil() as usize) + 4).min(h);
    let mut sum = 0u64;
    let mut count = 0u64;
    for y in 0..h {
        for x in 0..w {
            if x >= ex_x0 && x < ex_x1 && y >= ex_y0 && y < ex_y1 {
                continue;
            }
            let at = (y * w + x) * 3;
            for c in 0..3 {
                sum += u64::from(new_decoded[at + c].abs_diff(orig_decoded[at + c]));
                count += 1;
            }
        }
    }
    let mad = sum as f64 / count as f64;
    eprintln!("200dpi realistic JPEG outside MAD = {mad:.5}");
    assert!(mad < 0.02, "outside MAD too high: {mad:.5}");
}

#[test]
fn refuses_inline_image_even_with_unused_xobject() {
    let valid_1bit = vec![0xFFu8; 77 * 792];
    let inline_8x8 = vec![b'~'; 8 * 8];
    let inline_body = String::from_utf8(inline_8x8).expect("ascii");

    // 1. Page draws an 8x8 inline image (BI ... EI) scaled to 612x792, while /Resources /XObject
    // holds an undrawn 612x792 /Im1 image. Must be refused as ScanImageLayout.
    let content_inline_with_diff_xobj = format!(
        "q 612 0 0 792 0 0 cm BI /W 8 /H 8 /CS /G /BPC 8 ID {inline_body}\nEI Q\n\
         BT /F1 18 Tf 3 Tr 72 680 Td (Scan Line) Tj ET\n"
    );
    let pdf_diff = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
        &valid_1bit,
        &content_inline_with_diff_xobj,
        &[],
        "",
        "",
    );

    // 2. Same setup, except the undrawn /Im1 XObject happens to have the same 8x8 dimensions as
    // the inline image. Must still be refused as ScanImageLayout.
    let pdf_same = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &[0xF0u8; 8 * 8],
        &content_inline_with_diff_xobj,
        &[],
        "",
        "",
    );

    let mut host = new_host();
    let model = prepared(&mut host, "Replaced");
    for (tag, pdf) in [
        ("inline-with-different-xobj", pdf_diff),
        ("inline-with-same-size-xobj", pdf_same),
    ] {
        let guard = common::temp_pdf(tag, &pdf);
        let doc = open(&mut host, &guard);
        let listed = lines(&mut host, doc, 0);
        let l = line(&listed, "Scan Line");
        assert_eq!(
            l.refusal,
            Some(EditableLineRefusal::ScanImageLayout),
            "{tag}: {l:?}"
        );
        assert!(!l.scanned, "{tag}: inline image line must not be scanned");
        assert_eq!(
            refused(edit(&mut host, doc, 0, &l, "Replaced", Some(model.clone()))),
            WorkerErrorCode::InvalidRequest,
            "{tag}: editing refused line must fail"
        );
    }

    // 3. Positive control: a normal /Im1 Do scan whose text contains "(BI)" must still work.
    let pdf_literal_bi = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceGray /BitsPerComponent 1",
        &valid_1bit,
        "q 612 0 0 792 0 0 cm /Im1 Do Q\nBT /F1 18 Tf 3 Tr 72 680 Td (BI Report) Tj ET\n",
        &[],
        "",
        "",
    );
    let guard_ok = common::temp_pdf("literal-bi-text", &pdf_literal_bi);
    let doc_ok = open(&mut host, &guard_ok);
    let listed_ok = lines(&mut host, doc_ok, 0);
    let l_ok = line(&listed_ok, "BI Report");
    assert!(
        l_ok.scanned,
        "literal '(BI)' in text must not trigger inline-image refusal"
    );
    assert_eq!(l_ok.refusal, None);
}

#[test]
fn edits_full_image_sized_scan_line_and_preserves_outside_pixels() {
    let mut host = new_host();

    // Case 1: Large box (~1150 x 1060 > 1.2M px, ring > 17k px) on a 1200x1200 8-bit Gray Flate
    // scan with a distinct outer border outside the box. Both inside and ring exceed the sample
    // cap; outside pixels must stay byte-identical.
    let (w, h) = (1200usize, 1200usize);
    let mut gray = vec![235u8; w * h];
    // Distinct border pixels in the outermost 4 px (outside any line box & its 4px ring).
    for x in 0..w {
        gray[x] = 180;
        gray[(h - 1) * w + x] = 180;
    }
    for y in 0..h {
        gray[y * w] = 180;
        gray[y * w + (w - 1)] = 180;
    }
    // Dark ink in the middle of the box so ink sampling picks dark ink.
    for y in 500..700 {
        for x in 400..800 {
            if (x / 8) % 2 == 0 {
                gray[y * w + x] = 20;
            }
        }
    }
    let content_large =
        "q 1200 0 0 1200 0 0 cm /Im1 Do Q\nBT /F1 850 Tf 82 Tz 3 Tr 18 280 Td (MM) Tj ET\n";
    let objs_large: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1200 1200] \
           /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 6 0 R >> >> \
           /Contents 5 0 R >>"
            .to_vec(),
        HELVETICA.to_vec(),
        bin_stream("", content_large.as_bytes()),
        bin_stream(
            "/Type /XObject /Subtype /Image /Width 1200 /Height 1200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
            &flate_bytes(&gray),
        ),
    ];
    let guard_large = common::temp_pdf("scanned-large-box", &build_pdf_bytes(&objs_large));
    let doc_large = open(&mut host, &guard_large);
    let listed_large = lines(&mut host, doc_large, 0);
    let target_large = line(&listed_large, "MM");
    assert!(target_large.scanned, "{target_large:?}");
    let box_w = target_large.rect.x1 - target_large.rect.x0;
    let box_h = target_large.rect.y1 - target_large.rect.y0;
    assert!(
        box_w > 1000.0 && box_h > 900.0,
        "expected full-page-scale box, got {box_w}x{box_h}"
    );
    let model_large = prepared(&mut host, "OK");
    edit(
        &mut host,
        doc_large,
        0,
        &target_large,
        "OK",
        Some(model_large),
    )
    .expect("edit large box");
    assert_eq!(search(&mut host, doc_large, 0, "OK").len(), 1);
    assert!(search(&mut host, doc_large, 0, "MM").is_empty());

    let out_large = saved(&mut host, doc_large, "scanned-large-box-saved");
    let (_, _, _, after_large, _, _) = page_image(&out_large, 0);
    // Outermost border pixels must be completely unchanged.
    for x in 0..w {
        assert_eq!(after_large[x], 180, "top border changed at x={x}");
        assert_eq!(
            after_large[(h - 1) * w + x],
            180,
            "bottom border changed at x={x}"
        );
    }
    for y in 0..h {
        assert_eq!(after_large[y * w], 180, "left border changed at y={y}");
        assert_eq!(
            after_large[y * w + (w - 1)],
            180,
            "right border changed at y={y}"
        );
    }
    // Ink inside the box must be replaced with the sampled paper colour (235).
    for y in 500..700 {
        for x in 400..800 {
            assert_eq!(after_large[y * w + x], 235, "ink left at ({x}, {y})");
        }
    }

    // Case 2: Box spanning the entire image [0..w, 0..h] (empty ring).
    let (fw, fh) = (612usize, 792usize);
    let mut full_rgb = vec![240u8; fw * fh * 3];
    for y in 300..400 {
        for x in 200..400 {
            let at = (y * fw + x) * 3;
            full_rgb[at..at + 3].copy_from_slice(&[20, 20, 20]);
        }
    }
    let pdf_full = single_scan_pdf(
        "/Type /XObject /Subtype /Image /Width 612 /Height 792 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
        &flate_bytes(&full_rgb),
        "q 612 0 0 792 0 0 cm /Im1 Do Q\nBT /F1 570 Tf 63.6 Tz 3 Tr 1 173 Td (MM) Tj ET\n",
        &[],
        "",
        "",
    );
    let guard_full = common::temp_pdf("scanned-edge-to-edge-box", &pdf_full);
    let doc_full = open(&mut host, &guard_full);
    let target_full = line(&lines(&mut host, doc_full, 0), "MM");
    assert!(target_full.scanned, "{target_full:?}");
    let model_full = prepared(&mut host, "Full");
    edit(
        &mut host,
        doc_full,
        0,
        &target_full,
        "Full",
        Some(model_full),
    )
    .expect("edit edge-to-edge box");
    assert_eq!(search(&mut host, doc_full, 0, "Full").len(), 1);
    let _out_full = saved(&mut host, doc_full, "scanned-edge-to-edge-saved");
}

/// Builds a 1-bit Flate single-image scan PDF (no text layer) copied from `benign/scanned-text.pdf`.
fn scanned_text_flate_pdf() -> Vec<u8> {
    let (_, _, _, raw_1bit, w, h) = page_image(&corpus("benign/scanned-text.pdf"), 0);
    let flate_1bit = flate_bytes(&raw_1bit);
    single_scan_pdf(
        &format!(
            "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode"
        ),
        &flate_1bit,
        "q 612 0 0 792 0 0 cm /Im1 Do Q\n",
        &[],
        "",
        "",
    )
}

/// Builds a 2-page PDF where both pages have their own 1-bit Flate scan image and NO text layer.
fn two_page_scan_only_pdf() -> Vec<u8> {
    let (_, _, _, raw_1bit, w, h) = page_image(&corpus("benign/scanned-text.pdf"), 0);
    let flate_1bit = flate_bytes(&raw_1bit);
    let img_dict = format!(
        "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode"
    );
    let content = b"q 612 0 0 792 0 0 cm /Im1 Do Q\n";
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im1 5 0 R >> >> /Contents 7 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im1 6 0 R >> >> /Contents 8 0 R >>".to_vec(),
        bin_stream(&img_dict, &flate_1bit),
        bin_stream(&img_dict, &flate_1bit),
        bin_stream("", content),
        bin_stream("", content),
    ];
    build_pdf_bytes(&objects)
}

/// Collects the indirect object number of every `GlyphLessFont` referenced by each page in `path`.
fn glyphless_font_objects(path: &Path) -> Vec<i32> {
    let bytes = std::fs::read(path).expect("read pdf");
    let doc = MuPdfDocument::from_bytes(&bytes).expect("open mupdf");
    let count = doc.page_count().expect("page count");
    let mut nums = Vec::new();
    for p in 0..count {
        let page = doc.find_page(p).expect("page");
        let Some(res) = page.get_dict("Resources").expect("res") else {
            continue;
        };
        let Some(fonts) = res.get_dict("Font").expect("fonts") else {
            continue;
        };
        for item in fonts.dict_iter().expect("iter") {
            let (_, obj) = item.expect("entry");
            let is_glyphless = obj
                .get_dict("BaseFont")
                .ok()
                .flatten()
                .and_then(|v| v.as_name().ok())
                .as_deref()
                == Some(b"GlyphLessFont");
            if is_glyphless {
                nums.push(obj.as_indirect().expect("indirect"));
            }
        }
    }
    nums
}

#[test]
fn memory_ocr_page_edits_one_line_writes_other_lines_as_tr3_without_duplicating_edited_line() {
    let scan_guard = common::temp_pdf("scanned-ocr-adr0037-edit", &scanned_text_flate_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &scan_guard);

    load_eng_ocr(&mut host);
    recognise_page(&mut host, doc, 0, 60_000);

    // 1. Listing returns scanned lines in ocr_text order with memory_ocr = true.
    let ocr = ocr_page_text(&mut host, doc, 0).expect("GetOcrPageText returns OCR lines");
    assert!(ocr.recognised);
    assert!(
        ocr.lines.len() >= 2,
        "expected >= 2 OCR lines, got {:?}",
        ocr.lines
    );

    let listed = match lines_page(&mut host, doc, 0) {
        EditableLinesPage::Usable { lines, memory_ocr } => {
            assert!(memory_ocr, "expected memory_ocr = true");
            lines
        }
        other => panic!("expected Usable memory-OCR lines, got {other:?}"),
    };
    assert_eq!(listed.len(), ocr.lines.len());
    for (idx, (el, tl)) in listed.iter().zip(ocr.lines.iter()).enumerate() {
        assert_eq!(el.id, idx as u32);
        assert_eq!(el.text, tl.text);
        assert!(el.scanned && el.refusal.is_none(), "{el:?}");
    }

    // 2. CheckEditableLine reports substituted font (original = false).
    let privacy = listed
        .iter()
        .find(|l| l.text.contains("PRIVACY"))
        .expect("PRIVACY line")
        .clone();
    let checked = check(&mut host, doc, 0, &privacy, "PRIVACY NOTICE").expect("check");
    assert!(!checked.original && checked.width.is_none() && checked.font == blank_font());

    // 3. Edit "PRIVACY FIRST" -> "PRIVACY NOTICE" (keeps the word "PRIVACY" so any duplicate
    //    3 Tr write of the edited line would make searching "PRIVACY" return 2 hits instead of 1).
    let model = prepared(&mut host, "PRIVACY NOTICE");
    edit_with_ocr(
        &mut host,
        doc,
        0,
        &privacy,
        "PRIVACY NOTICE",
        Some(model),
        Some(ocr.lines.clone()),
    )
    .expect("edit memory-OCR line");

    // 4. Same session: new text found once, shared word "PRIVACY" found ONCE (no 3 Tr duplicate!),
    //    old text gone, other OCR line ("SECRET PAPER") still searchable, memory OCR forgotten.
    assert_eq!(search(&mut host, doc, 0, "PRIVACY NOTICE").len(), 1);
    assert_eq!(
        search(&mut host, doc, 0, "PRIVACY").len(),
        1,
        "edited line must not also be written into the 3 Tr layer"
    );
    assert!(search(&mut host, doc, 0, &privacy.text).is_empty());
    assert_eq!(search(&mut host, doc, 0, "SECRET PAPER").len(), 1);
    assert!(
        ocr_page_text(&mut host, doc, 0).is_none(),
        "page now has its own text and memory OCR was forgotten"
    );

    // Recognised words (3 Tr, #749) must contain only the other line, never the edited line.
    match host
        .request(|request| WorkerRequest::GetRecognisedWords {
            request,
            doc,
            page_index: 0,
        })
        .expect("GetRecognisedWords")
    {
        WorkerResponse::RecognisedWords {
            result: RecognisedWordsPage::Usable { words },
            ..
        } => {
            let joined: String = words.iter().map(|w| w.text.as_str()).collect();
            assert!(
                joined.contains("SECRET") && joined.contains("PAPER"),
                "expected SECRET PAPER in 3 Tr words, got {words:?}"
            );
            assert!(
                !joined.contains("PRIVACY") && !joined.contains("FIRST"),
                "edited line leaked into 3 Tr words: {words:?}"
            );
        }
        other => panic!("expected usable 3 Tr words after ADR 0037 edit, got {other:?}"),
    }

    // Re-listing now reports memory_ocr = false with the edited line as normal text and the other
    // line as a 3 Tr scanned line.
    match lines_page(&mut host, doc, 0) {
        EditableLinesPage::Usable { lines, memory_ocr } => {
            assert!(!memory_ocr);
            let edited = line(&lines, "PRIVACY NOTICE");
            assert!(!edited.scanned && edited.refusal.is_none());
            let other = lines
                .iter()
                .find(|l| l.text.contains("SECRET"))
                .expect("SECRET line");
            assert!(other.scanned && other.refusal.is_none());
        }
        other => panic!("expected Usable after edit, got {other:?}"),
    }

    // 5. Save (runs qpdf --check) and reopen in a fresh host without OCR.
    let saved_guard = saved(&mut host, doc, "scanned-ocr-adr0037-saved");
    let mut fresh = new_host();
    let reopened = open(&mut fresh, &saved_guard);
    assert_eq!(search(&mut fresh, reopened, 0, "PRIVACY NOTICE").len(), 1);
    assert_eq!(search(&mut fresh, reopened, 0, "PRIVACY").len(), 1);
    assert!(search(&mut fresh, reopened, 0, &privacy.text).is_empty());
    assert_eq!(search(&mut fresh, reopened, 0, "SECRET PAPER").len(), 1);
}

#[test]
fn two_memory_ocr_pages_share_one_glyphless_font_object() {
    let guard = common::temp_pdf("scanned-ocr-two-pages", &two_page_scan_only_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);

    load_eng_ocr(&mut host);
    recognise_page(&mut host, doc, 0, 60_000);
    recognise_page(&mut host, doc, 1, 60_000);

    for (page_idx, replacement) in [(0u32, "PAGE ONE EDITED"), (1u32, "PAGE TWO EDITED")] {
        let ocr = ocr_page_text(&mut host, doc, page_idx).expect("ocr lines");
        let listed = lines(&mut host, doc, page_idx);
        let target = listed
            .iter()
            .find(|l| l.text.contains("PRIVACY"))
            .expect("PRIVACY line")
            .clone();
        let model = prepared(&mut host, replacement);
        edit_with_ocr(
            &mut host,
            doc,
            page_idx,
            &target,
            replacement,
            Some(model),
            Some(ocr.lines),
        )
        .expect("edit page");
    }

    let out = saved(&mut host, doc, "scanned-ocr-two-pages-saved");
    let font_objs = glyphless_font_objects(&out);
    assert_eq!(
        font_objs.len(),
        2,
        "both pages should reference GlyphLessFont, got {font_objs:?}"
    );
    assert_eq!(
        font_objs[0], font_objs[1],
        "both pages must share a single GlyphLessFont indirect object"
    );

    let mut fresh = new_host();
    let reopened = open(&mut fresh, &out);
    assert_eq!(search(&mut fresh, reopened, 0, "PAGE ONE EDITED").len(), 1);
    assert_eq!(search(&mut fresh, reopened, 0, "SECRET PAPER").len(), 1);
    assert_eq!(search(&mut fresh, reopened, 1, "PAGE TWO EDITED").len(), 1);
    assert_eq!(search(&mut fresh, reopened, 1, "SECRET PAPER").len(), 1);
}

#[test]
fn memory_ocr_edit_replays_deterministically_without_memory_ocr_and_reverts_to_no_text() {
    let guard = common::temp_pdf("scanned-ocr-replay", &scanned_text_flate_pdf());

    // Capture the OCR lines and prepared model from one session.
    let (privacy, ocr_lines, model) = {
        let mut host = new_host();
        let doc = open(&mut host, &guard);
        load_eng_ocr(&mut host);
        recognise_page(&mut host, doc, 0, 60_000);
        let ocr = ocr_page_text(&mut host, doc, 0).expect("ocr lines");
        let privacy = lines(&mut host, doc, 0)
            .into_iter()
            .find(|l| l.text.contains("PRIVACY"))
            .expect("PRIVACY line");
        let model = prepared(&mut host, "PUBLIC NOTICE");
        (privacy, ocr.lines, model)
    };

    // Replay twice in fresh workers with NO memory OCR at all: must succeed, write the 3 Tr layer,
    // and produce byte-identical PDFs.
    let run_replay = |tag: &str| -> (Vec<u8>, WorkerHost, DocumentId) {
        let mut host = new_host();
        let doc = open(&mut host, &guard);
        assert!(
            ocr_page_text(&mut host, doc, 0).is_none(),
            "fresh worker must have no memory OCR"
        );
        edit_with_ocr(
            &mut host,
            doc,
            0,
            &privacy,
            "PUBLIC NOTICE",
            Some(model.clone()),
            Some(ocr_lines.clone()),
        )
        .expect("replay edit without memory OCR");
        assert_eq!(search(&mut host, doc, 0, "PUBLIC NOTICE").len(), 1);
        assert!(search(&mut host, doc, 0, &privacy.text).is_empty());
        assert_eq!(search(&mut host, doc, 0, "SECRET PAPER").len(), 1);
        let out = saved(&mut host, doc, tag);
        let bytes = std::fs::read(&out).expect("read saved");
        (bytes, host, doc)
    };

    let (bytes_a, mut host_a, doc_a) = run_replay("scanned-ocr-replay-a");
    let (bytes_b, _host_b, _doc_b) = run_replay("scanned-ocr-replay-b");
    assert_eq!(
        bytes_a, bytes_b,
        "replaying the same memory-OCR edit twice must produce identical bytes"
    );

    // Reverting to 0 edits returns the page to having no text at all.
    match host_a
        .request(|request| WorkerRequest::Revert {
            request,
            doc: doc_a,
            edits: Vec::new(),
            password: None,
        })
        .expect("Revert")
    {
        WorkerResponse::Edited { .. } => {}
        other => panic!("unexpected Revert response: {other:?}"),
    }
    assert!(search(&mut host_a, doc_a, 0, "PUBLIC NOTICE").is_empty());
    assert!(search(&mut host_a, doc_a, 0, "SECRET PAPER").is_empty());
    match host_a
        .request(|request| WorkerRequest::GetPageText {
            request,
            doc: doc_a,
            page_index: 0,
        })
        .expect("GetPageText")
    {
        WorkerResponse::PageText { text, .. } => {
            assert!(
                text.lines.is_empty(),
                "reverted page should have no text, got {text:?}"
            );
        }
        other => panic!("unexpected GetPageText response: {other:?}"),
    }
}

#[test]
fn memory_ocr_timed_out_page_reports_ocr_timed_out_and_get_ocr_page_text_excludes_text_boxes() {
    let guard = common::temp_pdf("scanned-ocr-timeout", &scanned_text_flate_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    load_eng_ocr(&mut host);

    // 1 ms deadline forces Tesseract to time out on the 200 dpi scan.
    recognise_page(&mut host, doc, 0, 1);
    assert_eq!(
        lines_page(&mut host, doc, 0),
        EditableLinesPage::Unusable {
            reason: EditableLinesUnusable::OcrTimedOut,
        }
    );

    // On a fresh doc, recognise properly, place a text box annotation on the same page, and
    // confirm GetOcrPageText returns only OCR lines and NEVER includes the text box's text.
    let doc2 = open(&mut host, &guard);
    recognise_page(&mut host, doc2, 0, 60_000);
    let tb_model = prepared(&mut host, "ANNOTATION ONLY");
    match host
        .request(|request| WorkerRequest::Edit {
            request,
            doc: doc2,
            edit: WorkerEdit::PlaceTextBox {
                page: 0,
                rect: ipc_contract::types::Rect {
                    x0: 72.0,
                    y0: 500.0,
                    x1: 250.0,
                    y1: 540.0,
                },
                model: tb_model,
                style: ipc_contract::types::TextBoxStyle {
                    size: 14.0,
                    color: ipc_contract::types::Rgb { r: 0, g: 0, b: 0 },
                    align: ipc_contract::types::TextAlign::Left,
                },
                callout: None,
                author: None,
            },
        })
        .expect("PlaceTextBox")
    {
        WorkerResponse::Edited { .. } => {}
        other => panic!("unexpected PlaceTextBox response: {other:?}"),
    }
    let ocr = ocr_page_text(&mut host, doc2, 0).expect("OCR lines still available");
    assert!(
        ocr.lines
            .iter()
            .all(|l| !l.text.contains("ANNOTATION ONLY")),
        "GetOcrPageText must not include text-box annotations: {:?}",
        ocr.lines
    );
}

#[test]
fn refuses_inline_image_on_memory_ocr_scanned_page() {
    use std::fmt::Write as _;

    let (_, _, _, raw_1bit, w, h) = page_image(&corpus("benign/scanned-text.pdf"), 0);
    let flate_1bit = flate_bytes(&raw_1bit);
    let mut hex = String::with_capacity(flate_1bit.len() * 2 + 1);
    for byte in &flate_1bit {
        let _ = write!(&mut hex, "{byte:02X}");
    }
    hex.push('>');

    // Page draws the real scanned image as an inline image (BI ... ID ... EI) while /Resources
    // /XObject holds an undrawn /Im1 of the exact same (w, h) dimensions.
    let content = format!(
        "q 612 0 0 792 0 0 cm BI /W {w} /H {h} /CS /G /BPC 1 /F [/AHx /Fl] ID {hex}\nEI Q\n"
    );
    let pdf = single_scan_pdf(
        &format!(
            "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode"
        ),
        &flate_1bit,
        &content,
        &[],
        "",
        "",
    );
    let guard = common::temp_pdf("scanned-ocr-inline-image", &pdf);
    let mut host = new_host();
    let doc = open(&mut host, &guard);

    load_eng_ocr(&mut host);
    recognise_page(&mut host, doc, 0, 60_000);

    let ocr = ocr_page_text(&mut host, doc, 0).expect("GetOcrPageText returns OCR lines");
    assert!(ocr.recognised && !ocr.lines.is_empty());

    let listed = match lines_page(&mut host, doc, 0) {
        EditableLinesPage::Usable { lines, memory_ocr } => {
            assert!(memory_ocr, "expected memory_ocr = true");
            lines
        }
        other => panic!("expected Usable memory-OCR lines, got {other:?}"),
    };
    let target = listed
        .iter()
        .find(|l| l.text.contains("PRIVACY"))
        .expect("PRIVACY line")
        .clone();
    assert_eq!(
        target.refusal,
        Some(EditableLineRefusal::ScanImageLayout),
        "memory-OCR line over inline image must be refused as ScanImageLayout: {target:?}"
    );
    assert!(
        !target.scanned,
        "inline image memory-OCR line must not be marked scanned"
    );

    let before_save = saved(&mut host, doc, "scanned-ocr-inline-before");
    // As the main process does before an edit once the document was written.
    host.request(|request| WorkerRequest::Reopen {
        request,
        doc,
        edits: Vec::new(),
        password: None,
    })
    .expect("open again");
    let model = prepared(&mut host, "PRIVACY NOTICE");
    assert_eq!(
        refused(edit_with_ocr(
            &mut host,
            doc,
            0,
            &target,
            "PRIVACY NOTICE",
            Some(model),
            Some(ocr.lines),
        )),
        WorkerErrorCode::InvalidRequest,
        "editing refused memory-OCR inline-image line must fail"
    );

    // Document and memory OCR state remain unchanged.
    assert!(ocr_page_text(&mut host, doc, 0).is_some());
    assert!(search(&mut host, doc, 0, "PRIVACY NOTICE").is_empty());
    let after_save = saved(&mut host, doc, "scanned-ocr-inline-after");
    assert_eq!(
        std::fs::read(&*before_save).expect("read before"),
        std::fs::read(&*after_save).expect("read after"),
        "refused edit must leave the saved PDF byte-identical"
    );
}

fn count_app_glyphless_fonts(doc: &MuPdfDocument) -> usize {
    (1..doc.xref_len().expect("xref_len"))
        .filter(|&number| {
            let number = i32::try_from(number).expect("object number");
            doc.new_indirect(number, 0)
                .is_ok_and(|object| is_app_glyphless_font(&object))
        })
        .count()
}

/// Builds a 1-page scan-only PDF (no text layer) whose `/Resources` — including `/Im1` and the
/// app's `GlyphLessFont` — live only on `/Pages` so the page has no `/Resources` of its own.
fn inherited_glyphless_font_scan_pdf() -> Vec<u8> {
    let (_, _, _, raw_1bit, w, h) = page_image(&corpus("benign/scanned-text.pdf"), 0);
    let flate_1bit = flate_bytes(&raw_1bit);
    let img_dict = format!(
        "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode"
    );
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /Resources << /Font << /PdfReaderOcrFont 4 0 R >> /XObject << /Im1 9 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 10 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /GlyphLessFont /Encoding /Identity-H /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /GlyphLessFont /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 5 0 R /CIDToGIDMap 6 0 R /DW 500 >>] /ToUnicode 7 0 R >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /GlyphLessFont /Flags 5 /FontBBox [0 0 500 1000] /ItalicAngle 0 /Ascent 1000 /Descent 0 /CapHeight 1000 /StemV 80 /FontFile2 8 0 R >>".to_vec(),
        bin_stream("", b"0"),
        bin_stream("", b"0"),
        bin_stream("", b"0"),
        bin_stream(&img_dict, &flate_1bit),
        bin_stream("", b"q 612 0 0 792 0 0 cm /Im1 Do Q\n"),
    ];
    build_pdf_bytes(&objects)
}

#[test]
fn memory_ocr_edit_reuses_glyphless_font_from_inherited_pages_resources() {
    let pdf_bytes = inherited_glyphless_font_scan_pdf();
    {
        let doc = MuPdfDocument::from_bytes(&pdf_bytes).expect("open mupdf");
        assert!(
            doc.find_page(0)
                .expect("page 0")
                .get_dict("Resources")
                .expect("get Resources")
                .is_none(),
            "the page must start with no /Resources of its own"
        );
        assert_eq!(
            count_app_glyphless_fonts(&doc),
            1,
            "the document starts with one app GlyphLessFont in /Pages /Resources"
        );
    }

    let guard = common::temp_pdf("scanned-ocr-inherited-glyphless", &pdf_bytes);
    let mut host = new_host();
    let doc = open(&mut host, &guard);

    load_eng_ocr(&mut host);
    recognise_page(&mut host, doc, 0, 60_000);

    let ocr = ocr_page_text(&mut host, doc, 0).expect("GetOcrPageText returns OCR lines");
    let listed = lines(&mut host, doc, 0);
    let privacy = listed
        .iter()
        .find(|l| l.text.contains("PRIVACY"))
        .expect("PRIVACY line")
        .clone();
    let model = prepared(&mut host, "PRIVACY NOTICE");
    edit_with_ocr(
        &mut host,
        doc,
        0,
        &privacy,
        "PRIVACY NOTICE",
        Some(model),
        Some(ocr.lines),
    )
    .expect("edit memory-OCR line");

    let out = saved(&mut host, doc, "scanned-ocr-inherited-glyphless-saved");
    let saved_bytes = std::fs::read(&out).expect("read saved pdf");
    let saved_doc = MuPdfDocument::from_bytes(&saved_bytes).expect("open saved mupdf");
    assert_eq!(
        count_app_glyphless_fonts(&saved_doc),
        1,
        "the inherited GlyphLessFont must be reused without writing a second copy"
    );
}

#[test]
fn memory_ocr_page_edit_writes_other_vertical_ocr_lines_to_text_layer() {
    let scan_guard = common::temp_pdf("scanned-ocr-adr0037-vertical", &scanned_text_flate_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &scan_guard);

    load_eng_ocr(&mut host);
    recognise_page(&mut host, doc, 0, 60_000);

    let ocr = ocr_page_text(&mut host, doc, 0).expect("GetOcrPageText returns OCR lines");
    let listed = match lines_page(&mut host, doc, 0) {
        EditableLinesPage::Usable { lines, memory_ocr } => {
            assert!(memory_ocr, "expected memory_ocr = true");
            lines
        }
        other => panic!("expected Usable memory-OCR lines, got {other:?}"),
    };
    let privacy = listed
        .iter()
        .find(|l| l.text.contains("PRIVACY"))
        .expect("PRIVACY line")
        .clone();

    let vert_text = "直書檔案備註";
    let vert_count = vert_text.chars().count();
    let vert_line = ipc_contract::types::TextLine {
        text: vert_text.to_owned(),
        quad: ipc_contract::types::Quad {
            ul: ipc_contract::types::Point { x: 520.0, y: 120.0 },
            ur: ipc_contract::types::Point { x: 520.0, y: 228.0 },
            ll: ipc_contract::types::Point { x: 502.0, y: 120.0 },
            lr: ipc_contract::types::Point { x: 502.0, y: 228.0 },
        },
        edges: (0..=vert_count).map(|i| i as f32 * 18.0).collect(),
    };
    let mut ocr_lines = ocr.lines;
    ocr_lines.push(vert_line);

    let model = prepared(&mut host, "PRIVACY NOTICE");
    edit_with_ocr(
        &mut host,
        doc,
        0,
        &privacy,
        "PRIVACY NOTICE",
        Some(model),
        Some(ocr_lines),
    )
    .expect("edit memory-OCR line with vertical sibling");

    // In the same session: edited line, horizontal sibling, and vertical sibling are all searchable.
    assert_eq!(search(&mut host, doc, 0, "PRIVACY NOTICE").len(), 1);
    assert_eq!(search(&mut host, doc, 0, "SECRET PAPER").len(), 1);
    assert_eq!(search(&mut host, doc, 0, vert_text).len(), 1);
    assert_eq!(search(&mut host, doc, 0, "檔案備註").len(), 1);
    assert!(ocr_page_text(&mut host, doc, 0).is_none());

    // Save (runs qpdf --check) and reopen in a fresh host without OCR.
    let saved_guard = saved(&mut host, doc, "scanned-ocr-adr0037-vertical-saved");
    let mut fresh = new_host();
    let reopened = open(&mut fresh, &saved_guard);
    assert_eq!(search(&mut fresh, reopened, 0, "PRIVACY NOTICE").len(), 1);
    assert_eq!(search(&mut fresh, reopened, 0, "SECRET PAPER").len(), 1);
    assert_eq!(search(&mut fresh, reopened, 0, vert_text).len(), 1);
    assert_eq!(search(&mut fresh, reopened, 0, "檔案備註").len(), 1);

    let extracted = match fresh
        .request(|request| WorkerRequest::GetPageText {
            request,
            doc: reopened,
            page_index: 0,
        })
        .expect("GetPageText")
    {
        WorkerResponse::PageText { text, .. } => text,
        other => panic!("unexpected PageText: {other:?}"),
    };
    assert!(!extracted.recognised);
    let extracted_vert = extracted
        .lines
        .iter()
        .find(|l| l.text == vert_text)
        .expect("extracted vertical line after ADR 0037 edit");
    let dy = extracted_vert.quad.ur.y - extracted_vert.quad.ul.y;
    let dx = extracted_vert.quad.ur.x - extracted_vert.quad.ul.x;
    assert!(
        dy > dx.abs(),
        "expected downward vertical quad: {:?}",
        extracted_vert.quad
    );
    assert!(extracted_vert.edges.windows(2).all(|w| w[1] > w[0]));
}
