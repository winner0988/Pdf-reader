//! Files that point to objects they do not have, as one that was cut short does (#1026). Such a
//! reference means nothing; what an edit adds must not take the place of what is missing.

use std::path::Path;

use ipc_contract::types::{Point, Rect, StampName};
use ipc_contract::worker::WorkerEdit;
use pdf_worker::engine::PdfDocument;
use pdf_worker::serve::apply;

fn open(bytes: &[u8]) -> PdfDocument {
    PdfDocument::from_bytes(bytes).expect("opens")
}

/// Ten pages, of which the content is there for the first four.
fn cut_short() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join("malformed/truncated.pdf");
    std::fs::read(path).expect("sample")
}

/// Two pages; the content of the second is object `missing`, which the file does not have.
fn one_reference(missing: u32) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] >>".to_owned(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents {missing} 0 R >>"),
    ];
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut table = "0000000000 65535 f \n".to_owned();
    for (index, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let start = bytes.len();
    bytes.extend(
        format!(
            "xref\n0 5\n{table}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n"
        )
        .bytes(),
    );
    bytes
}

/// Four pages of which the last two are not there themselves: each page comes with its content,
/// after the page tree, as many programs write them. `tree` is in the page tree's dictionary.
fn cut_between_pages(tree: &str) -> Vec<u8> {
    let content = "0 0 1 rg 10 10 50 50 re f\n".repeat(40);
    let mut bytes = format!(
        "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n\
         << /Type /Pages /Count 4 /Kids [3 0 R 5 0 R 7 0 R 9 0 R] {tree} >>\nendobj\n"
    );
    for number in [3, 5] {
        bytes += &format!(
            "{number} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] \
             /Contents {} 0 R >>\nendobj\n{} 0 obj\n<< /Length {} >>\nstream\n{content}\
             endstream\nendobj\n",
            number + 1,
            number + 1,
            content.len()
        );
    }
    bytes.into_bytes()
}

fn saved(document: &PdfDocument) -> Vec<u8> {
    let mut out = Vec::new();
    document.save(&mut out).expect("saved");
    out
}

/// What each page looks like.
fn looks(document: &PdfDocument) -> Vec<Vec<u8>> {
    (0..document.page_count().expect("pages"))
        .map(|page| document.render(page, 0.5, 0).expect("drawn").rgba)
        .collect()
}

fn stamp(page: u32) -> WorkerEdit {
    WorkerEdit::AddStamp {
        page,
        rect: Rect {
            x0: 100.0,
            y0: 100.0,
            x1: 250.0,
            y1: 160.0,
        },
        stamp: StampName::Approved,
        author: None,
    }
}

fn note(page: u32) -> WorkerEdit {
    WorkerEdit::AddNote {
        page,
        at: Point { x: 50.0, y: 50.0 },
        text: "A note".to_owned(),
        author: None,
    }
}

#[test]
fn what_an_edit_adds_shows_only_where_it_was_added() {
    let bytes = cut_short();
    let before = looks(&open(&bytes));
    assert_eq!(before.len(), 10);
    let blank = |page: &[u8]| page.iter().all(|&value| value == 255);
    assert!(!blank(&before[3]) && blank(&before[4]) && blank(&before[9]));

    for (what, edits) in [
        ("a stamp", vec![stamp(0)]),
        ("notes", vec![note(0), note(0), note(0)]),
        ("many stamps", vec![stamp(0); 8]),
    ] {
        let mut document = open(&bytes);
        for edit in &edits {
            apply(&mut document, edit).expect(what);
        }
        for document in [&document, &open(&saved(&document))] {
            let after = looks(document);
            assert_ne!(after[0], before[0], "{what}");
            for page in 1..10 {
                assert!(after[page] == before[page], "{what}: page {}", page + 1);
            }
        }
    }

    let mut document = open(&bytes);
    apply(
        &mut document,
        &WorkerEdit::InsertBlankPage { at: 1, like: 0 },
    )
    .expect("a page");
    apply(&mut document, &stamp(1)).expect("a stamp on it");
    for document in [&document, &open(&saved(&document))] {
        let after = looks(document);
        assert_eq!(after.len(), 11);
        assert!(!blank(&after[1]));
        assert!(after[0] == before[0] && after[2..] == before[1..]);
    }
}

/// The number may be any: nothing is set aside for what is not there, and no number is skipped.
#[test]
fn a_reference_far_past_the_end_costs_nothing() {
    // The first of these are the numbers that the stamp gets.
    for missing in (5..20).chain([5_000, 8_000_000]) {
        let mut document = open(&one_reference(missing));
        let before = looks(&document);
        assert_eq!(document.object_count(), Some(5), "{missing}");
        apply(&mut document, &stamp(0)).expect("a stamp");
        let count = document.object_count().expect("a count");
        assert!(count < 20, "{missing}: {count} objects");
        let out = saved(&document);
        assert!(out.len() < 20_000, "{missing}: {} bytes", out.len());
        for document in [&document, &open(&out)] {
            let after = looks(document);
            assert_ne!(after[0], before[0], "{missing}");
            assert!(after[1] == before[1], "{missing}");
        }
    }
}

#[test]
fn a_page_that_is_missing_is_a_blank_one() {
    let bytes = cut_between_pages("");
    let sizes = |document: &PdfDocument| {
        (0..document.page_count().expect("pages"))
            .map(|page| document.page_size(page).expect("a page"))
            .collect::<Vec<_>>()
    };
    let (small, letter) = ((300.0, 300.0), (612.0, 792.0));
    let untouched = open(&bytes);
    let before = looks(&untouched);
    for document in [&untouched, &open(&saved(&untouched))] {
        assert_eq!(sizes(document), [small, small, letter, letter]);
        assert!(looks(document) == before);
    }

    let edits = [
        (
            "turned",
            WorkerEdit::RotatePages {
                pages: vec![3],
                degrees: 90,
            },
            vec![small, small, letter, (792.0, 612.0)],
        ),
        ("a note", note(0), vec![small, small, letter, letter]),
        (
            "a stamp on a page that is there",
            stamp(0),
            vec![small, small, letter, letter],
        ),
        (
            "a stamp on one that is not",
            stamp(2),
            vec![small, small, letter, letter],
        ),
        (
            "deleted",
            WorkerEdit::DeletePages { pages: vec![2] },
            vec![small, small, letter],
        ),
        (
            "a page before it",
            WorkerEdit::InsertBlankPage { at: 2, like: 0 },
            vec![small, small, small, letter, letter],
        ),
        (
            "moved",
            WorkerEdit::MovePages {
                pages: vec![3],
                before: 0,
            },
            vec![letter, small, small, letter],
        ),
    ];
    for (what, edit, expected) in edits {
        let mut document = open(&bytes);
        apply(&mut document, &edit).expect(what);
        for document in [&document, &open(&saved(&document))] {
            assert_eq!(sizes(document), expected, "{what}");
            let after = looks(document);
            let blank = |page: &[u8]| page.iter().all(|&value| value == 255);
            let stamped = matches!(edit, WorkerEdit::AddStamp { page: 2, .. });
            for (page, size) in expected.iter().enumerate() {
                if *size != small && !(stamped && page == 2) {
                    assert!(blank(&after[page]), "{what}: page {}", page + 1);
                }
            }
        }
    }

    // As large as the others, if the page tree says how large they are.
    let sized = open(&cut_between_pages("/MediaBox [0 0 200 100]"));
    assert_eq!(
        sizes(&sized),
        [small, small, (200.0, 100.0), (200.0, 100.0)]
    );
}

/// MuPDF finds the damage only when it reads the object that has a wrong place in the table.
#[test]
fn a_file_that_is_repaired_late_has_its_references_cut_too() {
    for missing in 5..20 {
        let mut bytes = one_reference(missing);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let table = text.find("0000000000 65535 f").expect("a table");
        // The first page's own entry: it is found again where it is.
        let entry = table + 3 * 20;
        let place: usize = text[entry..entry + 10].parse().expect("a place");
        bytes[entry..entry + 10].copy_from_slice(format!("{:010}", place + 7).as_bytes());
        let mut document = open(&bytes);
        let before = looks(&document);
        apply(&mut document, &stamp(0)).expect("a stamp");
        for document in [&document, &open(&saved(&document))] {
            let after = looks(document);
            assert_ne!(after[0], before[0], "{missing}");
            assert!(after[1] == before[1], "{missing}");
        }
    }
}
