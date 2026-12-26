//! Form scripts of an untrusted PDF (B3-07, #238, ADR 0021), as the worker runs them once the
//! user agreed. The first 16 bytes choose the fields and what is typed; the rest is a PDF (first
//! byte even) or the text of a script that a small form of our own has for every event (odd).
//!
//! What must hold for any script: the open document never changes by itself, and what is to
//! change in it is a list the main process accepts.
//!
//! The time limit of the app is the main process's, which stops the worker; there is none here. A
//! script that asks for a regular expression is left out of the second kind, so that the fuzzer
//! does not spend its time on ones that take hours. MuPDF ends any other script by its own limit
//! of steps.
#![no_main]

use std::io::sink;

use ipc_contract::form_scripts::{FormScriptResult, WorkerFieldEvent};
use ipc_contract::types::{FieldId, FormField};
use ipc_contract::validate::Validate;
use libfuzzer_sys::fuzz_target;
use pdf_worker::engine::PdfDocument;

const HEADER_LEN: usize = 16;

/// Events in one input, each with two bytes of the header.
const EVENTS: usize = 3;

/// Longest script put into our own form.
const MAX_SCRIPT: usize = 4096;

/// Largest form run: a run looks at every field, before and after.
const MAX_FIELDS: usize = 200;

const VALUES: [&str; 12] = [
    "",
    "1",
    "12.5",
    "-3",
    "1,234.50",
    "Yes",
    "Off",
    "2026-12-25",
    "13:45",
    "\u{6f22}\u{5b57} \u{1f600}",
    "x",
    "00000000000000000000000000000001",
];

/// A form of three text fields, a list and a check box with `script` for every event of theirs,
/// and as the document's own.
fn form_with(script: &[u8]) -> Vec<u8> {
    let mut hex = String::with_capacity(script.len() * 2 + 2);
    hex.push('<');
    for byte in script {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.push('>');
    let action = format!("<< /S /JavaScript /JS {hex} >>");
    let widget = |name: &str, kind: &str| {
        format!(
            "<< /Type /Annot /Subtype /Widget /Rect [72 600 272 624] /F 4 /P 3 0 R /T ({name}) \
             {kind} /AA 10 0 R >>"
        )
    };
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /Names << /JavaScript << /Names [(own) 9 0 R] >> >> \
         /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] /CO [6 0 R 5 0 R] \
         /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv << /Type /Font /Subtype /Type1 \
         /BaseFont /Helvetica >> >> >> >> >>"
            .to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
         /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >>"
            .to_owned(),
        widget("a", "/FT /Tx"),
        widget("b", "/FT /Tx /V (2)"),
        widget("total", "/FT /Tx /Ff 1"),
        widget("list", "/FT /Ch /Ff 131072 /Opt [(1) (x) (Yes)]"),
        widget(
            "box",
            "/FT /Btn /V /Off /AS /Off /AP << /N << /Yes null /Off null >> >>",
        ),
        action.clone(),
        format!("<< /K {action} /F {action} /V {action} /C {action} >>"),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Whether `script` could make a regular expression: written out, or by one of the functions that
/// make one of a string.
fn has_regular_expression(script: &[u8]) -> bool {
    let has = |word: &[u8]| script.windows(word.len()).any(|window| window == word);
    has(b"/") || has(b"\\") || has(b"RegExp") || has(b"match") || has(b"search") || has(b"eval")
}

/// What the first two pages show of the form.
fn listing(document: &PdfDocument) -> Vec<(u32, FormField)> {
    let pages = document.page_count().unwrap_or(0).min(2);
    (0..pages)
        .flat_map(|page| {
            document
                .page_fields(page)
                .unwrap_or_default()
                .into_iter()
                .map(move |field| (page, field))
        })
        .collect()
}

/// The values of a listing; the rectangles of a damaged file may not equal themselves.
fn values(listing: &[(u32, FormField)]) -> Vec<(u32, FieldId, &str, Option<&str>)> {
    listing
        .iter()
        .map(|(page, field)| {
            (
                *page,
                field.id,
                field.value.as_str(),
                field.shown.as_deref(),
            )
        })
        .collect()
}

fn check(result: &FormScriptResult) {
    assert!(
        result.validate().is_ok(),
        "form scripts gave a result the main process refuses"
    );
    if !result.accepted || result.too_many_changes {
        assert!(result.changed_fields.is_empty());
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((header, rest)) = data.split_at_checked(HEADER_LEN) else {
        return;
    };
    let own;
    let bytes = if header[0] % 2 == 0 {
        rest
    } else {
        if rest.len() > MAX_SCRIPT || has_regular_expression(rest) {
            return;
        }
        own = form_with(rest);
        &own
    };
    let Ok(mut document) = PdfDocument::from_bytes(bytes) else {
        return;
    };
    let Ok(found) = document.form_scripts() else {
        return;
    };
    assert!(found.validate().is_ok());
    if found.too_large || (found.fields.is_empty() && !found.calculates) {
        return;
    }
    let before = listing(&document);
    if before.is_empty() || before.len() > MAX_FIELDS {
        return;
    }
    let Ok(mut session) = document.prepare_form_scripts() else {
        return;
    };
    let Ok(started) = session.enable(&document) else {
        return;
    };
    check(&started);
    assert_eq!(values(&listing(&document)), values(&before));
    let _ = document.set_field_values(&started.changed_fields);

    for choice in header[1..].chunks_exact(2).take(EVENTS) {
        let before = listing(&document);
        let Some((page, field)) = before.get(usize::from(choice[0]) % before.len().max(1)) else {
            return;
        };
        let text = VALUES[usize::from(choice[1] >> 1) % VALUES.len()].to_owned();
        let event = if choice[1] % 2 == 0 {
            WorkerFieldEvent::Commit { value: text }
        } else {
            let end = u32::try_from(field.value.encode_utf16().count()).unwrap_or(0);
            WorkerFieldEvent::Keystroke {
                value: field.value.clone(),
                change: text,
                sel_start: end,
                sel_end: end,
            }
        };
        let Ok(result) = session.run(&document, *page, field.id, &event) else {
            continue;
        };
        check(&result);
        // Nothing is in the document until the edit is made.
        assert_eq!(values(&listing(&document)), values(&before));
        let _ = document.set_field_values(&result.changed_fields);
    }
    let _ = document.render(0, 0.1, 0);
    let _ = document.save(&mut sink());
});
