//! Integration tests for Issue #796 (ADR 0039 Option A POC):
//! - Inspects `chi_tra_vert` OCR output when the external traineddata is present locally
//!   (returns early with a message when absent, as in CI; the test itself always runs).
//! - Verifies Option A searchable PDF copies (`searchable_copy_vertical_poc`) for both a
//!   3-column vertical page (`vertical-3col`) and a mixed horizontal+vertical page (`mixed`),
//!   reopening them through the real sandboxed worker (`WorkerHost`), checking `GetPageText`,
//!   `SearchPage`, `qpdf --check`, visual equivalence, and B2-20 `to_text_page` extraction.
#![cfg(windows)]

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ipc_contract::types::{DocumentId, PageText, Point, Quad, Rect, Rgb, TextAlign, TextBoxStyle};
use ipc_contract::worker::{WorkerRequest, WorkerResponse};
use mupdf::pdf::{
    InsertImageOptions, PageImageSource, PdfDocument as MuPdfDocument, PdfWriteOptions,
};
use mupdf::{Colorspace, Document, Image, Matrix, Rect as MuPdfRect, Size, TextPageFlags};
use pdf_worker::engine::{PdfDocument, bundled_font, sample_text_box_model};
use pdf_worker::ocr::{OcrChar, OcrLine, Recogniser};
use pdf_worker::ocr_worker::{Geometry, page_text};
use worker_host::{HostConfig, WorkerHost};

const PAGE_W: f32 = 612.0;
const PAGE_H: f32 = 792.0;
const SAMPLE_DPI: f32 = 300.0;
const OCR_TIME: Duration = Duration::from_secs(120);
const BLACK: Rgb = Rgb { r: 0, g: 0, b: 0 };

const COL_RIGHT_3: &str = "圖書館閱覽室開放時間";
const COL_MID_3: &str = "請保持安靜並關閉手機";
const COL_LEFT_3: &str = "離座時請將書籍放回原位";

const MIXED_TITLE: &str = "圖書館閱覽室重要公告";
const MIXED_RIGHT: &str = "週一至週五每日開放";
const MIXED_LEFT: &str = "禁止攜帶飲料與食物";

struct PlacedColumn {
    x0: f32,
    y0: f32,
    box_size: f32,
    pitch: f32,
    text: &'static str,
}

fn blank_pdf_bytes() -> Vec<u8> {
    let mut pdf = MuPdfDocument::new();
    pdf.new_page(Size {
        width: PAGE_W,
        height: PAGE_H,
    })
    .expect("new page");
    let mut out = Vec::new();
    pdf.write_to(&mut out).expect("write blank");
    out
}

fn place_vertical_column(doc: &mut PdfDocument, col: &PlacedColumn, font_size: f32) {
    let style = TextBoxStyle {
        size: font_size,
        color: BLACK,
        align: TextAlign::Center,
    };
    for (i, ch) in col.text.chars().enumerate() {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let model = sample_text_box_model(s).unwrap_or_else(|| panic!("model for {ch}"));
        let y0 = col.y0 + i as f32 * col.pitch;
        let rect = Rect {
            x0: col.x0,
            y0,
            x1: col.x0 + col.box_size,
            y1: y0 + col.box_size,
        };
        let made = doc
            .place_text_box(0, rect, &model, &style, None)
            .unwrap_or_else(|e| panic!("place_text_box {ch}: {e}"));
        assert!(!made.overflow, "char {ch} overflowed box");
    }
}

fn place_horizontal_line(doc: &mut PdfDocument, rect: Rect, font_size: f32, text: &str) {
    let style = TextBoxStyle {
        size: font_size,
        color: BLACK,
        align: TextAlign::Center,
    };
    let model = sample_text_box_model(text).unwrap_or_else(|| panic!("model for {text}"));
    let made = doc
        .place_text_box(0, rect, &model, &style, None)
        .unwrap_or_else(|e| panic!("place_text_box {text}: {e}"));
    assert!(!made.overflow, "line {text} overflowed box");
}

fn rasterize_to_image_only_pdf(doc: &mut PdfDocument) -> Vec<u8> {
    let mut vector_bytes = Vec::new();
    doc.save(&mut vector_bytes).expect("save vector page");

    let mupdf_doc = Document::from_bytes(&vector_bytes, "application/pdf").expect("open vector");
    let page = mupdf_doc.load_page(0).expect("page 0");
    let scale = SAMPLE_DPI / 72.0;
    let pixmap = page
        .to_pixmap(
            &Matrix::new_scale(scale, scale),
            &Colorspace::device_gray(),
            false,
            true,
        )
        .expect("render 300 dpi");

    let mut scan_pdf = MuPdfDocument::new();
    let mut scan_page = scan_pdf
        .new_page(Size {
            width: PAGE_W,
            height: PAGE_H,
        })
        .expect("new scan page");
    let img = Image::from_pixmap(&pixmap).expect("image from pixmap");
    scan_page
        .insert_image(
            &mut scan_pdf,
            MuPdfRect {
                x0: 0.0,
                y0: 0.0,
                x1: PAGE_W,
                y1: PAGE_H,
            },
            PageImageSource::Image(&img),
            InsertImageOptions::default(),
        )
        .expect("insert image");

    let mut out = Vec::new();
    let mut opts = PdfWriteOptions::default();
    opts.set_garbage(true);
    opts.set_compress(true);
    scan_pdf
        .write_to_with_options(&mut out, opts)
        .expect("write scan pdf");
    out
}

fn vertical_3col_spec() -> [PlacedColumn; 3] {
    [
        PlacedColumn {
            x0: 430.0,
            y0: 100.0,
            box_size: 24.0,
            pitch: 24.0,
            text: COL_RIGHT_3,
        },
        PlacedColumn {
            x0: 320.0,
            y0: 100.0,
            box_size: 24.0,
            pitch: 24.0,
            text: COL_MID_3,
        },
        PlacedColumn {
            x0: 210.0,
            y0: 100.0,
            box_size: 24.0,
            pitch: 24.0,
            text: COL_LEFT_3,
        },
    ]
}

fn mixed_spec() -> (Rect, [PlacedColumn; 2]) {
    let title_rect = Rect {
        x0: 80.0,
        y0: 70.0,
        x1: 532.0,
        y1: 130.0,
    };
    let cols = [
        PlacedColumn {
            x0: 380.0,
            y0: 160.0,
            box_size: 24.0,
            pitch: 24.0,
            text: MIXED_RIGHT,
        },
        PlacedColumn {
            x0: 220.0,
            y0: 160.0,
            box_size: 24.0,
            pitch: 24.0,
            text: MIXED_LEFT,
        },
    ];
    (title_rect, cols)
}

fn build_vertical_3col_scan() -> Vec<u8> {
    let _ = bundled_font();
    let mut doc = PdfDocument::from_bytes(&blank_pdf_bytes()).expect("open blank");
    for col in &vertical_3col_spec() {
        place_vertical_column(&mut doc, col, 16.0);
    }
    rasterize_to_image_only_pdf(&mut doc)
}

fn build_mixed_scan() -> Vec<u8> {
    let _ = bundled_font();
    let mut doc = PdfDocument::from_bytes(&blank_pdf_bytes()).expect("open blank");
    let (title_rect, cols) = mixed_spec();
    place_horizontal_line(&mut doc, title_rect, 20.0, MIXED_TITLE);
    for col in &cols {
        place_vertical_column(&mut doc, col, 16.0);
    }
    rasterize_to_image_only_pdf(&mut doc)
}

fn vertical_ocr_line(col: &PlacedColumn, geom: &Geometry) -> OcrLine {
    let ppp = geom.pixels_per_point;
    col.text
        .chars()
        .enumerate()
        .map(|(i, ch)| {
            let y0 = col.y0 + i as f32 * col.pitch + 2.0;
            OcrChar {
                ch,
                left: ((col.x0 + 3.0 - geom.x0) * ppp).round() as i32,
                top: ((y0 - geom.y0) * ppp).round() as i32,
                right: ((col.x0 + col.box_size - 3.0 - geom.x0) * ppp).round() as i32,
                bottom: ((y0 + col.box_size - 5.0 - geom.y0) * ppp).round() as i32,
            }
        })
        .collect()
}

fn horizontal_ocr_line(rect: &Rect, text: &str, geom: &Geometry) -> OcrLine {
    let ppp = geom.pixels_per_point;
    let count = text.chars().count() as f32;
    let char_w = 20.0_f32;
    let total_w = count * char_w;
    let start_x = (rect.x0 + rect.x1) / 2.0 - total_w / 2.0;
    let top_y = rect.y0 + 6.0;
    let bot_y = top_y + 20.0;
    text.chars()
        .enumerate()
        .map(|(i, ch)| {
            let x0 = start_x + i as f32 * char_w;
            OcrChar {
                ch,
                left: ((x0 - geom.x0) * ppp).round() as i32,
                top: ((top_y - geom.y0) * ppp).round() as i32,
                right: ((x0 + char_w - geom.x0) * ppp).round() as i32,
                bottom: ((bot_y - geom.y0) * ppp).round() as i32,
            }
        })
        .collect()
}

fn tessdata_path() -> PathBuf {
    if let Ok(p) = std::env::var("POC_796_TESSDATA") {
        return PathBuf::from(p);
    }
    std::env::temp_dir().join("poc-796/tessdata/chi_tra_vert.traineddata")
}

fn worker_page_text(host: &mut WorkerHost, doc: DocumentId, page_index: u32) -> PageText {
    match host
        .request(|request| WorkerRequest::GetPageText {
            request,
            doc,
            page_index,
        })
        .expect("GetPageText")
    {
        WorkerResponse::PageText { text, .. } => text,
        other => panic!("unexpected PageText response: {other:?}"),
    }
}

fn worker_search(host: &mut WorkerHost, doc: DocumentId, query: &str) -> (usize, bool) {
    match host
        .request(|request| WorkerRequest::SearchPage {
            request,
            doc,
            page_index: 0,
            query: query.to_owned(),
            case_sensitive: false,
            max_hits: 20,
        })
        .expect("SearchPage")
    {
        WorkerResponse::PageSearched { hits, has_text, .. } => (hits.len(), has_text),
        other => panic!("unexpected SearchPage response: {other:?}"),
    }
}

fn render_grey(bytes: &[u8]) -> Vec<u8> {
    let doc = Document::from_bytes(bytes, "application/pdf").expect("open");
    doc.load_page(0)
        .expect("page 0")
        .to_pixmap(
            &Matrix::new_scale(1.0, 1.0),
            &Colorspace::device_gray(),
            false,
            false,
        )
        .expect("render")
        .samples()
        .to_vec()
}

fn b2_20_page_words(bytes: &[u8]) -> String {
    let doc = Document::from_bytes(bytes, "application/pdf").expect("open");
    let page = doc.load_page(0).expect("page 0");
    let text_page = page
        .to_text_page(TextPageFlags::empty())
        .expect("to_text_page");
    let mut words = String::new();
    for block in text_page.blocks() {
        for line in block.lines() {
            for ch in line.chars() {
                if let Some(c) = ch.char() {
                    words.push(c);
                }
            }
            words.push(' ');
        }
    }
    words
}

fn b2_20_text_in_area(bytes: &[u8], area: mupdf::Rect) -> String {
    let doc = Document::from_bytes(bytes, "application/pdf").expect("open");
    let page = doc.load_page(0).expect("page 0");
    let text_page = page
        .to_text_page(TextPageFlags::empty())
        .expect("to_text_page");
    let mut out = String::new();
    for block in text_page.blocks() {
        for line in block.lines() {
            for ch in line.chars() {
                let Some(c) = ch.char() else {
                    continue;
                };
                let q = ch.quad();
                let x = (q.ul.x + q.ur.x + q.ll.x + q.lr.x) / 4.0;
                let y = (q.ul.y + q.ur.y + q.ll.y + q.lr.y) / 4.0;
                if area.x0 <= x && x <= area.x1 && area.y0 <= y && y <= area.y1 {
                    out.push(c);
                }
            }
        }
    }
    out
}

#[test]
fn chi_tra_vert_recognises_vertical_columns_when_traineddata_is_present() {
    let path = tessdata_path();
    let Ok(trained) = std::fs::read(&path) else {
        eprintln!(
            "skipping chi_tra_vert OCR test: {} not present (expected on CI)",
            path.display()
        );
        return;
    };

    let scan_m = build_mixed_scan();
    let mut doc = PdfDocument::from_bytes(&scan_m).expect("open mixed");
    assert!(doc.ocr_is_scan(0).expect("is_scan"));
    let (picture, geometry, _) = doc.ocr_picture(0).expect("ocr_picture");

    let mut recogniser = Recogniser::new("chi_tra_vert", &trained).expect("recogniser");
    let ocr_lines = recogniser
        .recognise(
            &picture.grey,
            picture.width,
            picture.height,
            picture.ppi,
            OCR_TIME,
            &AtomicBool::new(false),
        )
        .expect("recognise");

    let texts: Vec<String> = ocr_lines
        .iter()
        .map(|l| l.iter().map(|c| c.ch).collect())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("禁止攜帶飲料與食物")),
        "expected chi_tra_vert to recognise vertical column text, got {texts:?}"
    );
    // Document the Tesseract PageIterator::BoundingBoxInternal RIL_SYMBOL behavior:
    // vertical blocks return unrotated block-local coordinates clipped to left == right == 0.
    let vert_line = ocr_lines
        .iter()
        .find(|l| {
            l.iter()
                .map(|c| c.ch)
                .collect::<String>()
                .contains("禁止攜帶")
        })
        .expect("vertical line");
    assert!(
        vert_line.iter().all(|c| c.left == 0 && c.right == 0),
        "expected Tesseract RIL_SYMBOL unrotated vertical box clipping to left=right=0: {vert_line:?}"
    );

    let layer = page_text(&ocr_lines, geometry);
    assert!(!layer.lines.is_empty());
}

#[test]
fn option_a_vertical_3col_and_mixed_copies_work_through_worker_and_b2_20() {
    // 1. 3-column vertical page (right-to-left)
    let scan_v = build_vertical_3col_scan();
    let mut doc_v = PdfDocument::from_bytes(&scan_v).expect("open vertical scan");
    assert!(doc_v.ocr_is_scan(0).expect("is_scan"));
    let (_, geom_v, key_v) = doc_v.ocr_picture(0).expect("ocr_picture");
    let ocr_v: Vec<OcrLine> = vertical_3col_spec()
        .iter()
        .map(|c| vertical_ocr_line(c, &geom_v))
        .collect();
    let layer_v = page_text(&ocr_v, geom_v);
    let epoch_v = doc_v.ocr_epoch();
    doc_v.ocr_finish(key_v, epoch_v, Some(layer_v));

    let mut copy_v = Vec::new();
    let report_v = doc_v
        .searchable_copy_vertical_poc(&mut copy_v)
        .expect("searchable_copy_vertical_poc vertical-3col");
    assert_eq!(report_v.added_pages, 1);
    assert!(report_v.skipped.is_empty());
    assert_eq!(render_grey(&scan_v), render_grey(&copy_v));

    let guard_v = common::temp_pdf("poc-796-vertical-3col", &copy_v);
    common::qpdf::check_qpdf(&guard_v);

    let mut host_v = WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    );
    let id_v = host_v.open(&guard_v).expect("worker open vertical-3col").0;
    let extracted_v = worker_page_text(&mut host_v, id_v, 0);
    assert!(!extracted_v.recognised);
    let line_texts_v: Vec<&str> = extracted_v.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        line_texts_v,
        vec![COL_RIGHT_3, COL_MID_3, COL_LEFT_3],
        "columns must extract right-to-left, top-to-bottom"
    );
    for line in &extracted_v.lines {
        let dy = line.quad.ur.y - line.quad.ul.y;
        let dx = line.quad.ur.x - line.quad.ul.x;
        assert!(
            dy > dx.abs(),
            "expected downward vertical quad: {:?}",
            line.quad
        );
        assert!(line.edges.windows(2).all(|w| w[1] > w[0]));
    }
    for term in [
        "圖書館",
        "閱覽室",
        "開放時間",
        "保持安靜",
        "關閉手機",
        "書籍",
        "放回原位",
    ] {
        let (hits, has_text) = worker_search(&mut host_v, id_v, term);
        assert!(has_text && hits >= 1, "missing search hit for {term}");
    }
    let words_v = b2_20_page_words(&copy_v);
    assert_eq!(
        words_v.trim(),
        format!("{COL_RIGHT_3} {COL_MID_3} {COL_LEFT_3}"),
        "B2-20 extraction order mismatch: {words_v:?}"
    );
    assert_eq!(
        b2_20_text_in_area(
            &copy_v,
            mupdf::Rect {
                x0: 425.0,
                y0: 95.0,
                x1: 460.0,
                y1: 350.0,
            },
        ),
        COL_RIGHT_3
    );

    // 2. Mixed horizontal + vertical page
    let scan_m = build_mixed_scan();
    let mut doc_m = PdfDocument::from_bytes(&scan_m).expect("open mixed scan");
    assert!(doc_m.ocr_is_scan(0).expect("is_scan"));
    let (_, geom_m, key_m) = doc_m.ocr_picture(0).expect("ocr_picture");
    let (title_rect, cols_m) = mixed_spec();
    let mut ocr_m = vec![horizontal_ocr_line(&title_rect, MIXED_TITLE, &geom_m)];
    ocr_m.extend(cols_m.iter().map(|c| vertical_ocr_line(c, &geom_m)));
    let layer_m = page_text(&ocr_m, geom_m);
    let epoch_m = doc_m.ocr_epoch();
    doc_m.ocr_finish(key_m, epoch_m, Some(layer_m));

    let mut copy_m = Vec::new();
    let report_m = doc_m
        .searchable_copy_vertical_poc(&mut copy_m)
        .expect("searchable_copy_vertical_poc mixed");
    assert_eq!(report_m.added_pages, 1);
    assert!(report_m.skipped.is_empty());
    assert_eq!(render_grey(&scan_m), render_grey(&copy_m));

    let guard_m = common::temp_pdf("poc-796-mixed", &copy_m);
    common::qpdf::check_qpdf(&guard_m);

    let mut host_m = WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    );
    let id_m = host_m.open(&guard_m).expect("worker open mixed").0;
    let extracted_m = worker_page_text(&mut host_m, id_m, 0);
    assert!(!extracted_m.recognised);
    let line_texts_m: Vec<&str> = extracted_m.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        line_texts_m,
        vec![MIXED_TITLE, MIXED_RIGHT, MIXED_LEFT],
        "mixed horizontal and vertical lines must not interleave"
    );
    for term in [
        "重要公告",
        "週一至週五",
        "每日開放",
        "禁止攜帶",
        "飲料與食物",
    ] {
        let (hits, has_text) = worker_search(&mut host_m, id_m, term);
        assert!(has_text && hits >= 1, "missing search hit for {term}");
    }
    let words_m = b2_20_page_words(&copy_m);
    assert_eq!(
        words_m.trim(),
        format!("{MIXED_TITLE} {MIXED_RIGHT} {MIXED_LEFT}"),
        "B2-20 mixed extraction must not interleave: {words_m:?}"
    );
}

#[test]
fn option_a_skips_rtl_btt_and_diagonal_lines_while_default_copy_still_skips_vertical() {
    let scan = build_vertical_3col_scan();
    let mut doc = PdfDocument::from_bytes(&scan).expect("open scan");
    let (_, geom, key) = doc.ocr_picture(0).expect("ocr_picture");

    let make_dir_line = |text: &str, quad: Quad| ipc_contract::types::TextLine {
        text: text.to_owned(),
        quad,
        edges: vec![0.0, 20.0],
    };

    // Synthetic PageText containing:
    // - Horizontal LTR ("H") -> kept by both
    // - Vertical TTB ("V") -> kept only by searchable_copy_vertical_poc
    // - Horizontal RTL ("R"), Vertical BTT ("B"), 45° diagonal ("D") -> always skipped
    let mut layer = page_text(&[vertical_ocr_line(&vertical_3col_spec()[0], &geom)], geom);
    layer.lines.push(make_dir_line(
        "H",
        Quad {
            ul: Point { x: 50.0, y: 50.0 },
            ur: Point { x: 70.0, y: 50.0 },
            ll: Point { x: 50.0, y: 70.0 },
            lr: Point { x: 70.0, y: 70.0 },
        },
    ));
    layer.lines.push(make_dir_line(
        "R",
        Quad {
            ul: Point { x: 170.0, y: 50.0 },
            ur: Point { x: 150.0, y: 50.0 },
            ll: Point { x: 170.0, y: 70.0 },
            lr: Point { x: 150.0, y: 70.0 },
        },
    ));
    layer.lines.push(make_dir_line(
        "B",
        Quad {
            ul: Point { x: 100.0, y: 170.0 },
            ur: Point { x: 100.0, y: 150.0 },
            ll: Point { x: 80.0, y: 170.0 },
            lr: Point { x: 80.0, y: 150.0 },
        },
    ));
    layer.lines.push(make_dir_line(
        "D",
        Quad {
            ul: Point { x: 120.0, y: 120.0 },
            ur: Point { x: 140.0, y: 140.0 },
            ll: Point { x: 105.0, y: 135.0 },
            lr: Point { x: 125.0, y: 155.0 },
        },
    ));

    let epoch = doc.ocr_epoch();
    doc.ocr_finish(key, epoch, Some(layer));

    let mut default_out = Vec::new();
    doc.searchable_copy(&mut default_out).expect("default copy");
    let default_words = b2_20_page_words(&default_out);
    assert_eq!(
        default_words.trim(),
        "H",
        "default copy must skip vertical and invalid directions"
    );

    let mut poc_out = Vec::new();
    doc.searchable_copy_vertical_poc(&mut poc_out)
        .expect("poc copy");
    let poc_words = b2_20_page_words(&poc_out);
    assert_eq!(
        poc_words.trim(),
        format!("{COL_RIGHT_3} H"),
        "POC copy must keep TTB vertical and LTR horizontal, skipping RTL/BTT/diagonal: {poc_words:?}"
    );
}
