//! POC example for Issue #796 (ADR 0039 Option A):
//! 1. Generates 300 dpi image-only PDFs with MuPDF's bundled Chinese font (`Droid Sans Fallback`):
//!    - `vertical-3col.pdf`: three vertical columns (right-to-left, 10-11 chars each)
//!    - `mixed.pdf`: one horizontal title line at top + two vertical columns below
//! 2. Recognises both pages with `chi_tra_vert.traineddata` (when present) and prints every
//!    line's raw `OcrChar` pixel boxes, `TextLine.quad`, `edges`, and text.
//! 3. Writes Option A searchable copies (`searchable_copy_vertical_poc`) into
//!    `%TEMP%/poc-796/out/vertical-3col.pdf` and `%TEMP%/poc-796/out/mixed.pdf`, then reopens them
//!    to inspect `page_text`, `search_page`, and MuPDF `to_text_page` extraction order.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ipc_contract::limits::MAX_PAGE_TEXT_CHARS;
use ipc_contract::types::{PageText, Rect, Rgb, TextAlign, TextBoxStyle};
use mupdf::pdf::{
    InsertImageOptions, PageImageSource, PdfDocument as MuPdfDocument, PdfWriteOptions,
};
use mupdf::{Colorspace, Document, Image, Matrix, Rect as MuPdfRect, Size, TextPageFlags};
use pdf_worker::engine::{PdfDocument, bundled_font, sample_text_box_model};
use pdf_worker::ocr::{OcrChar, OcrLine, Recogniser};
use pdf_worker::ocr_worker::{Geometry, page_text};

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

struct PlacedColumn {
    x0: f32,
    y0: f32,
    box_size: f32,
    pitch: f32,
    text: &'static str,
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
    // Right-to-left column order.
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

fn dump_page_text(label: &str, text: &PageText) {
    println!("  {label} PageText lines = {}:", text.lines.len());
    for (i, line) in text.lines.iter().enumerate() {
        let q = &line.quad;
        let dx = q.ur.x - q.ul.x;
        let dy = q.ur.y - q.ul.y;
        let up_dx = q.ul.x - q.ll.x;
        let up_dy = q.ul.y - q.ll.y;
        let mono = line.edges.windows(2).all(|w| w[1] >= w[0]);
        println!(
            "    line[{i}]: text={:?}\n      quad: ul=({:.2},{:.2}) ur=({:.2},{:.2}) ll=({:.2},{:.2}) lr=({:.2},{:.2})\n      along=({:.2},{:.2}) up=({:.2},{:.2}) monotonic_edges={mono}\n      edges={:?}",
            line.text,
            q.ul.x,
            q.ul.y,
            q.ur.x,
            q.ur.y,
            q.ll.x,
            q.ll.y,
            q.lr.x,
            q.lr.y,
            dx,
            dy,
            up_dx,
            up_dy,
            line.edges
        );
    }
}

fn inspect_chi_tra_vert(label: &str, scan_bytes: &[u8], trained: &[u8]) {
    let mut doc = PdfDocument::from_bytes(scan_bytes).expect("open scan");
    assert!(doc.ocr_is_scan(0).expect("is_scan"));
    let (picture, geometry, _) = doc.ocr_picture(0).expect("ocr_picture");
    let mut recogniser = Recogniser::new("chi_tra_vert", trained).expect("recogniser");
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
    println!(
        "=== Step 2: {label} [chi_tra_vert] raw OcrLine count = {} ===",
        ocr_lines.len()
    );
    for (i, line) in ocr_lines.iter().enumerate() {
        let s: String = line.iter().map(|c| c.ch).collect();
        println!("  raw[{i}] = {s:?}");
        for c in line.iter().take(4) {
            println!(
                "    char {:?} px=({}, {}, {}, {})",
                c.ch, c.left, c.top, c.right, c.bottom
            );
        }
    }
    let layer = page_text(&ocr_lines, geometry);
    dump_page_text("chi_tra_vert PageText", &layer);
}

fn write_and_verify_copy(
    label: &str,
    scan_bytes: &[u8],
    ocr_lines_fn: impl FnOnce(&Geometry) -> Vec<OcrLine>,
    out_path: &Path,
    queries: &[&str],
) {
    let mut doc = PdfDocument::from_bytes(scan_bytes).expect("open scan");
    assert!(doc.ocr_is_scan(0).expect("is_scan"));
    let (_, geometry, key) = doc.ocr_picture(0).expect("ocr_picture");
    let ocr_lines = ocr_lines_fn(&geometry);
    let layer = page_text(&ocr_lines, geometry);
    println!("=== Step 3 input {label} ===");
    dump_page_text("vertical-input", &layer);

    let epoch = doc.ocr_epoch();
    doc.ocr_finish(key, epoch, Some(layer));

    let mut out_bytes = Vec::new();
    let report = doc
        .searchable_copy_vertical_poc(&mut out_bytes)
        .expect("searchable_copy_vertical_poc");
    assert_eq!(report.added_pages, 1, "{label} report={report:?}");
    assert!(report.skipped.is_empty(), "{label} report={report:?}");

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).expect("create out dir");
    }
    std::fs::write(out_path, &out_bytes).expect("write out pdf");
    println!("Wrote {} ({} bytes)", out_path.display(), out_bytes.len());

    let reopened = PdfDocument::from_bytes(&out_bytes).expect("reopen copy");
    let extracted = reopened
        .page_text(0, MAX_PAGE_TEXT_CHARS as usize)
        .expect("page_text");
    assert!(!extracted.recognised);
    println!("=== Step 4 reopened {label} ===");
    dump_page_text("reopened", &extracted);

    for q in queries {
        let hits = reopened.search_page(0, q, false, 10).expect("search_page");
        println!(
            "  search({q:?}) => has_text={} hits={}",
            hits.has_text,
            hits.hits.len()
        );
        assert!(
            hits.has_text && !hits.hits.is_empty(),
            "missing search hit for {q:?}"
        );
    }

    // Check MuPDF raw to_text_page() order (same API as B2-20 redaction verification).
    let mupdf_doc = Document::from_bytes(&out_bytes, "application/pdf").expect("open mupdf");
    let mupdf_page = mupdf_doc.load_page(0).expect("page 0");
    let tp = mupdf_page
        .to_text_page(TextPageFlags::empty())
        .expect("to_text_page");
    let mut b2_20_words = String::new();
    for block in tp.blocks() {
        for line in block.lines() {
            for ch in line.chars() {
                if let Some(c) = ch.char() {
                    b2_20_words.push(c);
                }
            }
            b2_20_words.push(' ');
        }
    }
    println!("  B2-20 to_text_page words: {b2_20_words:?}");
}

fn tessdata_path() -> PathBuf {
    if let Ok(p) = std::env::var("POC_796_TESSDATA") {
        return PathBuf::from(p);
    }
    std::env::temp_dir().join("poc-796/tessdata/chi_tra_vert.traineddata")
}

fn out_dir() -> PathBuf {
    if let Ok(p) = std::env::var("POC_796_OUT") {
        return PathBuf::from(p);
    }
    std::env::temp_dir().join("poc-796/out")
}

fn main() {
    let scan_v = build_vertical_3col_scan();
    let scan_m = build_mixed_scan();

    let tess_path = tessdata_path();
    if let Ok(trained) = std::fs::read(&tess_path) {
        inspect_chi_tra_vert("vertical-3col", &scan_v, &trained);
        inspect_chi_tra_vert("mixed", &scan_m, &trained);
    } else {
        println!(
            "Skipping chi_tra_vert OCR dump ({} not found)",
            tess_path.display()
        );
    }

    let out = out_dir();
    write_and_verify_copy(
        "vertical-3col",
        &scan_v,
        |geom| {
            vertical_3col_spec()
                .iter()
                .map(|c| vertical_ocr_line(c, geom))
                .collect()
        },
        &out.join("vertical-3col.pdf"),
        &[
            "圖書館",
            "閱覽室",
            "開放時間",
            "保持安靜",
            "關閉手機",
            "書籍",
            "放回原位",
        ],
    );

    write_and_verify_copy(
        "mixed",
        &scan_m,
        |geom| {
            let (title_rect, cols) = mixed_spec();
            let mut lines = vec![horizontal_ocr_line(&title_rect, MIXED_TITLE, geom)];
            lines.extend(cols.iter().map(|c| vertical_ocr_line(c, geom)));
            lines
        },
        &out.join("mixed.pdf"),
        &[
            "重要公告",
            "週一至週五",
            "每日開放",
            "禁止攜帶",
            "飲料與食物",
        ],
    );
}
