//! ADR 0040 POC item 1 (#855): Reading-order benchmark across six script-generated layouts.
//!
//! Compares three extraction orders on each layout sample:
//! 1. Current order (`TextPageFlags::empty()`, matching `get_page_text` / `docx.rs`).
//! 2. Experimental segmentation (`TextPageFlags::SEGMENT | TextPageFlags::PARAGRAPH_BREAK`).
//! 3. Tagged PDF structure tree (`TextPageFlags::COLLECT_STRUCTURE`).
//!
//! Also verifies what `mupdf::TextPage::blocks()` exposes vs `TextPage::to_json(1.0)` when
//! `SEGMENT` or `COLLECT_STRUCTURE` wraps content in `TextBlockType::Struct` nodes.

use std::path::PathBuf;

use mupdf::Document;
use mupdf::TextPageFlags;
use mupdf::text_page::TextBlockType;
use serde_json::Value;

fn corpus_file(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(rel)
}

#[derive(Debug, Clone)]
struct ExtractedBlock {
    text: String,
    struct_tags: Vec<String>,
}

fn is_wide(c: char) -> bool {
    matches!(
        c,
        '\u{2E80}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE4F}'
            | '\u{FF00}'..='\u{FFEF}'
            | '\u{20000}'..='\u{3FFFF}'
    )
}

/// Joins lines of a block with the same rule as `engine/docx.rs::space_between`:
/// no space between CJK characters or after a line-end hyphen before a lowercase letter.
fn push_joined_line(into: &mut String, line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    if let (Some(last), Some(next)) = (into.chars().last(), trimmed.chars().next()) {
        let need_space = !(last.is_whitespace()
            || next.is_whitespace()
            || is_wide(last)
            || is_wide(next)
            || (last == '-' && next.is_lowercase()));
        if need_space {
            into.push(' ');
        }
    }
    into.push_str(trimmed);
}

/// Walks the JSON emitted by `TextPage::to_json(1.0)` in depth-first order, collecting every text
/// block together with its ancestor PDF/segment structure tags (`std` or `raw`).
fn collect_json_blocks(
    nodes: &[Value],
    tag_stack: &mut Vec<String>,
    out: &mut Vec<ExtractedBlock>,
) {
    for node in nodes {
        match node.get("type").and_then(Value::as_str) {
            Some("structure") => {
                let tag = node
                    .get("raw")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| node.get("std").and_then(Value::as_str))
                    .unwrap_or("Struct")
                    .to_owned();
                tag_stack.push(tag);
                if let Some(contents) = node.get("contents").and_then(Value::as_array) {
                    collect_json_blocks(contents, tag_stack, out);
                }
                tag_stack.pop();
            }
            Some("text") => {
                let mut text = String::new();
                if let Some(lines) = node.get("lines").and_then(Value::as_array) {
                    for line in lines {
                        if let Some(line_text) = line.get("text").and_then(Value::as_str) {
                            push_joined_line(&mut text, line_text);
                        }
                    }
                }
                if !text.is_empty() {
                    out.push(ExtractedBlock {
                        text,
                        struct_tags: tag_stack.clone(),
                    });
                }
            }
            _ => {}
        }
    }
}

fn extract_blocks_via_json(
    bytes: &[u8],
    flags: TextPageFlags,
) -> (Vec<ExtractedBlock>, usize, usize) {
    let doc = Document::from_bytes(bytes, "sample.pdf").expect("open PDF");
    let page = doc.load_page(0).expect("load page 0");
    let text_page = page.to_text_page(flags).expect("to_text_page");

    let mut top_text = 0usize;
    let mut top_struct = 0usize;
    for block in text_page.blocks() {
        match block.r#type() {
            TextBlockType::Text => top_text += 1,
            TextBlockType::Struct => top_struct += 1,
            _ => {}
        }
    }

    let json_str = text_page.to_json(1.0).expect("to_json");
    let parsed: Value = serde_json::from_str(&json_str).expect("valid stext json");
    let mut blocks = Vec::new();
    let mut stack = Vec::new();
    if let Some(root_blocks) = parsed.get("blocks").and_then(Value::as_array) {
        collect_json_blocks(root_blocks, &mut stack, &mut blocks);
    }
    (blocks, top_text, top_struct)
}

/// Extracts blocks using the current `TextPage::blocks()` path (no experimental flags).
fn extract_current_blocks(bytes: &[u8]) -> Vec<ExtractedBlock> {
    let doc = Document::from_bytes(bytes, "sample.pdf").expect("open PDF");
    let page = doc.load_page(0).expect("load page 0");
    let text_page = page
        .to_text_page(TextPageFlags::empty())
        .expect("to_text_page");
    let mut blocks = Vec::new();
    for block in text_page.blocks() {
        if block.r#type() != TextBlockType::Text {
            continue;
        }
        let mut text = String::new();
        for line in block.lines() {
            let line_str: String = line.chars().filter_map(|c| c.char()).collect();
            push_joined_line(&mut text, &line_str);
        }
        if !text.is_empty() {
            blocks.push(ExtractedBlock {
                text,
                struct_tags: Vec::new(),
            });
        }
    }
    blocks
}

struct ExpectedUnit {
    label: &'static str,
    anchors: &'static [&'static str],
}

struct LayoutCase {
    name: &'static str,
    file: &'static str,
    units: &'static [ExpectedUnit],
}

#[derive(Debug)]
struct Score {
    /// Minimum number of block/fragment moves to match the ground-truth logical unit order:
    /// `runs.len() - LIS_strict(runs)`, where `runs` is the sequence of ground-truth unit IDs
    /// encountered across extracted text blocks (with adjacent duplicate IDs collapsed).
    moves: usize,
    /// Number of extracted text blocks that mixed anchors from more than one ground-truth unit.
    mixed_blocks: usize,
    /// Number of extracted text blocks total.
    extracted_blocks: usize,
    /// Ground-truth unit IDs as encountered (consecutive duplicates collapsed).
    runs: Vec<usize>,
    /// Whether every anchor appeared at least once (zero lost text).
    all_anchors_found: bool,
}

/// Length of the longest strictly increasing subsequence of `seq`.
fn lis_strict(seq: &[usize]) -> usize {
    let mut tails: Vec<usize> = Vec::new();
    for &x in seq {
        match tails.binary_search(&x) {
            Ok(_) => {}
            Err(pos) => {
                if pos == tails.len() {
                    tails.push(x);
                } else {
                    tails[pos] = x;
                }
            }
        }
    }
    tails.len()
}

fn score_blocks(blocks: &[ExtractedBlock], units: &[ExpectedUnit]) -> Score {
    let mut anchor_hits: Vec<Vec<bool>> =
        units.iter().map(|u| vec![false; u.anchors.len()]).collect();
    let mut runs: Vec<usize> = Vec::new();
    let mut mixed_blocks = 0usize;

    for block in blocks {
        let mut hits_in_block: Vec<(usize, usize)> = Vec::new();
        for (unit_idx, unit) in units.iter().enumerate() {
            for (anchor_idx, &anchor) in unit.anchors.iter().enumerate() {
                if let Some(byte_pos) = block.text.find(anchor) {
                    anchor_hits[unit_idx][anchor_idx] = true;
                    hits_in_block.push((byte_pos, unit_idx));
                }
            }
        }
        hits_in_block.sort_by_key(|&(pos, _)| pos);
        let distinct_units: std::collections::BTreeSet<usize> =
            hits_in_block.iter().map(|&(_, u)| u).collect();
        if distinct_units.len() > 1 {
            mixed_blocks += 1;
        }
        for (_, unit_idx) in hits_in_block {
            if runs.last().copied() != Some(unit_idx) {
                runs.push(unit_idx);
            }
        }
    }

    let all_anchors_found = anchor_hits.iter().all(|u| u.iter().all(|&hit| hit));
    let lis = lis_strict(&runs);
    let moves = runs.len().saturating_sub(lis);

    Score {
        moves,
        mixed_blocks,
        extracted_blocks: blocks.len(),
        runs,
        all_anchors_found,
    }
}

const CASES: &[LayoutCase] = &[
    LayoutCase {
        name: "雙欄論文 (two-column)",
        file: "benign/layout-two-column.pdf",
        units: &[
            ExpectedUnit {
                label: "Title",
                anchors: &["Two-Column Research Paper"],
            },
            ExpectedUnit {
                label: "L1",
                anchors: &["L1A", "L1B", "L1C"],
            },
            ExpectedUnit {
                label: "L2",
                anchors: &["L2A", "L2B"],
            },
            ExpectedUnit {
                label: "R1",
                anchors: &["R1A", "R1B", "R1C"],
            },
            ExpectedUnit {
                label: "R2",
                anchors: &["R2A", "R2B"],
            },
        ],
    },
    LayoutCase {
        name: "有側欄的頁 (sidebar)",
        file: "benign/layout-sidebar.pdf",
        units: &[
            ExpectedUnit {
                label: "Title",
                anchors: &["Main Article Heading"],
            },
            ExpectedUnit {
                label: "B1",
                anchors: &["B1A", "B1B", "B1C"],
            },
            ExpectedUnit {
                label: "B2",
                anchors: &["B2A", "B2B"],
            },
            ExpectedUnit {
                label: "SidebarHeading",
                anchors: &["SBH"],
            },
            ExpectedUnit {
                label: "SidebarBody",
                anchors: &["S1A", "S1B"],
            },
        ],
    },
    LayoutCase {
        name: "圖說夾在正文 (caption-in-body)",
        file: "benign/layout-caption-in-body.pdf",
        units: &[
            ExpectedUnit {
                label: "Title",
                anchors: &["Report With Embedded Figure"],
            },
            ExpectedUnit {
                label: "P1",
                anchors: &["P1A", "P1B"],
            },
            ExpectedUnit {
                label: "Caption",
                anchors: &["CAP"],
            },
            ExpectedUnit {
                label: "P2",
                anchors: &["P2A", "P2B"],
            },
        ],
    },
    LayoutCase {
        name: "中英混排 (mixed-zh-en)",
        file: "benign/layout-mixed-zh-en.pdf",
        units: &[
            ExpectedUnit {
                label: "Title",
                anchors: &["中英混排文件標題", "Bilingual Layout"],
            },
            ExpectedUnit {
                label: "L1",
                anchors: &["第一段說明離線閱讀與隱私保護。", "Offline PDF processing"],
            },
            ExpectedUnit {
                label: "L2",
                anchors: &["第二段測試段落邊界與區塊順序。", "Paragraph breaks keep"],
            },
            ExpectedUnit {
                label: "R1",
                anchors: &["右欄說明補充資料與驗證方法。", "Right column explains"],
            },
        ],
    },
    LayoutCase {
        name: "直書 (vertical-zh)",
        file: "benign/layout-vertical-zh.pdf",
        units: &[
            ExpectedUnit {
                label: "Col1",
                anchors: &["直書第一段右欄開始"],
            },
            ExpectedUnit {
                label: "Col2",
                anchors: &["直書第一段接續第二行"],
            },
            ExpectedUnit {
                label: "Col3",
                anchors: &["直書第二段由右往左讀"],
            },
            ExpectedUnit {
                label: "Col4",
                anchors: &["直書第二段結尾測試"],
            },
        ],
    },
    LayoutCase {
        name: "有標籤的 PDF (tagged H1/P)",
        file: "benign/layout-tagged-reading-order.pdf",
        units: &[
            ExpectedUnit {
                label: "H1",
                anchors: &["Tagged Document Title"],
            },
            ExpectedUnit {
                label: "P1",
                anchors: &["T1"],
            },
            ExpectedUnit {
                label: "H2",
                anchors: &["Tagged Section Heading"],
            },
            ExpectedUnit {
                label: "P2",
                anchors: &["T2"],
            },
            ExpectedUnit {
                label: "P3",
                anchors: &["T3"],
            },
        ],
    },
];

#[test]
fn reading_order_benchmark_across_six_layouts() {
    let seg_flags =
        TextPageFlags::SEGMENT | TextPageFlags::PARAGRAPH_BREAK | TextPageFlags::PRESERVE_IMAGES;
    let struct_flags = TextPageFlags::COLLECT_STRUCTURE | TextPageFlags::PRESERVE_IMAGES;
    let combined_flags = TextPageFlags::COLLECT_STRUCTURE
        | TextPageFlags::SEGMENT
        | TextPageFlags::PARAGRAPH_BREAK
        | TextPageFlags::PRESERVE_IMAGES;

    println!();
    println!(
        "| 樣本 | 正確區塊數 | 現況搬動次數 (混塊) | SEGMENT+PARAGRAPH_BREAK 搬動次數 (混塊) | COLLECT_STRUCTURE 搬動次數 (混塊) |"
    );
    println!("|---|---:|---:|---:|---:|");

    let mut tagged_struct_score_moves = usize::MAX;
    let mut tagged_saw_h1 = false;
    let mut tagged_saw_p = false;
    let mut two_col_current_moves = 0usize;
    let mut two_col_seg_moves = usize::MAX;

    for case in CASES {
        let bytes = std::fs::read(corpus_file(case.file))
            .unwrap_or_else(|e| panic!("missing corpus sample {}: {e}", case.file));

        let current_blocks = extract_current_blocks(&bytes);
        let (seg_blocks, seg_top_text, seg_top_struct) = extract_blocks_via_json(&bytes, seg_flags);
        let (struct_blocks, struct_top_text, struct_top_struct) =
            extract_blocks_via_json(&bytes, struct_flags);

        let s_cur = score_blocks(&current_blocks, case.units);
        let s_seg = score_blocks(&seg_blocks, case.units);
        let s_str = score_blocks(&struct_blocks, case.units);

        assert!(
            s_cur.all_anchors_found,
            "{}: current missed anchors: {current_blocks:#?}",
            case.file
        );
        assert!(
            s_seg.all_anchors_found,
            "{}: SEGMENT+PARAGRAPH_BREAK missed anchors: {seg_blocks:#?}",
            case.file
        );
        assert!(
            s_str.all_anchors_found,
            "{}: COLLECT_STRUCTURE missed anchors: {struct_blocks:#?}",
            case.file
        );

        println!(
            "| {} | {} | {} ({}) | {} ({}) [top: {}T/{}S] | {} ({}) [top: {}T/{}S] |",
            case.name,
            case.units.len(),
            s_cur.moves,
            s_cur.mixed_blocks,
            s_seg.moves,
            s_seg.mixed_blocks,
            seg_top_text,
            seg_top_struct,
            s_str.moves,
            s_str.mixed_blocks,
            struct_top_text,
            struct_top_struct,
        );
        let labels: Vec<&str> = case.units.iter().map(|u| u.label).collect();
        println!(
            "  detail {} expected={:?}: cur={:?} ({} blk) seg={:?} ({} blk) str={:?} ({} blk)",
            case.file,
            labels,
            s_cur.runs,
            s_cur.extracted_blocks,
            s_seg.runs,
            s_seg.extracted_blocks,
            s_str.runs,
            s_str.extracted_blocks,
        );

        if case.file == "benign/layout-two-column.pdf" {
            two_col_current_moves = s_cur.moves;
            two_col_seg_moves = s_seg.moves;
        }
        if case.file == "benign/layout-tagged-reading-order.pdf" {
            tagged_struct_score_moves = s_str.moves;
            tagged_saw_h1 = struct_blocks
                .iter()
                .any(|b| b.struct_tags.iter().any(|t| t == "H1"));
            tagged_saw_p = struct_blocks
                .iter()
                .any(|b| b.struct_tags.iter().any(|t| t == "P"));
            // Demonstrate that top-level `TextPage::blocks()` sees only Struct wrappers, not Text.
            assert_eq!(struct_top_text, 0, "tagged blocks live inside Struct nodes");
            assert!(
                struct_top_struct > 0,
                "tagged PDF produces top-level Struct"
            );
        }
    }

    assert!(
        two_col_seg_moves < two_col_current_moves,
        "SEGMENT+PARAGRAPH_BREAK should improve two-column order ({two_col_seg_moves} vs {two_col_current_moves})"
    );
    assert_eq!(
        tagged_struct_score_moves, 0,
        "COLLECT_STRUCTURE should restore exact reading order on tagged PDF"
    );
    assert!(
        tagged_saw_h1 && tagged_saw_p,
        "structure tree should report H1 and P tags"
    );

    // Verify that enabling COLLECT_STRUCTURE + SEGMENT + PARAGRAPH_BREAK together preserves
    // the structure-tree order on tagged PDFs (MuPDF skips segmentation when Struct is present).
    let tagged_bytes =
        std::fs::read(corpus_file("benign/layout-tagged-reading-order.pdf")).expect("tagged pdf");
    let (combined_blocks, _, _) = extract_blocks_via_json(&tagged_bytes, combined_flags);
    let combined_score = score_blocks(&combined_blocks, CASES[5].units);
    assert_eq!(
        combined_score.moves, 0,
        "combined COLLECT_STRUCTURE | SEGMENT | PARAGRAPH_BREAK should keep tagged order"
    );

    // Verify vertical sample genuinely uses MuPDF vertical writing mode (wmode == 1).
    let vert_bytes =
        std::fs::read(corpus_file("benign/layout-vertical-zh.pdf")).expect("vertical pdf");
    let vert_doc = Document::from_bytes(&vert_bytes, "vert.pdf").expect("open vertical");
    let vert_page = vert_doc.load_page(0).expect("load page 0");
    let vert_tp = vert_page
        .to_text_page(TextPageFlags::empty())
        .expect("to_text_page");
    let mut vert_lines = 0usize;
    for block in vert_tp.blocks() {
        for line in block.lines() {
            if line.wmode() == mupdf::WriteMode::Vertical {
                vert_lines += 1;
            }
        }
    }
    assert!(
        vert_lines >= 4,
        "vertical layout sample should have vertical wmode lines, got {vert_lines}"
    );
}
