//! Opening an untrusted PDF with MuPDF, then everything the worker does with it (QA-03):
//! page sizes, rendering, the outline, links, the active-content scan, search, the Word
//! document made of the first pages (B3-02) and the workbook of their tables (#964). The sandbox
//! contains a crash (ADR 0008), but it does not replace finding it.
#![no_main]

use std::time::Duration;

use ipc_contract::worker::SheetNames;
use libfuzzer_sys::fuzz_target;
use pdf_worker::engine::PdfDocument;
use pdf_worker::scan::ScanBudget;

fuzz_target!(|data: &[u8]| {
    let Ok(document) = PdfDocument::from_bytes(data) else {
        return;
    };
    let Ok(pages) = document.page_count() else {
        return;
    };
    // The first pages are enough: they exercise the same code, and each run stays fast.
    for index in 0..pages.min(2) {
        let _ = document.page_size(index);
        // Small scales keep rasters tiny; 90° exercises the rotated path.
        let _ = document.render(index, 0.1, 90);
        let _ = document.page_links(index, 100);
        let _ = document.search_page(index, "a", false, 100);
    }
    // The Word document of the same pages (B3-02, ADR 0041, #877): both the plain text-and-image
    // path and the layout-preserving paragraph-and-table path.
    let first_pages: Vec<u32> = (0..pages.min(2)).collect();
    let _ = document.docx(&first_pages, false, &mut std::io::sink());
    let _ = document.docx(&first_pages, true, &mut std::io::sink());
    // The Excel workbook of their tables (#964).
    let names = SheetNames {
        before: "Page ".into(),
        after: String::new(),
    };
    let _ = document.xlsx(&first_pages, &names, &mut std::io::sink());
    let _ = document.outline(1_000, 64);
    let _ = document.has_outline();
    let _ = document.page_labels();
    let _ = document.active_content(ScanBudget {
        max_objects: 100_000,
        max_time: Duration::from_secs(1),
    });
});
