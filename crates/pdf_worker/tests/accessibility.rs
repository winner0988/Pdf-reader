//! Integration tests for read-only PDF accessibility checks (B8-04, Issue #834).

use std::path::{Path, PathBuf};

use ipc_contract::types::{AccessibilityCheckId, AccessibilityReport, AccessibilityStatus};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{WorkerRequest, WorkerResponse};
use pdf_worker::engine::PdfDocument;
use worker_host::{HostConfig, WorkerHost};

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn find_item(
    report: &AccessibilityReport,
    id: AccessibilityCheckId,
) -> &ipc_contract::types::AccessibilityCheckItem {
    report
        .items
        .iter()
        .find(|item| item.id == id)
        .expect("check item present")
}

#[test]
fn corpus_accessibility_pass_passes_all_ten_checks() {
    let bytes = std::fs::read(corpus("benign/accessibility-pass.pdf")).expect("read pass sample");
    let doc = PdfDocument::from_bytes(&bytes).expect("open pass sample");
    let report = doc.accessibility_check().expect("accessibility check");

    report.validate().expect("report passes IPC validation");
    assert_eq!(report.items.len(), 10);
    for item in &report.items {
        assert_eq!(
            item.status,
            AccessibilityStatus::Pass,
            "expected Pass for {:?}, got {:?}",
            item.id,
            item
        );
        assert_eq!(item.count, 0);
        assert!(item.pages.is_empty());
        assert!(!item.pages_truncated);
    }
}

#[test]
fn corpus_accessibility_fail_fails_all_ten_checks_with_exact_counts_and_pages() {
    let bytes = std::fs::read(corpus("benign/accessibility-fail-restricted.pdf"))
        .expect("read fail sample");
    let doc = PdfDocument::open(&bytes, None).expect("open fail sample without password");
    let report = doc.accessibility_check().expect("accessibility check");

    report.validate().expect("report passes IPC validation");
    assert_eq!(report.items.len(), 10);

    for item in &report.items {
        assert_eq!(
            item.status,
            AccessibilityStatus::Fail,
            "expected Fail for {:?}, got {:?}",
            item.id,
            item
        );
    }

    assert_eq!(find_item(&report, AccessibilityCheckId::Tagged).count, 1);
    assert_eq!(find_item(&report, AccessibilityCheckId::Title).count, 1);
    assert_eq!(find_item(&report, AccessibilityCheckId::Language).count, 1);

    let extract = find_item(&report, AccessibilityCheckId::ExtractableText);
    assert_eq!(extract.count, 1);
    assert_eq!(extract.pages, vec![1]);

    let figure = find_item(&report, AccessibilityCheckId::FigureAltText);
    assert_eq!(figure.count, 1);
    assert_eq!(figure.pages, vec![2]);

    assert_eq!(find_item(&report, AccessibilityCheckId::Bookmarks).count, 1);
    assert_eq!(
        find_item(&report, AccessibilityCheckId::Permissions).count,
        1
    );

    let fields = find_item(&report, AccessibilityCheckId::FormFieldDescriptions);
    assert_eq!(fields.count, 1);
    assert_eq!(fields.pages, vec![0]);

    let tabs = find_item(&report, AccessibilityCheckId::TabOrder);
    assert_eq!(tabs.count, 2);
    assert_eq!(tabs.pages, vec![0, 2]);

    let tables = find_item(&report, AccessibilityCheckId::TableHeaders);
    assert_eq!(tables.count, 1);
    assert_eq!(tables.pages, vec![2]);
}

#[test]
fn sandboxed_worker_handles_check_accessibility_request() {
    let mut host = WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    );

    let (pass_doc, _) = host
        .open(&corpus("benign/accessibility-pass.pdf"))
        .expect("open pass sample");
    let resp = host
        .request(|request| WorkerRequest::CheckAccessibility {
            request,
            doc: pass_doc,
        })
        .expect("check accessibility pass");
    match resp {
        WorkerResponse::AccessibilityReport { report, .. } => {
            assert!(
                report
                    .items
                    .iter()
                    .all(|i| i.status == AccessibilityStatus::Pass)
            );
        }
        other => panic!("expected AccessibilityReport, got {other:?}"),
    }

    let (fail_doc, _) = host
        .open(&corpus("benign/accessibility-fail-restricted.pdf"))
        .expect("open fail sample");
    let resp = host
        .request(|request| WorkerRequest::CheckAccessibility {
            request,
            doc: fail_doc,
        })
        .expect("check accessibility fail");
    match resp {
        WorkerResponse::AccessibilityReport { report, .. } => {
            assert!(
                report
                    .items
                    .iter()
                    .all(|i| i.status == AccessibilityStatus::Fail)
            );
        }
        other => panic!("expected AccessibilityReport, got {other:?}"),
    }
}
