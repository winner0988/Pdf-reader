//! An Excel workbook of the tables of some pages (#964), through the real worker in the real
//! sandbox: it writes through a write-only handle to a file the main process created, or not at all.
#![cfg(windows)]

mod common;

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use ipc_contract::types::DocumentId;
use ipc_contract::worker::{SheetNames, WorkerErrorCode, WorkerResponse};
use worker_host::{HostConfig, HostError, WorkerHost};

fn open(host: &mut WorkerHost, name: &str) -> DocumentId {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus/benign")
        .join(name);
    match host.open(&path).expect("open") {
        (doc, WorkerResponse::Opened { .. }) => doc,
        other => panic!("{other:?}"),
    }
}

fn names(before: &str, after: &str) -> SheetNames {
    SheetNames {
        before: before.to_owned(),
        after: after.to_owned(),
    }
}

/// A new, empty file to write into, as the main process creates it.
fn new_file(name: &str) -> (PathBuf, File) {
    let path = std::env::temp_dir().join(format!("pdf-worker-{}-{name}.xlsx", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create");
    (path, file)
}

fn has(bytes: &[u8], needle: &str) -> bool {
    bytes
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn the_worker_writes_the_tables_through_its_handle_and_says_when_there_is_none() {
    let mut host = WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    );
    let tables = open(&mut host, "docx-bordered-table.pdf");
    let words = open(&mut host, "mixed-text-zh-en.pdf");

    let export = |host: &mut WorkerHost, name: &str| {
        let (path, file) = new_file(name);
        let response = host
            .export_xlsx(tables, &[1, 0], &names("第 ", " 頁"), &file)
            .expect("exported");
        drop(file);
        let WorkerResponse::Saved {
            bytes, incremental, ..
        } = response
        else {
            panic!("{response:?}");
        };
        let written = std::fs::read(&path).expect("read");
        let _ = std::fs::remove_file(path);
        assert!(!incremental);
        assert_eq!(written.len() as u64, bytes);
        written
    };
    let first = export(&mut host, "tables");
    assert_eq!(&first[..4], b"PK\x03\x04");
    for text in [
        "xl/worksheets/sheet2.xml",
        "第 2 頁",
        "Total Approved Budget",
        "<mergeCell ref=\"A5:C5\"/>",
    ] {
        assert!(has(&first, text), "{text}");
    }
    assert!(!has(&first, "<f>") && !has(&first, "docProps"));

    // What cannot be exported is an error that says which, and nothing is written.
    for (doc, pages, code) in [
        (words, &[0][..], WorkerErrorCode::NoTables),
        (tables, &[][..], WorkerErrorCode::InvalidRequest),
        (tables, &[0, 0][..], WorkerErrorCode::InvalidRequest),
        (tables, &[7][..], WorkerErrorCode::PageOutOfRange),
    ] {
        let (path, file) = new_file("none");
        match host.export_xlsx(doc, pages, &names("Page ", ""), &file) {
            Err(HostError::Worker(error)) => assert_eq!(error.code, code, "{pages:?}"),
            other => panic!("{pages:?}: {other:?}"),
        }
        assert_eq!(file.metadata().expect("metadata").len(), 0);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    // Nor with a name Excel would refuse.
    let (path, file) = new_file("name");
    match host.export_xlsx(tables, &[0], &names("a/b", ""), &file) {
        Err(HostError::Worker(error)) => assert_eq!(error.code, WorkerErrorCode::InvalidRequest),
        other => panic!("{other:?}"),
    }
    assert_eq!(file.metadata().expect("metadata").len(), 0);
    drop(file);
    let _ = std::fs::remove_file(path);

    // The worker goes on, and the same pages are the same bytes.
    assert!(export(&mut host, "again") == first);
}
