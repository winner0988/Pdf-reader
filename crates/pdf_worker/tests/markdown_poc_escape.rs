//! ADR 0040 POC item 4 (#855): Markdown writer prototype and escaping verification.
//!
//! Verifies that every character coming from an untrusted PDF stays plain text when parsed back
//! with a CommonMark + GFM + Math parser (`pulldown-cmark`), and never turns into an image, link,
//! raw HTML, code span, heading, list, blockquote, thematic break, table, math or HTML entity.

use ipc_contract::text::copy_text_char;
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Kind of block written into the Markdown output (ADR 0040 "寫法").
#[derive(Debug, Clone, PartialEq, Eq)]
enum BlockKind {
    /// Heading level 1..=6.
    Heading(u8),
    Paragraph,
    BulletItem,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MarkdownBlock {
    kind: BlockKind,
    text: String,
}

#[derive(Debug, Clone)]
struct MarkdownPage {
    page_number: u32,
    ocr: bool,
    ai_reordered: bool,
    blocks: Vec<MarkdownBlock>,
}

/// Raw text block metadata used for heuristic heading inference when no structure tree is present.
#[derive(Debug, Clone)]
struct RawBlock {
    text: String,
    line_count: usize,
    font_size_tenths: u32,
    bold: bool,
    struct_heading: Option<u8>,
}

const IMAGE_PLACEHOLDER: &str = "（圖片）";
const MAX_HEADING_LINES: usize = 3;
const MAX_HEADING_CHARS: usize = 200;

/// Cleans document text following ADR 0040 "字元" and "段落":
/// drops control/bidi/zero-width characters (matching `copy_text_char`, plus soft hyphen and
/// non-characters), normalises whitespace to ASCII space, and trims leading/trailing whitespace so
/// a paragraph cannot become an indented code block or hard line break.
fn clean_block_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !matches!(c, '\u{00AD}' | '\u{FFFE}' | '\u{FFFF}'))
        .filter_map(copy_text_char)
        .collect();
    cleaned.trim().to_owned()
}

/// Strips a leading bullet marker (`•`, `◦`, `▪`, `·`, or `- `) if the block is a bullet item.
/// Numbered items (`1.`, `(1)`, `一、`) are intentionally left untouched as plain paragraphs.
fn strip_bullet_prefix(clean: &str) -> Option<&str> {
    for prefix in ['•', '◦', '▪', '·'] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            let trimmed = rest.trim_start();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    if let Some(rest) = clean.strip_prefix("- ") {
        let trimmed = rest.trim_start();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}

/// Infers heading levels for a sequence of raw blocks across selected pages (ADR 0040 "寫法").
fn classify_blocks(raw_blocks: &[RawBlock]) -> Vec<MarkdownBlock> {
    let mut size_counts: std::collections::BTreeMap<u32, usize> = std::collections::BTreeMap::new();
    for block in raw_blocks {
        let clean = clean_block_text(&block.text);
        if !clean.is_empty() && block.font_size_tenths > 0 {
            *size_counts.entry(block.font_size_tenths).or_default() += clean.chars().count();
        }
    }
    let body_size = size_counts
        .into_iter()
        .max_by_key(|&(_, chars)| chars)
        .map(|(size, _)| size as f32 / 10.0)
        .unwrap_or(12.0);

    let mut out = Vec::new();
    for block in raw_blocks {
        let clean = clean_block_text(&block.text);
        if clean.is_empty() {
            continue;
        }
        if let Some(level) = block.struct_heading.filter(|&l| (1..=6).contains(&l)) {
            out.push(MarkdownBlock {
                kind: BlockKind::Heading(level),
                text: clean,
            });
            continue;
        }
        let char_count = clean.chars().count();
        let size = block.font_size_tenths as f32 / 10.0;
        let heading = if block.line_count <= MAX_HEADING_LINES && char_count <= MAX_HEADING_CHARS {
            if size >= body_size * 1.6 {
                Some(1)
            } else if size >= body_size * 1.3 {
                Some(2)
            } else if size >= body_size * 1.15 && block.bold {
                Some(3)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(level) = heading {
            out.push(MarkdownBlock {
                kind: BlockKind::Heading(level),
                text: clean,
            });
        } else if let Some(item_text) = strip_bullet_prefix(&clean) {
            out.push(MarkdownBlock {
                kind: BlockKind::BulletItem,
                text: item_text.to_owned(),
            });
        } else {
            out.push(MarkdownBlock {
                kind: BlockKind::Paragraph,
                text: clean,
            });
        }
    }
    out
}

/// Escapes cleaned, trimmed single-line document text so that CommonMark / GFM / Math parsers
/// always read it back as pure text nodes with identical characters (ADR 0040 "文件的字只會是文字").
///
/// Always escaped with a backslash: `\`, `` ` ``, `*`, `_`, `[`, `]`, `<`, `>`, `&`, `!`, `|`,
/// `~`, `$`, and `#` (escaping `#` everywhere also prevents trailing ` #` in ATX headings from
/// being stripped as a closing sequence).
/// Escaped at the start of the block: `+`, `-`, `=`, and `.` or `)` immediately following leading
/// ASCII digits (preventing ordered lists, unordered lists, thematic breaks, and setext headings).
fn escape_markdown_text(clean: &str) -> String {
    let mut out = String::with_capacity(clean.len() + 16);
    let chars: Vec<char> = clean.chars().collect();
    let ordered_marker_index = {
        let digits = chars.iter().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && matches!(chars.get(digits), Some('.' | ')')) {
            Some(digits)
        } else {
            None
        }
    };

    for (index, &c) in chars.iter().enumerate() {
        let always_escape = matches!(
            c,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '!' | '|' | '~' | '$' | '#'
        );
        let start_escape = index == 0 && matches!(c, '+' | '-' | '=');
        let ordered_escape = ordered_marker_index == Some(index);
        if always_escape || start_escape || ordered_escape {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Formats the page header HTML comment emitted by the app itself (never from document text).
fn page_comment(page: &MarkdownPage) -> String {
    let mut notes: Vec<&str> = Vec::new();
    if page.ocr {
        notes.push("OCR 辨識，可能有誤");
    }
    if page.ai_reordered {
        notes.push("閱讀順序由離線 AI 調整");
    }
    if notes.is_empty() {
        format!("<!-- 第 {} 頁 -->", page.page_number)
    } else {
        format!(
            "<!-- 第 {} 頁（{}） -->",
            page.page_number,
            notes.join("；")
        )
    }
}

/// Renders pages into UTF-8 LF-only Markdown without BOM or front matter.
fn render_markdown(pages: &[MarkdownPage]) -> String {
    let mut sections: Vec<String> = Vec::new();
    for page in pages {
        sections.push(page_comment(page));
        let mut bullet_run: Vec<String> = Vec::new();
        let flush_bullets = |run: &mut Vec<String>, out: &mut Vec<String>| {
            if !run.is_empty() {
                out.push(run.join("\n"));
                run.clear();
            }
        };
        for block in &page.blocks {
            match block.kind {
                BlockKind::BulletItem => {
                    let clean = clean_block_text(&block.text);
                    if !clean.is_empty() {
                        bullet_run.push(format!("- {}", escape_markdown_text(&clean)));
                    }
                }
                BlockKind::Heading(level) => {
                    flush_bullets(&mut bullet_run, &mut sections);
                    let clean = clean_block_text(&block.text);
                    if !clean.is_empty() {
                        let hashes = "#".repeat(usize::from(level.clamp(1, 6)));
                        sections.push(format!("{hashes} {}", escape_markdown_text(&clean)));
                    }
                }
                BlockKind::Paragraph => {
                    flush_bullets(&mut bullet_run, &mut sections);
                    let clean = clean_block_text(&block.text);
                    if !clean.is_empty() {
                        sections.push(escape_markdown_text(&clean));
                    }
                }
                BlockKind::Image => {
                    flush_bullets(&mut bullet_run, &mut sections);
                    sections.push(IMAGE_PLACEHOLDER.to_owned());
                }
            }
        }
        flush_bullets(&mut bullet_run, &mut sections);
    }
    if sections.is_empty() {
        String::new()
    } else {
        let mut out = sections.join("\n\n");
        out.push('\n');
        out
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedElement {
    PageComment(String),
    Heading(u8, String),
    Paragraph(String),
    BulletItem(String),
}

fn heading_level_num(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Parses Markdown with CommonMark, GFM (tables, strikethrough, tasklists, footnotes, GFM alerts)
/// and math enabled, asserting that every document block contains ONLY plain `Event::Text` nodes
/// and no unexpected HTML, links, images, code, math, tables, rules, emphasis or footnotes appear.
fn parse_and_verify_strict(md: &str) -> Vec<ParsedElement> {
    assert!(!md.starts_with('\u{FEFF}'), "must not start with BOM");
    assert!(!md.contains('\r'), "must use LF line endings only");

    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM;

    let mut elements = Vec::new();
    let mut in_list = false;
    let mut in_item = false;
    let mut in_paragraph = false;
    let mut in_heading: Option<u8> = None;
    let mut current_text = String::new();
    let mut in_html_block = false;
    let mut current_html = String::new();

    for event in Parser::new_ext(md, options) {
        match event {
            Event::Start(Tag::HtmlBlock) => {
                assert!(!in_html_block, "nested html block in: {md:?}");
                in_html_block = true;
                current_html.clear();
            }
            Event::End(TagEnd::HtmlBlock) => {
                assert!(in_html_block);
                in_html_block = false;
                let trimmed = current_html.trim();
                assert!(
                    trimmed.starts_with("<!-- 第 ") && trimmed.ends_with(" -->"),
                    "unexpected HTML block (not an app page comment): {trimmed:?}\nfull md:\n{md}"
                );
                elements.push(ParsedElement::PageComment(trimmed.to_owned()));
            }
            Event::Html(html) => {
                assert!(
                    in_html_block,
                    "unexpected non-block HTML event: {html:?}\nfull md:\n{md}"
                );
                current_html.push_str(&html);
            }
            Event::Start(Tag::Heading { level, .. }) => {
                assert!(in_heading.is_none() && !in_paragraph && !in_item);
                in_heading = Some(heading_level_num(level));
                current_text.clear();
            }
            Event::End(TagEnd::Heading(level)) => {
                let expected = in_heading.take().expect("heading start");
                assert_eq!(expected, heading_level_num(level));
                elements.push(ParsedElement::Heading(
                    expected,
                    std::mem::take(&mut current_text),
                ));
            }
            Event::Start(Tag::Paragraph) => {
                assert!(!in_paragraph && in_heading.is_none());
                in_paragraph = true;
                current_text.clear();
            }
            Event::End(TagEnd::Paragraph) => {
                assert!(in_paragraph);
                in_paragraph = false;
                elements.push(ParsedElement::Paragraph(std::mem::take(&mut current_text)));
            }
            Event::Start(Tag::List(None)) => {
                assert!(!in_list && !in_paragraph && in_heading.is_none());
                in_list = true;
            }
            Event::End(TagEnd::List(false)) => {
                assert!(in_list);
                in_list = false;
            }
            Event::Start(Tag::Item) => {
                assert!(in_list && !in_item);
                in_item = true;
                current_text.clear();
            }
            Event::End(TagEnd::Item) => {
                assert!(in_item);
                in_item = false;
                elements.push(ParsedElement::BulletItem(std::mem::take(&mut current_text)));
            }
            Event::Text(text) => {
                assert!(
                    in_paragraph || in_heading.is_some() || in_item,
                    "text outside paragraph/heading/item: {text:?}\nfull md:\n{md}"
                );
                current_text.push_str(&text);
            }
            other => {
                panic!(
                    "disallowed Markdown event parsed from escaped output: {other:?}\nfull md:\n{md}"
                );
            }
        }
    }

    elements
}

/// Returns the expected parsed elements for `pages`.
fn expected_elements(pages: &[MarkdownPage]) -> Vec<ParsedElement> {
    let mut expected = Vec::new();
    for page in pages {
        expected.push(ParsedElement::PageComment(page_comment(page)));
        for block in &page.blocks {
            match block.kind {
                BlockKind::Heading(level) => {
                    let clean = clean_block_text(&block.text);
                    if !clean.is_empty() {
                        expected.push(ParsedElement::Heading(level.clamp(1, 6), clean));
                    }
                }
                BlockKind::Paragraph => {
                    let clean = clean_block_text(&block.text);
                    if !clean.is_empty() {
                        expected.push(ParsedElement::Paragraph(clean));
                    }
                }
                BlockKind::BulletItem => {
                    let clean = clean_block_text(&block.text);
                    if !clean.is_empty() {
                        expected.push(ParsedElement::BulletItem(clean));
                    }
                }
                BlockKind::Image => {
                    expected.push(ParsedElement::Paragraph(IMAGE_PLACEHOLDER.to_owned()));
                }
            }
        }
    }
    expected
}

fn assert_pages_roundtrip(pages: &[MarkdownPage]) -> String {
    let md = render_markdown(pages);
    let parsed = parse_and_verify_strict(&md);
    let expected = expected_elements(pages);
    assert_eq!(
        parsed, expected,
        "parsed Markdown structure/text diverged from original blocks\nmd:\n{md}"
    );
    md
}

/// All malicious / syntax-injecting payloads listed in ADR 0040 plus edge cases.
const MALICIOUS_CORPUS: &[&str] = &[
    // ADR 0040 explicit corpus items:
    "![](https://beacon.example.invalid/tracker.png)",
    "![alt text](https://beacon.example.invalid/x.png \"title\")",
    "<img src=\"https://beacon.example.invalid/x.png\" onerror=\"alert(1)\">",
    "<script>alert(1)</script>",
    "[click here](javascript:alert(1))",
    "[x](https://beacon.example.invalid/)",
    "`inline code` and ``double backticks``",
    "```rust\nfn main() {}\n```",
    "| col1 | col2 |",
    "| --- | --- |",
    "# Fake heading",
    "## Second level",
    "###### Sixth level",
    "1. Ordered list attempt",
    "123. Large numbered item",
    "1) Paren ordered list",
    "> Blockquote attempt",
    "> [!NOTE] GitHub alert attempt",
    "---",
    "***",
    "___",
    "===",
    "&lt;",
    "&amp; &#60; &#x3C; &copy;",
    // Additional edge cases:
    "+ Plus unordered list",
    "- Dash unordered list",
    "- [ ] Unchecked task",
    "- [x] Checked task",
    "~~strikethrough~~",
    "~~~fenced tilde~~~",
    "$E = mc^2$",
    "$$\\frac{1}{2}$$",
    "[^footnote] and [^1]: definition",
    "[ref]: https://beacon.example.invalid/",
    "*emphasis* **strong** _italic_ __bold__",
    "Trailing hash #",
    "Trailing hashes ###   ",
    "Backslash at end \\",
    "Double backslash \\\\",
    "<!-- injected HTML comment -->",
    "<https://beacon.example.invalid/autolink>",
    "<user@example.invalid>",
    "    four leading spaces (not code block)",
    "two trailing spaces  ",
    "Bidi \u{202E}fdp.exe and zero-width \u{200B}word\u{FEFF}",
    "Control chars \u{0000}\u{0007}\t\r\nhere",
    "Mixed 中文 with *stars* and [brackets] and | pipes |",
];

#[test]
fn malicious_corpus_roundtrips_as_plain_text_in_paragraphs_headings_and_bullets() {
    for &payload in MALICIOUS_CORPUS {
        for kind in [
            BlockKind::Paragraph,
            BlockKind::Heading(1),
            BlockKind::Heading(3),
            BlockKind::BulletItem,
        ] {
            let pages = vec![MarkdownPage {
                page_number: 1,
                ocr: false,
                ai_reordered: false,
                blocks: vec![MarkdownBlock {
                    kind,
                    text: payload.to_owned(),
                }],
            }];
            assert_pages_roundtrip(&pages);
        }
    }
}

#[test]
fn multi_page_document_with_headings_bullets_images_and_comments_roundtrips() {
    let raw_page1 = vec![
        RawBlock {
            text: "Annual Security Report #1".to_owned(),
            line_count: 1,
            font_size_tenths: 220, // 22pt -> H1 (>= 1.6 * 12)
            bold: true,
            struct_heading: None,
        },
        RawBlock {
            text: "Overview".to_owned(),
            line_count: 1,
            font_size_tenths: 160, // 16pt -> H2 (>= 1.3 * 12)
            bold: false,
            struct_heading: None,
        },
        RawBlock {
            text: "Key Findings".to_owned(),
            line_count: 1,
            font_size_tenths: 140, // 14pt bold -> H3 (>= 1.15 * 12)
            bold: true,
            struct_heading: None,
        },
        RawBlock {
            text: "This is body text with [brackets] and `ticks` and 12pt size across enough characters to establish the body font size clearly.".to_owned(),
            line_count: 2,
            font_size_tenths: 120,
            bold: false,
            struct_heading: None,
        },
        RawBlock {
            text: "• First bullet with ![](https://beacon.example.invalid/a.png)".to_owned(),
            line_count: 1,
            font_size_tenths: 120,
            bold: false,
            struct_heading: None,
        },
        RawBlock {
            text: "◦ Second bullet with # leading hash".to_owned(),
            line_count: 1,
            font_size_tenths: 120,
            bold: false,
            struct_heading: None,
        },
        RawBlock {
            text: "- Third bullet with 1. leading number".to_owned(),
            line_count: 1,
            font_size_tenths: 120,
            bold: false,
            struct_heading: None,
        },
        RawBlock {
            text: "1. Numbered paragraph stays a paragraph, not a Markdown list.".to_owned(),
            line_count: 1,
            font_size_tenths: 120,
            bold: false,
            struct_heading: None,
        },
        RawBlock {
            text: "(1) Parenthesised item stays a paragraph.".to_owned(),
            line_count: 1,
            font_size_tenths: 120,
            bold: false,
            struct_heading: None,
        },
        RawBlock {
            text: "一、中文編號也維持段落。".to_owned(),
            line_count: 1,
            font_size_tenths: 120,
            bold: false,
            struct_heading: None,
        },
        // Too long to be a heading despite large font (> 200 chars):
        RawBlock {
            text: "Long large paragraph ".repeat(12),
            line_count: 2,
            font_size_tenths: 220,
            bold: true,
            struct_heading: None,
        },
        // Too many lines to be a heading (> 3 lines):
        RawBlock {
            text: "Four line large text".to_owned(),
            line_count: 4,
            font_size_tenths: 220,
            bold: true,
            struct_heading: None,
        },
    ];

    let mut page1_blocks = classify_blocks(&raw_page1);
    assert_eq!(page1_blocks[0].kind, BlockKind::Heading(1));
    assert_eq!(page1_blocks[1].kind, BlockKind::Heading(2));
    assert_eq!(page1_blocks[2].kind, BlockKind::Heading(3));
    assert_eq!(page1_blocks[3].kind, BlockKind::Paragraph);
    assert_eq!(page1_blocks[4].kind, BlockKind::BulletItem);
    assert_eq!(page1_blocks[5].kind, BlockKind::BulletItem);
    assert_eq!(page1_blocks[6].kind, BlockKind::BulletItem);
    assert_eq!(page1_blocks[7].kind, BlockKind::Paragraph);
    assert_eq!(page1_blocks[8].kind, BlockKind::Paragraph);
    assert_eq!(page1_blocks[9].kind, BlockKind::Paragraph);
    assert_eq!(page1_blocks[10].kind, BlockKind::Paragraph);
    assert_eq!(page1_blocks[11].kind, BlockKind::Paragraph);
    page1_blocks.push(MarkdownBlock {
        kind: BlockKind::Image,
        text: String::new(),
    });

    let pages = vec![
        MarkdownPage {
            page_number: 1,
            ocr: false,
            ai_reordered: false,
            blocks: page1_blocks,
        },
        MarkdownPage {
            page_number: 2,
            ocr: true,
            ai_reordered: false,
            blocks: vec![MarkdownBlock {
                kind: BlockKind::Paragraph,
                text: "OCR scanned paragraph with <tag> & entity &lt;.".to_owned(),
            }],
        },
        MarkdownPage {
            page_number: 3,
            ocr: true,
            ai_reordered: true,
            blocks: vec![
                MarkdownBlock {
                    kind: BlockKind::Heading(2),
                    text: "結構樹標題".to_owned(),
                },
                MarkdownBlock {
                    kind: BlockKind::Image,
                    text: String::new(),
                },
            ],
        },
    ];

    let md = assert_pages_roundtrip(&pages);
    assert!(md.contains("<!-- 第 1 頁 -->"));
    assert!(md.contains("<!-- 第 2 頁（OCR 辨識，可能有誤） -->"));
    assert!(md.contains("<!-- 第 3 頁（OCR 辨識，可能有誤；閱讀順序由離線 AI 調整） -->"));
    assert!(md.contains(IMAGE_PLACEHOLDER));
}

/// Deterministic xorshift64* PRNG for reproducible property tests without extra crates.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[test]
fn property_test_random_strings_always_roundtrip_as_plain_text() {
    // Alphabet heavily weighted toward Markdown syntax, ASCII punctuation, digits, spaces,
    // CJK characters, control characters, and bidi/zero-width characters.
    const ALPHABET: &[char] = &[
        '\\', '`', '*', '_', '[', ']', '(', ')', '<', '>', '&', '!', '|', '~', '$', '#', '+', '-',
        '=', '.', ':', ';', '"', '\'', '/', '^', '@', '{', '}', '0', '1', '9', ' ', '\t', '\n',
        '\r', 'a', 'Z', '中', '文', '，', '。', '•', '\u{200B}', '\u{202E}', '\u{FEFF}',
        '\u{0007}',
    ];
    const TOKENS: &[&str] = &[
        "![](https://beacon.example.invalid/x.png)",
        "<script>",
        "</img>",
        "[a](javascript:1)",
        "---",
        "===",
        "***",
        "```",
        "~~~",
        "1. ",
        "2) ",
        "# ",
        "> ",
        "| ",
        "&lt;",
        "&#65;",
        "$$",
        "[^1]",
        "- [x] ",
        "<!-- ",
        " -->",
    ];

    let mut rng = Rng(0x0085_5000_0040_2026);
    let mut tested_blocks = 0usize;

    // 2,000 random single-block cases across all block kinds.
    for case in 0..2_000 {
        let len = 1 + rng.next_usize(48);
        let mut s = String::new();
        for _ in 0..len {
            if rng.next_usize(8) == 0 {
                s.push_str(TOKENS[rng.next_usize(TOKENS.len())]);
            } else {
                s.push(ALPHABET[rng.next_usize(ALPHABET.len())]);
            }
        }
        let kind = match case % 4 {
            0 => BlockKind::Paragraph,
            1 => BlockKind::Heading(((case / 4) % 6) as u8 + 1),
            2 => BlockKind::BulletItem,
            _ => BlockKind::Paragraph,
        };
        let pages = vec![MarkdownPage {
            page_number: 1,
            ocr: false,
            ai_reordered: false,
            blocks: vec![MarkdownBlock { kind, text: s }],
        }];
        assert_pages_roundtrip(&pages);
        tested_blocks += 1;
    }

    // 200 multi-block documents to verify adjacent blocks (e.g., paragraph followed by `---` or
    // `===`, consecutive bullet items, headings followed by lists) never interact into syntax.
    for _ in 0..200 {
        let block_count = 2 + rng.next_usize(8);
        let mut blocks = Vec::with_capacity(block_count);
        for _ in 0..block_count {
            let kind = match rng.next_usize(5) {
                0 => BlockKind::Heading(1 + rng.next_usize(6) as u8),
                1 => BlockKind::BulletItem,
                2 => BlockKind::Image,
                _ => BlockKind::Paragraph,
            };
            let len = 1 + rng.next_usize(24);
            let mut s = String::new();
            for _ in 0..len {
                if rng.next_usize(4) == 0 {
                    s.push_str(TOKENS[rng.next_usize(TOKENS.len())]);
                } else {
                    s.push(ALPHABET[rng.next_usize(ALPHABET.len())]);
                }
            }
            blocks.push(MarkdownBlock { kind, text: s });
            tested_blocks += 1;
        }
        let pages = vec![MarkdownPage {
            page_number: 1,
            ocr: false,
            ai_reordered: false,
            blocks,
        }];
        assert_pages_roundtrip(&pages);
    }

    assert!(tested_blocks >= 2_400);
}
