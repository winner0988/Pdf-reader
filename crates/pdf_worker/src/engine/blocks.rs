//! The blocks of a page for a Markdown export (ADR 0040, #855, docs/architecture/markdown-export.md):
//! its text and its pictures in the order MuPDF reads them, as the Word export takes them
//! (`PRESERVE_IMAGES`, none of the experimental layout options), with the lines of each text block
//! joined into one string the way the Word export joins them. A scan with no text of its own has
//! instead the paragraphs that OCR recognised in it, in memory (ADR 0015), in the order Tesseract
//! read them; nothing is recognised here. The main process writes the Markdown; nothing here is
//! written anywhere.

use std::collections::HashMap;

use ipc_contract::limits::MAX_PAGE_SIDE_PT;
use ipc_contract::text::copy_text_char;
use ipc_contract::types::{PageText, Rect};
use ipc_contract::worker::{PageBlock, PageBlockSource};
use mupdf::text_page::TextBlockType;
use mupdf::{TextBlock, TextCharFlags, TextPageFlags};

use super::docx::space_between;
use super::{EngineError, PdfDocument};
use crate::ocr::LineStart;

/// The blocks of one page, where they come from, and whether some were left out.
#[derive(Debug, Clone, PartialEq)]
pub struct PageBlocks {
    pub source: PageBlockSource,
    pub blocks: Vec<PageBlock>,
    /// The page had more than `max_blocks` blocks or `max_chars` characters of text: the block
    /// that went over, and every one after it, were left out.
    pub truncated: bool,
}

/// Takes blocks in order up to the limits; past them, it only says that some were left out.
struct Blocks {
    blocks: Vec<PageBlock>,
    chars: usize,
    truncated: bool,
    max_blocks: usize,
    max_chars: usize,
}

impl Blocks {
    fn new(max_blocks: usize, max_chars: usize) -> Self {
        Self {
            blocks: Vec::new(),
            chars: 0,
            truncated: false,
            max_blocks,
            max_chars,
        }
    }

    fn push(&mut self, block: PageBlock) {
        if self.truncated {
            return;
        }
        if self.blocks.len() >= self.max_blocks {
            self.truncated = true;
            return;
        }
        if let PageBlock::Text { text, .. } = &block {
            self.chars += text.chars().count();
            if self.chars > self.max_chars {
                self.truncated = true;
                return;
            }
        }
        self.blocks.push(block);
    }

    fn finish(self, source: PageBlockSource) -> PageBlocks {
        PageBlocks {
            source,
            blocks: self.blocks,
            truncated: self.truncated,
        }
    }
}

impl PdfDocument {
    /// The blocks of page `index`: at most `max_blocks` of them, with at most `max_chars`
    /// characters of text together. A block with no letter that shows is left out.
    ///
    /// A page with no text of its own is a scan when pictures cover most of it (the test
    /// recognising uses, [`super::ocr::is_scan`]): its blocks are the paragraphs OCR recognised
    /// in it, or none if nothing was. A scan with a hidden text layer (another program recognised
    /// it) has text of its own and is a page like any other.
    pub fn page_blocks(
        &self,
        index: u32,
        max_blocks: usize,
        max_chars: usize,
    ) -> Result<PageBlocks, EngineError> {
        let page = self.load_page(index)?;
        let bounds = page.bounds()?;
        let text_page = page.to_text_page(TextPageFlags::PRESERVE_IMAGES)?;
        let mut found = Blocks::new(max_blocks, max_chars);
        let mut has_text = false;
        for block in text_page.blocks() {
            let block = match block.r#type() {
                TextBlockType::Text => text_block(&block),
                // Past the limits a picture says nothing more.
                TextBlockType::Image if !found.truncated => Some(PageBlock::Image {
                    bounds: contract_rect(block.bounds()),
                }),
                _ => None,
            };
            let Some(block) = block else {
                continue;
            };
            has_text |= matches!(block, PageBlock::Text { .. });
            found.push(block);
            // Past the limits, only whether the page has text at all is still to be found.
            if found.truncated && has_text {
                break;
            }
        }
        if has_text {
            return Ok(found.finish(PageBlockSource::Text));
        }
        if let Some((text, starts)) = self.ocr_text_with_starts(index) {
            let mut recognised = Blocks::new(max_blocks, max_chars);
            for block in recognised_blocks(text, starts) {
                recognised.push(block);
            }
            return Ok(recognised.finish(PageBlockSource::Recognised));
        }
        if super::ocr::is_scan(&text_page, bounds) {
            return Ok(Blocks::new(max_blocks, max_chars).finish(PageBlockSource::Scan));
        }
        Ok(found.finish(PageBlockSource::Text))
    }
}

/// The paragraphs OCR recognised in a scan as text blocks, in the order Tesseract read them: a
/// block begins at each line that begins one of Tesseract's blocks or paragraphs (`starts`, one for
/// each line; without them each line is a paragraph). The lines of a paragraph are joined as the
/// Word export joins lines. There is no font: the size is the height of its lines (the middle
/// one, to half a point), which is about that of the letters, and it is never bold.
fn recognised_blocks(text: &PageText, starts: Option<&[LineStart]>) -> Vec<PageBlock> {
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&ipc_contract::types::TextLine> = Vec::new();
    for (index, line) in text.lines.iter().enumerate() {
        let start = starts
            .and_then(|starts| starts.get(index).copied())
            .unwrap_or(LineStart::Paragraph);
        if start != LineStart::Continues && !paragraph.is_empty() {
            blocks.extend(recognised_paragraph(&paragraph));
            paragraph.clear();
        }
        paragraph.push(line);
    }
    blocks.extend(recognised_paragraph(&paragraph));
    blocks
}

/// One paragraph of recognised lines as a text block; nothing if it has no letter.
fn recognised_paragraph(lines: &[&ipc_contract::types::TextLine]) -> Option<PageBlock> {
    let mut text = String::new();
    let mut heights = Vec::with_capacity(lines.len());
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for line in lines {
        let line_text = line.text.trim_matches(' ');
        let Some(first) = line_text.chars().next() else {
            continue;
        };
        if text
            .chars()
            .last()
            .is_some_and(|last| space_between(last, first))
        {
            text.push(' ');
        }
        text.push_str(line_text);
        let q = &line.quad;
        heights.push((q.ll.x - q.ul.x).hypot(q.ll.y - q.ul.y));
        for point in [q.ul, q.ur, q.ll, q.lr] {
            x0 = x0.min(point.x);
            y0 = y0.min(point.y);
            x1 = x1.max(point.x);
            y1 = y1.max(point.y);
        }
    }
    // Only characters as they are copied: the lines were made of them, but they come from memory
    // that the page's own text did not go through.
    let text: String = text.chars().filter_map(copy_text_char).collect();
    let text = text.trim_matches(' ').to_owned();
    let letters = u32::try_from(text.chars().filter(|&c| c != ' ').count()).unwrap_or(u32::MAX);
    if letters == 0 {
        return None;
    }
    heights.sort_by(f32::total_cmp);
    let middle = heights.get(heights.len() / 2).copied().unwrap_or(12.0);
    let half_points = (middle * 2.0).round();
    let size = if half_points.is_finite() && half_points >= 1.0 {
        half_points.min(2.0 * MAX_PAGE_SIDE_PT) / 2.0
    } else {
        12.0
    };
    let lines = u32::try_from(heights.len())
        .unwrap_or(u32::MAX)
        .min(letters);
    Some(PageBlock::Text {
        bounds: contract_rect(mupdf::Rect { x0, y0, x1, y1 }),
        text,
        lines,
        size,
        size_chars: letters,
        bold: false,
    })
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
            source: blocks.source,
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

    fn corpus(name: &str) -> PdfDocument {
        let pdf = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/corpus")
                .join(name),
        )
        .expect("corpus");
        PdfDocument::from_bytes(&pdf).expect("open")
    }

    /// Recognises page 0 of `doc` in English as the worker does (the picture it draws, the
    /// recogniser's thread's result, the poll that keeps it).
    fn recognise(doc: &mut PdfDocument) {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        let _turn = crate::ocr::one_at_a_time();
        assert!(doc.ocr_is_scan(0).expect("is scan"));
        let (picture, geometry, key) = doc.ocr_picture(0).expect("picture");
        let mut recogniser =
            crate::ocr::Recogniser::new("eng", &crate::ocr::tests::traineddata("eng"))
                .expect("english");
        let recognition = recogniser
            .recognise(
                &picture.grey,
                picture.width,
                picture.height,
                picture.ppi,
                Duration::from_secs(120),
                &AtomicBool::new(false),
            )
            .expect("recognise");
        let page =
            crate::ocr_worker::recognised_page(&recognition.lines, &recognition.starts, geometry);
        let epoch = doc.ocr_epoch();
        assert_eq!(
            doc.ocr_finish_with_reason(key, epoch, Some(page), false),
            Some(0)
        );
    }

    #[test]
    fn a_scan_with_nothing_recognised_has_no_blocks_and_says_it_is_a_scan() {
        let doc = corpus("benign/scanned-text.pdf");
        let blocks = doc.page_blocks(0, 2_000, 100_000).expect("blocks");
        check(&blocks);
        assert_eq!(blocks.source, PageBlockSource::Scan);
        assert!(blocks.blocks.is_empty() && !blocks.truncated);
    }

    #[test]
    fn a_scan_with_a_hidden_text_layer_is_a_page_with_text() {
        let doc = corpus("benign/scanned-text-layer-jpeg.pdf");
        let blocks = doc.page_blocks(0, 2_000, 100_000).expect("blocks");
        check(&blocks);
        assert_eq!(blocks.source, PageBlockSource::Text);
        assert!(!texts(&blocks).is_empty(), "{:?}", blocks.blocks);
    }

    #[test]
    fn a_page_with_text_is_never_taken_for_a_scan() {
        let blocks = blocks_of("BT /F1 12 Tf 72 700 Td (Some words) Tj ET");
        assert_eq!(blocks.source, PageBlockSource::Text);
        // No text and no picture: not a scan either.
        let blocks = blocks_of("0 0 1 rg 72 72 200 200 re f");
        assert_eq!(blocks.source, PageBlockSource::Text);
    }

    #[test]
    fn a_recognised_scan_has_its_paragraphs_as_text_blocks() {
        let mut doc = corpus("benign/scanned-text.pdf");
        recognise(&mut doc);
        let blocks = doc.page_blocks(0, 2_000, 100_000).expect("blocks");
        check(&blocks);
        assert_eq!(blocks.source, PageBlockSource::Recognised);
        let joined = texts(&blocks).join(" | ");
        assert!(
            joined.contains("PRIVACY FIRST") && joined.contains("SECRET PAPER"),
            "{joined}"
        );
        assert!(
            joined.find("PRIVACY FIRST") < joined.find("SECRET PAPER"),
            "{joined}"
        );
    }

    /// ADR 0040's POC item 5: Tesseract's blocks and paragraphs on a scan in two columns are read
    /// in order (the title, the left column, the right one) and each paragraph is a block. The
    /// corpus's blocky letters are not all read right (an A may come out an H), so the structure
    /// is what is checked: how many blocks, their lines and words, and the first word of each.
    #[test]
    fn a_scan_in_two_columns_is_read_a_column_after_the_other_a_block_a_paragraph() {
        let mut doc = corpus("benign/scanned-two-columns.pdf");
        recognise(&mut doc);
        // Each column is one of Tesseract's blocks and its two paragraphs (first lines indented,
        // no gap between them) are told apart by RIL_PARA: both levels make a block of the export.
        let (_, starts) = doc.ocr_text_with_starts(0).expect("recognised");
        let starts: Vec<LineStart> = starts
            .expect("starts")
            .iter()
            .copied()
            .filter(|start| *start != LineStart::Continues)
            .collect();
        assert_eq!(
            starts,
            [
                LineStart::Block,
                LineStart::Block,
                LineStart::Paragraph,
                LineStart::Block,
                LineStart::Paragraph,
            ]
        );
        let blocks = doc.page_blocks(0, 2_000, 100_000).expect("blocks");
        check(&blocks);
        assert_eq!(blocks.source, PageBlockSource::Recognised);
        let found: Vec<(u32, usize, &str, f32, f32)> = blocks
            .blocks
            .iter()
            .map(|block| match block {
                PageBlock::Text {
                    text,
                    lines,
                    size,
                    bounds,
                    ..
                } => (
                    *lines,
                    text.split(' ').count(),
                    text.split(' ').next().unwrap_or_default(),
                    *size,
                    bounds.x0,
                ),
                PageBlock::Image { .. } => panic!("{block:?}"),
            })
            .collect();
        let shape: Vec<(u32, usize, &str)> = found
            .iter()
            .map(|&(lines, words, first, _, _)| (lines, words, first))
            .collect();
        assert_eq!(
            shape,
            [
                (1, 2, "FIFTY"),
                (4, 8, "FIRST"),
                (4, 8, "CREATE"),
                (4, 6, "SECRET"),
                (4, 7, "FAST"),
            ],
            "{:?}",
            blocks.blocks
        );
        // The right column is to the right of the left one.
        assert!(found[3].4 > found[2].4 + 200.0, "{found:?}");
        // The title's letters are 10/7 as tall as the columns': a heading by size.
        assert!(
            found[1..].iter().all(|f| found[0].3 > f.3 * 1.3),
            "{found:?}"
        );
        // The limits hold for what was recognised as for a page's text.
        let few = doc.page_blocks(0, 2, 100_000).expect("blocks");
        assert!(few.truncated && few.blocks == blocks.blocks[..2]);
        check(&few);
    }

    fn line_at(text: &str, top: f32, height: f32) -> ipc_contract::types::TextLine {
        use ipc_contract::types::{Point, Quad};
        let count = text.chars().count();
        ipc_contract::types::TextLine {
            text: text.to_owned(),
            quad: Quad {
                ul: Point { x: 72.0, y: top },
                ur: Point {
                    x: 72.0 + 10.0 * count as f32,
                    y: top,
                },
                ll: Point {
                    x: 72.0,
                    y: top + height,
                },
                lr: Point {
                    x: 72.0 + 10.0 * count as f32,
                    y: top + height,
                },
            },
            edges: (0..=count).map(|k| 10.0 * k as f32).collect(),
        }
    }

    #[test]
    fn recognised_lines_become_one_block_a_paragraph_joined_as_the_word_export_joins_lines() {
        let text = PageText {
            lines: vec![
                line_at("A first", 100.0, 10.0),
                line_at("para-", 112.0, 11.0),
                line_at("graph", 124.0, 30.0),
                line_at("隱私", 200.0, 12.0),
                line_at("優先", 214.0, 12.0),
                line_at("Next block", 300.0, 24.0),
            ],
            truncated: false,
            recognised: true,
        };
        let starts = [
            LineStart::Block,
            LineStart::Continues,
            LineStart::Continues,
            LineStart::Paragraph,
            LineStart::Continues,
            LineStart::Block,
        ];
        let blocks = recognised_blocks(&text, Some(&starts));
        let found: Vec<(&str, u32, f32, u32, bool)> = blocks
            .iter()
            .map(|block| match block {
                PageBlock::Text {
                    text,
                    lines,
                    size,
                    size_chars,
                    bold,
                    ..
                } => (text.as_str(), *lines, *size, *size_chars, *bold),
                PageBlock::Image { .. } => panic!("{block:?}"),
            })
            .collect();
        assert_eq!(
            found,
            [
                // The middle height of 10, 11 and 30.
                ("A first para-graph", 3, 11.0, 16, false),
                ("隱私優先", 2, 12.0, 4, false),
                ("Next block", 1, 24.0, 9, false),
            ]
        );
        let PageBlock::Text { bounds, .. } = &blocks[0] else {
            unreachable!()
        };
        assert_eq!(
            (bounds.x0, bounds.y0, bounds.x1, bounds.y1),
            (72.0, 100.0, 142.0, 154.0)
        );
        // Without the starts, each line is a paragraph.
        assert_eq!(recognised_blocks(&text, None).len(), 6);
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
