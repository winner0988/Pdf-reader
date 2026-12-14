//! ADR 0040 POC item 2 (#855): Table detection (`TABLE_HUNT`) and fork safe API inspection.
//!
//! Pure safe Rust (no `unsafe`, no `mupdf_sys`, no fork edits). Evaluates:
//! 1. Whether `TextPageFlags::TABLE_HUNT` (alone, with `SEGMENT`, and with `COLLECT_VECTORS`)
//!    detects the 4x3 bordered table (`benign/table-bordered.pdf`) and 4x3 borderless table
//!    (`benign/table-borderless.pdf`), and whether it false-positives on a two-column paper.
//! 2. Whether the fork's safe `TextBlock` API exposes `Grid` cell coordinates/flags or `Struct`
//!    children (it does not: `TextBlock` only exposes `type`, `bounds`, `lines`, `ctm`, `image`;
//!    the grid geometry is only observable safely via `TextPage::to_json`).

use std::path::PathBuf;

use mupdf::text_page::TextBlockType;
use mupdf::{Document, TextPageFlags};
use serde_json::Value;

fn corpus_file(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(rel)
}

#[derive(Debug, Clone)]
struct JsonGrid {
    w: usize,
    h: usize,
    xpos: Vec<f64>,
    ypos: Vec<f64>,
}

#[derive(Debug, Clone)]
struct JsonLine {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    text: String,
}

fn collect_grids_and_lines(nodes: &[Value], grids: &mut Vec<JsonGrid>, lines: &mut Vec<JsonLine>) {
    for node in nodes {
        match node.get("type").and_then(Value::as_str) {
            Some("structure") => {
                if let Some(contents) = node.get("contents").and_then(Value::as_array) {
                    collect_grids_and_lines(contents, grids, lines);
                }
            }
            Some("grid") => {
                let xpos: Vec<f64> = node
                    .get("xpos")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default();
                let ypos: Vec<f64> = node
                    .get("ypos")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default();
                let w = node
                    .get("w")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or_else(|| xpos.len().saturating_sub(1));
                let h = node
                    .get("h")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or_else(|| ypos.len().saturating_sub(1));
                grids.push(JsonGrid { w, h, xpos, ypos });
            }
            Some("text") => {
                if let Some(arr) = node.get("lines").and_then(Value::as_array) {
                    for line in arr {
                        let Some(text) = line.get("text").and_then(Value::as_str) else {
                            continue;
                        };
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let bbox = line.get("bbox");
                        let x = bbox
                            .and_then(|b| b.get("x"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        let y = bbox
                            .and_then(|b| b.get("y"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        let w = bbox
                            .and_then(|b| b.get("w"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        let h = bbox
                            .and_then(|b| b.get("h"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                        lines.push(JsonLine {
                            x,
                            y,
                            w,
                            h,
                            text: trimmed.to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

/// Maps extracted lines into a detected grid's `(row, col)` cells by line center point.
fn map_lines_to_grid(grid: &JsonGrid, lines: &[JsonLine]) -> Vec<Vec<String>> {
    if grid.xpos.len() < 2 || grid.ypos.len() < 2 {
        return Vec::new();
    }
    let rows = grid.ypos.len() - 1;
    let cols = grid.xpos.len() - 1;
    let mut table = vec![vec![String::new(); cols]; rows];
    for line in lines {
        let cx = line.x + line.w / 2.0;
        let cy = line.y + line.h / 2.0;
        let col = (0..cols).find(|&c| cx >= grid.xpos[c] - 2.0 && cx <= grid.xpos[c + 1] + 2.0);
        let row = (0..rows).find(|&r| cy >= grid.ypos[r] - 2.0 && cy <= grid.ypos[r + 1] + 2.0);
        if let (Some(r), Some(c)) = (row, col) {
            if !table[r][c].is_empty() {
                table[r][c].push(' ');
            }
            table[r][c].push_str(&line.text);
        }
    }
    table
}

#[test]
fn table_hunt_evaluation_on_bordered_borderless_and_non_table() {
    let flag_sets: &[(&str, TextPageFlags)] = &[
        ("TABLE_HUNT", TextPageFlags::TABLE_HUNT),
        (
            "SEGMENT | TABLE_HUNT",
            TextPageFlags::SEGMENT | TextPageFlags::TABLE_HUNT,
        ),
        (
            "SEGMENT | COLLECT_VECTORS | TABLE_HUNT",
            TextPageFlags::SEGMENT | TextPageFlags::COLLECT_VECTORS | TextPageFlags::TABLE_HUNT,
        ),
        (
            "SEGMENT | PARAGRAPH_BREAK | COLLECT_VECTORS | TABLE_HUNT",
            TextPageFlags::SEGMENT
                | TextPageFlags::PARAGRAPH_BREAK
                | TextPageFlags::COLLECT_VECTORS
                | TextPageFlags::TABLE_HUNT,
        ),
    ];

    type ExpectedTable = &'static [&'static [&'static str]];
    let samples: &[(&str, &str, Option<ExpectedTable>)] = &[
        (
            "bordered 4x3",
            "benign/table-bordered.pdf",
            Some(&[
                &["Item", "Quarter", "Amount"],
                &["Widget Alpha", "Q1 2026", "1200"],
                &["Widget Beta", "Q2 2026", "3450"],
                &["Widget Gamma", "Q3 2026", "5600"],
            ]),
        ),
        (
            "borderless 4x3",
            "benign/table-borderless.pdf",
            Some(&[
                &["Metric", "Baseline", "Candidate"],
                &["Latency", "42 ms", "19 ms"],
                &["Memory", "128 MB", "96 MB"],
                &["Accuracy", "91 pct", "98 pct"],
            ]),
        ),
        (
            "non-table two-column (false positive check)",
            "benign/layout-two-column.pdf",
            None,
        ),
    ];

    println!();
    println!(
        "| 樣本 | 旗標組合 | 頂層 blocks() (Text/Struct/Grid) | JSON 偵測 Grid 數 | 格線尺寸 (cols x rows) | 儲存格完全相符 |"
    );
    println!("|---|---|---|---:|---|---|");

    let mut bordered_exact_with_vectors = false;
    let mut borderless_exact_any = false;
    let mut two_column_false_positive = false;

    for &(label, rel_path, expected_cells) in samples {
        let bytes = std::fs::read(corpus_file(rel_path)).expect("read sample");
        let doc = Document::from_bytes(&bytes, "sample.pdf").expect("open pdf");
        let page = doc.load_page(0).expect("load page 0");

        for &(flag_name, flags) in flag_sets {
            let text_page = page.to_text_page(flags).expect("to_text_page");
            let (mut top_text, mut top_struct, mut top_grid) = (0usize, 0usize, 0usize);
            for block in text_page.blocks() {
                match block.r#type() {
                    TextBlockType::Text => top_text += 1,
                    TextBlockType::Struct => top_struct += 1,
                    TextBlockType::Grid => {
                        top_grid += 1;
                        // Safe `TextBlock` API returns empty `lines()` for Grid and provides no
                        // accessor for `u.b.xs`, `u.b.ys`, or `u.b.info`.
                        assert_eq!(block.lines().count(), 0);
                    }
                    _ => {}
                }
            }

            let json_str = text_page.to_json(1.0).expect("to_json");
            let parsed: Value = serde_json::from_str(&json_str).expect("valid json");
            let mut grids = Vec::new();
            let mut lines = Vec::new();
            if let Some(root) = parsed.get("blocks").and_then(Value::as_array) {
                collect_grids_and_lines(root, &mut grids, &mut lines);
            }

            let dims = if grids.is_empty() {
                "-".to_owned()
            } else {
                grids
                    .iter()
                    .map(|g| format!("{}x{}", g.w, g.h))
                    .collect::<Vec<_>>()
                    .join(", ")
            };

            let match_desc = match (expected_cells, grids.first()) {
                (Some(expected), Some(grid)) => {
                    let mapped = map_lines_to_grid(grid, &lines);
                    let exact = mapped.len() == expected.len()
                        && mapped.iter().zip(expected.iter()).all(|(got, exp)| {
                            got.len() == exp.len()
                                && got.iter().zip(exp.iter()).all(|(a, b)| a == b)
                        });
                    if exact {
                        if rel_path == "benign/table-bordered.pdf"
                            && flags.contains(TextPageFlags::COLLECT_VECTORS)
                        {
                            bordered_exact_with_vectors = true;
                        }
                        if rel_path == "benign/table-borderless.pdf" {
                            borderless_exact_any = true;
                        }
                        format!(
                            "YES ({}/{} cells)",
                            expected.len() * expected[0].len(),
                            expected.len() * expected[0].len()
                        )
                    } else {
                        format!("NO (mapped={mapped:?})")
                    }
                }
                (Some(_), None) => "NO (0 grids)".to_owned(),
                (None, Some(_)) => {
                    two_column_false_positive = true;
                    "FALSE POSITIVE".to_owned()
                }
                (None, None) => "OK (0 false positives)".to_owned(),
            };

            println!(
                "| {label} | `{flag_name}` | {top_text}T / {top_struct}S / {top_grid}G | {} | {dims} | {match_desc} |",
                grids.len()
            );
        }
    }

    // Reproducible POC item 2 findings:
    assert!(
        bordered_exact_with_vectors,
        "expected bordered 4x3 table to match with SEGMENT | COLLECT_VECTORS | TABLE_HUNT"
    );
    assert!(
        !borderless_exact_any,
        "borderless 4x3 table was expected to miss column 3 in MuPDF 1.28.7 TABLE_HUNT"
    );
    assert!(
        two_column_false_positive,
        "two-column paper triggers a false-positive Grid in MuPDF 1.28.7 TABLE_HUNT"
    );
}
