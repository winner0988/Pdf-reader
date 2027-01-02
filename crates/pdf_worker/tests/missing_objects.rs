//! Files that point to objects they do not have, as one that was cut short does (#1026). Such a
//! reference means nothing; what an edit adds must not take the place of what is missing.

use std::path::Path;

use ipc_contract::types::{Point, Rect, StampName};
use ipc_contract::worker::WorkerEdit;
use pdf_worker::engine::{OutlineTarget, PdfDocument};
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

/// A file with `objects`, numbered from 1, and a table of where they are.
fn whole_table(objects: &[String]) -> Vec<u8> {
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut table = "0000000000 65535 f \n".to_owned();
    for (index, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let (start, size) = (bytes.len(), objects.len() + 1);
    bytes.extend(
        format!(
            "xref\n0 {size}\n{table}trailer\n<< /Size {size} /Root 1 0 R >>\n\
             startxref\n{start}\n%%EOF\n"
        )
        .bytes(),
    );
    bytes
}

/// Two pages; the content of the second is object `missing`, which the file does not have.
fn one_reference(missing: u32) -> Vec<u8> {
    whole_table(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] >>".to_owned(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents {missing} 0 R >>"),
    ])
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

    // Whatever the tree says of its pages: it is not said of one that is not there.
    let tree = "/MediaBox [0 0 200 100] /CropBox [0 0 90 50] /Rotate 90";
    let mut document = open(&cut_between_pages(tree));
    let (shown, before) = (sizes(&document), looks(&document));
    assert_eq!(shown[2..], [letter, letter]);
    apply(&mut document, &note(0)).expect("a note");
    for document in [&document, &open(&saved(&document))] {
        assert_eq!(sizes(document), shown);
        assert!(looks(document)[1..] == before[1..]);
    }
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

/// The objects of six pages as a word processor writes them: each page, then its content, then a
/// link to the page after it. The bookmarks, one for each page, come before them.
fn six_pages_with_links() -> Vec<String> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>".to_owned(),
        "<< /Type /Pages /Count 6 /Kids [10 0 R 13 0 R 16 0 R 19 0 R 22 0 R 25 0 R] >>".to_owned(),
        "<< /Type /Outlines /First 4 0 R /Last 9 0 R /Count 6 >>".to_owned(),
    ];
    for page in 0..6 {
        let next = if page < 5 {
            format!("/Next {} 0 R", 5 + page)
        } else {
            String::new()
        };
        objects.push(format!(
            "<< /Title (Page {page}) /Parent 3 0 R {next} /Dest [{} 0 R /Fit] >>",
            10 + 3 * page
        ));
    }
    for page in 0..6 {
        let number = 10 + 3 * page;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 {}] /Contents {} 0 R \
             /Annots [{} 0 R] >>",
            300 + page,
            number + 1,
            number + 2
        ));
        objects.push("<< /Length 26 >>\nstream\n0 0 1 rg 10 10 50 50 re f\n\nendstream".to_owned());
        objects.push(format!(
            "<< /Type /Annot /Subtype /Link /Rect [10 10 60 60] /Dest [{} 0 R /Fit] >>",
            10 + 3 * ((page + 1) % 6)
        ));
    }
    objects
}

fn page_of(target: OutlineTarget) -> Option<u32> {
    match target {
        OutlineTarget::Page(page) => Some(page),
        _ => None,
    }
}

/// The blank pages have the numbers of what the file lacks: they must not be taken for that.
#[test]
fn a_blank_page_is_not_taken_for_anything_else_that_is_missing() {
    let objects = six_pages_with_links();
    for end in 9..objects.len() {
        // The pages that are there: the last may lack its content and its link.
        let there = (end - 7) / 3;
        let mut bytes = b"%PDF-1.7\n".to_vec();
        for (index, object) in objects[..end].iter().enumerate() {
            bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
        }
        let check = |document: &PdfDocument, what: &str| {
            for page in 0..6 {
                let (_, height) = document.page_size(page).expect("a page");
                let blank = page as usize >= there;
                let expected = if blank { 792.0 } else { 300.0 + page as f32 };
                assert_eq!(height, expected, "{what}: {end}, page {page}");
                for link in document.page_links(page, 10).expect("links") {
                    let target = page_of(link.target);
                    let next = (page + 1) % 6;
                    assert_eq!(
                        target,
                        ((next as usize) < there).then_some(next),
                        "{what}: {end}"
                    );
                }
            }
            let bookmarks = document.outline(100, 10).expect("bookmarks").entries;
            assert_eq!(bookmarks.len(), 6);
            for (page, bookmark) in bookmarks.into_iter().enumerate() {
                let expected = (page < there).then_some(page as u32);
                assert_eq!(page_of(bookmark.target), expected, "{what}: {end}, {page}");
            }
        };
        let document = open(&bytes);
        check(&document, "opened");
        check(&open(&saved(&document)), "saved");
        let mut document = open(&bytes);
        apply(&mut document, &note(5)).expect("a note");
        check(&document, "edited");
        check(&open(&saved(&document)), "edited and saved");
        for page in 0..6 {
            let mut document = open(&bytes);
            let delete = WorkerEdit::DeletePages { pages: vec![page] };
            apply(&mut document, &delete).unwrap_or_else(|error| {
                panic!("page {page} of a file with {end} objects: {error:?}")
            });
            assert_eq!(open(&saved(&document)).page_count().expect("pages"), 5);
        }
    }
}

/// A repair takes away what was added before it: the blank pages come after it.
#[test]
fn a_page_is_missing_in_a_file_that_is_repaired_late() {
    let mut bytes = whole_table(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 9 0 R] /Count 2 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R >>".to_owned(),
        "<< /Length 26 >>\nstream\n0 0 1 rg 10 10 50 50 re f\n\nendstream".to_owned(),
    ]);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let entry = text.find("0000000000 65535 f").expect("a table") + 4 * 20;
    let place: usize = text[entry..entry + 10].parse().expect("a place");
    bytes[entry..entry + 10].copy_from_slice(format!("{:010}", place + 7).as_bytes());
    let untouched = open(&bytes);
    let before = looks(&untouched);
    assert!(looks(&open(&saved(&untouched))) == before);
    let mut document = open(&bytes);
    apply(&mut document, &stamp(0)).expect("a stamp");
    for document in [&document, &open(&saved(&document))] {
        let after = looks(document);
        assert_ne!(after[0], before[0]);
        assert!(after[1] == before[1]);
    }
}

/// One that breaks the rules, with a node of the page tree written inside another.
#[test]
fn a_page_is_missing_below_a_node_without_a_number() {
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] >>";
    let bytes = whole_table(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Count 3 /Kids [3 0 R \
         << /Type /Pages /Parent 2 0 R /Count 2 /Kids [50 0 R 4 0 R] >>] >>"
            .to_owned(),
        page.to_owned(),
        page.to_owned(),
    ]);
    let before = looks(&open(&bytes));
    assert_eq!(before.len(), 3);
    for page in 0..3 {
        let mut document = open(&bytes);
        apply(&mut document, &stamp(page)).expect("a stamp");
        for document in [&document, &open(&saved(&document))] {
            for (index, after) in looks(document).iter().enumerate() {
                assert_eq!(*after != before[index], index == page as usize);
            }
        }
    }
}

/// Too many to replace: the pages that are there can still be edited.
#[test]
fn a_page_tree_that_is_too_large_is_edited_as_it_is() {
    let bytes = whole_table(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Count 2 /Kids [9 0 R 3 0 R {}] >>",
            "9 0 R ".repeat(200_001)
        ),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] >>".to_owned(),
    ]);
    let mut document = open(&bytes);
    let turn = WorkerEdit::RotatePages {
        pages: vec![1],
        degrees: 90,
    };
    apply(&mut document, &turn).expect("turned");
    assert_eq!(document.page_size(1).expect("a page"), (200.0, 300.0));
    // The app asks for the size of every page after an edit, and refuses it without one.
    assert_eq!(document.page_size(0).expect("a page"), (612.0, 792.0));
}
