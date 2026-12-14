//! ADR 0040 POC item 3 (#855): Runs MuPDF's experimental/structure stext flags across every
//! committed PDF in `tests/corpus/` (`benign/`, `malicious/`, `malformed/`).
//!
//! Records open failures (expected on intentionally malformed files), `to_text_page` errors,
//! `to_text` errors, and `to_json` errors for each flag set without crashing or panicking.

use std::path::PathBuf;

use mupdf::{Document, TextPageFlags};
use pdf_worker::engine::{EngineError, PdfDocument};
use serde_json::Value;

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus")
}

#[test]
fn all_corpus_pdfs_survive_experimental_stext_layout_flags() {
    let manifest_bytes = std::fs::read(corpus_dir().join("manifest.json")).expect("manifest.json");
    let manifest: Value = serde_json::from_slice(&manifest_bytes).expect("parse manifest");
    let files = manifest["files"].as_array().expect("manifest files array");

    let flag_sets: &[(&str, TextPageFlags)] = &[
        ("SEGMENT", TextPageFlags::SEGMENT),
        ("PARAGRAPH_BREAK", TextPageFlags::PARAGRAPH_BREAK),
        ("TABLE_HUNT", TextPageFlags::TABLE_HUNT),
        ("COLLECT_STRUCTURE", TextPageFlags::COLLECT_STRUCTURE),
        (
            "SEGMENT | PARAGRAPH_BREAK",
            TextPageFlags::SEGMENT | TextPageFlags::PARAGRAPH_BREAK,
        ),
        (
            "SEGMENT | COLLECT_VECTORS | TABLE_HUNT",
            TextPageFlags::SEGMENT | TextPageFlags::COLLECT_VECTORS | TextPageFlags::TABLE_HUNT,
        ),
    ];

    let mut total_files = 0usize;
    let mut opened_files = 0usize;
    let mut open_rejected = 0usize;
    let mut total_pages = 0usize;
    let mut stext_errors = vec![0usize; flag_sets.len()];
    let mut json_errors = vec![0usize; flag_sets.len()];
    let mut error_details: Vec<String> = Vec::new();
    let mut benign_or_malicious_stext_errors = 0usize;

    for entry in files {
        if entry.get("onDemand").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let rel = entry["path"].as_str().expect("path");
        let category = entry["category"].as_str().unwrap_or("");
        total_files += 1;

        let bytes = std::fs::read(corpus_dir().join(rel))
            .unwrap_or_else(|e| panic!("missing corpus file {rel}: {e}"));

        // 1. Exercise `PdfDocument::exercise_stext_layout` (exact fuzz target entry point).
        let worker_doc = match PdfDocument::open(&bytes, None) {
            Ok(doc) => Some(doc),
            Err(EngineError::Encrypted) => PdfDocument::open(&bytes, Some("user"))
                .or_else(|_| PdfDocument::open(&bytes, Some("owner")))
                .ok(),
            Err(_) => None,
        };
        let Some(worker_doc) = worker_doc else {
            open_rejected += 1;
            continue;
        };
        opened_files += 1;

        let Ok(page_count) = worker_doc.page_count() else {
            continue;
        };
        for page_index in 0..page_count {
            total_pages += 1;
            if let Err(err) = worker_doc.exercise_stext_layout(page_index) {
                error_details.push(format!("{rel} p{page_index} exercise_stext_layout: {err}"));
                if category != "malformed" {
                    benign_or_malicious_stext_errors += 1;
                }
            }
        }

        // 2. Also measure per-flag `to_text_page` and `to_json(1.0)` results separately.
        let Ok(mut raw_doc) = Document::from_bytes(&bytes, rel) else {
            continue;
        };
        if raw_doc.needs_password().unwrap_or(false)
            && !raw_doc.authenticate("user").unwrap_or(false)
            && !raw_doc.authenticate("owner").unwrap_or(false)
        {
            continue;
        }
        let Ok(raw_pages) = raw_doc.page_count() else {
            continue;
        };
        for p in 0..raw_pages {
            let Ok(page) = raw_doc.load_page(p) else {
                continue;
            };
            for (i, &(name, flags)) in flag_sets.iter().enumerate() {
                match page.to_text_page(flags) {
                    Ok(tp) => {
                        for block in tp.blocks() {
                            let _ = block.r#type();
                            let _ = block.bounds();
                        }
                        if let Err(err) = tp.to_json(1.0) {
                            json_errors[i] += 1;
                            error_details.push(format!("{rel} p{p} [{name}] to_json: {err}"));
                        }
                    }
                    Err(err) => {
                        stext_errors[i] += 1;
                        error_details.push(format!("{rel} p{p} [{name}] to_text_page: {err}"));
                        if category != "malformed" {
                            benign_or_malicious_stext_errors += 1;
                        }
                    }
                }
            }
        }
    }

    println!();
    println!(
        "Corpus stext_layout sweep: total_files={total_files}, opened={opened_files}, open_rejected={open_rejected}, total_pages={total_pages}"
    );
    println!("| 旗標組合 | to_text_page 錯誤數 | to_json(1.0) 錯誤數 |");
    println!("|---|---:|---:|");
    for (i, &(name, _)) in flag_sets.iter().enumerate() {
        println!("| `{name}` | {} | {} |", stext_errors[i], json_errors[i]);
    }
    if !error_details.is_empty() {
        println!("Error details:");
        for detail in &error_details {
            println!("  - {detail}");
        }
    }

    assert!(
        total_files >= 119,
        "expected full corpus, got {total_files}"
    );
    assert_eq!(
        benign_or_malicious_stext_errors, 0,
        "unexpected stext errors on benign/malicious corpus files: {error_details:#?}"
    );
}
