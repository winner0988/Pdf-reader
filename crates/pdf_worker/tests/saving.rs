//! Editing and saving through the real worker in the real sandbox (B2-02, ADR 0013): the worker
//! changes the document in memory and writes it through a write-only handle to a file the main
//! process created; it never gets a path.
#![cfg(windows)]

mod common;

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use ipc_contract::limits::MAX_FRAME_BYTES;
use ipc_contract::types::{
    DocumentId, HighlightColor, HighlightMark, PageSize, Point, Quad, TextMarkKind,
};
use ipc_contract::worker::{WorkerEdit, WorkerErrorCode, WorkerRequest, WorkerResponse};
use worker_host::{HostConfig, HostError, WorkerHost};

fn host() -> WorkerHost {
    WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    )
}

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn opened(host: &mut WorkerHost, path: &Path) -> (DocumentId, Vec<PageSize>) {
    match host.open(path).expect("open") {
        (doc, WorkerResponse::Opened { document, .. }) => (doc, document.pages),
        other => panic!("{other:?}"),
    }
}

/// A new, empty file to save into, as the main process creates it.
fn new_file(name: &str) -> (PathBuf, File) {
    let path = std::env::temp_dir().join(format!("pdf-worker-{}-{name}.pdf", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create");
    (path, file)
}

#[test]
fn an_edited_document_is_saved_through_a_write_only_handle() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));

    let edited = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::RotatePages {
                pages: vec![0],
                degrees: 90,
            },
        })
        .expect("edit");
    let WorkerResponse::Edited { pages: turned, .. } = edited else {
        panic!("{edited:?}");
    };
    assert_eq!(turned.len(), pages.len());
    assert_eq!(
        (turned[0].width_pt, turned[0].height_pt),
        (pages[0].height_pt, pages[0].width_pt)
    );
    assert_eq!(turned[1], pages[1]);

    let (path, file) = new_file("saved");
    let saved = host.save(doc, &file).expect("save");
    let WorkerResponse::Saved {
        bytes, incremental, ..
    } = saved
    else {
        panic!("{saved:?}");
    };
    drop(file);
    assert!(!incremental);
    assert_eq!(std::fs::metadata(&path).expect("saved file").len(), bytes);
    common::check_qpdf(&path);

    // The saved file opens with the page turned, the others as they were.
    let (_, reopened) = opened(&mut host, &path);
    assert_eq!(reopened, turned);
    std::fs::remove_file(&path).ok();
}

#[test]
fn a_signed_document_is_saved_incrementally_and_passes_qpdf() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/signed.pdf"));

    let edited = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::RotatePages {
                pages: vec![0],
                degrees: 90,
            },
        })
        .expect("edit");
    let WorkerResponse::Edited { pages: turned, .. } = edited else {
        panic!("{edited:?}");
    };
    assert_eq!(turned.len(), pages.len());

    let (path, file) = new_file("saved-signed");
    let saved = host.save(doc, &file).expect("save");
    let WorkerResponse::Saved {
        bytes, incremental, ..
    } = saved
    else {
        panic!("{saved:?}");
    };
    drop(file);
    assert!(incremental);
    assert_eq!(std::fs::metadata(&path).expect("saved file").len(), bytes);
    common::check_qpdf(&path);

    // The saved file opens with the page turned, the others as they were.
    let (_, reopened) = opened(&mut host, &path);
    assert_eq!(reopened, turned);
    std::fs::remove_file(&path).ok();
}

#[test]
fn an_edit_of_a_missing_page_is_refused() {
    let mut host = host();
    let (doc, _) = opened(&mut host, &corpus("benign/single-page.pdf"));
    let refused = host.request(|request| WorkerRequest::Edit {
        request,
        doc,
        edit: WorkerEdit::RotatePages {
            pages: vec![3],
            degrees: 90,
        },
    });
    assert!(refused.is_err(), "{refused:?}");
    // The worker is still there for the document.
    assert!(host.is_running());
}

fn turn(host: &mut WorkerHost, doc: DocumentId, page: u32) -> Result<WorkerResponse, HostError> {
    host.request(|request| WorkerRequest::Edit {
        request,
        doc,
        edit: WorkerEdit::RotatePages {
            pages: vec![page],
            degrees: 90,
        },
    })
}

/// Goes on from the file at `path`, which `doc` was just saved to, as the main process does before
/// the next edit.
fn continue_from(host: &mut WorkerHost, doc: DocumentId, path: &Path) {
    let rebased = host.rebase(doc, path).expect("rebase");
    assert!(matches!(rebased, WorkerResponse::Rebased { .. }));
    let reopened = reopen(host, doc, Vec::new());
    assert!(
        matches!(reopened, Ok(WorkerResponse::Edited { .. })),
        "{reopened:?}"
    );
}

fn asks_to_be_reopened(result: &Result<WorkerResponse, HostError>) -> bool {
    matches!(result, Err(HostError::Worker(error)) if error.code == WorkerErrorCode::ReopenFirst)
}

fn reopen(
    host: &mut WorkerHost,
    doc: DocumentId,
    edits: Vec<WorkerEdit>,
) -> Result<WorkerResponse, HostError> {
    host.request(|request| WorkerRequest::Reopen {
        request,
        doc,
        edits,
        password: None,
    })
}

#[test]
fn a_document_that_was_written_asks_to_be_opened_again_before_an_edit() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));
    let once = pages_of(turn(&mut host, doc, 0));
    let write = |host: &mut WorkerHost, rebase: bool| {
        let (path, file) = new_file("asks");
        host.save(doc, &file).expect("save");
        drop(file);
        if rebase {
            host.rebase(doc, &path).expect("rebase");
        }
        std::fs::remove_file(path).ok();
    };
    write(&mut host, false);
    // Asked once: one whose password the app does not have is edited as it is.
    assert!(asks_to_be_reopened(&turn(&mut host, doc, 0)));
    assert_eq!(pages_of(turn(&mut host, doc, 0)), pages);
    assert_eq!(pages_of(turn(&mut host, doc, 0)), once);
    // And once more when it goes on from another file.
    write(&mut host, true);
    assert!(asks_to_be_reopened(&turn(&mut host, doc, 0)));

    let edits = || {
        vec![WorkerEdit::RotatePages {
            pages: vec![0],
            degrees: 90,
        }]
    };
    // With other edits it is not the same document, and stays as it is.
    assert!(matches!(
        reopen(&mut host, doc, edits()),
        Err(HostError::Worker(error)) if error.code == WorkerErrorCode::Internal
    ));
    assert_eq!(pages_of(turn(&mut host, doc, 0)), pages);
    assert_eq!(pages_of(reopen(&mut host, doc, edits())), pages);
    assert_eq!(pages_of(turn(&mut host, doc, 0)), once);
}

/// The references to objects that are not there are cut before the first edit (#1026). One that was
/// tried, or a copy written before it, leaves a document without edits that had that done.
#[test]
fn a_document_with_missing_objects_is_the_same_when_opened_again_without_edits() {
    let path = std::env::temp_dir().join(format!("pdf-worker-{}-missing.pdf", std::process::id()));
    std::fs::write(
        &path,
        "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R \
         /AcroForm << /Fields [21 0 R] >> >>\nendobj\n\
         2 0 obj\n<< /Type /Pages /Kids [3 0 R 22 0 R] /Count 2 >>\nendobj\n\
         3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] \
         /Annots [20 0 R] >>\nendobj\n",
    )
    .expect("write");
    for copy_first in [false, true] {
        let mut host = host();
        let (doc, pages) = opened(&mut host, &path);
        assert_eq!(pages.len(), 2);
        if copy_first {
            let (copy, file) = new_file("missing-copy");
            host.save(doc, &file).expect("a copy");
            drop(file);
            std::fs::remove_file(copy).ok();
            assert!(asks_to_be_reopened(&turn(&mut host, doc, 0)));
        } else {
            assert!(turn(&mut host, doc, 7).is_err());
        }
        assert_eq!(pages_of(reopen(&mut host, doc, Vec::new())), pages);
        let turned = pages_of(turn(&mut host, doc, 1));
        assert_eq!(turned[1].width_pt, pages[1].height_pt);
    }
    std::fs::remove_file(path).ok();
}

#[test]
fn an_edit_that_failed_has_the_document_opened_again_only_if_it_used_up_numbers() {
    // The second page is not one: marks on both pages fail after the first one was made.
    let path = std::env::temp_dir().join(format!("pdf-worker-{}-half.pdf", std::process::id()));
    std::fs::write(
        &path,
        "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
         2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n\
         3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>\nendobj\n\
         4 0 obj\n42\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n",
    )
    .expect("write");
    let mut host = host();
    let (doc, _) = opened(&mut host, &path);
    std::fs::remove_file(path).ok();
    let corner = |x, y| Point { x, y };
    let marks = (0..2).map(|page| HighlightMark {
        page,
        quads: vec![Quad {
            ul: corner(10.0, 10.0),
            ur: corner(50.0, 10.0),
            ll: corner(10.0, 20.0),
            lr: corner(50.0, 20.0),
        }],
    });
    let both = WorkerEdit::AddHighlight {
        mark_kind: TextMarkKind::Highlight,
        marks: marks.collect(),
        color: HighlightColor::Yellow,
        author: None,
    };
    assert!(!asks_to_be_reopened(&turn(&mut host, doc, 99)));
    assert!(turn(&mut host, doc, 0).is_ok());
    let failed = host.request(|request| WorkerRequest::Edit {
        request,
        doc,
        edit: both,
    });
    assert!(failed.is_err() && !asks_to_be_reopened(&failed));
    assert!(asks_to_be_reopened(&turn(&mut host, doc, 0)));
}

#[test]
fn a_request_too_large_to_send_is_refused_and_the_worker_goes_on() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));
    let turned = pages_of(turn(&mut host, doc, 0));
    assert_ne!(turned, pages);
    let insert = WorkerEdit::InsertPages {
        at: 0,
        source: vec![0; MAX_FRAME_BYTES],
        text_boxes: Vec::new(),
    };
    let result = host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: vec![insert],
        password: None,
    });
    assert!(matches!(result, Err(HostError::RequestTooLarge)));
    assert_eq!(pages_of(turn(&mut host, doc, 0)), pages);
}

fn pages_of(response: Result<WorkerResponse, HostError>) -> Vec<PageSize> {
    match response.expect("request") {
        WorkerResponse::Edited { pages, .. } => pages,
        other => panic!("{other:?}"),
    }
}

#[test]
fn undo_opens_the_kept_bytes_again_and_applies_the_edits_before() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));
    let turn = WorkerEdit::RotatePages {
        pages: vec![0],
        degrees: 90,
    };
    let delete = WorkerEdit::DeletePages { pages: vec![9] };
    for edit in [turn.clone(), delete] {
        pages_of(host.request(|request| WorkerRequest::Edit { request, doc, edit }));
    }
    // Undoing the deletion: the file's bytes again, turned once.
    let undone = pages_of(host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: vec![turn.clone()],
        password: None,
    }));
    assert_eq!(undone.len(), 10);
    assert_eq!(
        (undone[0].width_pt, undone[0].height_pt),
        (pages[0].height_pt, pages[0].width_pt)
    );
    // Undoing everything: the file as it was.
    let original = pages_of(host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: Vec::new(),
        password: None,
    }));
    assert_eq!(original, pages);

    // One edit that cannot be applied: refused, and the document stays as it was.
    let refused = host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: vec![turn, WorkerEdit::DeletePages { pages: vec![42] }],
        password: None,
    });
    assert!(refused.is_err(), "{refused:?}");
    let still = pages_of(host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: Vec::new(),
        password: None,
    }));
    assert_eq!(still, pages);
}

#[test]
fn a_document_opened_with_a_password_is_opened_again_with_it() {
    use ipc_contract::types::Password;
    let mut host = host();
    let response = host
        .open_with_password(
            &corpus("benign/encrypted-aes256.pdf"),
            Password::new("user".to_owned()),
        )
        .expect("open");
    let (doc, WorkerResponse::Opened { document, .. }) = response else {
        panic!("{response:?}");
    };
    // Its password is not kept: without it, or with a wrong one, undo is refused.
    for password in [None, Some(Password::new("wrong".to_owned()))] {
        let refused = host.request(|request| WorkerRequest::Revert {
            request,
            doc,
            edits: Vec::new(),
            password,
        });
        assert!(refused.is_err(), "{refused:?}");
    }
    assert!(host.is_running());
    let reverted = pages_of(host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: Vec::new(),
        password: Some(Password::new("user".to_owned())),
    }));
    assert_eq!(reverted, document.pages);
}

#[test]
fn after_a_save_undo_opens_the_saved_file_again() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));
    let delete = WorkerEdit::DeletePages { pages: vec![9] };
    pages_of(host.request(|request| WorkerRequest::Edit {
        request,
        doc,
        edit: delete,
    }));
    let (path, file) = new_file("rebase");
    host.save(doc, &file).expect("save");
    drop(file);
    let rebased = host.rebase(doc, &path).expect("rebase");
    assert!(
        matches!(rebased, WorkerResponse::Rebased { .. }),
        "{rebased:?}"
    );
    // Undoing everything since the save: the saved file, nine pages, not the ten it was opened with.
    let reverted = pages_of(host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: Vec::new(),
        password: None,
    }));
    assert_eq!(reverted.len(), pages.len() - 1);
    std::fs::remove_file(&path).ok();
}

#[test]
fn some_pages_are_saved_as_a_document_of_their_own_and_the_document_is_not_changed() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));
    assert_eq!(pages.len(), 10);

    let (path, file) = new_file("pages");
    let saved = host.save_pages(doc, &[1, 2, 6], &file).expect("save pages");
    let WorkerResponse::Saved {
        bytes, incremental, ..
    } = saved
    else {
        panic!("{saved:?}");
    };
    drop(file);
    assert!(!incremental);
    assert_eq!(std::fs::metadata(&path).expect("file").len(), bytes);
    common::check_qpdf(&path);
    let (_, copy) = opened(&mut host, &path);
    assert_eq!(copy.len(), 3);
    std::fs::remove_file(&path).ok();

    // The document still has all its pages, and the worker serves it.
    let again = host
        .request(|request| WorkerRequest::GetOutline { request, doc })
        .expect("the document is still there");
    assert!(matches!(again, WorkerResponse::Outline { .. }), "{again:?}");

    // What is not a list of this document's pages is refused, and writes nothing.
    for wrong in [vec![], vec![10], vec![3, 3]] {
        let (path, file) = new_file("refused");
        assert!(host.save_pages(doc, &wrong, &file).is_err(), "{wrong:?}");
        drop(file);
        assert_eq!(std::fs::metadata(&path).expect("file").len(), 0);
        std::fs::remove_file(&path).ok();
    }
    assert!(host.is_running());
}

#[test]
fn page_edits_update_page_labels_matching_save_and_reopen() {
    let mut host = host();
    let (doc, opened) = host
        .open(&corpus("benign/page-labels-styles.pdf"))
        .expect("open benign/page-labels-styles.pdf");

    let initial_labels = match opened {
        WorkerResponse::Opened { document, .. } => {
            assert_eq!(document.pages.len(), 10);
            document.page_labels.expect("has page labels")
        }
        ref other => panic!("expected Opened, got: {other:?}"),
    };
    assert_eq!(initial_labels.len(), 10);

    // 1. Delete a page (page 3)
    let delete_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::DeletePages { pages: vec![3] },
        })
        .expect("delete page must succeed");
    let delete_labels = match delete_res {
        WorkerResponse::Edited {
            pages, page_labels, ..
        } => {
            assert_eq!(pages.len(), 9);
            let labels = page_labels.expect("has page labels after delete");
            assert_eq!(labels.len(), pages.len());
            labels
        }
        ref other => panic!("expected Edited, got: {other:?}"),
    };

    let (path1, file1) = new_file("after-delete");
    let saved1 = host.save(doc, &file1).expect("save after delete");
    assert!(matches!(saved1, WorkerResponse::Saved { .. }));
    drop(file1);
    let (_, reopened1) = host.open(&path1).expect("reopen after delete");
    match reopened1 {
        WorkerResponse::Opened { document, .. } => {
            assert_eq!(document.pages.len(), 9);
            assert_eq!(document.page_labels, Some(delete_labels));
        }
        ref other => panic!("expected Opened, got: {other:?}"),
    }
    continue_from(&mut host, doc, &path1);
    std::fs::remove_file(&path1).ok();

    // 2. Insert blank page at index 0
    let insert_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::InsertBlankPage { at: 0, like: 0 },
        })
        .expect("insert blank page must succeed");
    let insert_labels = match insert_res {
        WorkerResponse::Edited {
            pages, page_labels, ..
        } => {
            assert_eq!(pages.len(), 10);
            let labels = page_labels.expect("has page labels after insert");
            assert_eq!(labels.len(), pages.len());
            labels
        }
        ref other => panic!("expected Edited, got: {other:?}"),
    };

    let (path2, file2) = new_file("after-insert");
    let saved2 = host.save(doc, &file2).expect("save after insert");
    assert!(matches!(saved2, WorkerResponse::Saved { .. }));
    drop(file2);
    let (_, reopened2) = host.open(&path2).expect("reopen after insert");
    match reopened2 {
        WorkerResponse::Opened { document, .. } => {
            assert_eq!(document.pages.len(), 10);
            assert_eq!(document.page_labels, Some(insert_labels));
        }
        ref other => panic!("expected Opened, got: {other:?}"),
    }
    continue_from(&mut host, doc, &path2);
    std::fs::remove_file(&path2).ok();

    // 3. Move a page (move page 2 to before 0)
    let move_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::MovePages {
                pages: vec![2],
                before: 0,
            },
        })
        .expect("move page must succeed");
    let move_labels = match move_res {
        WorkerResponse::Edited {
            pages, page_labels, ..
        } => {
            assert_eq!(pages.len(), 10);
            let labels = page_labels.expect("has page labels after move");
            assert_eq!(labels.len(), pages.len());
            labels
        }
        ref other => panic!("expected Edited, got: {other:?}"),
    };

    let (path3, file3) = new_file("after-move");
    let saved3 = host.save(doc, &file3).expect("save after move");
    assert!(matches!(saved3, WorkerResponse::Saved { .. }));
    drop(file3);
    let (_, reopened3) = host.open(&path3).expect("reopen after move");
    match reopened3 {
        WorkerResponse::Opened { document, .. } => {
            assert_eq!(document.pages.len(), 10);
            assert_eq!(document.page_labels, Some(move_labels));
        }
        ref other => panic!("expected Opened, got: {other:?}"),
    }
    std::fs::remove_file(&path3).ok();

    assert!(host.is_running());
}

#[test]
fn unlabeled_document_page_edits_keep_page_labels_none_and_save_reopen() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));
    assert_eq!(pages.len(), 10);

    // 1. Delete page 3 (0-based index 2)
    let del_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::DeletePages { pages: vec![2] },
        })
        .expect("delete page 3");
    let WorkerResponse::Edited {
        pages: pages_after_del,
        page_labels: del_labels,
        ..
    } = del_res
    else {
        panic!("expected Edited, got {del_res:?}");
    };
    assert_eq!(pages_after_del.len(), 9);
    assert_eq!(del_labels, None);

    // 2. Move page 4 (0-based index 3, which was page 5 before delete) to before 0
    let move_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::MovePages {
                pages: vec![3],
                before: 0,
            },
        })
        .expect("move page 4 to front");
    let WorkerResponse::Edited {
        pages: pages_after_move,
        page_labels: move_labels,
        ..
    } = move_res
    else {
        panic!("expected Edited, got {move_res:?}");
    };
    assert_eq!(pages_after_move.len(), 9);
    assert_eq!(move_labels, None);

    // 3. Rotate page 3 (0-based index 2) by 90 degrees CW
    let rot_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::RotatePages {
                pages: vec![2],
                degrees: 90,
            },
        })
        .expect("rotate page 3");
    let WorkerResponse::Edited {
        pages: pages_after_rot,
        page_labels: rot_labels,
        ..
    } = rot_res
    else {
        panic!("expected Edited, got {rot_res:?}");
    };
    assert_eq!(pages_after_rot.len(), 9);
    assert_eq!(rot_labels, None);

    // Save and reopen
    let (path, file) = new_file("unlabeled-rearranged");
    let saved = host.save(doc, &file).expect("save");
    assert!(matches!(saved, WorkerResponse::Saved { .. }));
    drop(file);

    let (_, reopened) = host.open(&path).expect("reopen");
    let WorkerResponse::Opened { document, .. } = reopened else {
        panic!("expected Opened, got {reopened:?}");
    };
    assert_eq!(document.pages.len(), 9);
    assert_eq!(document.page_labels, None);
    // Page 3 (0-based index 2) is landscape (width > height), while page 2 (index 1) is portrait.
    assert!(document.pages[1].width_pt < document.pages[1].height_pt);
    assert!(document.pages[2].width_pt > document.pages[2].height_pt);
    std::fs::remove_file(&path).ok();
}

#[test]
fn unlabeled_document_insert_blank_and_source_pages_at_front_keeps_page_labels_none() {
    let mut host = host();
    let (doc, pages) = opened(&mut host, &corpus("benign/multi-page-10.pdf"));
    assert_eq!(pages.len(), 10);

    // 1. Insert blank page at index 0
    let insert_blank = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::InsertBlankPage { at: 0, like: 0 },
        })
        .expect("insert blank page");
    let WorkerResponse::Edited {
        pages: blank_pages,
        page_labels: blank_labels,
        ..
    } = insert_blank
    else {
        panic!("expected Edited, got {insert_blank:?}");
    };
    assert_eq!(blank_pages.len(), 11);
    assert_eq!(blank_labels, None);

    // 2. Insert pages from another document at index 0
    let source_file = File::open(corpus("benign/single-page.pdf")).expect("open source pdf");
    let WorkerResponse::Source {
        bytes: source_bytes,
        ..
    } = host
        .prepare_source(&source_file, None)
        .expect("prepare source")
    else {
        panic!("expected Source response");
    };
    let insert_source = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::InsertPages {
                at: 0,
                source: source_bytes,
                text_boxes: Vec::new(),
            },
        })
        .expect("insert source pages");
    let WorkerResponse::Edited {
        pages: source_pages,
        page_labels: source_labels,
        ..
    } = insert_source
    else {
        panic!("expected Edited, got {insert_source:?}");
    };
    assert_eq!(source_pages.len(), 12);
    assert_eq!(source_labels, None);

    // Save and reopen
    let (path, file) = new_file("unlabeled-inserted");
    let saved = host.save(doc, &file).expect("save");
    assert!(matches!(saved, WorkerResponse::Saved { .. }));
    drop(file);

    let (_, reopened) = host.open(&path).expect("reopen");
    let WorkerResponse::Opened { document, .. } = reopened else {
        panic!("expected Opened, got {reopened:?}");
    };
    assert_eq!(document.pages.len(), 12);
    assert_eq!(document.page_labels, None);
    std::fs::remove_file(&path).ok();
}

#[test]
fn labeled_document_insert_blank_page_at_front_keeps_page_labels() {
    let mut host = host();
    let (doc, _) = host
        .open(&corpus("benign/page-labels-styles.pdf"))
        .expect("open");
    let insert_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::InsertBlankPage { at: 0, like: 0 },
        })
        .expect("insert blank page at 0");
    let WorkerResponse::Edited {
        pages, page_labels, ..
    } = insert_res
    else {
        panic!("expected Edited, got {insert_res:?}");
    };
    assert_eq!(pages.len(), 11);
    // MuPDF adjusts page labels when inserting a page before page 0 of a document with labels.
    // We verify labels remain present and match the updated page count.
    let labels = page_labels.expect("labeled document keeps page labels after insert");
    assert_eq!(labels.len(), pages.len());
}

#[test]
fn reset_form_saves_cleanly_reopens_and_can_be_undone() {
    let mut host = host();
    let (doc, _) = opened(&mut host, &corpus("benign/form-fields.pdf"));

    let fields = match host
        .request(|request| WorkerRequest::GetPageFields {
            request,
            doc,
            page_index: 0,
        })
        .expect("fields")
    {
        WorkerResponse::PageFields { fields, .. } => fields,
        other => panic!("{other:?}"),
    };
    let name_id = fields
        .iter()
        .find(|f| f.label.as_deref() == Some("Your name"))
        .expect("Your name")
        .id;
    let agree_id = fields
        .iter()
        .find(|f| f.label.as_deref() == Some("I agree"))
        .expect("I agree")
        .id;
    let radio_id = fields
        .iter()
        .find(|f| f.label.as_deref() == Some("Size") && f.on_value.as_deref() == Some("Medium"))
        .expect("Size Medium")
        .id;

    let fill_edits = vec![
        WorkerEdit::SetFieldValue {
            page: 0,
            field: name_id,
            value: "Filled Name".to_owned(),
        },
        WorkerEdit::SetFieldValue {
            page: 0,
            field: agree_id,
            value: "Yes".to_owned(),
        },
        WorkerEdit::SetFieldValue {
            page: 0,
            field: radio_id,
            value: "Medium".to_owned(),
        },
    ];
    for edit in &fill_edits {
        let res = host
            .request(|request| WorkerRequest::Edit {
                request,
                doc,
                edit: edit.clone(),
            })
            .expect("fill");
        assert!(matches!(res, WorkerResponse::Edited { .. }));
    }

    let reset_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::ResetForm,
        })
        .expect("reset");
    assert!(matches!(reset_res, WorkerResponse::Edited { .. }));

    let (path, file) = new_file("reset-form");
    let saved = host.save(doc, &file).expect("save");
    assert!(matches!(saved, WorkerResponse::Saved { .. }));
    drop(file);
    common::check_qpdf(&path);

    let (reopened_doc, _) = opened(&mut host, &path);
    let reopened_fields = match host
        .request(|request| WorkerRequest::GetPageFields {
            request,
            doc: reopened_doc,
            page_index: 0,
        })
        .expect("reopened fields")
    {
        WorkerResponse::PageFields { fields, .. } => fields,
        other => panic!("{other:?}"),
    };
    let by_label = |label: &str| {
        reopened_fields
            .iter()
            .filter(|f| f.label.as_deref() == Some(label))
            .map(|f| f.value.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(by_label("Your name"), [""]);
    assert_eq!(by_label("I agree"), ["Off"]);
    assert_eq!(by_label("Size"), ["Off", "Off", "Off"]);
    assert_eq!(by_label("locked"), ["Locked value"]);

    // Reverting to the edits before ResetForm restores the filled values.
    let reverted = host
        .request(|request| WorkerRequest::Revert {
            request,
            doc,
            edits: fill_edits,
            password: None,
        })
        .expect("revert");
    assert!(matches!(reverted, WorkerResponse::Edited { .. }));
    let after_undo = match host
        .request(|request| WorkerRequest::GetPageFields {
            request,
            doc,
            page_index: 0,
        })
        .expect("fields after undo")
    {
        WorkerResponse::PageFields { fields, .. } => fields,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        after_undo.iter().find(|f| f.id == name_id).unwrap().value,
        "Filled Name"
    );
    assert_eq!(
        after_undo.iter().find(|f| f.id == agree_id).unwrap().value,
        "Yes"
    );
    assert_eq!(
        after_undo.iter().find(|f| f.id == radio_id).unwrap().value,
        "Medium"
    );

    std::fs::remove_file(&path).ok();
}

#[test]
fn filled_chinese_text_and_listbox_appearance_passes_qpdf_and_flattens() {
    let mut host = host();
    let (doc, _) = opened(&mut host, &corpus("benign/form-fields.pdf"));
    let fields = match host
        .request(|request| WorkerRequest::GetPageFields {
            request,
            doc,
            page_index: 0,
        })
        .expect("fields")
    {
        WorkerResponse::PageFields { fields, .. } => fields,
        other => panic!("{other:?}"),
    };
    let name_id = fields
        .iter()
        .find(|f| f.label.as_deref() == Some("Your name"))
        .expect("Your name")
        .id;
    let notes_id = fields
        .iter()
        .find(|f| f.label.as_deref() == Some("Notes"))
        .expect("Notes")
        .id;
    let list_field = fields
        .iter()
        .find(|f| f.kind == ipc_contract::types::FieldKind::List)
        .expect("list field");
    let list_id = list_field.id;
    let list_option = list_field
        .options
        .get(1)
        .expect("at least 2 list options")
        .value
        .clone();

    for edit in [
        WorkerEdit::SetFieldValue {
            page: 0,
            field: name_id,
            value: "閱讀 Reading".to_owned(),
        },
        WorkerEdit::SetFieldValue {
            page: 0,
            field: notes_id,
            value: "王小明 John Doe".to_owned(),
        },
        WorkerEdit::SetFieldValue {
            page: 0,
            field: list_id,
            value: list_option.clone(),
        },
    ] {
        let res = host
            .request(|request| WorkerRequest::Edit { request, doc, edit })
            .expect("edit");
        assert!(matches!(res, WorkerResponse::Edited { .. }));
    }

    let (path, file) = new_file("form-appearance-cjk");
    let saved = host.save(doc, &file).expect("save");
    assert!(matches!(saved, WorkerResponse::Saved { .. }));
    drop(file);
    common::check_qpdf(&path);
    continue_from(&mut host, doc, &path);

    let flat_res = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::FlattenForm,
        })
        .expect("flatten");
    assert!(matches!(flat_res, WorkerResponse::Edited { .. }));
    let (flat_path, flat_file) = new_file("form-appearance-cjk-flat");
    let flat_saved = host.save(doc, &flat_file).expect("save flat");
    assert!(matches!(flat_saved, WorkerResponse::Saved { .. }));
    drop(flat_file);
    common::check_qpdf(&flat_path);

    std::fs::remove_file(&path).ok();
    std::fs::remove_file(&flat_path).ok();
}
