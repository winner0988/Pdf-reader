//! Printable summary runner for the ADR 0040 Markdown export POC (#855).
//!
//! Run with:
//! `cargo run -p pdf_worker --example markdown_poc -- <path-to-pdf>`
//!
//! Inspects one PDF page using MuPDF's `SEGMENT | PARAGRAPH_BREAK` and `COLLECT_STRUCTURE`
//! flags and reports the top-level `TextPage::blocks()` types alongside the depth-first text
//! extracted via `TextPage::to_text()`.

use std::env;
use std::fs;
use std::process::ExitCode;

use mupdf::text_page::TextBlockType;
use mupdf::{Document, TextPageFlags};

fn summarize(page: &mupdf::Page, label: &str, flags: TextPageFlags) {
    match page.to_text_page(flags) {
        Ok(tp) => {
            let (mut text_n, mut img_n, mut struct_n, mut grid_n, mut other_n) = (0, 0, 0, 0, 0);
            for block in tp.blocks() {
                match block.r#type() {
                    TextBlockType::Text => text_n += 1,
                    TextBlockType::Image => img_n += 1,
                    TextBlockType::Struct => struct_n += 1,
                    TextBlockType::Grid => grid_n += 1,
                    TextBlockType::Vector => other_n += 1,
                }
            }
            let text_len = tp.to_text().map(|s| s.chars().count()).unwrap_or(0);
            println!(
                "{label}: top blocks = {text_n} Text / {img_n} Image / {struct_n} Struct / {grid_n} Grid / {other_n} Vector; to_text chars = {text_len}"
            );
        }
        Err(err) => println!("{label}: error = {err}"),
    }
}

fn main() -> ExitCode {
    let Some(path) = env::args().nth(1) else {
        eprintln!("usage: markdown_poc <pdf-path>");
        return ExitCode::FAILURE;
    };
    let Ok(bytes) = fs::read(&path) else {
        eprintln!("could not read {path}");
        return ExitCode::FAILURE;
    };
    let Ok(doc) = Document::from_bytes(&bytes, &path) else {
        eprintln!("could not open {path} as PDF");
        return ExitCode::FAILURE;
    };
    let Ok(page) = doc.load_page(0) else {
        eprintln!("could not load page 0 of {path}");
        return ExitCode::FAILURE;
    };

    summarize(&page, "default", TextPageFlags::empty());
    summarize(
        &page,
        "SEGMENT | PARAGRAPH_BREAK",
        TextPageFlags::SEGMENT | TextPageFlags::PARAGRAPH_BREAK,
    );
    summarize(&page, "COLLECT_STRUCTURE", TextPageFlags::COLLECT_STRUCTURE);
    summarize(
        &page,
        "SEGMENT | COLLECT_VECTORS | TABLE_HUNT",
        TextPageFlags::SEGMENT | TextPageFlags::COLLECT_VECTORS | TextPageFlags::TABLE_HUNT,
    );
    ExitCode::SUCCESS
}
