//! Files whose damage MuPDF only finds after opening them (#958): repairing them forgets the
//! edits made so far, and may take pages or fields away. Neither may happen without a word.

use std::path::Path;

use ipc_contract::types::ImageQuality;
use ipc_contract::worker::WorkerEdit;
use pdf_worker::engine::{EngineError, PdfDocument};
use pdf_worker::serve::apply;

fn corpus(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name);
    std::fs::read(path).expect("sample")
}

fn open(bytes: &[u8]) -> PdfDocument {
    PdfDocument::from_bytes(bytes).expect("opens")
}

fn rotate(page: u32) -> WorkerEdit {
    WorkerEdit::RotatePages {
        pages: vec![page],
        degrees: 90,
    }
}

fn saved(document: &PdfDocument) -> Result<Vec<u8>, EngineError> {
    let mut out = Vec::new();
    let result = document.save(&mut out);
    if result.is_err() {
        assert!(out.is_empty(), "nothing is written when saving is refused");
    }
    result.map(|_| out)
}

fn is_landscape(document: &PdfDocument, page: u32) -> bool {
    let (width, height) = document.page_size(page).expect("size");
    width > height
}

/// `signed.pdf` with a wrong place in its cross-reference table for the content of its page.
fn signed_with_misplaced_content() -> Vec<u8> {
    let mut bytes = corpus("benign/signed.pdf");
    let find = |bytes: &[u8], from: usize, what: &[u8]| {
        from + bytes[from..]
            .windows(what.len())
            .position(|window| window == what)
            .expect("found")
    };
    let page = find(&bytes, 0, b"/Contents ") + b"/Contents ".len();
    // The signature has a /Contents of its own, which is a string.
    let number: usize = String::from_utf8_lossy(&bytes[page..page + 6])
        .split(' ')
        .next()
        .and_then(|text| text.parse().ok())
        .expect("the page's content comes first");
    let table = find(&bytes, 0, b"\nxref\n0 ") + 1;
    let entries = find(&bytes, table, b"0000000000 65535 f");
    let entry = entries + number * 20;
    let offset: usize = String::from_utf8_lossy(&bytes[entry..entry + 10])
        .parse()
        .expect("an offset");
    bytes[entry..entry + 10].copy_from_slice(format!("{:010}", offset + 7).as_bytes());
    bytes
}

#[test]
fn edits_are_kept_when_the_file_is_repaired_after_opening() {
    let mut document = open(&corpus("malformed/late-repair.pdf"));
    apply(&mut document, &rotate(0)).expect("rotated");
    let field = document.page_fields(0).expect("fields")[0].id;
    let value = WorkerEdit::SetFieldValue {
        page: 0,
        field,
        value: "Ada".to_owned(),
    };
    apply(&mut document, &value).expect("filled in");

    let again = open(&saved(&document).expect("saved"));
    assert_eq!(again.page_count().unwrap(), 2);
    assert!(is_landscape(&again, 0));
    assert!(!is_landscape(&again, 1));
    assert_eq!(again.page_fields(0).unwrap()[0].value, "Ada");
}

#[test]
fn a_deleted_page_stays_deleted() {
    let mut document = open(&corpus("malformed/late-repair.pdf"));
    apply(&mut document, &WorkerEdit::DeletePages { pages: vec![0] }).expect("deleted");
    assert_eq!(document.page_count().unwrap(), 1);
    let again = open(&saved(&document).expect("saved"));
    assert_eq!(again.page_count().unwrap(), 1);
}

#[test]
fn a_file_repaired_by_showing_it_is_edited_and_saved_as_usual() {
    let mut document = open(&corpus("malformed/late-repair.pdf"));
    document.render(1, 1.0, 0).expect("shown");
    apply(&mut document, &rotate(1)).expect("rotated");
    let again = open(&saved(&document).expect("saved"));
    assert_eq!(again.page_count().unwrap(), 2);
    assert!(is_landscape(&again, 1));
}

#[test]
fn a_repair_that_takes_a_page_or_a_field_away_is_refused() {
    for name in [
        "malformed/late-repair-loses-page.pdf",
        "malformed/late-repair-loses-field.pdf",
    ] {
        let bytes = corpus(name);
        let mut document = open(&bytes);
        assert_eq!(document.page_count().unwrap(), 2, "{name}");
        assert_eq!(document.page_fields(0).unwrap().len(), 1, "{name}");
        let refused = apply(&mut document, &rotate(0));
        assert!(
            matches!(refused, Err(EngineError::Damaged)),
            "{name}: {refused:?}"
        );
        // It stays refused: what is in memory is not what the user was shown.
        let refused = apply(&mut document, &rotate(0));
        assert!(
            matches!(refused, Err(EngineError::Damaged)),
            "{name}: {refused:?}"
        );
        let refused = saved(&document);
        assert!(matches!(refused, Err(EngineError::Damaged)), "{name}");

        // Saving without an edit before it, and after the page was shown.
        assert!(
            matches!(saved(&open(&bytes)), Err(EngineError::Damaged)),
            "{name}"
        );
        let shown = open(&bytes);
        let _ = shown.render(1, 1.0, 0);
        assert!(matches!(saved(&shown), Err(EngineError::Damaged)), "{name}");
    }
}

#[test]
fn no_copy_is_made_that_lacks_a_page() {
    let bytes = corpus("malformed/late-repair-loses-page.pdf");
    let mut out = Vec::new();
    let id = [7; 16];
    let results = [
        ("privacy", open(&bytes).privacy_copy(&id, &mut out).err()),
        (
            "compressed",
            open(&bytes)
                .compressed_copy(ImageQuality::High, None, &mut out)
                .err(),
        ),
        ("exif", open(&bytes).exif_clean_copy(&mut out).err()),
        ("pages", open(&bytes).pages_copy(&[0], &mut out).err()),
        (
            "encrypted",
            open(&bytes)
                .encrypted_copy(None, "owner", Default::default(), &mut out)
                .err(),
        ),
    ];
    for (name, error) in results {
        assert!(
            matches!(error, Some(EngineError::Damaged)),
            "{name}: {error:?}"
        );
    }
    assert!(out.is_empty());
    // Pages for another document: that one is not the damaged one.
    let source = PdfDocument::prepare_source(&bytes, None);
    assert!(matches!(source, Err(EngineError::InvalidSource(_))));
}

#[test]
fn a_signed_file_is_appended_to_and_never_written_whole() {
    let bytes = signed_with_misplaced_content();
    // Not read by the edit: the changes are appended and every signed byte stays.
    let mut document = open(&bytes);
    assert!(document.is_signed());
    apply(&mut document, &rotate(0)).expect("rotated");
    let written = saved(&document).expect("saved");
    assert!(written.starts_with(&bytes));

    // Repaired in between: the edit is gone from memory, and it is not saved without it.
    let mut document = open(&bytes);
    apply(&mut document, &rotate(0)).expect("rotated");
    let _ = document.render(0, 1.0, 0);
    let copy = document.privacy_copy(&[7; 16], &mut Vec::new());
    assert!(matches!(copy, Err(EngineError::Damaged)), "{copy:?}");
    let next = apply(&mut document, &rotate(0));
    assert!(matches!(next, Err(EngineError::Damaged)), "{next:?}");
    assert!(matches!(saved(&document), Err(EngineError::Damaged)));

    // Repaired before any edit: nothing can be appended, so there is no edit that could not be
    // saved.
    let mut document = open(&bytes);
    let _ = document.render(0, 1.0, 0);
    let edit = apply(&mut document, &rotate(0));
    assert!(matches!(edit, Err(EngineError::Damaged)), "{edit:?}");
    assert!(matches!(saved(&document), Err(EngineError::Damaged)));
}

#[test]
fn redacting_is_not_taken_for_damage() {
    let mut document = open(&corpus("malformed/late-repair.pdf"));
    let rect = ipc_contract::types::Rect {
        x0: 60.0,
        y0: 60.0,
        x1: 360.0,
        y1: 120.0,
    };
    apply(&mut document, &WorkerEdit::AddRedaction { page: 1, rect }).expect("marked");
    apply(&mut document, &WorkerEdit::ApplyRedactions).expect("redacted");
    apply(&mut document, &rotate(0)).expect("rotated");
    assert!(is_landscape(&open(&saved(&document).expect("saved")), 0));
}
