//! Experimental MuPDF stext layout flags (`SEGMENT`, `PARAGRAPH_BREAK`, `TABLE_HUNT`,
//! `COLLECT_STRUCTURE`) on untrusted PDFs (ADR 0040 POC item 3, #855).
#![no_main]

use libfuzzer_sys::fuzz_target;
use pdf_worker::engine::{EngineError, PdfDocument};

fn exercise_document(document: &PdfDocument) {
    let Ok(pages) = document.page_count() else {
        return;
    };
    for index in 0..pages.min(2) {
        let _ = document.exercise_stext_layout(index);
    }
}

fuzz_target!(|data: &[u8]| {
    match PdfDocument::open(data, None) {
        Ok(document) => exercise_document(&document),
        Err(EngineError::Encrypted) => {
            for password in ["user", "owner", "wrong"] {
                if let Ok(document) = PdfDocument::open(data, Some(password)) {
                    exercise_document(&document);
                }
            }
        }
        Err(_) => {}
    }
});
