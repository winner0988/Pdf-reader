//! Multi-file PDF merge with one bookmark per source, through the real worker in the real sandbox
//! (B5-03, Issue #440, ADR 0032).
#![cfg(windows)]

mod common;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use ipc_contract::limits::{
    MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS, MAX_SOURCE_BYTES, MAX_SOURCES_BYTES,
};
use ipc_contract::types::{ErrorCode, LinkTarget, MergeSourceId, Password};
use ipc_contract::worker::{
    FontData, InsertedTextBox, WorkerErrorCode, WorkerRequest, WorkerResponse,
};
use mupdf::pdf::PdfDocument as MuPdfDocument;
use pdf_worker::engine::{PdfDocument, write_identifier};
use pdf_worker::scan::ScanBudget;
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

fn droid() -> FontData {
    FontData {
        bytes: mupdf_fonts_droid::find_by_name("Droid Sans Fallback", false, false)
            .expect("the bundled font")
            .data
            .to_vec(),
        face: 0,
        name: "Droid Sans Fallback".to_owned(),
    }
}

fn new_output_file(tag: &str) -> (common::TempFileGuard, File) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "pdf-worker-{}-merge-many-{id}-{tag}.pdf",
        std::process::id()
    ));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create output file");
    (common::TempFileGuard(path), file)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn expand_qdf(pdf_bytes: &[u8], tag: &str) -> Vec<u8> {
    let qpdf = common::find_qpdf().expect("qpdf");
    let input = common::temp_pdf(&format!("{tag}-in"), pdf_bytes);
    let output = common::temp_pdf(&format!("{tag}-qdf"), b"");
    let status = Command::new(qpdf)
        .arg("--qdf")
        .arg("--object-streams=disable")
        .arg(&*input)
        .arg(&*output)
        .output()
        .expect("run qpdf --qdf");
    assert!(
        status.status.success(),
        "qpdf --qdf failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    std::fs::read(&*output).expect("read expanded qdf")
}

fn pdf_string(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)");
    format!("({escaped})")
}

fn utf16_hex(text: &str) -> String {
    let units: String = text
        .encode_utf16()
        .map(|unit| format!("{unit:04X}"))
        .collect();
    format!("<FEFF{units}>")
}

struct OutlineSpec<'a> {
    title_pdf: String,
    depth: usize,
    page: Option<usize>,
    extra: &'a str,
}

fn build_pdf_with_outline(
    page_texts: &[&str],
    entries: &[OutlineSpec<'_>],
    catalog_extra: &str,
    page_extra: &str,
) -> Vec<u8> {
    let pages = page_texts.len();
    assert!(pages > 0);
    let mut objects: Vec<String> = Vec::new();
    let reserve = |objs: &mut Vec<String>| -> usize {
        objs.push(String::new());
        objs.len()
    };

    let catalog = reserve(&mut objects);
    let pages_root = reserve(&mut objects);
    let font = reserve(&mut objects);
    objects[font - 1] =
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_owned();

    let mut page_nums = Vec::with_capacity(pages);
    for _ in 0..pages {
        page_nums.push(reserve(&mut objects));
    }
    for (idx, text) in page_texts.iter().enumerate() {
        let ops = format!("BT /F1 24 Tf 72 720 Td {} Tj ET\n", pdf_string(text));
        let stream_num = reserve(&mut objects);
        objects[stream_num - 1] = format!("<< /Length {} >>\nstream\n{ops}\nendstream", ops.len());
        objects[page_nums[idx] - 1] = format!(
            "<< /Type /Page /Parent {pages_root} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {font} 0 R >> >> /Contents {stream_num} 0 R{page_extra} >>"
        );
    }

    let kids: Vec<String> = page_nums.iter().map(|n| format!("{n} 0 R")).collect();
    objects[pages_root - 1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {pages} >>",
        kids.join(" ")
    );

    let outlines_ref = if entries.is_empty() {
        String::new()
    } else {
        let root = reserve(&mut objects);
        let nums: Vec<usize> = (0..entries.len()).map(|_| reserve(&mut objects)).collect();
        let mut parents: Vec<usize> = Vec::new();
        let mut children: std::collections::HashMap<usize, Vec<usize>> =
            std::collections::HashMap::new();
        children.insert(root, Vec::new());

        for (i, entry) in entries.iter().enumerate() {
            parents.truncate(entry.depth);
            let parent = parents.last().map_or(root, |&p| nums[p]);
            children.entry(parent).or_default().push(i);
            parents.push(i);
        }

        for (&parent, kids_idx) in &children {
            for (k, &i) in kids_idx.iter().enumerate() {
                let entry = &entries[i];
                let mut dict = format!("<< /Title {} /Parent {parent} 0 R", entry.title_pdf);
                if k > 0 {
                    dict.push_str(&format!(" /Prev {} 0 R", nums[kids_idx[k - 1]]));
                }
                if k + 1 < kids_idx.len() {
                    dict.push_str(&format!(" /Next {} 0 R", nums[kids_idx[k + 1]]));
                }
                if let Some(own) = children.get(&nums[i])
                    && !own.is_empty()
                {
                    dict.push_str(&format!(
                        " /First {} 0 R /Last {} 0 R /Count {}",
                        nums[own[0]],
                        nums[own[own.len() - 1]],
                        own.len()
                    ));
                }
                if let Some(page) = entry.page {
                    dict.push_str(&format!(" /Dest [{} 0 R /Fit]", page_nums[page]));
                }
                if !entry.extra.is_empty() {
                    dict.push(' ');
                    dict.push_str(entry.extra);
                }
                dict.push_str(" >>");
                objects[nums[i] - 1] = dict;
            }
        }
        let top = &children[&root];
        objects[root - 1] = format!(
            "<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {} >>",
            nums[top[0]],
            nums[top[top.len() - 1]],
            top.len()
        );
        format!(" /Outlines {root} 0 R")
    };

    objects[catalog - 1] =
        format!("<< /Type /Catalog /Pages {pages_root} 0 R{outlines_ref}{catalog_extra} >>");
    common::build_pdf(&objects)
}

fn nested_chain_pdf(count: usize) -> Vec<u8> {
    let entries: Vec<OutlineSpec<'_>> = (0..count)
        .map(|depth| OutlineSpec {
            title_pdf: pdf_string(&format!("Level {depth}")),
            depth,
            page: Some(0),
            extra: "",
        })
        .collect();
    build_pdf_with_outline(&["Nested outline page"], &entries, "", "")
}

fn flat_items_pdf(prefix: &str, count: usize) -> Vec<u8> {
    let entries: Vec<OutlineSpec<'_>> = (0..count)
        .map(|i| OutlineSpec {
            title_pdf: pdf_string(&format!("{prefix}-{i}")),
            depth: 0,
            page: Some(0),
            extra: "",
        })
        .collect();
    build_pdf_with_outline(&["Flat outline page"], &entries, "", "")
}

/// Checks `/Outlines` links and asserts every item with children is collapsed (`/Count < 0`) and
/// carries none of `/A`, `/C`, `/F`, or `/SE`.
fn assert_collapsed_outline_links(pdf_bytes: &[u8], expected_root_count: Option<i32>) {
    let doc = MuPdfDocument::from_bytes(pdf_bytes).expect("open mupdf");
    let catalog = doc.catalog().expect("catalog");
    let root = catalog.get_dict("Outlines").expect("Outlines");
    let Some(root) = root else {
        assert_eq!(expected_root_count, None);
        return;
    };
    let root_count = root
        .get_dict("Count")
        .expect("root count")
        .map(|c| c.as_int().expect("int"));
    assert_eq!(root_count, expected_root_count);

    fn walk_under(parent: &mupdf::pdf::PdfObject) -> i32 {
        let parent_num = parent.as_indirect().expect("indirect");
        let mut children = Vec::new();
        let mut visible_count = 0;
        let mut curr = parent.get_dict("First").expect("First");
        while let Some(item) = curr {
            let num = item.as_indirect().expect("item indirect");
            assert_eq!(
                item.get_dict("Parent")
                    .expect("Parent")
                    .expect("has Parent")
                    .as_indirect()
                    .expect("parent indirect"),
                parent_num
            );
            assert_eq!(
                item.get_dict("Prev")
                    .expect("Prev")
                    .map(|p| p.as_indirect().expect("prev indirect")),
                children.last().copied()
            );
            for forbidden in ["A", "C", "F", "SE"] {
                assert!(
                    item.get_dict(forbidden).expect(forbidden).is_none(),
                    "outline item {num} unexpectedly has /{forbidden}"
                );
            }
            let under = walk_under(&item);
            let count = item
                .get_dict("Count")
                .expect("Count")
                .map(|c| c.as_int().expect("int"));
            if item.get_dict("First").expect("First").is_some() {
                assert_eq!(count, Some(-under));
            } else {
                assert_eq!(count, None);
            }
            visible_count += 1;
            children.push(num);
            curr = item.get_dict("Next").expect("Next");
        }
        assert_eq!(
            parent
                .get_dict("Last")
                .expect("Last")
                .map(|l| l.as_indirect().expect("last indirect")),
            children.last().copied()
        );
        visible_count
    }

    let top_visible = walk_under(&root);
    assert_eq!(Some(top_visible), expected_root_count);
}

fn add_file(
    host: &mut WorkerHost,
    id: u32,
    path: &Path,
    password: Option<&str>,
) -> Result<WorkerResponse, HostError> {
    let file = File::open(path).expect("open source file");
    host.merge_add_source(
        MergeSourceId(id),
        &file,
        password.map(|p| Password::new(p.to_owned())),
    )
}

fn run_merge(
    host: &mut WorkerHost,
    ids: &[u32],
    titles: Option<&[&str]>,
    identifier: Option<[u8; 16]>,
    tag: &str,
) -> (common::TempFileGuard, Vec<u8>, u32) {
    let mut last_pages = 0;
    for (idx, &id) in ids.iter().enumerate() {
        let resp = host
            .merge_append(MergeSourceId(id), idx == 0, Vec::new())
            .expect("merge_append");
        let WorkerResponse::MergeAppended { pages, .. } = resp else {
            panic!("expected MergeAppended, got {resp:?}");
        };
        last_pages = pages;
    }
    let (guard, out_file) = new_output_file(tag);
    let titles_owned = titles.map(|slice| slice.iter().map(|s| (*s).to_owned()).collect());
    let resp = host
        .merge_write(
            titles_owned,
            "（沒有標題）".to_owned(),
            identifier,
            &out_file,
        )
        .expect("merge_write");
    drop(out_file);
    let WorkerResponse::MergeWritten { bytes, pages, .. } = resp else {
        panic!("expected MergeWritten, got {resp:?}");
    };
    assert_eq!(pages, last_pages);
    let written = std::fs::read(&*guard).expect("read written pdf");
    assert_eq!(written.len() as u64, bytes);
    common::check_qpdf(&guard);
    (guard, written, pages)
}

fn page_text_joined(doc: &PdfDocument, page: u32) -> String {
    doc.page_text(page, 10_000)
        .expect("page_text")
        .lines
        .into_iter()
        .map(|l| l.text)
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_outline_via_worker(host: &mut WorkerHost, path: &Path) -> Vec<(String, u16, Option<u32>)> {
    let (doc, resp) = host.open(path).expect("open merged");
    assert!(matches!(resp, WorkerResponse::Opened { .. }));
    let outline_resp = host
        .request(|request| WorkerRequest::GetOutline { request, doc })
        .expect("get outline");
    let WorkerResponse::Outline { outline, .. } = outline_resp else {
        panic!("expected Outline, got {outline_resp:?}");
    };
    assert!(!outline.truncated);
    let items = outline
        .items
        .into_iter()
        .map(|item| {
            let page = match item.target {
                Some(LinkTarget::Page { page_index, .. }) => Some(page_index),
                None => None,
                other => panic!("unexpected non-page outline target: {other:?}"),
            };
            (item.title, item.depth, page)
        })
        .collect();
    let _ = host.notify(&WorkerRequest::Close { doc });
    items
}

#[test]
fn three_sources_page_order_bookmarks_custom_titles_and_without_source_bookmarks() {
    let source_2_bytes = build_pdf_with_outline(
        &["Source 2 Page 1", "Source 2 Page 2"],
        &[
            OutlineSpec {
                title_pdf: pdf_string("Part A"),
                depth: 0,
                page: Some(0),
                extra: "",
            },
            OutlineSpec {
                title_pdf: utf16_hex("中文子節"),
                depth: 1,
                page: Some(1),
                extra: "",
            },
        ],
        "",
        "",
    );
    let source_3_bytes = build_pdf_with_outline(
        &["Source 3 Page 1", "Source 3 Page 2", "Source 3 Page 3"],
        &[
            OutlineSpec {
                title_pdf: pdf_string("Appendix I"),
                depth: 0,
                page: Some(0),
                extra: "",
            },
            OutlineSpec {
                title_pdf: pdf_string("Appendix II"),
                depth: 0,
                page: Some(2),
                extra: "",
            },
        ],
        "",
        "",
    );
    let s2 = common::temp_pdf("merge-s2", &source_2_bytes);
    let s3 = common::temp_pdf("merge-s3", &source_3_bytes);

    let mut host = host();
    let r1 = add_file(&mut host, 1, &corpus("benign/outline-3-levels.pdf"), None).expect("add s1");
    let WorkerResponse::MergeSourceAdded {
        pages: p1,
        outline_items: oi1,
        outline_max_depth: od1,
        outline_truncated: ot1,
        encrypted: e1,
        signed: sig1,
        has_identifier: id1,
        has_layers: l1,
        ..
    } = r1
    else {
        panic!("{r1:?}");
    };
    assert_eq!(
        (p1, oi1, od1, ot1, e1, sig1, id1, l1),
        (6, 6, 2, false, false, false, false, false)
    );

    let r2 = add_file(&mut host, 2, &s2, None).expect("add s2");
    assert!(matches!(
        r2,
        WorkerResponse::MergeSourceAdded {
            pages: 2,
            outline_items: 2,
            outline_max_depth: 1,
            outline_truncated: false,
            ..
        }
    ));
    let r3 = add_file(&mut host, 3, &s3, None).expect("add s3");
    assert!(matches!(
        r3,
        WorkerResponse::MergeSourceAdded {
            pages: 3,
            outline_items: 2,
            outline_max_depth: 0,
            outline_truncated: false,
            ..
        }
    ));

    // Merge with per-source bookmarks and custom titles.
    let (out_with, bytes_with, total_pages) = run_merge(
        &mut host,
        &[1, 2, 3],
        Some(&["第一份自訂標題", "第二份", "第三份"]),
        None,
        "three-with",
    );
    assert_eq!(total_pages, 11);
    assert!(!contains(&bytes_with, b"/Info") && !contains(&bytes_with, b"/Producer"));
    assert_collapsed_outline_links(&bytes_with, Some(3));

    let outline_with = read_outline_via_worker(&mut host, &out_with);
    assert_eq!(
        outline_with,
        vec![
            ("第一份自訂標題".to_owned(), 0, Some(0)),
            ("Chapter 1".to_owned(), 1, Some(0)),
            ("Section 1.1".to_owned(), 2, Some(1)),
            ("Subsection 1.1.1".to_owned(), 3, Some(2)),
            ("Chapter 2".to_owned(), 1, Some(3)),
            ("Section 2.1".to_owned(), 2, Some(4)),
            ("Appendix".to_owned(), 1, Some(5)),
            ("第二份".to_owned(), 0, Some(6)),
            ("Part A".to_owned(), 1, Some(6)),
            ("中文子節".to_owned(), 2, Some(7)),
            ("第三份".to_owned(), 0, Some(8)),
            ("Appendix I".to_owned(), 1, Some(8)),
            ("Appendix II".to_owned(), 1, Some(10)),
        ]
    );

    // Check page order via text extraction on reopened merged file.
    let reopened = PdfDocument::from_bytes(&bytes_with).expect("reopen merged");
    assert!(page_text_joined(&reopened, 0).contains("Chapter 1"));
    assert!(page_text_joined(&reopened, 6).contains("Source 2 Page 1"));
    assert!(page_text_joined(&reopened, 8).contains("Source 3 Page 1"));
    assert!(page_text_joined(&reopened, 10).contains("Source 3 Page 3"));

    // Merge again in the same worker without per-source bookmarks and in reordered sequence [3, 2, 1].
    let (out_without, bytes_without, total_pages_2) =
        run_merge(&mut host, &[3, 2, 1], None, None, "three-without");
    assert_eq!(total_pages_2, 11);
    assert!(!contains(&bytes_without, b"/Info") && !contains(&bytes_without, b"/Producer"));
    assert_collapsed_outline_links(&bytes_without, Some(6));

    let outline_without = read_outline_via_worker(&mut host, &out_without);
    assert_eq!(
        outline_without,
        vec![
            ("Appendix I".to_owned(), 0, Some(0)),
            ("Appendix II".to_owned(), 0, Some(2)),
            ("Part A".to_owned(), 0, Some(3)),
            ("中文子節".to_owned(), 1, Some(4)),
            ("Chapter 1".to_owned(), 0, Some(5)),
            ("Section 1.1".to_owned(), 1, Some(6)),
            ("Subsection 1.1.1".to_owned(), 2, Some(7)),
            ("Chapter 2".to_owned(), 0, Some(8)),
            ("Section 2.1".to_owned(), 1, Some(9)),
            ("Appendix".to_owned(), 0, Some(10)),
        ]
    );
}

#[test]
fn malicious_outline_actions_are_stripped_completely() {
    let mut host = host();
    add_file(&mut host, 1, &corpus("malicious/outline-actions.pdf"), None).expect("add malicious");
    add_file(&mut host, 2, &corpus("benign/single-page.pdf"), None).expect("add benign");

    let (out_path, bytes, pages) = run_merge(
        &mut host,
        &[1, 2],
        Some(&["outline-actions", "single-page"]),
        None,
        "malicious-outline",
    );
    assert_eq!(pages, 3);
    assert_collapsed_outline_links(&bytes, Some(2));

    let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
    let scan = reopened.active_content(ScanBudget::default());
    assert!(scan.scan_complete);
    assert!(scan.findings.is_empty(), "{:?}", scan.findings);
    assert!(
        scan.remote_addresses.is_empty(),
        "{:?}",
        scan.remote_addresses
    );

    let outline = read_outline_via_worker(&mut host, &out_path);
    assert_eq!(
        outline,
        vec![
            ("outline-actions".to_owned(), 0, Some(0)),
            ("JS Bookmark".to_owned(), 1, None),
            ("Launch Bookmark".to_owned(), 1, None),
            ("GoToR Bookmark".to_owned(), 1, None),
            ("URI Bookmark".to_owned(), 1, None),
            ("Chained URI Next JS".to_owned(), 1, None),
            ("Chained GoTo Next JS".to_owned(), 1, Some(1)),
            ("Valid Jump".to_owned(), 1, Some(1)),
            ("single-page".to_owned(), 0, Some(2)),
        ]
    );

    let qdf = expand_qdf(&bytes, "merge-many-actions");
    for forbidden in [
        &b"/JS"[..],
        b"/JavaScript",
        b"/Launch",
        b"/GoToR",
        b"/URI",
        b"/OpenAction",
        b"/AA",
        b"/A ",
        b"/A\n",
        b"/A<",
    ] {
        assert!(
            !contains(&qdf, forbidden),
            "expanded QDF unexpectedly contains {}",
            String::from_utf8_lossy(forbidden)
        );
    }
}

#[test]
fn cycle_depth_and_item_limits_drop_whole_source_outline_in_order() {
    let mut host = host();

    // 1. Cycle: outline_truncated = true, so its own outline is dropped whole.
    let cycle_resp =
        add_file(&mut host, 1, &corpus("malformed/outline-cycle.pdf"), None).expect("add cycle");
    assert!(matches!(
        cycle_resp,
        WorkerResponse::MergeSourceAdded {
            outline_truncated: true,
            ..
        }
    ));
    add_file(&mut host, 2, &corpus("benign/outline-3-levels.pdf"), None).expect("add 3-levels");

    let (out_cycle, _, _) = run_merge(
        &mut host,
        &[1, 2],
        Some(&["cycle", "three-levels"]),
        None,
        "cycle",
    );
    let items = read_outline_via_worker(&mut host, &out_cycle);
    assert_eq!(items.len(), 1 + 1 + 6);
    assert_eq!(items[0].0, "cycle");
    assert_eq!(items[1].0, "three-levels");

    // 2. Depth 63 vs 64 (0-based depths: 64 levels -> max depth 63, 65 levels -> max depth 64).
    let chain_64 = common::temp_pdf("merge-chain-64", &nested_chain_pdf(64));
    let chain_65 = common::temp_pdf("merge-chain-65", &nested_chain_pdf(65));
    let r64 = add_file(&mut host, 3, &chain_64, None).expect("add 64");
    assert!(matches!(
        r64,
        WorkerResponse::MergeSourceAdded {
            outline_items: 64,
            outline_max_depth: 63,
            outline_truncated: false,
            ..
        }
    ));
    let r65 = add_file(&mut host, 4, &chain_65, None).expect("add 65");
    assert!(matches!(
        r65,
        WorkerResponse::MergeSourceAdded {
            outline_items: 65,
            outline_max_depth: 64,
            outline_truncated: false,
            ..
        }
    ));

    // With per-source bookmark: depth 63 fits (becomes 64); depth 64 drops whole.
    let (out_d_with, _, _) = run_merge(
        &mut host,
        &[3, 4],
        Some(&["chain-64", "chain-65"]),
        None,
        "depth-with",
    );
    let items_d_with = read_outline_via_worker(&mut host, &out_d_with);
    assert_eq!(items_d_with.len(), 1 + 64 + 1);
    assert_eq!(items_d_with[64].1, MAX_OUTLINE_DEPTH);
    assert_eq!(items_d_with[65].0, "chain-65");

    // Without per-source bookmark: depth 64 fits.
    let (out_d_without, _, _) = run_merge(&mut host, &[4, 2], None, None, "depth-without");
    let items_d_without = read_outline_via_worker(&mut host, &out_d_without);
    assert_eq!(items_d_without.len(), 65 + 6);
    assert_eq!(items_d_without[64].1, MAX_OUTLINE_DEPTH);

    // 3. Total item limit (10,000) and order sensitivity.
    let s1 = common::temp_pdf("merge-flat-9989", &flat_items_pdf("s1", 9_989));
    let s2 = common::temp_pdf("merge-flat-7", &flat_items_pdf("s2", 7));
    let s3 = common::temp_pdf("merge-flat-6", &flat_items_pdf("s3", 6));
    add_file(&mut host, 10, &s1, None).expect("add s1");
    add_file(&mut host, 11, &s2, None).expect("add s2");
    add_file(&mut host, 12, &s3, None).expect("add s3");

    let (out_a, _, _) = run_merge(
        &mut host,
        &[10, 11, 12],
        Some(&["s1", "s2", "s3"]),
        None,
        "limit-order-a",
    );
    let items_a = read_outline_via_worker(&mut host, &out_a);
    assert_eq!(items_a.len(), 1 + 9_989 + 1 + 7 + 1);
    assert!(items_a.len() <= MAX_OUTLINE_ITEMS as usize);
    assert!(items_a.iter().any(|i| i.0 == "s2-6"));
    assert!(!items_a.iter().any(|i| i.0 == "s3-0"));

    let (out_b, _, _) = run_merge(
        &mut host,
        &[10, 12, 11],
        Some(&["s1", "s3", "s2"]),
        None,
        "limit-order-b",
    );
    let items_b = read_outline_via_worker(&mut host, &out_b);
    assert_eq!(items_b.len(), 1 + 9_989 + 1 + 6 + 1);
    assert!(items_b.iter().any(|i| i.0 == "s3-5"));
    assert!(!items_b.iter().any(|i| i.0 == "s2-0"));
}

#[test]
fn layers_detection_reports_every_layer_variant_and_output_drops_ocproperties() {
    let mut host = host();
    let with_layers = [
        "benign/layers-hidden.pdf",
        "benign/layers-base-off.pdf",
        "benign/layers-intent-design.pdf",
        "benign/layers-ocmd-ve.pdf",
        "benign/layers-visible.pdf",
    ];
    let mut ids = Vec::new();
    for (idx, sample) in with_layers.iter().enumerate() {
        let id = (idx + 1) as u32;
        let resp = add_file(&mut host, id, &corpus(sample), None).expect(sample);
        let WorkerResponse::MergeSourceAdded { has_layers, .. } = resp else {
            panic!("{resp:?}");
        };
        assert!(has_layers, "{sample} must report has_layers=true");
        ids.push(id);
    }

    for (idx, sample) in ["benign/single-page.pdf", "benign/layers-empty-ocgs.pdf"]
        .iter()
        .enumerate()
    {
        let id = (100 + idx) as u32;
        let resp = add_file(&mut host, id, &corpus(sample), None).expect(sample);
        let WorkerResponse::MergeSourceAdded { has_layers, .. } = resp else {
            panic!("{resp:?}");
        };
        assert!(!has_layers, "{sample} must report has_layers=false");
    }

    let titles: Vec<&str> = with_layers.iter().copied().collect();
    let (_, bytes, pages) = run_merge(&mut host, &ids, Some(&titles), None, "layers");
    assert_eq!(pages, with_layers.len() as u32);
    let qdf = expand_qdf(&bytes, "merge-many-layers");
    assert!(!contains(&qdf, b"/OCProperties"));
    let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
    assert!(!reopened.has_layers());
}

#[test]
fn encrypted_restricted_and_signed_sources_follow_permission_and_warning_rules() {
    let mut host = host();

    // Missing password -> Encrypted; wrong password -> WrongPassword; right password -> ok & encrypted=true.
    let enc_path = corpus("benign/encrypted-aes256.pdf");
    let err_none = add_file(&mut host, 1, &enc_path, None).unwrap_err();
    assert!(matches!(
        err_none,
        HostError::Worker(ref e) if e.code == WorkerErrorCode::Encrypted
    ));
    let err_wrong = add_file(&mut host, 1, &enc_path, Some("wrong")).unwrap_err();
    assert!(matches!(
        err_wrong,
        HostError::Worker(ref e) if e.code == WorkerErrorCode::WrongPassword
    ));
    let ok_enc = add_file(&mut host, 1, &enc_path, Some("user")).expect("open with user password");
    assert!(matches!(
        ok_enc,
        WorkerResponse::MergeSourceAdded {
            encrypted: true,
            ..
        }
    ));

    // Author forbids extracting pages without an open password: refused with NotAllowed.
    let no_copy = corpus("benign/restricted-no-copy-no-print.pdf");
    let err_restricted = add_file(&mut host, 2, &no_copy, None).unwrap_err();
    assert_eq!(err_restricted.code(), ErrorCode::NotAllowed);

    // Author forbids extracting pages with open password: user password refused, owner password lifts it.
    let open_restricted = corpus("benign/restricted-open-password.pdf");
    let err_user_restricted = add_file(&mut host, 2, &open_restricted, Some("user")).unwrap_err();
    assert_eq!(err_user_restricted.code(), ErrorCode::NotAllowed);
    let ok_open_owner = add_file(&mut host, 2, &open_restricted, Some("owner")).expect("owner");
    assert!(matches!(
        ok_open_owner,
        WorkerResponse::MergeSourceAdded {
            encrypted: true,
            ..
        }
    ));

    // Signed source reports signed=true; merged output is unencrypted and unsigned.
    let signed_resp =
        add_file(&mut host, 3, &corpus("benign/signed.pdf"), None).expect("add signed");
    assert!(matches!(
        signed_resp,
        WorkerResponse::MergeSourceAdded { signed: true, .. }
    ));

    let (_, bytes, pages) = run_merge(
        &mut host,
        &[1, 2, 3],
        Some(&["enc", "open-restricted", "signed"]),
        None,
        "enc-signed",
    );
    assert_eq!(pages, 3);
    let reopened = PdfDocument::from_bytes(&bytes).expect("reopen unencrypted");
    assert!(!reopened.is_encrypted());
    assert!(!reopened.is_signed());
}

#[test]
fn sensitive_source_flag_and_new_identifier_on_write() {
    let source_id: [u8; 16] = [0x11; 16];
    let merged_id: [u8; 16] = [0xaa; 16];
    let original = std::fs::read(corpus("benign/single-page.pdf")).expect("read");
    let mut marked_bytes = Vec::new();
    write_identifier(&original, None, Some(&source_id), &mut marked_bytes).expect("mark");
    let marked_file = common::temp_pdf("merge-sensitive-src", &marked_bytes);

    let mut host = host();
    let r1 = add_file(&mut host, 1, &marked_file, None).expect("add sensitive");
    assert!(matches!(
        r1,
        WorkerResponse::MergeSourceAdded {
            has_identifier: true,
            ..
        }
    ));
    let r2 = add_file(&mut host, 2, &corpus("benign/single-page.pdf"), None).expect("add plain");
    assert!(matches!(
        r2,
        WorkerResponse::MergeSourceAdded {
            has_identifier: false,
            ..
        }
    ));

    // Checked: merged file gets the NEW identifier in /Info, and no other /Info keys.
    let (_, bytes_marked, _) = run_merge(
        &mut host,
        &[1, 2],
        Some(&["sensitive", "plain"]),
        Some(merged_id),
        "sensitive-on",
    );
    let reopened_marked = PdfDocument::from_bytes(&bytes_marked).expect("reopen marked");
    assert_eq!(reopened_marked.identifier(), Some(merged_id));
    assert_ne!(reopened_marked.identifier(), Some(source_id));
    let raw_doc = MuPdfDocument::from_bytes(&bytes_marked).expect("mupdf");
    let info = raw_doc
        .trailer()
        .unwrap()
        .get_dict("Info")
        .unwrap()
        .expect("Info dict present for sensitive file");
    assert!(info.get_dict("PdfReaderDocumentId").unwrap().is_some());
    for forbidden_key in [
        "Title",
        "Author",
        "Subject",
        "Keywords",
        "Creator",
        "Producer",
        "CreationDate",
        "ModDate",
    ] {
        assert!(
            info.get_dict(forbidden_key).unwrap().is_none(),
            "Info unexpectedly contains /{forbidden_key}"
        );
    }
    let qdf_marked = expand_qdf(&bytes_marked, "merge-many-sensitive-marked");
    assert!(!contains(&qdf_marked, b"/Producer"));
    assert!(!contains(&qdf_marked, b"/Metadata"));

    // Unchecked: merged file has NO /Info at all.
    let (_, bytes_unmarked, _) = run_merge(
        &mut host,
        &[1, 2],
        Some(&["sensitive", "plain"]),
        None,
        "sensitive-off",
    );
    let reopened_unmarked = PdfDocument::from_bytes(&bytes_unmarked).expect("reopen unmarked");
    assert_eq!(reopened_unmarked.identifier(), None);
    assert!(!contains(&bytes_unmarked, b"/Info") && !contains(&bytes_unmarked, b"/Producer"));
}

#[test]
fn annotations_and_text_boxes_are_carried_and_malicious_annotation_action_is_stripped() {
    let mut host = host();
    let resp = add_file(
        &mut host,
        1,
        &corpus("malicious/annotations-action.pdf"),
        None,
    )
    .expect("add annotations-action");
    let WorkerResponse::MergeSourceAdded { text_boxes, .. } = resp else {
        panic!("{resp:?}");
    };
    assert_eq!(text_boxes.len(), 1);
    let stb = &text_boxes[0];

    let prepared_resp = host
        .request(|request| WorkerRequest::PrepareTextBox {
            request,
            font: droid(),
            text: stb.text.clone(),
        })
        .expect("prepare text box");
    let WorkerResponse::TextBoxPrepared { model, .. } = prepared_resp else {
        panic!("{prepared_resp:?}");
    };
    let inserted = vec![InsertedTextBox {
        page: stb.page,
        rect: stb.rect,
        model,
        style: stb.style,
        callout: stb.callout.clone(),
    }];

    add_file(&mut host, 2, &corpus("benign/single-page.pdf"), None).expect("add s2");

    host.merge_append(MergeSourceId(1), true, inserted)
        .expect("append 1");
    host.merge_append(MergeSourceId(2), false, Vec::new())
        .expect("append 2");
    let (guard, out_file) = new_output_file("annotations");
    host.merge_write(
        Some(vec!["annots".to_owned(), "single".to_owned()]),
        "（沒有標題）".to_owned(),
        None,
        &out_file,
    )
    .expect("merge_write");
    drop(out_file);
    common::check_qpdf(&guard);

    let bytes = std::fs::read(&*guard).expect("read");
    let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
    let scan = reopened.active_content(ScanBudget::default());
    assert!(scan.scan_complete);
    assert!(scan.findings.is_empty(), "{:?}", scan.findings);
    let annots = reopened.page_annotations(0).expect("page annotations");
    // 5 clean annotations + 1 highlight (whose malicious /A was stripped) recreated.
    assert!(annots.len() >= 5, "got {} annotations", annots.len());
    assert!(page_text_joined(&reopened, 0).contains("Merged Text Box"));
}

#[test]
fn corrupted_non_pdf_oversized_and_remove_errors_keep_worker_alive() {
    let mut host = host();

    // Non-PDF file -> NotPdf.
    let not_pdf = common::temp_pdf("merge-not-pdf", b"hello world not a pdf");
    let err_not_pdf = add_file(&mut host, 1, &not_pdf, None).unwrap_err();
    assert_eq!(err_not_pdf.code(), ErrorCode::NotPdf);

    // Corrupted PDF -> Corrupted.
    let bad_pdf = common::temp_pdf("merge-corrupt", b"%PDF-1.7\ngarbage truncated");
    let err_corrupt = add_file(&mut host, 1, &bad_pdf, None).unwrap_err();
    assert_eq!(err_corrupt.code(), ErrorCode::Corrupted);

    // Oversized file (> MAX_SOURCE_BYTES) -> TooLarge (checked before sending to worker).
    let huge_path =
        std::env::temp_dir().join(format!("pdf-worker-{}-merge-huge.pdf", std::process::id()));
    {
        let f = File::create(&huge_path).expect("create huge");
        f.set_len(MAX_SOURCE_BYTES as u64 + 1).expect("set_len");
    }
    let _huge_guard = common::TempFileGuard(huge_path.clone());
    let err_huge = add_file(&mut host, 1, &huge_path, None).unwrap_err();
    assert_eq!(err_huge.code(), ErrorCode::TooLarge);

    // Worker is still alive and serves valid sources, removal, and merge!
    add_file(&mut host, 1, &corpus("benign/single-page.pdf"), None).expect("add 1");
    add_file(&mut host, 2, &corpus("benign/single-page.pdf"), None).expect("add 2");

    // Removing unknown id fails cleanly without killing worker.
    let err_rm = host.merge_remove_source(MergeSourceId(999)).unwrap_err();
    assert_eq!(err_rm.code(), ErrorCode::InvalidArgument);

    // Removing id 2 succeeds, then id 2 can be re-added.
    assert!(matches!(
        host.merge_remove_source(MergeSourceId(2))
            .expect("remove 2"),
        WorkerResponse::MergeSourceRemoved { .. }
    ));
    add_file(&mut host, 2, &corpus("benign/multi-page-10.pdf"), None).expect("re-add 2");

    // Total sources byte cap check (just ensure the constant is wired).
    assert_eq!(MAX_SOURCES_BYTES, 128 * 1024 * 1024);

    let (_, _, pages) = run_merge(
        &mut host,
        &[1, 2],
        Some(&["one", "ten"]),
        None,
        "after-errors",
    );
    assert_eq!(pages, 11);
}
