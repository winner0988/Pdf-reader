//! A Markdown file of some pages (ADR 0040 step 1, #855, docs/architecture/markdown-export.md):
//! the blocks the document's worker found on each page (`GetPageBlocks`), in the order MuPDF
//! reads them (for a scan, the paragraphs OCR recognised, in the order Tesseract read them),
//! written as headings, paragraphs and bulleted lists. The document's text is escaped, so a
//! viewer shows it as text and never as a picture, HTML, code, a table, a heading, a list or a
//! link that leads somewhere else; only text that looks like a web or email address may still
//! become a link to that same address in a viewer with GFM's autolinks, which loads nothing
//! (ADR 0040). What the app writes itself (`#`, `- `, the comment at the start of each
//! page, the line for a picture or a scan) comes only from here and from the string table.

use std::cmp::Reverse;
use std::collections::HashMap;

use ipc_contract::worker::{PageBlock, PageBlockSource};

use crate::strings::Strings;

/// One page of the export: its number, counted from 1, and what the worker found on it.
pub struct MarkdownPage {
    pub number: u32,
    /// Its own text, what OCR recognised in it, or a scan with nothing recognised (no blocks).
    pub source: PageBlockSource,
    pub blocks: Vec<PageBlock>,
    /// The page had more blocks or text than the worker sends; the rest is left out.
    pub truncated: bool,
}

impl MarkdownPage {
    /// A scan the file says nothing was recognised in (ADR 0040, "掃描頁"): nothing was, or none
    /// of the paragraphs recognised fits in what the worker sends. The export counts these.
    pub fn is_unrecognised_scan(&self) -> bool {
        match self.source {
            PageBlockSource::Scan => true,
            PageBlockSource::Recognised => !self
                .blocks
                .iter()
                .any(|block| matches!(block, PageBlock::Text { .. })),
            PageBlockSource::Text => false,
        }
    }
}

/// How much larger than the body text a block is to be a heading of level 1, 2 or 3; level 3
/// must also be bold (ADR 0040, "寫法").
const HEADING_1: f32 = 1.6;
const HEADING_2: f32 = 1.3;
const HEADING_3: f32 = 1.15;
/// A heading is short: at most this many lines and characters.
const MAX_HEADING_LINES: u32 = 3;
const MAX_HEADING_CHARS: usize = 200;

/// What starts an item of a bulleted list. The symbol itself is not written: `- ` takes its place.
const BULLETS: [char; 9] = ['•', '◦', '▪', '▫', '‣', '●', '○', '■', '□'];
/// These start an item only when a space follows them ("-5" is a number, "·" a middle dot).
const SPACED_BULLETS: [char; 2] = ['-', '·'];

/// The Markdown file of `pages`: each page starts with a comment saying which it is (and, for
/// a scan whose text OCR recognised, that it may be wrong); then its blocks, a blank line between
/// two; a picture is a line saying so; a scan with nothing recognised says so, and so does a page
/// without text; a page that was cut off says so at its end. UTF-8, `\n` line ends, nothing about
/// who made the file or when.
pub fn markdown_file(pages: &[MarkdownPage], strings: &Strings) -> String {
    let body = body_size(pages);
    let mut parts: Vec<String> = Vec::new();
    for page in pages {
        match page.source {
            PageBlockSource::Text => parts.push(strings.markdown_page_comment(page.number)),
            PageBlockSource::Recognised => {
                parts.push(strings.markdown_recognised_page_comment(page.number));
            }
            PageBlockSource::Scan => {
                parts.push(strings.markdown_page_comment(page.number));
                parts.push(strings.markdown_scan_page(page.number));
                continue;
            }
        }
        let mut has_text = false;
        for block in &page.blocks {
            match block {
                PageBlock::Text {
                    text,
                    lines,
                    size,
                    bold,
                    ..
                } => {
                    has_text = true;
                    parts.push(text_block(text, *lines, *size, *bold, body));
                }
                PageBlock::Image { .. } => parts.push(strings.markdown_picture.to_owned()),
            }
        }
        if !has_text {
            parts.push(if page.is_unrecognised_scan() {
                strings.markdown_scan_page(page.number)
            } else {
                strings.markdown_no_text_page(page.number)
            });
        }
        if page.truncated {
            parts.push(strings.markdown_page_truncated.to_owned());
        }
    }
    let mut file = parts.join("\n\n");
    file.push('\n');
    file
}

/// The size of the body text: the one most letters of the pages have (of two as common, the
/// smaller). Nothing if the pages have no text.
fn body_size(pages: &[MarkdownPage]) -> Option<f32> {
    let mut letters: HashMap<u32, u64> = HashMap::new();
    for block in pages.iter().flat_map(|page| &page.blocks) {
        if let PageBlock::Text {
            size, size_chars, ..
        } = block
        {
            let half_points = (size * 2.0).round() as u32;
            *letters.entry(half_points).or_default() += u64::from(*size_chars);
        }
    }
    letters
        .into_iter()
        .max_by_key(|&(half_points, count)| (count, Reverse(half_points)))
        .map(|(half_points, _)| half_points as f32 / 2.0)
}

/// A text block as Markdown: an item of a bulleted list if it starts with a bullet, else a
/// heading if it is short and large enough, else a paragraph.
fn text_block(text: &str, lines: u32, size: f32, bold: bool, body: Option<f32>) -> String {
    // The worker sends it without spaces at either end; a space there would make it code or a
    // line break.
    let text = text.trim_matches(' ');
    if let Some(rest) = list_item(text) {
        return format!("- {}", escape(rest));
    }
    match heading_level(text, lines, size, bold, body) {
        Some(level) => format!("{} {}", "#".repeat(level), escape(text)),
        None => escape(text),
    }
}

/// What follows the bullet of a list item, or nothing if `text` is not one.
fn list_item(text: &str) -> Option<&str> {
    let mut chars = text.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    let rest =
        if BULLETS.contains(&first) || (SPACED_BULLETS.contains(&first) && rest.starts_with(' ')) {
            rest.trim_start_matches(' ')
        } else {
            return None;
        };
    (!rest.is_empty()).then_some(rest)
}

/// The level of the heading `text` is (1 to 3), from its size against the body text's.
fn heading_level(
    text: &str,
    lines: u32,
    size: f32,
    bold: bool,
    body: Option<f32>,
) -> Option<usize> {
    let body = body.filter(|body| *body > 0.0)?;
    if lines > MAX_HEADING_LINES || text.chars().count() > MAX_HEADING_CHARS {
        return None;
    }
    // A little room for sizes that are a hair under the line in floating point.
    let ratio = size / body + 1e-4;
    if ratio >= HEADING_1 {
        Some(1)
    } else if ratio >= HEADING_2 {
        Some(2)
    } else if ratio >= HEADING_3 && bold {
        Some(3)
    } else {
        None
    }
}

/// `text`, one line of the document, as Markdown that reads as the text itself (ADR 0040, "文件的
/// 字只會是文字"): every character Markdown, GFM or a common extension gives a meaning to, but
/// for what makes an autolink (below), has a backslash before it, wherever it is; at the start,
/// so do what would start a list, a quote, a
/// heading underline or a definition (which would make the block before it a term). A backslash
/// before any ASCII punctuation shows only the character. `:`, `/`, `.` and `@` in the middle of
/// a line are left as they are, so a viewer with GFM's autolinks may still show text that looks
/// like a web or email address as a link to that same address; that loads nothing (ADR 0040
/// lists it as what escaping does not stop).
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '`'
                | '*'
                | '_'
                | '['
                | ']'
                | '<'
                | '>'
                | '&'
                | '!'
                | '|'
                | '~'
                | '$'
                | '#'
                | '{'
                | '}'
                | '^'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    // ASCII digits are a byte each, so their count is where they end.
    let digits = out.chars().take_while(|c| c.is_ascii_digit()).count();
    if out.starts_with(['+', '-', '=', ':']) {
        out.insert(0, '\\');
    } else if digits > 0 && out[digits..].starts_with(['.', ')']) {
        out.insert(digits, '\\');
    }
    out
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::Rect;
    use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

    use super::*;
    use crate::strings::{EN, ZH_TW};

    const AREA: Rect = Rect {
        x0: 72.0,
        y0: 72.0,
        x1: 540.0,
        y1: 100.0,
    };

    fn text(text: &str, lines: u32, size: f32, bold: bool) -> PageBlock {
        let letters = text.chars().filter(|c| *c != ' ').count() as u32;
        PageBlock::Text {
            bounds: AREA,
            text: text.to_owned(),
            lines,
            size,
            size_chars: letters,
            bold,
        }
    }

    fn body(words: &str) -> PageBlock {
        text(words, 1, 12.0, false)
    }

    /// What a strict reader makes of `markdown`: CommonMark with GitHub's extensions and the
    /// others a reader may have on (footnotes, math, task lists, heading attributes).
    fn parse(markdown: &str) -> Vec<Event<'_>> {
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_MATH
            | Options::ENABLE_GFM
            | Options::ENABLE_HEADING_ATTRIBUTES
            | Options::ENABLE_DEFINITION_LIST
            | Options::ENABLE_SUPERSCRIPT
            | Options::ENABLE_SUBSCRIPT
            | Options::ENABLE_WIKILINKS;
        Parser::new_ext(markdown, options).collect()
    }

    /// The blocks a reader sees in `markdown`: each with what it is and its text, which must be
    /// nothing but text. Comments (HTML blocks) are listed as they are.
    fn blocks(markdown: &str) -> Vec<(String, String)> {
        let mut found = Vec::new();
        let mut current: Option<(String, String)> = None;
        for event in parse(markdown) {
            match event {
                Event::Start(Tag::Paragraph) => {
                    if current.is_none() {
                        current = Some(("p".to_owned(), String::new()));
                    }
                }
                Event::Start(Tag::Heading {
                    level,
                    id,
                    classes,
                    attrs,
                }) => {
                    assert!(id.is_none() && classes.is_empty() && attrs.is_empty());
                    let level = match level {
                        HeadingLevel::H1 => "h1",
                        HeadingLevel::H2 => "h2",
                        HeadingLevel::H3 => "h3",
                        other => panic!("{other:?} in {markdown:?}"),
                    };
                    current = Some((level.to_owned(), String::new()));
                }
                Event::Start(Tag::List(None) | Tag::HtmlBlock) => {}
                Event::End(TagEnd::HtmlBlock) => {}
                Event::Start(Tag::Item) => current = Some(("li".to_owned(), String::new())),
                Event::Text(words) => match &mut current {
                    Some((_, text)) => text.push_str(&words),
                    None => panic!("text outside a block in {markdown:?}"),
                },
                Event::End(TagEnd::Paragraph) => {
                    if current.as_ref().is_some_and(|(kind, _)| kind == "p") {
                        found.extend(current.take());
                    }
                }
                Event::End(TagEnd::Heading(_)) | Event::End(TagEnd::Item) => {
                    found.extend(current.take());
                }
                Event::End(TagEnd::List(false)) => {}
                Event::Html(html) => found.push(("html".to_owned(), html.trim_end().to_owned())),
                other => panic!("{other:?} in {markdown:?}"),
            }
        }
        found
    }

    /// Words of a document that mean something to Markdown readers, and what is around them.
    fn hostile_words() -> Vec<String> {
        let words = [
            "![](https://example.com/x.png)",
            "![alt](https://example.com/x.png \"t\")",
            "<img src=x onerror=alert(1)>",
            "<script>alert(1)</script>",
            "<!-- a comment -->",
            "<https://example.com>",
            "<a@example.com>",
            "[x](javascript:alert(1))",
            "[x]: https://example.com",
            "[^1] and [^1]: a note",
            "[[Wiki link]]",
            "`code` and ``more``",
            "```",
            "~~~",
            "~~struck~~",
            "*em* _em_ **strong** __strong__",
            "| a | b |",
            "|---|---|",
            "# heading",
            "## heading ##",
            "heading {#id .class}",
            "1. first",
            "1) first",
            "2026. a year",
            "- item",
            "+ item",
            "* item",
            "- [ ] task",
            "> quote",
            "---",
            "***",
            "___",
            "===",
            "&lt;b&gt; &amp; &#60; &#x3C;",
            "$x^2$ and $$y$$",
            "H~2~O and x^2^",
            "term\n: definition",
            ": a definition of the block before",
            ":: two colons",
            "back\\slash at the end\\",
            "a line break  ",
            "\\*not em\\*",
            "日本語の*強調*と[リンク](x)",
            "隱私優先 # 標題 | 表格",
            "<",
            "&",
            "!",
            "#",
            "1.",
        ];
        words.iter().map(|word| word.to_string()).collect()
    }

    /// A text the worker could send: no control characters, no spaces at either end.
    fn as_sent(word: &str) -> String {
        word.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim_matches(' ')
            .to_owned()
    }

    #[test]
    fn hostile_words_are_text_in_a_paragraph_a_heading_and_a_list_item() {
        for word in hostile_words() {
            let word = as_sent(&word);
            let paragraph = escape(&word);
            assert_eq!(
                blocks(&paragraph),
                [("p".to_owned(), word.clone())],
                "{paragraph:?}"
            );
            for level in 1..=3 {
                let heading = format!("{} {}", "#".repeat(level), escape(&word));
                assert_eq!(
                    blocks(&heading),
                    [(format!("h{level}"), word.clone())],
                    "{heading:?}"
                );
            }
            let item = format!("- {}", escape(&word));
            assert_eq!(blocks(&item), [("li".to_owned(), word.clone())], "{item:?}");
        }
    }

    /// Random text of the characters Markdown readers care about, letters, digits, spaces and
    /// Chinese, always read back as itself.
    #[test]
    fn random_text_reads_back_as_itself() {
        let pool: Vec<char> = "\\`*_[]<>&!|~$#{}()+-=.:;'\"^@/%? 0123456789abcXYZ 隱私優先。、"
            .chars()
            .collect();
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..3_000 {
            let len = 1 + (next() % 40) as usize;
            let word: String = (0..len)
                .map(|_| pool[(next() % pool.len() as u64) as usize])
                .collect();
            let word = as_sent(&word);
            if word.is_empty() {
                continue;
            }
            let paragraph = escape(&word);
            assert_eq!(
                blocks(&paragraph),
                [("p".to_owned(), word.clone())],
                "{paragraph:?}"
            );
            let heading = format!("## {}", escape(&word));
            assert_eq!(
                blocks(&heading),
                [("h2".to_owned(), word.clone())],
                "{heading:?}"
            );
            let two = format!("Before\n\n{paragraph}");
            assert_eq!(
                blocks(&two),
                [
                    ("p".to_owned(), "Before".to_owned()),
                    ("p".to_owned(), word.clone())
                ],
                "{two:?}"
            );
        }
    }

    /// A block of the document is written after a paragraph, a heading and a list item: neither
    /// becomes anything else for it (a term of a definition list, a heading underline, a table).
    #[test]
    fn a_block_never_changes_the_block_before_it() {
        let before = [
            ("Before".to_owned(), ("p", "Before")),
            ("## Before".to_owned(), ("h2", "Before")),
            ("- Before".to_owned(), ("li", "Before")),
        ];
        for word in hostile_words() {
            let word = as_sent(&word);
            for (markdown, (kind, text)) in &before {
                let two = format!("{markdown}\n\n{}", escape(&word));
                assert_eq!(
                    blocks(&two),
                    [
                        (kind.to_string(), text.to_string()),
                        ("p".to_owned(), word.clone())
                    ],
                    "{two:?}"
                );
            }
        }
    }

    #[test]
    fn a_file_is_its_pages_with_headings_paragraphs_lists_and_pictures_in_order() {
        let pages = [
            MarkdownPage {
                number: 1,
                source: PageBlockSource::Text,
                blocks: vec![
                    text("A title", 1, 24.0, true),
                    text("A section", 1, 16.0, false),
                    text("A bold sub-section", 1, 14.0, true),
                    text("Not bold, so not a heading", 1, 14.0, false),
                    body("The body of the page, the size most letters have."),
                    PageBlock::Image { bounds: AREA },
                    text("• first point", 1, 12.0, false),
                    text("- second point", 1, 12.0, false),
                    body("1. stays a numbered paragraph"),
                    body("-5 degrees is not a list"),
                ],
                truncated: false,
            },
            MarkdownPage {
                number: 2,
                source: PageBlockSource::Text,
                blocks: vec![PageBlock::Image { bounds: AREA }],
                truncated: false,
            },
            MarkdownPage {
                number: 3,
                source: PageBlockSource::Text,
                blocks: vec![body("Cut off")],
                truncated: true,
            },
        ];
        let file = markdown_file(&pages, &EN);
        assert!(
            file.ends_with(".)\n") && !file.ends_with("\n\n"),
            "{file:?}"
        );
        assert!(!file.contains('\r'));
        let found = blocks(&file);
        let expected: Vec<(String, String)> = [
            ("html", "<!-- Page 1 -->"),
            ("h1", "A title"),
            ("h2", "A section"),
            ("h3", "A bold sub-section"),
            ("p", "Not bold, so not a heading"),
            ("p", "The body of the page, the size most letters have."),
            ("p", "(Picture)"),
            ("li", "first point"),
            ("li", "second point"),
            ("p", "1. stays a numbered paragraph"),
            ("p", "-5 degrees is not a list"),
            ("html", "<!-- Page 2 -->"),
            ("p", "(Picture)"),
            ("p", "(Page 2 has no text layer)"),
            ("html", "<!-- Page 3 -->"),
            ("p", "Cut off"),
            (
                "p",
                "(This page has too much text; the rest was not exported.)",
            ),
        ]
        .iter()
        .map(|(kind, text)| ((*kind).to_owned(), (*text).to_owned()))
        .collect();
        assert_eq!(found, expected, "{file}");
    }

    #[test]
    fn a_long_or_many_lined_block_is_never_a_heading() {
        let long = "x".repeat(MAX_HEADING_CHARS + 1);
        let pages = [MarkdownPage {
            number: 1,
            source: PageBlockSource::Text,
            blocks: vec![
                body("body text that sets the size"),
                text(&long, 1, 30.0, true),
                text("one two three four", 4, 30.0, true),
            ],
            truncated: false,
        }];
        let found = blocks(&markdown_file(&pages, &EN));
        assert_eq!(found[2].0, "p");
        assert_eq!(found[3], ("p".to_owned(), "one two three four".to_owned()));
    }

    #[test]
    fn the_body_size_is_the_one_most_letters_have() {
        let pages = [MarkdownPage {
            number: 1,
            source: PageBlockSource::Text,
            // Fewer large letters than small ones: the small are the body.
            blocks: vec![
                text("Big but short", 1, 20.0, false),
                text(
                    "small letters, many more of them than the big ones",
                    2,
                    10.0,
                    false,
                ),
            ],
            truncated: false,
        }];
        assert_eq!(body_size(&pages), Some(10.0));
        let found = blocks(&markdown_file(&pages, &EN));
        assert_eq!(found[1], ("h1".to_owned(), "Big but short".to_owned()));
        assert_eq!(body_size(&[]), None);
    }

    #[test]
    fn a_recognised_scan_says_so_and_a_scan_with_nothing_recognised_says_that() {
        let pages = [
            MarkdownPage {
                number: 1,
                source: PageBlockSource::Recognised,
                blocks: vec![
                    text("FIFTY CITIES", 1, 30.0, false),
                    body("Recognised *text* <b> of a paragraph"),
                    body("Another paragraph"),
                ],
                truncated: false,
            },
            MarkdownPage {
                number: 2,
                source: PageBlockSource::Scan,
                blocks: Vec::new(),
                truncated: false,
            },
            MarkdownPage {
                number: 3,
                source: PageBlockSource::Text,
                blocks: Vec::new(),
                truncated: false,
            },
        ];
        let expected = |strings: &Strings, recognised: &str, scan: &str, no_text: &str| {
            vec![
                (
                    "html".to_owned(),
                    format!(
                        "<!-- {}{recognised} -->",
                        strings.annotation_summary_page(1)
                    ),
                ),
                ("h1".to_owned(), "FIFTY CITIES".to_owned()),
                (
                    "p".to_owned(),
                    "Recognised *text* <b> of a paragraph".to_owned(),
                ),
                ("p".to_owned(), "Another paragraph".to_owned()),
                ("html".to_owned(), strings.markdown_page_comment(2)),
                ("p".to_owned(), scan.to_owned()),
                ("html".to_owned(), strings.markdown_page_comment(3)),
                ("p".to_owned(), no_text.to_owned()),
            ]
        };
        assert_eq!(
            blocks(&markdown_file(&pages, &EN)),
            expected(
                &EN,
                ": recognised by OCR, may be wrong",
                "(Page 2 is a scan; no text was recognised in it)",
                "(Page 3 has no text layer)",
            )
        );
        assert_eq!(
            blocks(&markdown_file(&pages, &ZH_TW)),
            expected(
                &ZH_TW,
                "：OCR 辨識，可能有誤",
                "（第 2 頁是掃描頁，沒有辨識出文字）",
                "（第 3 頁沒有文字層）",
            )
        );
        // A recognised scan whose paragraphs were all left out has nothing recognised to show.
        let empty = [MarkdownPage {
            number: 4,
            source: PageBlockSource::Recognised,
            blocks: Vec::new(),
            truncated: true,
        }];
        let found = blocks(&markdown_file(&empty, &EN));
        assert_eq!(
            found[1],
            (
                "p".to_owned(),
                "(Page 4 is a scan; no text was recognised in it)".to_owned()
            )
        );

        // The pages the file says nothing was recognised in are the ones the export counts.
        let counted: Vec<bool> = pages
            .iter()
            .chain(&empty)
            .map(MarkdownPage::is_unrecognised_scan)
            .collect();
        assert_eq!(counted, [false, true, false, true]);
    }

    #[test]
    fn the_words_of_the_app_follow_the_language_and_only_the_app_writes_markup() {
        let pages = [MarkdownPage {
            number: 3,
            source: PageBlockSource::Text,
            blocks: vec![PageBlock::Image { bounds: AREA }],
            truncated: false,
        }];
        let file = markdown_file(&pages, &ZH_TW);
        assert_eq!(
            blocks(&file),
            [
                ("html".to_owned(), "<!-- 第 3 頁 -->".to_owned()),
                ("p".to_owned(), "（圖片）".to_owned()),
                ("p".to_owned(), "（第 3 頁沒有文字層）".to_owned()),
            ]
        );
        // What the app writes for itself never needs escaping, so it stays exactly as it is.
        for strings in [&ZH_TW, &EN] {
            for line in [
                strings.markdown_picture.to_owned(),
                strings.markdown_no_text_page(12),
                strings.markdown_scan_page(12),
                strings.markdown_page_truncated.to_owned(),
            ] {
                assert_eq!(escape(&line), line);
            }
            for comment in [
                strings.markdown_page_comment(12),
                strings.markdown_recognised_page_comment(12),
            ] {
                let inside = &comment["<!-- ".len()..comment.len() - " -->".len()];
                assert!(!inside.contains("--") && !inside.contains('>'), "{comment}");
            }
        }
    }
}
