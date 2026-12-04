//! Editing a line of the text on a page in place (B7-13, Issue #750, ADR 0036) through the real
//! sandboxed worker (`WorkerHost`): the line's glyphs are taken out with the content filter and the
//! new words written where it started, in its own font or in a prepared subset; links,
//! annotations, background text and the lines above and below stay; what cannot be edited is
//! refused and the page does not change.
#![cfg(windows)]

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};

use ipc_contract::types::{
    DocumentId, EditableLine, EditableLineRefusal, EditableLinesPage, EditableLinesUnusable,
    Rotation, SearchHit,
};
use ipc_contract::worker::{
    EditableLineCheck, FontData, Raster, TextBoxModel, WorkerEdit, WorkerErrorCode, WorkerRequest,
    WorkerResponse,
};
use mupdf::pdf::{PdfAnnotationType, PdfDocument as MuPdfDocument, PdfPage};
use mupdf::{Rect, TextPageFlags};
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
    let edit = WorkerEdit::EditTextLine {
        page,
        line: line.id,
        expected: line.text.clone(),
        text: text.to_owned(),
        model,
        ocr_lines: None,
    };
    match host.request(|request| WorkerRequest::Edit { request, doc, edit })? {
        WorkerResponse::Edited { .. } => Ok(()),
        other => panic!("unexpected response: {other:?}"),
    }
}

fn refused(result: Result<(), HostError>) -> WorkerErrorCode {
    match result {
        Err(HostError::Worker(error)) => error.code,
        other => panic!("expected a refusal, got {other:?}"),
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

fn render(host: &mut WorkerHost, doc: DocumentId, page_index: u32) -> Raster {
    match host
        .request(|request| WorkerRequest::Render {
            request,
            doc,
            page_index,
            scale: 1.0,
            rotation: Rotation::None,
        })
        .expect("render")
    {
        WorkerResponse::Rendered { raster, .. } => raster,
        other => panic!("unexpected render response: {other:?}"),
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

fn stream(dict: &str, content: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    )
}

const HELVETICA: &str =
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

/// A page with the line to edit, the lines just above and below it, large grey text under it, a
/// link and a square over it, a table row of two cells and a half transparent line.
const BASIC: &str = "BT /F1 40 Tf 0.8 g 60 690 Td (BACKGROUND) Tj ET\n\
BT /F1 12 Tf 0 g 72 713.5 Td (Line Above) Tj ET\n\
BT /F1 12 Tf 1 0 0 rg 72 700 Td (Hello World) Tj ET\n\
BT /F1 12 Tf 0 g 72 686.5 Td (Line Below) Tj ET\n\
BT /F1 12 Tf 0 g 72 650 Td (Name) Tj 228 0 Td (Value) Tj ET\n\
q /Half gs BT /F1 12 Tf 0 0 1 rg 72 600 Td (Half Seen) Tj ET Q\n";

fn basic_pdf() -> Vec<u8> {
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> /ExtGState << /Half 6 0 R >> >> \
         /Annots [7 0 R 8 0 R] >>"
            .into(),
        stream("", BASIC),
        HELVETICA.into(),
        "<< /Type /ExtGState /ca 0.5 >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [70 695 150 712] /Border [0 0 0] \
         /A << /S /URI /URI (https://example.com/) >> >>"
            .into(),
        "<< /Type /Annot /Subtype /Square /Rect [70 695 150 712] /C [0 0 1] >>".into(),
    ])
}

fn hit_box(hit: &SearchHit) -> (f32, f32, f32, f32) {
    let q = hit.quads[0];
    let xs = [q.ul.x, q.ur.x, q.ll.x, q.lr.x];
    let ys = [q.ul.y, q.ur.y, q.ll.y, q.lr.y];
    (
        xs.iter().copied().fold(f32::INFINITY, f32::min),
        ys.iter().copied().fold(f32::INFINITY, f32::min),
        xs.iter().copied().fold(f32::NEG_INFINITY, f32::max),
        ys.iter().copied().fold(f32::NEG_INFINITY, f32::max),
    )
}

/// The new words start where the old ones did, on the same band.
fn assert_starts_at(new: &SearchHit, old: &SearchHit, label: &str) {
    let (a, b) = (hit_box(new), hit_box(old));
    assert!(
        (a.0 - b.0).abs() < 1.0 && (a.1 - b.1).abs() < 1.5 && (a.3 - b.3).abs() < 1.5,
        "{label}: new {a:?} does not start where old {b:?} did"
    );
}

/// What a fresh structured text of the saved file says the character `c` near `(x, y)` is
/// painted in: its `argb`.
fn argb_at(path: &Path, c: char, near: (f32, f32)) -> u32 {
    let doc = MuPdfDocument::from_bytes(&std::fs::read(path).expect("read")).expect("open");
    let page = doc.load_page(0).expect("page");
    let text = page.to_text_page(TextPageFlags::empty()).expect("text");
    let mut best: Option<(f32, u32)> = None;
    for block in text.blocks() {
        for line in block.lines() {
            for ch in line.chars() {
                if ch.char() == Some(c) {
                    let o = ch.origin();
                    let distance = (o.x - near.0).hypot(o.y - near.1);
                    if best.is_none_or(|(d, _)| distance < d) {
                        best = Some((distance, ch.argb()));
                    }
                }
            }
        }
    }
    best.expect("the character").1
}

#[test]
fn lists_lines_of_one_style_with_their_font_size_colour_and_room() {
    let guard = common::temp_pdf("edit-line-list", &basic_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    for text in [
        "BACKGROUND",
        "Line Above",
        "Hello World",
        "Line Below",
        "Name",
        "Value",
        "Half Seen",
    ] {
        let found = line(&listed, text);
        assert_eq!(found.refusal, None, "{text}");
        assert_eq!(found.font.name, "Helvetica", "{text}");
    }
    let hello = line(&listed, "Hello World");
    assert!((hello.size - 12.0).abs() < 0.1, "{}", hello.size);
    assert_eq!((hello.color.r, hello.color.g, hello.color.b), (255, 0, 0));
    assert!(!hello.font.serif && !hello.font.bold && !hello.font.italic);
    // A table's cells are lines of their own: the room of the first ends where the second starts.
    let name = line(&listed, "Name");
    assert!((name.room - 228.0).abs() < 2.0, "room {}", name.room);
    let value = line(&listed, "Value");
    assert!((value.room - 312.0).abs() < 2.0, "room {}", value.room);
    // In reading order.
    let order: Vec<&str> = listed.iter().map(|l| l.text.as_str()).collect();
    let at = |text: &str| order.iter().position(|t| *t == text).unwrap();
    assert!(at("Line Above") < at("Hello World") && at("Hello World") < at("Line Below"));
    assert!(at("Name") < at("Value"));
}

#[test]
fn edits_a_line_in_its_own_font_and_keeps_links_annotations_and_other_text() {
    let guard = common::temp_pdf("edit-line-own", &basic_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let before_hit = search(&mut host, doc, 0, "Hello World")[0].clone();
    let (links, annotations) = (
        link_count(&mut host, doc, 0),
        annotation_count(&mut host, doc, 0),
    );
    // The link is listed with the links, the square with the annotations.
    assert_eq!((links, annotations), (1, 1));
    let target = line(&lines(&mut host, doc, 0), "Hello World");

    let checked = check(&mut host, doc, 0, &target, "Hello Earth").expect("check");
    assert!(checked.original, "{checked:?}");
    let width = checked.width.expect("a width");
    // Helvetica: "Hello Earth" at 12 points is about 63 points long.
    assert!((55.0..75.0).contains(&width), "{width}");

    edit(&mut host, doc, 0, &target, "Hello Earth", None).expect("edit");
    let after = search(&mut host, doc, 0, "Hello Earth");
    assert_eq!(after.len(), 1);
    assert_starts_at(&after[0], &before_hit, "own font");
    assert!(search(&mut host, doc, 0, "Hello World").is_empty());
    assert!(search(&mut host, doc, 0, "World").is_empty());
    for kept in [
        "Line Above",
        "Line Below",
        "BACKGROUND",
        "Name",
        "Value",
        "Half Seen",
    ] {
        assert_eq!(search(&mut host, doc, 0, kept).len(), 1, "{kept} must stay");
    }
    assert_eq!(link_count(&mut host, doc, 0), links, "the link must stay");
    assert_eq!(
        annotation_count(&mut host, doc, 0),
        annotations,
        "the annotations must stay"
    );
    // The edited line is listed again, in the same font and colour.
    let relisted = line(&lines(&mut host, doc, 0), "Hello Earth");
    assert_eq!(relisted.font.name, "Helvetica");
    assert_eq!(
        (relisted.color.r, relisted.color.g, relisted.color.b),
        (255, 0, 0)
    );

    let file = saved(&mut host, doc, "edit-line-own-saved");
    let mut reader = new_host();
    let reopened = open(&mut reader, &file);
    assert_eq!(search(&mut reader, reopened, 0, "Hello Earth").len(), 1);
    assert!(search(&mut reader, reopened, 0, "Hello World").is_empty());
    assert_eq!(argb_at(&file, 'E', (72.0, 92.0)) & 0x00FF_FFFF, 0x00FF_0000);
}

/// What `pdf_redact_page` does over the same line takes away what the edit keeps: the checks of
/// the test above would fail had the edit used it (ADR 0036, the negative control it asks for).
#[test]
fn redaction_over_the_line_would_take_what_the_edit_keeps() {
    let doc = MuPdfDocument::from_bytes(&basic_pdf()).expect("open");
    let mut page = PdfPage::try_from(doc.load_page(0).expect("page")).expect("pdf page");
    let text = page.to_text_page(TextPageFlags::empty()).expect("text");
    let quad = text
        .search("Hello World")
        .expect("search")
        .into_iter()
        .next()
        .expect("a hit");
    let bounds = Rect::from(quad);
    let mut redaction = page
        .create_annotation(PdfAnnotationType::Redact)
        .expect("redaction");
    redaction.set_rect(bounds).expect("rect");
    page.redact().expect("redact");
    let text = page.to_text_page(TextPageFlags::empty()).expect("text");
    let links = page.links().expect("links").count();
    let background = text.search("BACKGROUND").expect("search").len();
    let annotations = page.annotations().count();
    assert!(
        links == 0 || background == 0 || annotations < 2,
        "redaction kept the link ({links}), the background ({background}) and the square \
         ({annotations}): the negative control does not hold"
    );
}

#[test]
fn edits_a_line_in_a_prepared_font_and_then_in_that_font_as_its_own() {
    let guard = common::temp_pdf("edit-line-model", &basic_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let before_hit = search(&mut host, doc, 0, "Hello World")[0].clone();
    let target = line(&lines(&mut host, doc, 0), "Hello World");

    // Helvetica in WinAnsiEncoding has no Chinese.
    let checked = check(&mut host, doc, 0, &target, "你好 World").expect("check");
    assert!(!checked.original && checked.width.is_none(), "{checked:?}");
    assert_eq!(checked.font.name, "Helvetica");

    let model = prepared(&mut host, "你好 World");
    // A model for other words is refused before the page changes.
    assert_eq!(
        refused(edit(
            &mut host,
            doc,
            0,
            &target,
            "你好 Earth",
            Some(model.clone())
        )),
        WorkerErrorCode::InvalidRequest
    );
    edit(&mut host, doc, 0, &target, "你好 World", Some(model)).expect("edit");
    let after = search(&mut host, doc, 0, "你好 World");
    assert_eq!(after.len(), 1);
    assert_starts_at(&after[0], &before_hit, "prepared font");
    assert!(search(&mut host, doc, 0, "Hello World").is_empty());
    assert_eq!(search(&mut host, doc, 0, "Line Above").len(), 1);
    assert_eq!(link_count(&mut host, doc, 0), 1);

    // Now the line is set in a Type 0 font with a ToUnicode map: words of its characters can be
    // set in it, others cannot.
    let edited = line(&lines(&mut host, doc, 0), "你好 World");
    assert_eq!(edited.refusal, None);
    let reordered = check(&mut host, doc, 0, &edited, "World 你好").expect("check");
    assert!(reordered.original, "{reordered:?}");
    let missing = check(&mut host, doc, 0, &edited, "你好 Wxrld").expect("check");
    assert!(!missing.original, "{missing:?}");
    assert_eq!(
        refused(edit(&mut host, doc, 0, &edited, "你好 Wxrld", None)),
        WorkerErrorCode::InvalidRequest
    );
    edit(&mut host, doc, 0, &edited, "World 你好", None).expect("edit in own font");
    assert_eq!(search(&mut host, doc, 0, "World 你好").len(), 1);
    assert!(search(&mut host, doc, 0, "你好 World").is_empty());

    let file = saved(&mut host, doc, "edit-line-model-saved");
    let mut reader = new_host();
    let reopened = open(&mut reader, &file);
    assert_eq!(search(&mut reader, reopened, 0, "World 你好").len(), 1);
}

#[test]
fn a_changed_line_or_a_stale_id_is_refused_and_the_page_stays() {
    let guard = common::temp_pdf("edit-line-stale", &basic_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let before = render(&mut host, doc, 0);
    let mut target = line(&lines(&mut host, doc, 0), "Hello World");
    target.text = "Hello There".to_owned();
    assert_eq!(
        refused(edit(&mut host, doc, 0, &target, "Hello Earth", None)),
        WorkerErrorCode::InvalidRequest
    );
    target.text = "Hello World".to_owned();
    target.id = 10_000;
    assert_eq!(
        refused(edit(&mut host, doc, 0, &target, "Hello Earth", None)),
        WorkerErrorCode::InvalidRequest
    );
    assert_eq!(render(&mut host, doc, 0), before);
}

fn refusals_pdf() -> Vec<u8> {
    let content = "BT /F1 12 Tf 72 700 Td 3 Tr (Invisible Line) Tj ET\n\
        BT /F1 12 Tf 72 670 Td 7 Tr (Clip Line) Tj ET\n\
        BT /F1 12 Tf 72 640 Td 1 Tr (Stroked Line) Tj ET\n\
        BT /F1 12 Tf 72 610 Td 2 Tr (Filled Stroked) Tj ET\n\
        BT /T3 24 Tf 72 560 Td (aa) Tj ET\n\
        BT /V1 20 Tf 400 700 Td <7E3D66F8> Tj ET\n\
        BT /F1 12 Tf 72 500 Td 0 Tr (Plain Line) Tj ET\n\
        q BT /F1 12 Tf 72 460 Td 4 Tr (Fill Clip) Tj ET Q\n\
        q BT /F1 12 Tf 72 430 Td 5 Tr (Stroke Clip) Tj ET Q\n\
        q BT /F1 12 Tf 72 400 Td 6 Tr (Both Clip) Tj ET Q\n\
        BT /C1 12 Tf 72 370 Td (ABC) Tj ET\n\
        BT /N1 12 Tf 72 340 Td <00410042> Tj ET\n\
        BT /H1 20 Tf 72 300 Td <7E3D66F8> Tj ET\n";
    let charproc = "1000 0 0 0 1000 1000 d1\n0 0 1000 1000 re f\n";
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R /T3 6 0 R /V1 8 0 R /C1 11 0 R /N1 12 0 R /H1 15 0 R >> >> >>"
            .into(),
        stream("", content),
        HELVETICA.into(),
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] \
         /CharProcs << /a 7 0 R >> /Encoding << /Type /Encoding /Differences [97 /a] >> \
         /FirstChar 97 /LastChar 97 /Widths [1000] >>"
            .into(),
        stream("", charproc),
        "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-V \
         /DescendantFonts [9 0 R] >>"
            .into(),
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >> \
         /FontDescriptor 10 0 R >>"
            .into(),
        "<< /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 800] \
         /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 >>"
            .into(),
        // A custom encoding without ToUnicode: glyph names no table knows.
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /FirstChar 65 /LastChar 67 \
         /Widths [600 600 600] /Encoding << /Type /Encoding /Differences [65 /gx1 /gx2 /gx3] >> >>"
            .into(),
        // Type 0 with Identity-H and no ToUnicode: CIDs that say nothing about the characters.
        "<< /Type /Font /Subtype /Type0 /BaseFont /NoMap /Encoding /Identity-H \
         /DescendantFonts [13 0 R] >>"
            .into(),
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /NoMap \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
         /FontDescriptor 14 0 R /DW 600 >>"
            .into(),
        "<< /Type /FontDescriptor /FontName /NoMap /Flags 32 /FontBBox [0 -200 1000 800] \
         /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 >>"
            .into(),
        // No ToUnicode either, but a collection MuPDF has a table for; MuPDF draws it with a
        // builtin font, under that font's name.
        "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-H \
         /DescendantFonts [9 0 R] >>"
            .into(),
    ])
}

#[test]
fn refuses_invisible_clipping_outlined_type3_vertical_and_unreadable_lines_and_leaves_the_page() {
    let guard = common::temp_pdf("edit-line-refusals", &refusals_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let before = render(&mut host, doc, 0);
    let listed = lines(&mut host, doc, 0);
    let refusal = |text: &str| line(&listed, text).refusal;
    assert_eq!(
        refusal("Invisible Line"),
        Some(EditableLineRefusal::RenderMode)
    );
    assert_eq!(refusal("Clip Line"), Some(EditableLineRefusal::RenderMode));
    assert_eq!(
        refusal("Stroked Line"),
        Some(EditableLineRefusal::RenderMode)
    );
    assert_eq!(
        refusal("Filled Stroked"),
        Some(EditableLineRefusal::RenderMode)
    );
    assert_eq!(refusal("Plain Line"), None);
    // Filled, stroked, or both, and added to the clip (4 to 6 Tr).
    for text in ["Fill Clip", "Stroke Clip", "Both Clip"] {
        assert_eq!(
            refusal(text),
            Some(EditableLineRefusal::RenderMode),
            "{text}"
        );
    }
    // The characters of a custom encoding without ToUnicode cannot be read, in a simple font
    // (on 370) and in a Type 0 font (on 340).
    let on_baseline = |baseline: f32| {
        let y = 792.0 - baseline;
        listed
            .iter()
            .find(|l| (l.rect.x0 - 72.0).abs() < 1.0 && l.rect.y0 < y && l.rect.y1 > y)
            .unwrap_or_else(|| panic!("no line on {baseline}: {listed:?}"))
    };
    for baseline in [370.0, 340.0] {
        assert_eq!(
            on_baseline(baseline).refusal,
            Some(EditableLineRefusal::UnknownCharacters),
            "{:?}",
            on_baseline(baseline)
        );
    }
    // Readable from Adobe-CNS1's table, but drawn by a font MuPDF put in, under its own name, on
    // a page with a font whose characters are guessed: it cannot be told from one of those.
    assert_eq!(
        refusal("總書"),
        Some(EditableLineRefusal::UnknownCharacters)
    );
    let type3 = listed
        .iter()
        .find(|l| l.rect.y0 > 200.0 && l.rect.y1 < 240.0)
        .expect("the Type 3 line");
    assert_eq!(type3.refusal, Some(EditableLineRefusal::Type3Font));
    // 總書 set from top to bottom: MuPDF gives each character a line of its own.
    let vertical: Vec<&EditableLine> = listed
        .iter()
        .filter(|l| l.text == "總" || l.text == "書")
        .collect();
    assert_eq!(vertical.len(), 2, "{listed:?}");
    for line in vertical {
        assert_eq!(line.refusal, Some(EditableLineRefusal::Vertical));
    }

    for refused_line in listed.iter().filter(|l| l.refusal.is_some()) {
        assert_eq!(
            refused(edit(&mut host, doc, 0, refused_line, "Changed", None)),
            WorkerErrorCode::InvalidRequest,
            "{}",
            refused_line.text
        );
    }
    assert_eq!(render(&mut host, doc, 0), before);
    // The plain line still can be edited.
    let plain = line(&listed, "Plain Line");
    edit(&mut host, doc, 0, &plain, "Plain Edit", None).expect("edit");
    assert_eq!(search(&mut host, doc, 0, "Plain Edit").len(), 1);
    assert_eq!(search(&mut host, doc, 0, "Invisible Line").len(), 1);
}

#[test]
fn a_signed_or_locked_document_lists_no_line() {
    let mut host = new_host();
    let signed = open(&mut host, &corpus("benign/signed.pdf"));
    assert_eq!(
        lines_page(&mut host, signed, 0),
        EditableLinesPage::Unusable {
            reason: EditableLinesUnusable::Signed
        }
    );
    let locked = open(&mut host, &corpus("benign/restricted-no-modify.pdf"));
    assert_eq!(
        lines_page(&mut host, locked, 0),
        EditableLinesPage::Unusable {
            reason: EditableLinesUnusable::NotAllowed
        }
    );
}

/// A page whose content draws a form (with `form_extra` in its dictionary) by `page_content`.
fn form_pdf(page_content: &str, form_extra: &str) -> Vec<u8> {
    let form = "BT /F1 16 Tf 72 700 Td (Form Line) Tj ET\n";
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 7 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 6 0 R >> /XObject << /Fm0 5 0 R >> >> >>"
            .into(),
        stream("", page_content),
        stream(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 612 792] {form_extra} \
                 /Resources << /Font << /F1 6 0 R >> >>"
            ),
            form,
        ),
        HELVETICA.into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 8 0 R \
         /Resources << /XObject << /Fm0 5 0 R >> >> >>"
            .into(),
        stream("", "q /Fm0 Do Q\n"),
    ])
}

fn edits_the_form_line(page_content: &str, form_extra: &str, tag: &str) {
    let guard = common::temp_pdf(tag, &form_pdf(page_content, form_extra));
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let before_hits = search(&mut host, doc, 0, "Form Line");
    let listed = lines(&mut host, doc, 0);
    let forms: Vec<&EditableLine> = listed.iter().filter(|l| l.text == "Form Line").collect();
    assert_eq!(
        forms.len(),
        before_hits.len(),
        "{tag}: one line per drawing of the form"
    );
    let target = forms[0].clone();
    let old_hit = before_hits
        .iter()
        .find(|hit| (hit_box(hit).0 - target.rect.x0).abs() < 1.0)
        .expect("the hit of the target")
        .clone();
    edit(&mut host, doc, 0, &target, "Form Edit", None).expect("edit");
    let after = search(&mut host, doc, 0, "Form Edit");
    assert_eq!(after.len(), 1, "{tag}");
    assert_starts_at(&after[0], &old_hit, tag);
    assert_eq!(
        search(&mut host, doc, 0, "Form Line").len(),
        before_hits.len() - 1,
        "{tag}: another drawing of the form keeps its line"
    );
    assert_eq!(search(&mut host, doc, 0, "Page Line").len(), 1, "{tag}");
    // The other page that draws the same form keeps it as it was.
    assert_eq!(search(&mut host, doc, 1, "Form Line").len(), 1, "{tag}");
    let file = saved(&mut host, doc, &format!("{tag}-saved"));
    let mut reader = new_host();
    let reopened = open(&mut reader, &file);
    assert_eq!(
        search(&mut reader, reopened, 0, "Form Edit").len(),
        1,
        "{tag}"
    );
    assert_eq!(
        search(&mut reader, reopened, 1, "Form Line").len(),
        1,
        "{tag}"
    );
}

#[test]
fn edits_a_line_drawn_by_a_form_after_page_text_under_cm_with_a_matrix_and_drawn_twice() {
    edits_the_form_line(
        "BT /F1 12 Tf 72 500 Td (Page Line) Tj ET\nq /Fm0 Do Q\n",
        "",
        "form-after-text",
    );
    edits_the_form_line(
        "q 1 0 0 1 30 -120 cm /Fm0 Do Q\nBT /F1 12 Tf 72 500 Td (Page Line) Tj ET\n",
        "",
        "form-under-cm",
    );
    edits_the_form_line(
        "q /Fm0 Do Q\nBT /F1 12 Tf 72 500 Td (Page Line) Tj ET\n",
        "/Matrix [0.8 0 0 0.8 40 60]",
        "form-matrix",
    );
    edits_the_form_line(
        "q /Fm0 Do Q\nq 1 0 0 1 0 -300 cm /Fm0 Do Q\nBT /F1 12 Tf 72 500 Td (Page Line) Tj ET\n",
        "",
        "form-twice",
    );
}

#[test]
fn listing_lines_changes_nothing_in_the_document() {
    let charproc = "1000 0 0 0 1000 1000 d1\n0 0 1000 1000 re f\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 7 0 R /T3 8 0 R >> /XObject << /Fm0 6 0 R >> >> >>"
            .into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
         /Resources << /Font << /F1 7 0 R /T3 8 0 R >> /XObject << /Fm0 6 0 R >> >> >>"
            .into(),
        stream(
            "",
            "q /Fm0 Do Q\nBT /T3 24 Tf 72 500 Td (a) Tj ET\nBT /F1 12 Tf 72 400 Td (Page Line) Tj ET\n",
        ),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >>",
            "BT /F1 16 Tf 72 700 Td (Shared Form) Tj ET\n",
        ),
        HELVETICA.into(),
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] \
         /CharProcs << /a 9 0 R >> /Encoding << /Type /Encoding /Differences [97 /a] >> \
         /FirstChar 97 /LastChar 97 /Widths [1000] /Resources 10 0 R >>"
            .into(),
        stream("", charproc),
        "<< /ProcSet [/PDF /ImageB] /ExtGState << /GSunused << /ca 0.5 >> >> >>".into(),
    ]);
    let guard = common::temp_pdf("edit-line-list-only", &pdf);

    let mut plain = new_host();
    let untouched = open(&mut plain, &guard);
    let plain_saved = saved(&mut plain, untouched, "edit-line-plain");

    let read = |guard: &common::TempFileGuard| std::fs::read(&**guard).expect("read");
    let mut listing = new_host();
    let doc = open(&mut listing, &guard);
    let mut listed = Vec::new();
    for page in 0..2 {
        let found = lines(&mut listing, doc, page);
        assert!(found.iter().any(|l| l.text == "Shared Form"));
        assert!(found.iter().any(|l| l.text == "Page Line"));
        listed.push(found);
    }
    // The file has no /ID to leave aside: the two saves are the same bytes.
    let listed_saved = saved(&mut listing, doc, "edit-line-listed");
    assert!(
        read(&listed_saved) == read(&plain_saved),
        "listing lines must not change the document"
    );

    let mut checked = 0;
    for (page, found) in listed.iter().enumerate() {
        for target in found.iter().filter(|l| l.refusal.is_none()) {
            check(&mut listing, doc, page as u32, target, "Checked Only").expect("check");
            checked += 1;
        }
    }
    assert_eq!(checked, 4);
    // Checking a line drawn by a form walks copies of the page's forms that nothing refers to:
    // the save leaves them out, and its cross-reference table lists their numbers as free.
    let objects = |bytes: &[u8]| {
        let end = bytes
            .windows(6)
            .rposition(|w| {
                w == b"
xref
"
            })
            .expect("a cross-reference table");
        bytes[..end].to_vec()
    };
    let checked_saved = saved(&mut listing, doc, "edit-line-checked");
    assert!(
        objects(&read(&checked_saved)) == objects(&read(&plain_saved)),
        "checking lines must not change the document's objects"
    );
}

#[test]
fn a_glyph_far_off_the_page_is_left_out_and_the_worker_stays() {
    let content =
        "BT /F1 16 Tf 72 700 Td (Near Line) Tj ET\nBT /F1 16 Tf 2000000 700 Td (Far Line) Tj ET\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .into(),
        stream("", content),
        HELVETICA.into(),
    ]);
    let guard = common::temp_pdf("edit-line-far", &pdf);
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    assert!(listed.iter().any(|l| l.text == "Near Line"));
    assert!(!listed.iter().any(|l| l.text.contains("Far")));
    let near = line(&listed, "Near Line");
    edit(&mut host, doc, 0, &near, "Near Edit", None).expect("edit");
    assert_eq!(search(&mut host, doc, 0, "Near Edit").len(), 1);
}

#[test]
fn keeps_the_place_of_a_turned_page_and_the_skew_and_scale_of_the_text() {
    let content = "BT /F1 12 Tf 1 0 0.3 1 120 700 Tm (Skewed Line) Tj ET\n\
        BT /F1 12 Tf 50 Tz 120 650 Td (Narrow Line) Tj ET\n\
        BT /F1 12 Tf 0.866 0.5 -0.5 0.866 150 500 Tm (Turned Line) Tj ET\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [50 50 662 842] /Rotate 90 /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .into(),
        stream("", content),
        HELVETICA.into(),
    ]);
    let guard = common::temp_pdf("edit-line-turned", &pdf);
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    for (old, new) in [
        ("Skewed Line", "Skewed Edit"),
        ("Narrow Line", "Narrow Edit"),
        ("Turned Line", "Turned Edit"),
    ] {
        let before = search(&mut host, doc, 0, old)[0].clone();
        let target = line(&lines(&mut host, doc, 0), old);
        assert_eq!(target.refusal, None, "{old}");
        edit(&mut host, doc, 0, &target, new, None).expect("edit");
        let after = search(&mut host, doc, 0, new);
        assert_eq!(after.len(), 1, "{new}");
        let (a, b) = (after[0].quads[0], before.quads[0]);
        // Same start, same direction, same slant: the quads' first corners and sides agree.
        let close = |p: f32, q: f32| (p - q).abs() < 1.0;
        assert!(
            close(a.ul.x, b.ul.x) && close(a.ul.y, b.ul.y),
            "{old}: {a:?} {b:?}"
        );
        assert!(
            close(a.ll.x, b.ll.x) && close(a.ll.y, b.ll.y),
            "{old}: {a:?} {b:?}"
        );
        let direction = |q: &ipc_contract::types::Quad| {
            let (dx, dy) = (q.ur.x - q.ul.x, q.ur.y - q.ul.y);
            dy.atan2(dx)
        };
        assert!((direction(&a) - direction(&b)).abs() < 0.02, "{old}");
        assert!(search(&mut host, doc, 0, old).is_empty(), "{old}");
    }
    drop(listed);
    saved(&mut host, doc, "edit-line-turned-saved");
}

#[test]
fn keeps_the_opacity_of_half_transparent_text() {
    let guard = common::temp_pdf("edit-line-alpha", &basic_pdf());
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let target = line(&lines(&mut host, doc, 0), "Half Seen");
    edit(&mut host, doc, 0, &target, "Half Edit", None).expect("edit");
    let file = saved(&mut host, doc, "edit-line-alpha-saved");
    let argb = argb_at(&file, 'E', (72.0, 192.0));
    assert!((0x70..=0x90).contains(&(argb >> 24)), "{argb:08X}");
    assert_eq!(argb & 0x00FF_FFFF, 0x0000_00FF);
}

#[test]
fn a_page_that_takes_its_resources_from_the_page_tree_keeps_them() {
    let content = "BT /F1 12 Tf 72 700 Td (Inherited Line) Tj ET\nBT /F1 12 Tf 72 680 Td (Other Line) Tj ET\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".into(),
        stream("", content),
        HELVETICA.into(),
    ]);
    let guard = common::temp_pdf("edit-line-inherited", &pdf);
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let target = line(&lines(&mut host, doc, 0), "Inherited Line");
    edit(&mut host, doc, 0, &target, "Inherited Edit", None).expect("edit");
    assert_eq!(search(&mut host, doc, 0, "Inherited Edit").len(), 1);
    assert_eq!(search(&mut host, doc, 0, "Other Line").len(), 1);
    let file = saved(&mut host, doc, "edit-line-inherited-saved");
    let mut reader = new_host();
    let reopened = open(&mut reader, &file);
    assert_eq!(search(&mut reader, reopened, 0, "Other Line").len(), 1);
    assert_eq!(search(&mut reader, reopened, 0, "Inherited Edit").len(), 1);
}

#[test]
fn bold_made_by_drawing_a_line_twice_is_one_line_and_both_go() {
    let content =
        "BT /F1 12 Tf 72 700 Td (Bold Word) Tj ET\nBT /F1 12 Tf 72.3 700 Td (Bold Word) Tj ET\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .into(),
        stream("", content),
        HELVETICA.into(),
    ]);
    let guard = common::temp_pdf("edit-line-fake-bold", &pdf);
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let drawn = search(&mut host, doc, 0, "Bold Word").len();
    assert!(drawn >= 1);
    let listed = lines(&mut host, doc, 0);
    let bold: Vec<&EditableLine> = listed.iter().filter(|l| l.text == "Bold Word").collect();
    assert_eq!(bold.len(), 1, "{listed:?}");
    let target = bold[0].clone();
    edit(&mut host, doc, 0, &target, "Plain Word", None).expect("edit");
    assert!(search(&mut host, doc, 0, "Bold").is_empty());
    // The new words are drawn as often as the old were, so that they look as bold.
    assert_eq!(search(&mut host, doc, 0, "Plain Word").len(), drawn);
    let relisted = lines(&mut host, doc, 0);
    assert_eq!(
        relisted.iter().filter(|l| l.text == "Plain Word").count(),
        1,
        "{relisted:?}"
    );
    saved(&mut host, doc, "edit-line-fake-bold-saved");
}

fn one_font_pdf(content: &str) -> Vec<u8> {
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .into(),
        stream("", content),
        HELVETICA.into(),
    ])
}

/// Other words drawn over the line start where its first letter does: only the line's own
/// characters go.
#[test]
fn words_drawn_over_the_line_stay() {
    let content = "BT /F1 12 Tf 0 g 72 700 Td (Hello World) Tj ET\n\
        BT /F1 12 Tf 1 0 0 rg 72 700 Td (++++) Tj ET\n";
    let guard = common::temp_pdf("edit-line-over", &one_font_pdf(content));
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let target = line(&lines(&mut host, doc, 0), "Hello World");
    edit(&mut host, doc, 0, &target, "Hello Earth", None).expect("edit");
    assert_eq!(search(&mut host, doc, 0, "Hello Earth").len(), 1);
    assert_eq!(
        search(&mut host, doc, 0, "++++").len(),
        1,
        "the words over it stay"
    );
}

/// The cells of a table row share a baseline and letters: only those of the edited cell go.
#[test]
fn the_next_cell_on_the_baseline_keeps_its_letters() {
    let content = "BT /F1 12 Tf 0 g 72 650 Td (Name) Tj 228 0 Td (Value) Tj ET\n";
    let guard = common::temp_pdf("edit-line-cell", &one_font_pdf(content));
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let target = line(&lines(&mut host, doc, 0), "Name");
    edit(&mut host, doc, 0, &target, "Nombre", None).expect("edit");
    assert_eq!(search(&mut host, doc, 0, "Nombre").len(), 1);
    assert_eq!(
        search(&mut host, doc, 0, "Value").len(),
        1,
        "the next cell stays"
    );
}

/// Letters turned where a letter of the line starts stay: one turned a quarter runs another way,
/// one turned upside down lies outside the line's band.
#[test]
fn letters_turned_at_the_start_of_a_letter_of_the_line_stay() {
    // 80.664 = 72 + the width of "H" (0.722 em) at 12 points: where the "e" of "Hello" starts.
    // Each turned letter is 12 points: 1 Tf times a matrix of 12.
    let content = "BT /F1 12 Tf 0 g 72 700 Td (Hello World) Tj ET
        BT /F1 1 Tf 0 0 1 rg -12 0 0 -12 80.664 700 Tm (e) Tj ET
        BT /F1 1 Tf 0 0 1 rg 0 12 -12 0 80.664 700 Tm (e) Tj ET
";
    let guard = common::temp_pdf("edit-line-turned-letter", &one_font_pdf(content));
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    let turned = |lines: &[EditableLine]| {
        let letters: Vec<&EditableLine> = lines
            .iter()
            .filter(|l| l.text == "e" && (l.size - 12.0).abs() < 0.1)
            .collect();
        (
            letters
                .iter()
                .filter(|l| l.quad.ur.x < l.quad.ul.x - 1.0)
                .count(),
            letters
                .iter()
                .filter(|l| l.quad.ur.y < l.quad.ul.y - 1.0)
                .count(),
        )
    };
    assert_eq!(turned(&listed), (1, 1), "{listed:?}");
    let target = line(&listed, "Hello World");
    edit(&mut host, doc, 0, &target, "Hello Earth", None).expect("edit");
    assert_eq!(search(&mut host, doc, 0, "Hello Earth").len(), 1);
    assert_eq!(
        turned(&lines(&mut host, doc, 0)),
        (1, 1),
        "the turned letters stay"
    );
}

/// A large letter and the words of a small line start at the same point: each line takes only
/// glyphs of its own size.
#[test]
fn a_large_letter_and_a_small_line_at_the_same_start_keep_apart() {
    let content = "BT /F1 40 Tf 0.6 g 72 550 Td (e) Tj ET\n\
        BT /F1 12 Tf 0 g 72 550 Td (eat) Tj ET\n";
    let guard = common::temp_pdf("edit-line-sizes", &one_font_pdf(content));
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    let large = listed
        .iter()
        .find(|l| l.text == "e" && l.size > 30.0)
        .expect("the large letter")
        .clone();
    edit(&mut host, doc, 0, &large, "E", None).expect("edit");
    assert_eq!(
        search(&mut host, doc, 0, "eat").len(),
        1,
        "the small line stays"
    );
    let relisted = lines(&mut host, doc, 0);
    assert!(
        relisted.iter().any(|l| l.text == "E" && l.size > 30.0),
        "{relisted:?}"
    );
    let small = line(&relisted, "eat");
    edit(&mut host, doc, 0, &small, "ate", None).expect("edit");
    let after = lines(&mut host, doc, 0);
    assert!(
        after.iter().any(|l| l.text == "E" && l.size > 30.0),
        "{after:?}"
    );
    assert_eq!(search(&mut host, doc, 0, "ate").len(), 1);
}

/// A letter of a Type 3 font whose box lies above its baseline starts where a letter of the line
/// starts, at its size and running its way: its middle lies in the top 15 % of the line's band,
/// which the band leaves out, so it stays.
#[test]
fn a_letter_whose_box_lies_above_its_start_stays() {
    let content = "BT /F1 12 Tf 0 g 72 700 Td (Hello World) Tj ET\n\
        BT /T3 12 Tf 0 0 1 rg 80.664 700 Td (e) Tj ET\n";
    // The middle of its box is 0.95 em above its baseline: 11.4 points, where the band of the
    // line (12 points, from its descender to its ascender) has its top 15 %.
    let charproc = "500 0 0 900 500 1000 d1\n0 900 500 100 re f\n";
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R /T3 6 0 R >> >> >>"
            .into(),
        stream("", content),
        HELVETICA.into(),
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 900 500 1000] \
         /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /e 7 0 R >> \
         /Encoding << /Type /Encoding /Differences [101 /e] >> \
         /FirstChar 101 /LastChar 101 /Widths [500] >>"
            .into(),
        stream("", charproc),
    ]);
    let guard = common::temp_pdf("edit-line-high-box", &pdf);
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    let high = |lines: &[EditableLine]| {
        lines
            .iter()
            .filter(|l| l.text == "e" && l.refusal == Some(EditableLineRefusal::Type3Font))
            .count()
    };
    assert_eq!(high(&listed), 1, "{listed:?}");
    let target = line(&listed, "Hello World");
    edit(&mut host, doc, 0, &target, "Hello Earth", None).expect("edit");
    assert_eq!(search(&mut host, doc, 0, "Hello Earth").len(), 1);
    assert_eq!(high(&lines(&mut host, doc, 0)), 1, "the high letter stays");
}

/// MuPDF draws a font it has no file for with a builtin font, under that font's name: on a page
/// without a font whose characters are guessed, such a line can still be edited.
#[test]
fn a_line_a_builtin_font_draws_is_kept_editable_on_a_page_without_guessed_characters() {
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /H1 5 0 R >> >> >>"
            .into(),
        stream("", "BT /H1 20 Tf 72 700 Td <7E3D66F8> Tj ET\n"),
        "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-H \
         /DescendantFonts [6 0 R] >>"
            .into(),
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >> \
         /FontDescriptor 7 0 R >>"
            .into(),
        "<< /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 800] \
         /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 >>"
            .into(),
    ]);
    let guard = common::temp_pdf("edit-line-builtin-font", &pdf);
    let mut host = new_host();
    let doc = open(&mut host, &guard);
    let listed = lines(&mut host, doc, 0);
    assert_eq!(line(&listed, "總書").refusal, None, "{listed:?}");
}
