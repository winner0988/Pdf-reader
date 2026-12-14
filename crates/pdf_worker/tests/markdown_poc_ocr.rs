//! ADR 0040 POC item 5 (#855): Scanned page OCR layout boundaries (`RIL_BLOCK`, `RIL_PARA`).
//!
//! Uses only the repository's bundled `eng.traineddata` (no downloads) and runs `Recogniser::recognise_with_layout`
//! on `benign/scanned-text.pdf` and `benign/scanned-two-column.pdf` to verify Tesseract's block
//! reading order and paragraph boundaries.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use pdf_worker::engine::PdfDocument;
use pdf_worker::ocr::{OcrLayoutLine, Recogniser};

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn line_text(line: &OcrLayoutLine) -> String {
    line.chars.iter().map(|c| c.ch).collect()
}

/// Groups recognised lines into paragraphs by `(block_index, para_index)` preserving order.
fn group_paragraphs(lines: &[OcrLayoutLine]) -> Vec<(u32, u32, Vec<String>)> {
    let mut groups: Vec<(u32, u32, Vec<String>)> = Vec::new();
    for line in lines {
        let text = line_text(line);
        match groups.last_mut() {
            Some((b, p, items)) if *b == line.block_index && *p == line.para_index => {
                items.push(text);
            }
            _ => {
                groups.push((line.block_index, line.para_index, vec![text]));
            }
        }
    }
    groups
}

#[test]
fn tesseract_reports_block_order_and_paragraph_boundaries_on_scanned_pages() {
    let lang_data =
        std::fs::read(repo_path("src-tauri/resources/tessdata/eng.traineddata")).expect("eng");
    let mut recogniser = Recogniser::new("eng", &lang_data).expect("init eng recogniser");
    let cancel = AtomicBool::new(false);

    // 1. Single-column scanned sample: `benign/scanned-text.pdf`
    let single_bytes =
        std::fs::read(repo_path("tests/corpus/benign/scanned-text.pdf")).expect("scanned-text");
    let single_doc = PdfDocument::open(&single_bytes, None).expect("open scanned-text");
    let (pic1, _geom1, _) = single_doc.ocr_picture(0).expect("render scanned-text");
    let lines1 = recogniser
        .recognise_with_layout(
            &pic1.grey,
            pic1.width,
            pic1.height,
            pic1.ppi,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("ocr scanned-text");

    let paras1 = group_paragraphs(&lines1);
    println!("\n=== scanned-text.pdf ===");
    for line in &lines1 {
        println!(
            "  block={} para={} block_box={:?} para_box={:?} text={:?}",
            line.block_index,
            line.para_index,
            line.block_box,
            line.para_box,
            line_text(line)
        );
    }
    println!("  grouped paragraphs ({}): {:?}", paras1.len(), paras1);

    let all1: String = lines1
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    assert!(
        all1.contains("PRIVACY") && all1.contains("SECRET"),
        "expected PRIVACY and SECRET in scanned-text OCR, got: {all1:?}"
    );
    assert!(
        all1.find("PRIVACY").unwrap() < all1.find("SECRET").unwrap(),
        "PRIVACY should come before SECRET: {all1:?}"
    );
    for line in &lines1 {
        assert!(line.block_box.is_some(), "expected RIL_BLOCK bounding box");
        assert!(line.para_box.is_some(), "expected RIL_PARA bounding box");
    }

    // 2. Two-column scanned sample: `benign/scanned-two-column.pdf`
    let two_bytes = std::fs::read(repo_path("tests/corpus/benign/scanned-two-column.pdf"))
        .expect("scanned-two-column");
    let two_doc = PdfDocument::open(&two_bytes, None).expect("open scanned-two-column");
    let (pic2, _geom2, _) = two_doc.ocr_picture(0).expect("render scanned-two-column");
    let lines2 = recogniser
        .recognise_with_layout(
            &pic2.grey,
            pic2.width,
            pic2.height,
            pic2.ppi,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("ocr scanned-two-column");

    let paras2 = group_paragraphs(&lines2);
    println!("\n=== scanned-two-column.pdf ===");
    for line in &lines2 {
        println!(
            "  block={} para={} block_box={:?} para_box={:?} text={:?}",
            line.block_index,
            line.para_index,
            line.block_box,
            line.para_box,
            line_text(line)
        );
    }
    println!("  grouped paragraphs ({}): {:?}", paras2.len(), paras2);

    // Check column reading order: left column paragraphs (PRIVACY/SAFE, FIRST/VERIFY) must appear
    // before right column paragraphs (SECRET/CRAFT, FINAL/STRICT), without interleaving rows.
    let joined_paras: Vec<String> = paras2
        .iter()
        .map(|(_, _, items)| items.join(" ").to_ascii_uppercase())
        .collect();
    let full2 = joined_paras.join(" | ");
    let pos = |needle: &str| {
        full2
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in OCR output: {full2:?}"))
    };

    let p_l1 = pos("PRIVACY");
    let p_l2 = pos("PRINT FILE");
    let p_r1 = pos("SECRET");
    let p_r2 = pos("STRICT CASE");
    assert!(
        p_l1 < p_l2 && p_l2 < p_r1 && p_r1 < p_r2,
        "expected left-column-then-right-column order (PRIVACY < PRINT FILE < SECRET < STRICT CASE), got: {full2:?}"
    );
    assert!(
        paras2.len() >= 4,
        "expected at least 4 distinct (block, para) groups across 2 columns x 2 paragraphs, got {}: {:?}",
        paras2.len(),
        paras2
    );
}
