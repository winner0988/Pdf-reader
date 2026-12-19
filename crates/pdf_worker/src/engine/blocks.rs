//! The blocks of a page for a Markdown export (ADR 0040, #855, docs/architecture/markdown-export.md):
//! its text and its pictures in the order MuPDF reads them, as the Word export takes them
//! (`PRESERVE_IMAGES`, none of the experimental layout options), with the lines of each text block
//! joined into one string the way the Word export joins them. The main process writes the
//! Markdown; nothing here is written anywhere.

use std::collections::HashMap;

use ipc_contract::limits::MAX_PAGE_SIDE_PT;
use ipc_contract::text::copy_text_char;
use ipc_contract::types::Rect;
use ipc_contract::worker::PageBlock;
use mupdf::text_page::TextBlockType;
use mupdf::{TextBlock, TextCharFlags, TextPageFlags};

use super::docx::space_between;
use super::{EngineError, PdfDocument};

/// The blocks of one page, and whether some were left out.
#[derive(Debug, Clone, PartialEq)]
pub struct PageBlocks {
    pub blocks: Vec<PageBlock>,
    /// The page had more than `max_blocks` blocks or `max_chars` characters of text: the block
    /// that went over, and every one after it, were left out.
    pub truncated: bool,
}

impl PdfDocument {
    /// The blocks of page `index`: at most `max_blocks` of them, with at most `max_chars`
    /// characters of text together. A block with no letter that shows is left out.
    pub fn page_blocks(
        &self,
        index: u32,
        max_blocks: usize,
        max_chars: usize,
    ) -> Result<PageBlocks, EngineError> {
        let text_page = self
            .load_page(index)?
            .to_text_page(TextPageFlags::PRESERVE_IMAGES)?;
        let mut blocks = Vec::new();
        let mut chars = 0usize;
        let mut truncated = false;
        for block in text_page.blocks() {
            let found = match block.r#type() {
                TextBlockType::Text => text_block(&block),
                TextBlockType::Image => Some(PageBlock::Image {
                    bounds: contract_rect(block.bounds()),
                }),
                _ => None,
            };
            let Some(found) = found else {
                continue;
            };
            if blocks.len() >= max_blocks {
                truncated = true;
                break;
            }
            if let PageBlock::Text { text, .. } = &found {
                chars += text.chars().count();
                if chars > max_chars {
                    truncated = true;
                    break;
                }
            }
            blocks.push(found);
        }
        Ok(PageBlocks { blocks, truncated })
    }
}

/// A text block as one string: its characters as they are copied, a space between two lines
/// unless the Word export would write none, no spaces at either end. Its size is the one most of
/// its letters have (to half a point), and it is bold if most of its letters are. Nothing if it
/// has no letter.
fn text_block(block: &TextBlock) -> Option<PageBlock> {
    let mut text = String::new();
    let mut last: Option<char> = None;
    let mut lines = 0u32;
    let mut letters = 0u32;
    let mut bold_letters = 0u32;
    // Half points to how many letters have that size.
    let mut sizes: HashMap<u32, u32> = HashMap::new();
    for line in block.lines() {
        let mut first_of_line = true;
        let mut has_letter = false;
        for ch in line.chars() {
            let Some(c) = ch.char().and_then(copy_text_char) else {
                continue;
            };
            if first_of_line && last.is_some_and(|last| space_between(last, c)) {
                text.push(' ');
            }
            first_of_line = false;
            text.push(c);
            last = Some(c);
            if c == ' ' {
                continue;
            }
            has_letter = true;
            letters += 1;
            let half_points = (ch.size() * 2.0).round();
            if half_points.is_finite() && half_points >= 1.0 {
                let half_points = half_points.min(2.0 * MAX_PAGE_SIDE_PT) as u32;
                *sizes.entry(half_points).or_default() += 1;
            }
            let bold = ch.font().is_some_and(|font| font.is_bold())
                || ch.flags().contains(TextCharFlags::BOLD);
            if bold {
                bold_letters += 1;
            }
        }
        if has_letter {
            lines += 1;
        }
    }
    if letters == 0 {
        return None;
    }
    // The size most letters have; of two as common, the larger. A block whose letters have no
    // size that makes sense is taken as body text of 12 points.
    let (half_points, size_chars) = sizes
        .into_iter()
        .max_by_key(|&(half_points, count)| (count, half_points))
        .unwrap_or((24, letters));
    Some(PageBlock::Text {
        bounds: contract_rect(block.bounds()),
        text: text.trim_matches(' ').to_owned(),
        lines,
        size: half_points as f32 / 2.0,
        size_chars,
        bold: bold_letters * 2 > letters,
    })
}

/// A rectangle the main process takes: each side a finite number within the largest page.
fn contract_rect(rect: mupdf::Rect) -> Rect {
    let side = |value: f32| {
        if value.is_finite() {
            value.clamp(-MAX_PAGE_SIDE_PT, MAX_PAGE_SIDE_PT)
        } else {
            0.0
        }
    };
    Rect {
        x0: side(rect.x0),
        y0: side(rect.y0),
        x1: side(rect.x1),
        y1: side(rect.y1),
    }
}

#[cfg(test)]
mod tests {
    use ipc_contract::validate::Validate;
    use ipc_contract::worker::WorkerResponse;

    use super::*;
    use crate::engine::docx::tests::pdf_of;

    fn blocks_of(content: &str) -> PageBlocks {
        let pdf = pdf_of(&[(612, 792, content)]);
        PdfDocument::from_bytes(&pdf)
            .expect("open")
            .page_blocks(0, 2_000, 100_000)
            .expect("blocks")
    }

    fn texts(blocks: &PageBlocks) -> Vec<&str> {
        blocks
            .blocks
            .iter()
            .filter_map(|block| match block {
                PageBlock::Text { text, .. } => Some(text.as_str()),
                PageBlock::Image { .. } => None,
            })
            .collect()
    }

    /// The answer the worker would send for `blocks`, as the main process checks it.
    fn check(blocks: &PageBlocks) {
        let response = WorkerResponse::PageBlocks {
            request: ipc_contract::types::RequestId(1),
            page_index: 0,
            blocks: blocks.blocks.clone(),
            truncated: blocks.truncated,
        };
        response.validate().expect("the main process takes it");
    }

    #[test]
    fn a_page_is_its_blocks_in_reading_order_with_their_lines_joined_as_the_word_export_joins_them()
    {
        let blocks = blocks_of(
            "BT /F2 24 Tf 72 720 Td (A heading) Tj ET\n\
BT /F1 12 Tf 14 TL 72 680 Td (First paragraph, line one) Tj T* (line two of the first.) Tj ET\n\
BT /F1 12 Tf 72 600 Td (hyphen-) Tj 0 -14 Td (ated word) Tj ET",
        );
        check(&blocks);
        assert!(!blocks.truncated);
        let texts = texts(&blocks);
        assert_eq!(texts[0], "A heading", "{texts:?}");
        assert_eq!(
            texts[1], "First paragraph, line one line two of the first.",
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|text| text.contains("hyphen-ated word")),
            "{texts:?}"
        );
        let PageBlock::Text {
            size,
            size_chars,
            bold,
            lines,
            ..
        } = &blocks.blocks[0]
        else {
            panic!("{:?}", blocks.blocks[0]);
        };
        assert_eq!((*size, *bold, *lines), (24.0, true, 1));
        assert_eq!(*size_chars, 8, "the letters of `A heading`, not its space");
        let PageBlock::Text {
            size, bold, lines, ..
        } = &blocks.blocks[1]
        else {
            panic!("{:?}", blocks.blocks[1]);
        };
        assert_eq!((*size, *bold, *lines), (12.0, false, 2));
    }

    #[test]
    fn chinese_lines_are_joined_without_a_space() {
        let pdf = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/corpus/benign/mixed-text-zh-en.pdf"),
        )
        .expect("corpus");
        let doc = PdfDocument::from_bytes(&pdf).expect("open");
        let blocks = doc.page_blocks(0, 2_000, 100_000).expect("blocks");
        check(&blocks);
        let texts = texts(&blocks);
        assert!(texts.contains(&"隱私優先的 PDF 閱讀器"), "{texts:?}");
        assert!(texts.contains(&"Privacy-first PDF Reader"), "{texts:?}");
    }

    #[test]
    fn controls_and_invisible_characters_never_reach_the_text() {
        // A tab in the shown string: a control, which is copied as a space.
        let blocks = blocks_of("BT /F1 12 Tf 72 700 Td (a\\tb) Tj ET");
        check(&blocks);
        for text in texts(&blocks) {
            assert!(ipc_contract::text::is_clean_copy_text(text), "{text:?}");
        }
    }

    #[test]
    fn a_page_without_text_has_no_text_block() {
        let blocks = blocks_of("0 0 1 rg 72 72 200 200 re f");
        check(&blocks);
        assert!(texts(&blocks).is_empty(), "{:?}", blocks.blocks);
    }

    #[test]
    fn too_many_blocks_or_characters_are_cut_off_and_flagged() {
        let content: String = (0..12)
            .map(|k| {
                format!(
                    "BT /F1 10 Tf 72 {} Td (Block number {k}) Tj ET\n",
                    760 - 60 * k
                )
            })
            .collect();
        let pdf = pdf_of(&[(612, 792, content.as_str())]);
        let doc = PdfDocument::from_bytes(&pdf).expect("open");
        let all = doc.page_blocks(0, 2_000, 100_000).expect("blocks");
        assert!(!all.truncated);
        assert_eq!(all.blocks.len(), 12, "{:?}", all.blocks);

        let few = doc.page_blocks(0, 5, 100_000).expect("blocks");
        assert!(few.truncated);
        assert_eq!(few.blocks, all.blocks[..5]);
        check(&few);

        // "Block number 0" is 14 characters: 40 take two blocks and a part of the third, which
        // is left out whole.
        let short = doc.page_blocks(0, 2_000, 40).expect("blocks");
        assert!(short.truncated);
        assert_eq!(short.blocks, all.blocks[..2]);
        check(&short);
    }

    #[test]
    fn a_rectangle_beyond_any_page_is_brought_within_one() {
        let rect = contract_rect(mupdf::Rect {
            x0: f32::NAN,
            y0: f32::NEG_INFINITY,
            x1: 3.0e9,
            y1: 10.0,
        });
        assert_eq!(
            rect,
            Rect {
                x0: 0.0,
                y0: 0.0,
                x1: MAX_PAGE_SIDE_PT,
                y1: 10.0,
            }
        );
    }
}
