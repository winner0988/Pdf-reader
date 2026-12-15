//! Importing annotations from an untrusted XFDF file (B5-10, #447, ADR 0033):
//! Parse arbitrary bytes as XFDF against a benign PDF, verify the parsed response satisfies
//! `Validate`, convert the annotations to `PreparedXfdfAnnotation` (using the bundled font for a
//! bounded number of text boxes so one fuzz input cannot stall on font shaping), import them into
//! the document, save, reopen, and render page 0.
#![no_main]

use ipc_contract::validate::Validate;
use ipc_contract::worker::{ParsedXfdfAnnotation, ParsedXfdfOutcome, PreparedXfdfAnnotation};
use libfuzzer_sys::fuzz_target;
use pdf_worker::engine::{PdfDocument, sample_text_box_model};

/// A benign single-page PDF to resolve coordinates and import annotations into.
const PAGE: &[u8] = include_bytes!("../../tests/corpus/benign/single-page.pdf");

/// Cap text box font preparations per fuzz input so one input cannot dominate execution time.
const MAX_FUZZ_TEXT_BOXES: usize = 8;

fuzz_target!(|data: &[u8]| {
    let Ok(mut document) = PdfDocument::from_bytes(PAGE) else {
        return;
    };
    let Ok(outcome) = document.parse_xfdf(data) else {
        return;
    };
    assert!(
        outcome.validate().is_ok(),
        "parse_xfdf produced an outcome that failed IPC Validate"
    );

    let ParsedXfdfOutcome::Parsed(parsed) = outcome else {
        return;
    };
    if parsed.items.is_empty() {
        return;
    }

    let mut prepared = Vec::with_capacity(parsed.items.len());
    let mut text_boxes = 0usize;
    for item in parsed.items {
        let ready = match item {
            ParsedXfdfAnnotation::Highlight {
                mark_kind,
                page,
                quads,
                color,
            } => PreparedXfdfAnnotation::Highlight {
                mark_kind,
                page,
                quads,
                color,
            },
            ParsedXfdfAnnotation::Note { page, at, text } => {
                PreparedXfdfAnnotation::Note { page, at, text }
            }
            ParsedXfdfAnnotation::Ink {
                page,
                strokes,
                color,
                width,
            } => PreparedXfdfAnnotation::Ink {
                page,
                strokes,
                color,
                width,
            },
            ParsedXfdfAnnotation::Stamp { page, rect, stamp } => {
                PreparedXfdfAnnotation::Stamp { page, rect, stamp }
            }
            ParsedXfdfAnnotation::Shape {
                page,
                shape,
                color,
                width,
            } => PreparedXfdfAnnotation::Shape {
                page,
                shape,
                color,
                width,
            },
            ParsedXfdfAnnotation::TextBox {
                page,
                rect,
                text,
                style,
                font_family: _,
                style_adjusted: _,
            } => {
                if text_boxes >= MAX_FUZZ_TEXT_BOXES {
                    continue;
                }
                text_boxes += 1;
                let Some(model) = sample_text_box_model(&text) else {
                    continue;
                };
                PreparedXfdfAnnotation::TextBox {
                    page,
                    rect,
                    model,
                    style,
                }
            }
        };
        assert!(
            ready.validate().is_ok(),
            "prepared XFDF annotation failed IPC Validate"
        );
        prepared.push(ready);
    }

    if prepared.is_empty() {
        return;
    }
    if document.import_annotations(&prepared).is_ok() {
        let mut saved = Vec::new();
        if document.save_checked(&mut saved).is_ok() {
            if let Ok(again) = PdfDocument::from_bytes(&saved) {
                let _ = again.render(0, 0.25, 0);
            }
        }
    }
});
