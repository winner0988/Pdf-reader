//! POC 2 for Issue #445 (ADR 0035, Option 5A): verifies `PdfAnnotation::set_hidden_for_editing`
//! keeps replies off rendered pages across every worker rendering path while leaving the parent
//! annotation drawn and the saved PDF bytes/flags untouched.
//!
//! Also checks the structural invariants of the POC 1 sample variants (`no_popup`, `with_popup`,
//! `with_author`) with `qpdf --check`.

mod common;

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use ipc_contract::types::{RasterRegion, Rotation};
use mupdf::color::AnnotationColor;
use mupdf::pdf::{
    PdfAnnotation, PdfAnnotationType, PdfDocument as MuPdfDocument, PdfObject, PdfPage,
    PdfWriteOptions,
};
use mupdf::{Colorspace, Device, IRect, ImageFormat, Matrix, Pixmap, Quad, Rect};
use pdf_worker::engine::{PdfDocument as WorkerDocument, RenderedPage};

const THUMBNAIL_SCALE: f32 = 0.25;
const PAGE_SCALE: f32 = 1.0;
const EXPORT_SCALE: f32 = 150.0 / 72.0;
const PRINT_SCALE: f32 = 200.0 / 72.0;
const REGION_SCALE: f32 = 2.0;
const JPEG_QUALITY: u8 = 90;

const HIGHLIGHT_RECT: Rect = Rect {
    x0: 72.0,
    y0: 100.0,
    x1: 220.0,
    y1: 120.0,
};
const REPLY_TO_HIGHLIGHT_RECT: Rect = Rect {
    x0: 72.0,
    y0: 100.0,
    x1: 92.0,
    y1: 120.0,
};
const PARENT_NOTE_RECT: Rect = Rect {
    x0: 300.0,
    y0: 100.0,
    x1: 320.0,
    y1: 120.0,
};
const REGION: RasterRegion = RasterRegion {
    x: 120,
    y: 180,
    width: 540,
    height: 100,
};

fn corpus(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Identifies reply annotations on `page` per ADR 0035 and hides them in MuPDF memory:
/// - `Subtype` is `Text`;
/// - `/IRT` points to an indirect object that is another annotation on the same page;
/// - `/RT` is absent or `/R` (excluding `/Group` etc.);
/// - `/State` and `/StateModel` are absent (review states are excluded by ADR 0035).
///
/// Note: in MuPDF, `hidden_for_editing` lives on each loaded `PdfPage`'s `pdf_annot` list rather
/// than on the underlying `pdf_obj`, so it is lost both when reopening from bytes and on every
/// fresh `load_pdf_page`/`load_page` call. Therefore, rendering must call this on the `PdfPage`
/// instance it is about to render.
fn hide_replies_on_page(page: &PdfPage) -> Result<usize, mupdf::Error> {
    let mut hidden = 0usize;
    let annots: Vec<PdfAnnotation> = page.annotations().collect();
    let page_xrefs: HashSet<i32> = annots
        .iter()
        .filter_map(|annot| annot.xref().ok())
        .filter(|&xref| xref > 0)
        .collect();
    for mut annot in annots {
        if is_reply(&annot, &page_xrefs)? {
            annot.set_hidden_for_editing(true)?;
            hidden += 1;
        }
    }
    Ok(hidden)
}

fn hide_replies(doc: &MuPdfDocument) -> Result<usize, mupdf::Error> {
    let mut hidden = 0usize;
    let count = doc.page_count()?;
    for index in 0..count {
        let page = doc.load_pdf_page(index)?;
        hidden += hide_replies_on_page(&page)?;
    }
    Ok(hidden)
}

fn is_reply(annot: &PdfAnnotation, page_xrefs: &HashSet<i32>) -> Result<bool, mupdf::Error> {
    if annot.r#type()? != PdfAnnotationType::Text {
        return Ok(false);
    }
    let dict = annot.object();
    let Some(irt) = dict.get_dict("IRT")? else {
        return Ok(false);
    };
    let Ok(target_xref) = irt.as_indirect() else {
        return Ok(false);
    };
    let own_xref = annot.xref()?;
    if target_xref == own_xref || !page_xrefs.contains(&target_xref) {
        return Ok(false);
    }
    if let Some(rt) = dict.get_dict("RT")?
        && rt.as_name()? != b"R"
    {
        return Ok(false);
    }
    if dict.get_dict("State")?.is_some() || dict.get_dict("StateModel")?.is_some() {
        return Ok(false);
    }
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RenderBundle {
    page: RenderedPage,
    thumbnail: RenderedPage,
    print: RenderedPage,
    region: RenderedPage,
    png: Vec<u8>,
    jpeg: Vec<u8>,
}

/// Mirrors `crates/pdf_worker/src/engine.rs` (`opaque_rgba`).
fn opaque_rgba(pixmap: &Pixmap) -> RenderedPage {
    let (width, height) = (pixmap.width(), pixmap.height());
    let channels = usize::from(pixmap.n());
    let stride = usize::try_from(pixmap.stride()).unwrap_or(0);
    let row_bytes = width as usize * channels;
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in pixmap.samples().chunks_exact(stride.max(1)) {
        for pixel in row[..row_bytes].chunks_exact(channels) {
            rgba.extend_from_slice(&pixel[..3]);
            rgba.push(255);
        }
    }
    RenderedPage {
        width,
        height,
        rgba,
    }
}

/// Mirrors `PdfDocument::pixmap` in `crates/pdf_worker/src/engine.rs`, which backs
/// `render` (page view, thumbnails, printing), `render_png`, and `render_jpeg`.
fn mupdf_pixmap(page: &PdfPage, scale: f32) -> Pixmap {
    let ctm = Matrix::new_scale(scale, scale);
    page.to_pixmap(&ctm, &Colorspace::device_rgb(), false, true)
        .expect("to_pixmap")
}

/// Mirrors `PdfDocument::render_region` in `crates/pdf_worker/src/engine.rs` (`page.run`).
fn mupdf_render_region(page: &PdfPage, scale: f32, region: RasterRegion) -> RenderedPage {
    let bounds = page.bounds().expect("bounds");
    let ctm = Matrix::new_scale(scale, scale);
    let whole = bounds.transform(&ctm).round();
    let x0 = whole.x0 + region.x as i32;
    let y0 = whole.y0 + region.y as i32;
    let area = IRect::new(x0, y0, x0 + region.width as i32, y0 + region.height as i32);
    let mut pixmap = Pixmap::new_with_rect(&Colorspace::device_rgb(), area, false).expect("pixmap");
    pixmap.clear_with(255).expect("clear");
    {
        let device = Device::from_pixmap(&pixmap).expect("device");
        page.run(&device, &ctm).expect("run");
    }
    opaque_rgba(&pixmap)
}

/// Mirrors `PdfDocument::render_jpeg` in `crates/pdf_worker/src/engine.rs`.
fn encode_jpeg(pixmap: &Pixmap) -> Vec<u8> {
    let (width, height) = (pixmap.width(), pixmap.height());
    let channels = usize::from(pixmap.n());
    let stride = usize::try_from(pixmap.stride()).unwrap_or(0);
    let row_bytes = width as usize * channels;
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in pixmap.samples().chunks_exact(stride.max(1)) {
        for pixel in row[..row_bytes].chunks_exact(channels) {
            rgb.extend_from_slice(&pixel[..3]);
        }
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY)
        .encode(
            &rgb,
            width as u16,
            height as u16,
            jpeg_encoder::ColorType::Rgb,
        )
        .expect("jpeg");
    jpeg
}

fn render_all_mupdf(page: &PdfPage) -> RenderBundle {
    let export_pixmap = mupdf_pixmap(page, EXPORT_SCALE);
    let mut png = Vec::new();
    export_pixmap
        .write_to(&mut png, ImageFormat::PNG)
        .expect("png");
    let jpeg = encode_jpeg(&export_pixmap);
    RenderBundle {
        page: opaque_rgba(&mupdf_pixmap(page, PAGE_SCALE)),
        thumbnail: opaque_rgba(&mupdf_pixmap(page, THUMBNAIL_SCALE)),
        print: opaque_rgba(&mupdf_pixmap(page, PRINT_SCALE)),
        region: mupdf_render_region(page, REGION_SCALE, REGION),
        png,
        jpeg,
    }
}

fn render_all_worker(doc: &WorkerDocument) -> RenderBundle {
    RenderBundle {
        page: doc.render(0, PAGE_SCALE, 0).expect("page"),
        thumbnail: doc.render(0, THUMBNAIL_SCALE, 0).expect("thumbnail"),
        print: doc.render(0, PRINT_SCALE, 0).expect("print"),
        region: doc
            .render_region(0, REGION_SCALE, Rotation::None, REGION, false)
            .expect("region"),
        png: doc.render_png(0, EXPORT_SCALE).expect("png"),
        jpeg: doc.render_jpeg(0, EXPORT_SCALE).expect("jpeg"),
    }
}

fn differing_pixels(a: &RenderedPage, b: &RenderedPage) -> usize {
    assert_eq!((a.width, a.height), (b.width, b.height));
    a.rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0.iter())
        .filter(|(pa, pb)| pa != pb)
        .count()
}

fn assert_bundles_identical(actual: &RenderBundle, expected: &RenderBundle, label: &str) {
    assert_eq!(
        differing_pixels(&actual.page, &expected.page),
        0,
        "{label}: page pixels differed"
    );
    assert_eq!(
        differing_pixels(&actual.thumbnail, &expected.thumbnail),
        0,
        "{label}: thumbnail pixels differed"
    );
    assert_eq!(
        differing_pixels(&actual.print, &expected.print),
        0,
        "{label}: print pixels differed"
    );
    assert_eq!(
        differing_pixels(&actual.region, &expected.region),
        0,
        "{label}: region pixels differed"
    );
    assert_eq!(actual.png, expected.png, "{label}: PNG export differed");
    assert_eq!(actual.jpeg, expected.jpeg, "{label}: JPEG export differed");
}

fn write_bytes(doc: &MuPdfDocument, incremental: bool) -> Vec<u8> {
    let mut options = PdfWriteOptions::default();
    if incremental {
        options.set_incremental(true);
    } else {
        options.set_garbage(true);
    }
    let mut out = Vec::new();
    doc.write_to_with_options(&mut out, options).expect("write");
    out
}

fn remove_reply_popup(page: &PdfPage, reply: &mut PdfAnnotation) {
    let popup_xref = reply
        .object()
        .get_dict("Popup")
        .expect("popup")
        .and_then(|obj| obj.as_indirect().ok());
    reply.object().dict_delete("Popup").expect("delete /Popup");
    if let Some(popup_xref) = popup_xref
        && let Some(mut annots) = page.object().get_dict("Annots").expect("annots")
    {
        for index in (0..annots.len().expect("len")).rev() {
            let i = i32::try_from(index).expect("i32");
            if annots
                .get_array(i)
                .expect("item")
                .and_then(|obj| obj.as_indirect().ok())
                == Some(popup_xref)
            {
                annots.array_delete(i).expect("delete popup from Annots");
            }
        }
    }
}

fn add_parent_annotations(doc: &MuPdfDocument) -> (i32, i32) {
    let mut page = doc.load_pdf_page(0).expect("page");
    let quad = Quad::new(
        mupdf::Point {
            x: HIGHLIGHT_RECT.x0,
            y: HIGHLIGHT_RECT.y0,
        },
        mupdf::Point {
            x: HIGHLIGHT_RECT.x1,
            y: HIGHLIGHT_RECT.y0,
        },
        mupdf::Point {
            x: HIGHLIGHT_RECT.x0,
            y: HIGHLIGHT_RECT.y1,
        },
        mupdf::Point {
            x: HIGHLIGHT_RECT.x1,
            y: HIGHLIGHT_RECT.y1,
        },
    );
    let mut highlight = page.add_highlight_annotation([quad]).expect("highlight");
    highlight
        .set_color(AnnotationColor::Rgb {
            red: 1.0,
            green: 0.92,
            blue: 0.0,
        })
        .expect("color");
    highlight.update().expect("update highlight");
    let highlight_xref = highlight.xref().expect("highlight xref");
    drop(highlight);

    let mut note = page
        .add_text_annotation(PARENT_NOTE_RECT, "Parent note")
        .expect("note");
    note.update().expect("update note");
    let note_xref = note.xref().expect("note xref");
    (highlight_xref, note_xref)
}

fn add_reply_to(
    doc: &MuPdfDocument,
    page_index: i32,
    parent_xref: i32,
    rect: Rect,
    text: &str,
    keep_popup: bool,
    author: Option<&str>,
) -> i32 {
    let mut page = doc.load_pdf_page(page_index).expect("page");
    let mut reply = page.add_text_annotation(rect, text).expect("add reply");
    if let Some(name) = author {
        reply.set_author(name).expect("author");
    }
    reply.update().expect("update reply");
    let parent_ref = doc.new_indirect(parent_xref, 0).expect("indirect");
    reply.object().dict_put("IRT", parent_ref).expect("put IRT");
    if !keep_popup {
        remove_reply_popup(&page, &mut reply);
    }
    reply.xref().expect("reply xref")
}

/// Builds a document with parent highlight + parent note + two replies (one on the highlight at
/// the same rect, one on the parent note at the same rect), returning `(doc, baseline_bytes)`.
fn build_sample_with_replies(source: &[u8]) -> (MuPdfDocument, Vec<u8>) {
    let baseline_doc = MuPdfDocument::from_bytes(source).expect("open");
    add_parent_annotations(&baseline_doc);
    let baseline_bytes = write_bytes(&baseline_doc, false);

    let doc = MuPdfDocument::from_bytes(&baseline_bytes).expect("open baseline");
    let page = doc.load_pdf_page(0).expect("page");
    let annots: Vec<PdfAnnotation> = page.annotations().collect();
    let highlight_xref = annots
        .iter()
        .find(|a| a.r#type().ok() == Some(PdfAnnotationType::Highlight))
        .expect("highlight")
        .xref()
        .expect("xref");
    let note_xref = annots
        .iter()
        .find(|a| a.r#type().ok() == Some(PdfAnnotationType::Text))
        .expect("note")
        .xref()
        .expect("xref");
    drop(annots);
    drop(page);

    add_reply_to(
        &doc,
        0,
        highlight_xref,
        REPLY_TO_HIGHLIGHT_RECT,
        "Reply to highlight",
        false,
        None,
    );
    add_reply_to(
        &doc,
        0,
        note_xref,
        PARENT_NOTE_RECT,
        "Reply to note",
        false,
        None,
    );
    (doc, baseline_bytes)
}

fn format_pdf_object(obj: &PdfObject, depth: usize) -> String {
    if depth > 4 {
        return "<depth>".to_owned();
    }
    if obj.is_null().unwrap_or(false) {
        return "null".to_owned();
    }
    if obj.is_bool().unwrap_or(false) {
        return obj.as_bool().expect("bool").to_string();
    }
    if obj.is_int().unwrap_or(false) {
        return obj.as_int().expect("int").to_string();
    }
    if obj.is_real().unwrap_or(false) {
        return format!("{:.6}", obj.as_float().expect("float"));
    }
    if obj.is_name().unwrap_or(false) {
        let name = obj.as_name().expect("name");
        return format!("/{}", String::from_utf8_lossy(&name));
    }
    if obj.is_string().unwrap_or(false) {
        return format!("({})", obj.as_string().expect("string"));
    }
    if obj.is_array().unwrap_or(false) {
        let items: Vec<String> = (0..obj.len().expect("len"))
            .map(|i| {
                let item = obj.get_array(i32::try_from(i).expect("i32")).expect("item");
                item.map_or_else(
                    || "null".to_owned(),
                    |v| {
                        if v.is_indirect().unwrap_or(false) {
                            format!("{} 0 R", v.as_indirect().expect("indirect"))
                        } else {
                            format_pdf_object(&v, depth + 1)
                        }
                    },
                )
            })
            .collect();
        return format!("[{}]", items.join(" "));
    }
    if obj.is_dict().unwrap_or(false) {
        let entries: Vec<String> = dict_snapshot(obj, depth + 1)
            .into_iter()
            .map(|(k, v)| format!("/{k} {v}"))
            .collect();
        return format!("<<{}>>", entries.join(" "));
    }
    "<other>".to_owned()
}

fn dict_snapshot(obj: &PdfObject, depth: usize) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let len = obj.dict_len().expect("dict_len");
    for i in 0..len {
        let idx = i32::try_from(i).expect("i32");
        let key = obj.get_dict_key(idx).expect("key").expect("some key");
        let key_name = String::from_utf8_lossy(&key.as_name().expect("key name")).into_owned();
        let val = obj.get_dict_val(idx).expect("val").expect("some val");
        let repr = if val.is_indirect().unwrap_or(false) {
            format!("{} 0 R", val.as_indirect().expect("indirect"))
        } else {
            format_pdf_object(&val, depth)
        };
        map.insert(key_name, repr);
    }
    map
}

fn annotation_snapshots(
    doc: &MuPdfDocument,
    assert_unhidden: bool,
) -> Vec<(i32, i32, BTreeMap<String, String>)> {
    let page = doc.load_pdf_page(0).expect("page");
    page.annotations()
        .filter(|a| a.r#type().ok() != Some(PdfAnnotationType::Popup))
        .map(|a| {
            if assert_unhidden {
                assert!(
                    !a.is_hidden_for_editing().expect("flag"),
                    "hidden_for_editing should not persist"
                );
            }
            let flags = a.flags().expect("flags").bits();
            let f_int = a
                .object()
                .get_dict("F")
                .expect("F")
                .expect("some F")
                .as_int()
                .expect("int");
            assert_eq!(flags, f_int);
            (
                a.xref().expect("xref"),
                flags,
                dict_snapshot(&a.object(), 0),
            )
        })
        .collect()
}

#[test]
fn hidden_replies_stay_off_all_worker_render_paths_while_parents_draw() {
    let plain_bytes = corpus("benign/single-page.pdf");
    let plain_worker = WorkerDocument::from_bytes(&plain_bytes).expect("plain");
    let plain_renders = render_all_worker(&plain_worker);

    let (doc, baseline_bytes) = build_sample_with_replies(&plain_bytes);
    let baseline_worker = WorkerDocument::from_bytes(&baseline_bytes).expect("baseline worker");
    let baseline_worker_renders = render_all_worker(&baseline_worker);
    let baseline_mupdf = MuPdfDocument::from_bytes(&baseline_bytes).expect("baseline mupdf");
    let baseline_mupdf_page = baseline_mupdf.load_pdf_page(0).expect("page");
    let baseline_mupdf_renders = render_all_mupdf(&baseline_mupdf_page);

    // Confirm the test's MuPDF render helper produces byte-for-byte identical output to the worker.
    assert_bundles_identical(
        &baseline_mupdf_renders,
        &baseline_worker_renders,
        "baseline mupdf vs worker",
    );

    // Confirm the parent annotations visibly draw on the page compared to the unannotated PDF.
    assert!(
        differing_pixels(&baseline_worker_renders.page, &plain_renders.page) > 0,
        "parent annotations should visibly draw on the page"
    );

    // Before calling `set_hidden_for_editing(true)`, the reply's icon visibly alters the page
    // across every rendering path.
    let page = doc.load_pdf_page(0).expect("page");
    let before_hide = render_all_mupdf(&page);
    let diff_page = differing_pixels(&before_hide.page, &baseline_worker_renders.page);
    let diff_thumb = differing_pixels(&before_hide.thumbnail, &baseline_worker_renders.thumbnail);
    let diff_print = differing_pixels(&before_hide.print, &baseline_worker_renders.print);
    let diff_region = differing_pixels(&before_hide.region, &baseline_worker_renders.region);
    let parent_diff = differing_pixels(&baseline_worker_renders.page, &plain_renders.page);
    println!(
        "POC 2 pixels: parent_vs_plain={parent_diff}, before_hide(page={diff_page}, thumb={diff_thumb}, print={diff_print}, region={diff_region}), png_len=({}, {}), jpeg_len=({}, {})",
        before_hide.png.len(),
        baseline_worker_renders.png.len(),
        before_hide.jpeg.len(),
        baseline_worker_renders.jpeg.len()
    );
    assert!(diff_page > 0, "visible reply should change page pixels");
    assert!(
        diff_thumb > 0,
        "visible reply should change thumbnail pixels"
    );
    assert!(diff_print > 0, "visible reply should change print pixels");
    assert!(diff_region > 0, "visible reply should change region pixels");
    assert_ne!(before_hide.png, baseline_worker_renders.png);
    assert_ne!(before_hide.jpeg, baseline_worker_renders.jpeg);

    // Hide the replies on this loaded PdfPage in MuPDF memory.
    let hidden_count = hide_replies_on_page(&page).expect("hide_replies_on_page");
    assert_eq!(hidden_count, 2);

    let annots: Vec<PdfAnnotation> = page.annotations().collect();
    let hidden_flags: Vec<(PdfAnnotationType, bool)> = annots
        .iter()
        .filter(|a| a.r#type().ok() != Some(PdfAnnotationType::Popup))
        .map(|a| {
            (
                a.r#type().expect("type"),
                a.is_hidden_for_editing().expect("flag"),
            )
        })
        .collect();
    assert_eq!(
        hidden_flags,
        vec![
            (PdfAnnotationType::Highlight, false),
            (PdfAnnotationType::Text, false),
            (PdfAnnotationType::Text, true),
            (PdfAnnotationType::Text, true),
        ]
    );

    let after_hide = render_all_mupdf(&page);
    assert_bundles_identical(
        &after_hide,
        &baseline_worker_renders,
        "hidden replies vs parent-only worker baseline",
    );

    // Important MuPDF finding: `hidden_for_editing` lives on the loaded `PdfPage`'s `pdf_annot`
    // list. Once `page` (and any `PdfAnnotation` handles from it) is dropped, a subsequent
    // `load_pdf_page(0)` creates fresh `pdf_annot` structs without the flag, so
    // `hide_replies_on_page` must run on the `PdfPage` that renders (or the page must be kept).
    drop(annots);
    drop(page);
    let reloaded_page = doc.load_pdf_page(0).expect("reloaded page");
    for annot in reloaded_page.annotations() {
        assert!(!annot.is_hidden_for_editing().expect("flag"));
    }
}

#[test]
fn reopening_from_bytes_loses_the_flag_until_hide_replies_runs_again() {
    let plain_bytes = corpus("benign/single-page.pdf");
    let (doc_full, baseline_bytes) = build_sample_with_replies(&plain_bytes);
    let baseline_worker = WorkerDocument::from_bytes(&baseline_bytes).expect("baseline worker");
    let baseline_renders = render_all_worker(&baseline_worker);

    assert_eq!(hide_replies(&doc_full).expect("hide"), 2);
    let saved_full = write_bytes(&doc_full, false);

    // Build a separate document for incremental save so `write_bytes(..., true)` appends the
    // replies to `baseline_bytes` rather than writing after a prior full rewrite.
    let (doc_inc, _) = build_sample_with_replies(&plain_bytes);
    assert_eq!(hide_replies(&doc_inc).expect("hide inc"), 2);
    let saved_inc = write_bytes(&doc_inc, true);

    for (label, bytes) in [("full rewrite", saved_full), ("incremental", saved_inc)] {
        // Worker opening from bytes does not have the flag yet, so replies draw until the worker
        // implementation calls `hide_replies` on load.
        let worker_reopened = WorkerDocument::from_bytes(&bytes).expect("worker reopen");
        let worker_renders = render_all_worker(&worker_reopened);
        assert!(
            differing_pixels(&worker_renders.page, &baseline_renders.page) > 0,
            "{label}: without re-applying the flag on open, the reply is drawn"
        );

        let reopened = MuPdfDocument::from_bytes(&bytes).expect("mupdf reopen");
        assert!(!reopened.has_unsaved_changes());
        let page = reopened.load_pdf_page(0).expect("page");
        for annot in page.annotations() {
            assert!(
                !annot.is_hidden_for_editing().expect("flag"),
                "{label}: flag must be false on reopen from bytes"
            );
        }

        assert_eq!(hide_replies_on_page(&page).expect("re-hide"), 2);
        // Setting the in-memory flag must not mark the document dirty.
        assert!(!reopened.has_unsaved_changes());

        let after_rehide = render_all_mupdf(&page);
        assert_bundles_identical(
            &after_rehide,
            &baseline_renders,
            &format!("{label} after hide_replies_on_page"),
        );
    }

    // Simulate ADR 0013 undo/redo replay, crash recovery, and worker restart: open the original
    // bytes from scratch and replay the edits. Newly added replies start unhidden until
    // `hide_replies_on_page` runs on the page being rendered.
    let (replayed, _) = build_sample_with_replies(&plain_bytes);
    let replayed_page = replayed.load_pdf_page(0).expect("replayed page");
    assert!(
        differing_pixels(
            &render_all_mupdf(&replayed_page).page,
            &baseline_renders.page
        ) > 0,
        "replayed reply starts visible before hide_replies_on_page"
    );
    assert_eq!(
        hide_replies_on_page(&replayed_page).expect("hide replayed"),
        2
    );
    assert_bundles_identical(
        &render_all_mupdf(&replayed_page),
        &baseline_renders,
        "ADR 0013 replay after hide_replies_on_page",
    );
}

#[test]
fn saving_full_or_incremental_preserves_annotation_flags_and_all_dict_keys() {
    let plain_bytes = corpus("benign/single-page.pdf");
    let (initial_doc, _) = build_sample_with_replies(&plain_bytes);
    let initial_bytes = write_bytes(&initial_doc, false);

    // Snapshot every non-Popup annotation's /F and full dictionary before hiding.
    let before_doc = MuPdfDocument::from_bytes(&initial_bytes).expect("open");
    let before_snapshots = annotation_snapshots(&before_doc, false);
    assert_eq!(before_snapshots.len(), 4);

    assert_eq!(hide_replies(&before_doc).expect("hide"), 2);
    assert!(!before_doc.has_unsaved_changes());

    let saved_full = write_bytes(&before_doc, false);
    let saved_inc = write_bytes(&before_doc, true);
    common::check_qpdf_bytes(&saved_full);
    common::check_qpdf_bytes(&saved_inc);

    for (label, bytes) in [("full rewrite", saved_full), ("incremental", saved_inc)] {
        let reopened = MuPdfDocument::from_bytes(&bytes).expect("reopen");
        let after_snapshots = annotation_snapshots(&reopened, true);
        assert_eq!(
            after_snapshots, before_snapshots,
            "{label}: /F or annotation dictionary changed after hiding and saving"
        );
    }

    // Incremental save on a signed document also preserves the original signed bytes and passes qpdf.
    let signed_bytes = corpus("benign/signed.pdf");
    let signed_doc = MuPdfDocument::from_bytes(&signed_bytes).expect("open signed");
    assert!(signed_doc.can_be_saved_incrementally());
    let (_, note_xref) = add_parent_annotations(&signed_doc);
    let reply_xref = add_reply_to(
        &signed_doc,
        0,
        note_xref,
        PARENT_NOTE_RECT,
        "Reply on signed PDF",
        false,
        None,
    );
    assert_eq!(hide_replies(&signed_doc).expect("hide signed"), 1);
    let signed_inc = write_bytes(&signed_doc, true);
    assert!(signed_inc.starts_with(&signed_bytes));
    common::check_qpdf_bytes(&signed_inc);

    let signed_reopened = MuPdfDocument::from_bytes(&signed_inc).expect("reopen signed");
    let signed_page = signed_reopened.load_pdf_page(0).expect("page");
    let signed_reply = signed_page
        .annotations()
        .find(|a| a.xref().ok() == Some(reply_xref))
        .expect("reply on signed doc");
    assert!(!signed_reply.is_hidden_for_editing().expect("flag"));
    assert_eq!(signed_reply.flags().expect("flags").bits(), 28);
}

#[test]
fn non_reply_annotations_are_not_hidden() {
    let doc = MuPdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    let (_, parent_xref) = add_parent_annotations(&doc);

    // /RT /Group is a group annotation, not a reply (ADR 0035).
    let group_xref = add_reply_to(
        &doc,
        0,
        parent_xref,
        Rect::new(200.0, 200.0, 220.0, 220.0),
        "Grouped",
        false,
        None,
    );
    {
        let page = doc.load_pdf_page(0).expect("page");
        let group = page
            .annotations()
            .find(|a| a.xref().ok() == Some(group_xref))
            .expect("group");
        group
            .object()
            .dict_put("RT", PdfObject::new_name("Group").expect("name"))
            .expect("put RT");
    }

    // A note with /State or /StateModel is a review state, excluded by ADR 0035.
    let state_xref = add_reply_to(
        &doc,
        0,
        parent_xref,
        Rect::new(240.0, 200.0, 260.0, 220.0),
        "Accepted",
        false,
        None,
    );
    {
        let page = doc.load_pdf_page(0).expect("page");
        let state = page
            .annotations()
            .find(|a| a.xref().ok() == Some(state_xref))
            .expect("state");
        state
            .object()
            .dict_put("State", doc.new_string("Accepted").expect("str"))
            .expect("put State");
    }

    // A valid reply to the parent note, plus a reply to that reply (2 levels).
    let reply1_xref = add_reply_to(
        &doc,
        0,
        parent_xref,
        PARENT_NOTE_RECT,
        "First reply",
        false,
        None,
    );
    let reply2_xref = add_reply_to(
        &doc,
        0,
        reply1_xref,
        PARENT_NOTE_RECT,
        "Nested reply",
        false,
        None,
    );

    let page = doc.load_pdf_page(0).expect("page");
    assert_eq!(hide_replies_on_page(&page).expect("hide"), 2);
    for annot in page.annotations() {
        let xref = annot.xref().expect("xref");
        let hidden = annot.is_hidden_for_editing().expect("flag");
        if xref == reply1_xref || xref == reply2_xref {
            assert!(hidden, "reply {xref} should be hidden");
        } else {
            assert!(!hidden, "non-reply {xref} should remain visible");
        }
    }
}

#[test]
fn poc1_variants_have_expected_pdf_dictionaries_and_pass_qpdf() {
    for (keep_popup, author) in [(false, None), (true, None), (false, Some("測試者"))] {
        let doc = MuPdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
        let mut page = doc.load_pdf_page(0).expect("page");
        let mut parent = page
            .add_text_annotation(PARENT_NOTE_RECT, "Parent note")
            .expect("parent");
        if let Some(name) = author {
            parent.set_author(name).expect("author");
        }
        parent.update().expect("update parent");
        let parent_xref = parent.xref().expect("parent xref");
        drop(parent);
        drop(page);

        let reply_xref = add_reply_to(
            &doc,
            0,
            parent_xref,
            PARENT_NOTE_RECT,
            "Reply note",
            keep_popup,
            author,
        );
        let bytes = write_bytes(&doc, false);
        common::check_qpdf_bytes(&bytes);

        let reopened = MuPdfDocument::from_bytes(&bytes).expect("reopen");
        let page = reopened.load_pdf_page(0).expect("page");
        // MuPDF's `page.annotations()` skips `/Subtype /Popup`, so count Popups in `/Annots`.
        let annots_array = page
            .object()
            .get_dict("Annots")
            .expect("Annots")
            .expect("some Annots");
        let popups = (0..annots_array.len().expect("len"))
            .filter(|&i| {
                annots_array
                    .get_array(i32::try_from(i).expect("i32"))
                    .expect("item")
                    .and_then(|obj| obj.get_dict("Subtype").ok().flatten())
                    .and_then(|sub| sub.as_name().ok())
                    .as_deref()
                    == Some(b"Popup")
            })
            .count();
        assert_eq!(popups, if keep_popup { 2 } else { 1 });

        let annots: Vec<PdfAnnotation> = page.annotations().collect();

        let parent = annots
            .iter()
            .find(|a| a.xref().ok() == Some(parent_xref))
            .expect("parent");
        let reply = annots
            .iter()
            .find(|a| a.xref().ok() == Some(reply_xref))
            .expect("reply");

        assert_eq!(
            parent.bounds().expect("bounds"),
            reply.bounds().expect("bounds")
        );
        assert_eq!(
            format_pdf_object(
                &parent
                    .object()
                    .get_dict("Rect")
                    .expect("Rect")
                    .expect("some"),
                0
            ),
            format_pdf_object(
                &reply
                    .object()
                    .get_dict("Rect")
                    .expect("Rect")
                    .expect("some"),
                0
            ),
        );

        let rdict = reply.object();
        assert_eq!(
            rdict
                .get_dict("IRT")
                .expect("IRT")
                .expect("some IRT")
                .as_indirect()
                .expect("indirect"),
            parent_xref
        );
        assert!(rdict.get_dict("RT").expect("RT").is_none());
        assert!(rdict.get_dict("M").expect("M").is_none());
        assert!(
            rdict
                .get_dict("CreationDate")
                .expect("CreationDate")
                .is_none()
        );
        assert!(rdict.get_dict("NM").expect("NM").is_none());
        assert_eq!(
            rdict.get_dict("Popup").expect("Popup").is_some(),
            keep_popup
        );

        assert_eq!(
            parent.object().get_dict("T").expect("parent T").is_some(),
            author.is_some()
        );
        assert_eq!(
            reply.object().get_dict("T").expect("reply T").is_some(),
            author.is_some()
        );
        if let Some(name) = author {
            assert_eq!(parent.author().expect("parent author"), Some(name));
            assert_eq!(reply.author().expect("reply author"), Some(name));
        }
    }
}
