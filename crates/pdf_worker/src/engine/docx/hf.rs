//! Repeating header, footer, and page-number detection for Word export (ADR 0041, #878, Card B).
//!
//! Runs a lightweight, memory-bounded Pass 1 over at most `MAX_HF_ANALYSIS_PAGES` pages, keeping
//! only text segments and horizontal rules inside the top/bottom header/footer zones (no body text,
//! no decoded image pixels, no full page drawings).
//!
//! Conservative promotion rules (never drop or fabricate text):
//! - A segment is promoted ONLY if its text is **exact-identical** across `>= 2` pages, OR if it
//!   matches a recognized page-number format whose number equals the source PDF page number (with
//!   at most a constant offset, e.g. unnumbered cover pages) on every matched page and whose total
//!   page count (when present) is identical and matches the expected source total.
//! - Arbitrary varying numbers (e.g. "Invoice 1001" / "Invoice 1002", dates, chapter numbers) are
//!   never merged and remain untouched in each page's body.
//! - `PAGE` is only emitted when the matched exported pages form a single contiguous ascending run
//!   (`num[i] - num[0] == pos[i] - pos[0]`), using `w:pgNumType w:start` on the first section of
//!   the starting page when `num[0] != pos[0] + 1` (never on continuous section breaks). Otherwise
//!   the segment stays literal in the page body.
//! - `NUMPAGES` is only emitted when the document's original total equals the exported page count;
//!   otherwise the total stays literal text so Word never shows the wrong denominator.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use mupdf::drawing::{DrawingItem, DrawingType};
use mupdf::text_page::TextBlockType;
use mupdf::{Page, WriteMode};

use super::layout::{
    HSeg, MAX_LAYOUT_DRAWING_ITEMS, MAX_LAYOUT_DRAWING_SEGMENTS, MAX_LAYOUT_TEXT_SEGMENTS,
    SegAccum, StyledSpan, TextSeg, VSeg, finite_quad_bounds, grid_boxes, meets_verticals,
    push_axis_segment, rgb_from_floats,
};
use super::page_text;
use super::{
    EngineError, NAMESPACES, PdfDocument, Style, XML_HEADER, escape, is_kept, margin,
    space_between, twips, write_run_rpr, write_run_xml,
};

/// Maximum visual lines allowed in a single promoted header or footer zone.
pub(super) const MAX_HF_LINES: usize = 3;
/// Maximum number of exported pages scanned in Pass 1 for repeating headers/footers.
/// Exports exceeding this bound skip header/footer extraction and fall back to Card A.
pub(super) const MAX_HF_ANALYSIS_PAGES: usize = 200;
/// Maximum total `word/header*.xml` and `word/footer*.xml` OPC parts emitted in one document.
pub(super) const MAX_HF_PARTS: usize = 16;
/// Per-page, per-zone cap on raw text segments collected during Pass 1.
const MAX_ZONE_SEGS_PER_PAGE: usize = 24;

/// Maximum font size (in points) considered for running headers/footers.
const MAX_HF_FONT_PT: f32 = 13.0;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum HSlot {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedPagePattern {
    prefix: String,
    page_range: (usize, usize),
    page_num: u32,
    total: Option<(String, (usize, usize), u32)>,
    suffix: String,
    explicit_format: bool,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PageTemplateKey {
    prefix: String,
    middle: Option<String>,
    suffix: String,
    explicit_format: bool,
}

struct PageZoneSummary {
    src_page: u32,
    width_pt: f32,
    height_pt: f32,
    top_segs: Vec<TextSeg>,
    bot_segs: Vec<TextSeg>,
    top_rules: Vec<HSeg>,
    bot_rules: Vec<HSeg>,
    body_item_count: usize,
    eligible: bool,
}

/// Identifies one exact text segment (by text and bounding-box origin) to strip from a page body
/// during Pass 2 because it was promoted into a `header*.xml` or `footer*.xml` part.
#[derive(Clone)]
pub(super) struct StripSegTarget {
    pub(super) plain: String,
    pub(super) x0: f32,
    pub(super) y0: f32,
}

/// Per-page instructions produced by Pass 1 and consumed during Pass 2 rendering.
#[derive(Default)]
pub(super) struct PageHfDirective {
    /// Active header part index (into `HfPlan::parts`), or `None` if this page has no header.
    pub(super) hdr_part: Option<usize>,
    /// Active footer part index (into `HfPlan::parts`), or `None` if this page has no footer.
    pub(super) ftr_part: Option<usize>,
    /// Optional `<w:pgNumType w:start="..."/>` for the FIRST section of this page only.
    pub(super) pg_num_start: Option<u32>,
    /// Segments to strip from the page's body in Pass 2.
    pub(super) strip_segs: Vec<StripSegTarget>,
    /// Optional header divider rule Y band (`(y_center, tol)`) to strip from body `hlines`.
    pub(super) strip_top_rule_y: Option<f32>,
    /// Optional footer divider rule Y band (`(y_center, tol)`) to strip from body `hlines`.
    pub(super) strip_bot_rule_y: Option<f32>,
    /// Where the header and the footer end on the page.
    hdr_ends: PartEnds,
    ftr_ends: PartEnds,
}

/// Where a header or footer ends on the right of the page, in points from the left.
#[derive(Clone, Copy, Default)]
struct PartEnds {
    /// Its text, which its last tab is made for.
    text_x1: f32,
    /// Its divider rule, if it has one.
    rule_x1: Option<f32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HfKind {
    Header,
    Footer,
}

pub(super) struct HfPart {
    pub(super) kind: HfKind,
    /// Relative target inside `word/`, e.g. `header1.xml` or `footer1.xml`.
    pub(super) target: String,
    /// Relationship ID in `word/_rels/document.xml.rels`, e.g. `rId2`.
    pub(super) rid: String,
    spec: HfPartSpec,
    /// The sections it is in; none before the first of them is written.
    fit: Option<SectionFit>,
}

/// The tightest of the sections a header or footer is in, in twips.
#[derive(Clone, Copy)]
struct SectionFit {
    /// The width of the text of the section.
    text_width: i64,
    /// Its margin on the right.
    right_margin: i64,
    /// How far the header or footer and its divider rule go on into that margin on the page.
    into_margin: i64,
    rule_into_margin: i64,
}

impl HfPart {
    pub(super) fn xml(&self) -> String {
        render_hf_part_xml(&self.spec, self.fit)
    }
}

pub(super) struct HfPlan {
    pub(super) parts: Vec<HfPart>,
    pub(super) pages: Vec<PageHfDirective>,
    /// Relationship ID base for images (`rId{image_rid_base + n}`).
    pub(super) image_rid_base: usize,
}

impl HfPlan {
    pub(super) fn empty(page_count: usize) -> Self {
        Self {
            parts: Vec::new(),
            pages: (0..page_count)
                .map(|_| PageHfDirective::default())
                .collect(),
            image_rid_base: 1,
        }
    }

    /// Takes note that the header and footer of the page at `position` are in a section `width` wide
    /// with the margins `left` and `right`, all in points.
    pub(super) fn note_section(&mut self, position: usize, width: f32, (left, right): (f32, f32)) {
        let (width, left, right) = (twips(width), twips(left), twips(right));
        let page = &self.pages[position];
        for (part, ends) in [
            (page.hdr_part, page.hdr_ends),
            (page.ftr_part, page.ftr_ends),
        ] {
            let Some(part) = part else { continue };
            let fit = SectionFit {
                text_width: width - left - right,
                right_margin: right,
                into_margin: twips(ends.text_x1) - (width - right),
                rule_into_margin: ends.rule_x1.map_or(0, |x1| twips(x1) - (width - right)),
            };
            let part = &mut self.parts[part];
            part.fit = Some(part.fit.map_or(fit, |other| SectionFit {
                text_width: fit.text_width.min(other.text_width),
                right_margin: fit.right_margin.min(other.right_margin),
                into_margin: fit.into_margin.max(other.into_margin),
                rule_into_margin: fit.rule_into_margin.max(other.rule_into_margin),
            }));
        }
    }

    pub(super) fn blank_header_xml() -> String {
        format!("{XML_HEADER}<w:hdr {NAMESPACES}><w:p/></w:hdr>")
    }

    pub(super) fn blank_footer_xml() -> String {
        format!("{XML_HEADER}<w:ftr {NAMESPACES}><w:p/></w:ftr>")
    }
}

#[derive(Clone, PartialEq, Eq)]
enum HfPiece {
    Span(StyledSpan),
    Tab,
    PageField { style: Style, cached: String },
    NumPagesField { style: Style, cached: String },
}

#[derive(Clone, PartialEq, Eq)]
struct HfLineSpec {
    align: Option<&'static str>,
    center_tab_twips: Option<i64>,
    right_tab_twips: Option<i64>,
    pieces: Vec<HfPiece>,
}

#[derive(Clone, PartialEq, Eq)]
struct HfPartSpec {
    kind: HfKind,
    lines: Vec<HfLineSpec>,
    /// Optional divider rule `(eighths, color_rgb)` on bottom (for header) or top (for footer).
    rule: Option<(u32, u32)>,
}

fn parse_pos_int(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 5 || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u32 = s.parse().ok()?;
    (v >= 1).then_some(v)
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn skip_spaces(s: &str, mut at: usize) -> usize {
    while at < s.len() {
        let ch = s[at..].chars().next().expect("valid utf8");
        if ch == ' ' || ch == '\t' || ch == '\u{3000}' {
            at += ch.len_utf8();
        } else {
            break;
        }
    }
    at
}

fn read_digits_at(s: &str, at: usize) -> Option<(usize, usize, u32)> {
    let start = at;
    let mut end = at;
    for b in s[at..].bytes() {
        if b.is_ascii_digit() {
            end += 1;
        } else {
            break;
        }
    }
    let val = parse_pos_int(&s[start..end])?;
    Some((start, end, val))
}

fn trailing_number_boundary_ok(rest: &str) -> bool {
    match rest.chars().next() {
        None => true,
        // Reject things like "Page 1.2" or "Page 1-A" or "Page 1a".
        Some(c) if c.is_ascii_alphanumeric() => false,
        Some('.') => !rest[1..].starts_with(|c: char| c.is_ascii_digit()),
        Some('-') => !rest[1..].starts_with(|c: char| c.is_ascii_alphanumeric()),
        Some(_) => true,
    }
}

/// Recognizes genuine page-number expressions (English "Page N of T" / "Page N", Chinese
/// "第 N 頁，共 T 頁" / "第 N/T 頁" / "第 N 頁", decorated "- N -" / "N / T", and bare "N").
/// Rejects arbitrary numbered text such as "Invoice 1001", "發票 1001", dates, or chapter titles.
fn parse_page_number_pattern(plain: &str) -> Option<ParsedPagePattern> {
    // 1. Chinese patterns: "第 <N> 頁 [sep] 共 <T> 頁", "第 <N>/<T> 頁", "第 <N> 頁"
    for (di_pos, _) in plain.match_indices('第') {
        let after_di = skip_spaces(plain, di_pos + '第'.len_utf8());
        let Some((p0, p1, page_num)) = read_digits_at(plain, after_di) else {
            continue;
        };
        let after_p = skip_spaces(plain, p1);

        // 1a. "第 <N> / <T> 頁" or "第 <N>／<T> 頁"
        if let Some(slash) = plain[after_p..]
            .chars()
            .next()
            .filter(|&c| c == '/' || c == '／')
        {
            let after_slash = skip_spaces(plain, after_p + slash.len_utf8());
            if let Some((t0, t1, total_num)) = read_digits_at(plain, after_slash) {
                let after_t = skip_spaces(plain, t1);
                if let Some(ye) = plain[after_t..]
                    .chars()
                    .next()
                    .filter(|&c| c == '頁' || c == '页')
                {
                    let _ = ye;
                    return Some(ParsedPagePattern {
                        prefix: plain[..p0].to_owned(),
                        page_range: (p0, p1),
                        page_num,
                        total: Some((plain[p1..t0].to_owned(), (t0, t1), total_num)),
                        suffix: plain[t1..].to_owned(),
                        explicit_format: true,
                    });
                }
            }
        }

        // 1b. "第 <N> 頁..."
        if let Some(ye) = plain[after_p..]
            .chars()
            .next()
            .filter(|&c| c == '頁' || c == '页')
        {
            let after_ye = after_p + ye.len_utf8();
            // Optional separator + "共 <T> 頁"
            let mut scan = after_ye;
            while scan < plain.len() {
                let ch = plain[scan..].chars().next().expect("valid utf8");
                if matches!(
                    ch,
                    ' ' | '\t' | '\u{3000}' | ',' | '，' | '/' | '／' | '、' | '|'
                ) {
                    scan += ch.len_utf8();
                } else {
                    break;
                }
            }
            if plain[scan..].starts_with('共') {
                let after_gong = skip_spaces(plain, scan + '共'.len_utf8());
                if let Some((t0, t1, total_num)) = read_digits_at(plain, after_gong) {
                    let after_t = skip_spaces(plain, t1);
                    if let Some(ye2) = plain[after_t..]
                        .chars()
                        .next()
                        .filter(|&c| c == '頁' || c == '页')
                    {
                        let _end = after_t + ye2.len_utf8();
                        return Some(ParsedPagePattern {
                            prefix: plain[..p0].to_owned(),
                            page_range: (p0, p1),
                            page_num,
                            total: Some((plain[p1..t0].to_owned(), (t0, t1), total_num)),
                            suffix: plain[t1..].to_owned(),
                            explicit_format: true,
                        });
                    }
                }
            }
            // Standalone "第 <N> 頁"
            return Some(ParsedPagePattern {
                prefix: plain[..p0].to_owned(),
                page_range: (p0, p1),
                page_num,
                total: None,
                suffix: plain[p1..].to_owned(),
                explicit_format: true,
            });
        }
    }

    // 2. English patterns: "Page <N> of <T>", "Page <N> / <T>", "Pg. <N> of <T>", "Page <N>"
    let lower = plain.to_ascii_lowercase();
    for kw in ["page ", "pg. ", "pg "] {
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(kw) {
            let kw_pos = search_from + rel;
            search_from = kw_pos + 1;
            let boundary_before = kw_pos == 0
                || !plain[..kw_pos]
                    .chars()
                    .next_back()
                    .is_some_and(is_ascii_word_char);
            if !boundary_before {
                continue;
            }
            let after_kw = skip_spaces(plain, kw_pos + kw.len());
            let Some((p0, p1, page_num)) = read_digits_at(plain, after_kw) else {
                continue;
            };
            if !trailing_number_boundary_ok(&plain[p1..]) {
                continue;
            }
            // Try total separator: " of ", " / ", "/"
            let after_p = skip_spaces(plain, p1);
            let total_start = if lower[after_p..].starts_with("of ") {
                Some(skip_spaces(plain, after_p + 3))
            } else if plain[after_p..].starts_with('/') {
                Some(skip_spaces(plain, after_p + 1))
            } else {
                None
            };
            if let Some(ts) = total_start
                && let Some((t0, t1, total_num)) = read_digits_at(plain, ts)
                && trailing_number_boundary_ok(&plain[t1..])
            {
                return Some(ParsedPagePattern {
                    prefix: plain[..p0].to_owned(),
                    page_range: (p0, p1),
                    page_num,
                    total: Some((plain[p1..t0].to_owned(), (t0, t1), total_num)),
                    suffix: plain[t1..].to_owned(),
                    explicit_format: true,
                });
            }
            return Some(ParsedPagePattern {
                prefix: plain[..p0].to_owned(),
                page_range: (p0, p1),
                page_num,
                total: None,
                suffix: plain[p1..].to_owned(),
                explicit_format: true,
            });
        }
    }

    // 3. Standalone decorated numbers or fractions (whole trimmed segment only).
    let trimmed_start = skip_spaces(plain, 0);
    let trimmed = plain[trimmed_start..].trim_end();
    let trimmed_end = trimmed_start + trimmed.len();
    if trimmed.is_empty() {
        return None;
    }

    // Matching wrappers: "- <inner> -", "– <inner> –", "— <inner> —", "[ <inner> ]", "( <inner> )"
    for (open, close) in [('-', '-'), ('–', '–'), ('—', '—'), ('[', ']'), ('(', ')')] {
        if trimmed.starts_with(open)
            && trimmed.ends_with(close)
            && trimmed.len() > open.len_utf8() + close.len_utf8()
        {
            let inner_start = skip_spaces(plain, trimmed_start + open.len_utf8());
            let inner_limit = trimmed_end - close.len_utf8();
            if let Some((p0, p1, page_num)) = read_digits_at(plain, inner_start) {
                let after_p = skip_spaces(plain, p1);
                if after_p == inner_limit {
                    return Some(ParsedPagePattern {
                        prefix: plain[..p0].to_owned(),
                        page_range: (p0, p1),
                        page_num,
                        total: None,
                        suffix: plain[p1..].to_owned(),
                        explicit_format: true,
                    });
                }
                if let Some(slash) = plain[after_p..inner_limit]
                    .chars()
                    .next()
                    .filter(|&c| c == '/' || c == '／')
                {
                    let after_slash = skip_spaces(plain, after_p + slash.len_utf8());
                    if let Some((t0, t1, total_num)) = read_digits_at(plain, after_slash)
                        && skip_spaces(plain, t1) == inner_limit
                    {
                        return Some(ParsedPagePattern {
                            prefix: plain[..p0].to_owned(),
                            page_range: (p0, p1),
                            page_num,
                            total: Some((plain[p1..t0].to_owned(), (t0, t1), total_num)),
                            suffix: plain[t1..].to_owned(),
                            explicit_format: true,
                        });
                    }
                }
            }
        }
    }

    // Bare fraction "<N> / <T>" or "<N>/<T>" or "<N>／<T>"
    if let Some((p0, p1, page_num)) = read_digits_at(plain, trimmed_start) {
        let after_p = skip_spaces(plain, p1);
        if after_p == trimmed_end {
            // Bare standalone integer "<N>"
            return Some(ParsedPagePattern {
                prefix: plain[..p0].to_owned(),
                page_range: (p0, p1),
                page_num,
                total: None,
                suffix: plain[p1..].to_owned(),
                explicit_format: false,
            });
        }
        if let Some(slash) = plain[after_p..trimmed_end]
            .chars()
            .next()
            .filter(|&c| c == '/' || c == '／')
        {
            let after_slash = skip_spaces(plain, after_p + slash.len_utf8());
            if let Some((t0, t1, total_num)) = read_digits_at(plain, after_slash)
                && skip_spaces(plain, t1) == trimmed_end
            {
                return Some(ParsedPagePattern {
                    prefix: plain[..p0].to_owned(),
                    page_range: (p0, p1),
                    page_num,
                    total: Some((plain[p1..t0].to_owned(), (t0, t1), total_num)),
                    suffix: plain[t1..].to_owned(),
                    explicit_format: true,
                });
            }
        }
    }

    None
}

fn classify_h_slot(seg: &TextSeg, width_pt: f32) -> HSlot {
    let mid = 0.5 * (seg.x0 + seg.x1);
    if (mid - 0.5 * width_pt).abs() <= 28.0 && seg.x0 > width_pt * 0.18 && seg.x1 < width_pt * 0.82
    {
        HSlot::Center
    } else if seg.x0 > width_pt * 0.45 && (width_pt - seg.x1) <= 120.0 {
        HSlot::Right
    } else {
        HSlot::Left
    }
}

fn slice_styled_spans(spans: &[StyledSpan], start: usize, end: usize) -> Vec<StyledSpan> {
    if start >= end {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for sp in spans {
        let sp_start = cursor;
        let sp_end = cursor + sp.text.len();
        cursor = sp_end;
        let ov_start = sp_start.max(start);
        let ov_end = sp_end.min(end);
        if ov_start < ov_end {
            let sub = &sp.text[ov_start - sp_start..ov_end - sp_start];
            if !sub.is_empty() {
                out.push(StyledSpan {
                    style: sp.style,
                    text: sub.to_owned(),
                });
            }
        }
    }
    out
}

fn style_at_byte(spans: &[StyledSpan], byte_pos: usize) -> Style {
    let mut cursor = 0usize;
    for sp in spans {
        let next = cursor + sp.text.len();
        if byte_pos < next {
            return sp.style;
        }
        cursor = next;
    }
    spans.first().expect("non-empty spans").style
}

/// Lightweight Pass 1 extractor for one page: keeps ONLY top/bottom zone segments and nearby
/// horizontal divider rules; never decodes image pixels or retains body text segments.
fn extract_zone_summary(
    page: &Page,
    src_page: u32,
    width_pt: f32,
    height_pt: f32,
) -> Result<PageZoneSummary, EngineError> {
    let bounds = page.bounds()?;
    let (ox, oy) = if bounds.x0.is_finite() && bounds.y0.is_finite() {
        (bounds.x0, bounds.y0)
    } else {
        (0.0, 0.0)
    };

    let (tp, looks) = page_text::read(page)?;
    let mut looks = looks.into_iter();

    let mut top_segs = Vec::new();
    let mut bot_segs = Vec::new();
    let mut body_item_count = 0usize;
    let mut total_segs = 0usize;
    let mut eligible = true;
    let mut scratch = Vec::with_capacity(4);

    let top_y0_lim = height_pt * 0.11;
    let top_y1_lim = height_pt * 0.14;
    let bot_y1_lim = height_pt * 0.89;
    let bot_y0_lim = height_pt * 0.86;

    'blocks: for block in tp.blocks() {
        match block.r#type() {
            TextBlockType::Text => {
                for line in block.lines() {
                    let vertical = line.wmode() == WriteMode::Vertical;
                    let mut acc = SegAccum::new(vertical);
                    let mut prev_char: Option<(char, f32)> = None;

                    for ch in line.chars() {
                        let look = looks.next().flatten();
                        let Some((c, flags)) = ch.char().filter(|c| is_kept(*c)).zip(look) else {
                            continue;
                        };
                        let Some((gx0, gy0, gx1, gy1)) = finite_quad_bounds(&ch.quad(), ox, oy)
                        else {
                            eligible = false;
                            break 'blocks;
                        };
                        let style = Style::with_flags(&ch, c, flags);
                        let raw_size = ch.size();
                        let char_size = if raw_size.is_finite() {
                            raw_size.clamp(4.0, 200.0)
                        } else {
                            11.0
                        };
                        let origin_y = ch.origin().y - oy;
                        let cur_y = if origin_y.is_finite() { origin_y } else { gy1 };

                        if !vertical && let Some((pc, px1)) = prev_char {
                            let gap = gx0 - px1;
                            let split_thresh = (char_size * 1.65).max(14.0);
                            if gap > split_thresh && !acc.spans.is_empty() {
                                acc.flush(&mut scratch);
                                acc.reset_bounds();
                            } else if gap > char_size * 0.18
                                && space_between(pc, c)
                                && let Some(last) = acc.spans.last_mut()
                            {
                                last.text.push(' ');
                            }
                        }

                        acc.x0 = acc.x0.min(gx0);
                        acc.y0 = acc.y0.min(gy0);
                        acc.x1 = acc.x1.max(gx1);
                        acc.y1 = acc.y1.max(gy1);
                        acc.baseline_y = cur_y;
                        acc.size_sum += char_size;
                        acc.glyph_count += 1;

                        if let Some(last) = acc.spans.last_mut()
                            && last.style == style
                        {
                            last.text.push(c);
                        } else {
                            acc.spans.push(StyledSpan {
                                style,
                                text: c.to_string(),
                            });
                        }
                        prev_char = Some((c, gx1));
                    }
                    acc.flush(&mut scratch);

                    for seg in scratch.drain(..) {
                        total_segs += 1;
                        if total_segs > MAX_LAYOUT_TEXT_SEGMENTS {
                            eligible = false;
                            break 'blocks;
                        }
                        if !seg.vertical
                            && seg.size_pt <= MAX_HF_FONT_PT
                            && seg.y0 <= top_y0_lim
                            && seg.y1 <= top_y1_lim
                        {
                            if top_segs.len() < MAX_ZONE_SEGS_PER_PAGE {
                                top_segs.push(seg);
                            } else {
                                body_item_count += 1;
                            }
                        } else if !seg.vertical
                            && seg.size_pt <= MAX_HF_FONT_PT
                            && seg.y1 >= bot_y1_lim
                            && seg.y0 >= bot_y0_lim
                        {
                            if bot_segs.len() < MAX_ZONE_SEGS_PER_PAGE {
                                bot_segs.push(seg);
                            } else {
                                body_item_count += 1;
                            }
                        } else {
                            body_item_count += 1;
                        }
                    }
                }
            }
            TextBlockType::Image => {
                let b = block.bounds();
                let (w, h) = (b.x1 - b.x0, b.y1 - b.y0);
                if w.is_finite() && h.is_finite() && w >= 2.0 && h >= 2.0 {
                    body_item_count += 1;
                }
            }
            _ => {}
        }
    }

    let mut top_rules = Vec::new();
    let mut bot_rules = Vec::new();
    if eligible {
        if let Ok(drawings) = page.drawings() {
            let mut item_count = 0usize;
            let mut tmp_h = Vec::new();
            let mut tmp_v = Vec::new();
            // Every line of the page, to tell the border of a table from a divider.
            let mut all_h: Vec<HSeg> = Vec::new();
            let mut all_v: Vec<VSeg> = Vec::new();
            let min_rule_w = width_pt * 0.40;
            'drawings: for d in drawings {
                let is_stroked = matches!(
                    d.drawing_type,
                    DrawingType::Stroke | DrawingType::FillStroke
                );
                let is_filled =
                    matches!(d.drawing_type, DrawingType::Fill | DrawingType::FillStroke);
                let stroke_rgb = d.color.map(rgb_from_floats).unwrap_or(0);
                let stroke_w = d
                    .width
                    .filter(|w| w.is_finite())
                    .unwrap_or(0.75)
                    .clamp(0.25, 6.0);

                for item in &d.items {
                    item_count += 1;
                    if item_count > MAX_LAYOUT_DRAWING_ITEMS {
                        eligible = false;
                        break 'drawings;
                    }
                    tmp_h.clear();
                    tmp_v.clear();
                    if is_stroked && d.stroke_opacity.unwrap_or(1.0) > 0.05 {
                        match item {
                            DrawingItem::Line(p0, p1) => {
                                push_axis_segment(
                                    (*p0, *p1),
                                    (ox, oy),
                                    (stroke_w, stroke_rgb),
                                    &mut tmp_h,
                                    &mut tmp_v,
                                );
                            }
                            DrawingItem::Rect { rect, .. } => {
                                let (rx0, ry0, rx1, ry1) =
                                    (rect.x0 - ox, rect.y0 - oy, rect.x1 - ox, rect.y1 - oy);
                                if rx0.is_finite()
                                    && ry0.is_finite()
                                    && rx1.is_finite()
                                    && ry1.is_finite()
                                {
                                    let (ax0, ax1) = (rx0.min(rx1), rx0.max(rx1));
                                    let (ay0, ay1) = (ry0.min(ry1), ry0.max(ry1));
                                    if (ay1 - ay0) >= 10.0 {
                                        for x in [ax0, ax1] {
                                            tmp_v.push(VSeg {
                                                x,
                                                y0: ay0,
                                                y1: ay1,
                                                width_pt: stroke_w,
                                                color: stroke_rgb,
                                            });
                                        }
                                    }
                                    if (ax1 - ax0) >= 10.0 {
                                        tmp_h.push(HSeg {
                                            y: ay0,
                                            x0: ax0,
                                            x1: ax1,
                                            width_pt: stroke_w,
                                            color: stroke_rgb,
                                        });
                                        tmp_h.push(HSeg {
                                            y: ay1,
                                            x0: ax0,
                                            x1: ax1,
                                            width_pt: stroke_w,
                                            color: stroke_rgb,
                                        });
                                    }
                                }
                            }
                            DrawingItem::Quad(q) => {
                                for (a, b) in
                                    [(q.ul, q.ur), (q.ur, q.lr), (q.lr, q.ll), (q.ll, q.ul)]
                                {
                                    push_axis_segment(
                                        (a, b),
                                        (ox, oy),
                                        (stroke_w, stroke_rgb),
                                        &mut tmp_h,
                                        &mut tmp_v,
                                    );
                                }
                            }
                            DrawingItem::Curve(..) => {}
                        }
                    }
                    if is_filled
                        && d.fill_opacity.unwrap_or(1.0) > 0.05
                        && let DrawingItem::Rect { rect, .. } = item
                    {
                        let fill_rgb = d.fill.map(rgb_from_floats).unwrap_or(0xFF_FFFF);
                        if fill_rgb != 0xFF_FFFF {
                            let (rx0, ry0, rx1, ry1) =
                                (rect.x0 - ox, rect.y0 - oy, rect.x1 - ox, rect.y1 - oy);
                            if rx0.is_finite()
                                && ry0.is_finite()
                                && rx1.is_finite()
                                && ry1.is_finite()
                            {
                                let (ax0, ax1) = (rx0.min(rx1), rx0.max(rx1));
                                let (ay0, ay1) = (ry0.min(ry1), ry0.max(ry1));
                                let (rw, rh) = (ax1 - ax0, ay1 - ay0);
                                if rh <= 3.5 && rw >= 12.0 {
                                    tmp_h.push(HSeg {
                                        y: 0.5 * (ay0 + ay1),
                                        x0: ax0,
                                        x1: ax1,
                                        width_pt: rh.max(0.5),
                                        color: fill_rgb,
                                    });
                                } else if rw <= 3.5 && rh >= 12.0 {
                                    tmp_v.push(VSeg {
                                        x: 0.5 * (ax0 + ax1),
                                        y0: ay0,
                                        y1: ay1,
                                        width_pt: rw.max(0.5),
                                        color: fill_rgb,
                                    });
                                }
                            }
                        }
                    }
                    let room =
                        MAX_LAYOUT_DRAWING_SEGMENTS.saturating_sub(all_h.len() + all_v.len());
                    all_h.extend(tmp_h.iter().take(room));
                    let room =
                        MAX_LAYOUT_DRAWING_SEGMENTS.saturating_sub(all_h.len() + all_v.len());
                    all_v.extend(tmp_v.iter().take(room));
                    for h in &tmp_h {
                        if (h.x1 - h.x0) >= min_rule_w {
                            if h.y <= height_pt * 0.20 && top_rules.len() < 8 {
                                top_rules.push(*h);
                            } else if h.y >= height_pt * 0.80 && bot_rules.len() < 8 {
                                bot_rules.push(*h);
                            }
                        }
                    }
                }
            }
            // A table right below the header, or right above the footer, keeps its border and its
            // text, also a heading that is the same on every page.
            if eligible {
                // With more lines than this, the page is written without tables.
                let grids = if all_h.len() + all_v.len() < MAX_LAYOUT_DRAWING_SEGMENTS {
                    grid_boxes(&all_h, &all_v)
                } else {
                    Vec::new()
                };
                let on_grid = |rule: &HSeg| {
                    grids.iter().any(|grid| {
                        grid.y0 - 2.5 <= rule.y
                            && rule.y <= grid.y1 + 2.5
                            && rule.x0 < grid.x1
                            && grid.x0 < rule.x1
                    }) && (meets_verticals(rule, &all_v)
                        // A divider very close to the table, which has a border of its own.
                        || !all_h.iter().any(|h| {
                            let off = (h.y - rule.y).abs();
                            off > 0.5 && off <= 4.5 && meets_verticals(h, &all_v)
                        }))
                };
                top_rules.retain(|rule| !on_grid(rule));
                bot_rules.retain(|rule| !on_grid(rule));
                for segs in [&mut top_segs, &mut bot_segs] {
                    let before = segs.len();
                    segs.retain(|seg| {
                        let (cx, cy) = (0.5 * (seg.x0 + seg.x1), 0.5 * (seg.y0 + seg.y1));
                        !grids.iter().any(|grid| {
                            grid.x0 <= cx && cx <= grid.x1 && grid.y0 <= cy && cy <= grid.y1
                        })
                    });
                    body_item_count += before - segs.len();
                }
            }
        } else {
            eligible = false;
        }
    }

    if !eligible {
        top_segs.clear();
        bot_segs.clear();
        top_rules.clear();
        bot_rules.clear();
    }

    Ok(PageZoneSummary {
        src_page,
        width_pt,
        height_pt,
        top_segs,
        bot_segs,
        top_rules,
        bot_rules,
        body_item_count,
        eligible,
    })
}

#[derive(Clone)]
enum PromotedSegKind {
    Static,
    PageNumber {
        parsed: ParsedPagePattern,
        use_numpages_field: bool,
        first_page_num: u32,
        export_page_count: usize,
    },
}

#[derive(Clone)]
struct PromotedEntry {
    group_id: usize,
    seg_idx: usize,
    slot: HSlot,
    kind: PromotedSegKind,
}

fn count_visual_lines(segs: &[TextSeg], height_pt: f32, is_top: bool) -> usize {
    if segs.is_empty() {
        return 0;
    }
    let mut ys: Vec<f32> = segs
        .iter()
        .map(|s| {
            if is_top {
                s.baseline_y
            } else {
                height_pt - s.baseline_y
            }
        })
        .collect();
    ys.sort_by(f32::total_cmp);
    let mut lines = 1usize;
    let mut cur = ys[0];
    for &y in &ys[1..] {
        if (y - cur).abs() > 5.0 {
            lines += 1;
            cur = y;
        }
    }
    lines
}

/// Analyzes one zone (top or bottom) across all pages and returns per-page candidate promoted
/// segments (static text and page-number patterns). Page-number start values and cross-zone
/// conflicts are resolved jointly across headers and footers in `analyze_headers_footers`.
fn analyze_zone(
    summaries: &[PageZoneSummary],
    is_top: bool,
    src_doc_page_count: u32,
    next_group_id: &mut usize,
) -> Vec<Vec<PromotedEntry>> {
    let n = summaries.len();
    let mut promoted: Vec<Vec<PromotedEntry>> = vec![Vec::new(); n];
    let mut claimed: Vec<Vec<bool>> = summaries
        .iter()
        .map(|s| {
            let len = if is_top {
                s.top_segs.len()
            } else {
                s.bot_segs.len()
            };
            vec![false; len]
        })
        .collect();

    // Pre-filter: pages whose zone already has > MAX_HF_LINES visual lines or >= MAX_ZONE_SEGS_PER_PAGE
    // segments are skipped for this zone.
    let zone_ok: Vec<bool> = summaries
        .iter()
        .map(|s| {
            if !s.eligible {
                return false;
            }
            let segs = if is_top { &s.top_segs } else { &s.bot_segs };
            !segs.is_empty()
                && segs.len() < MAX_ZONE_SEGS_PER_PAGE
                && count_visual_lines(segs, s.height_pt, is_top) <= MAX_HF_LINES
        })
        .collect();

    // 1. Exact-identical static text across >= 2 pages.
    let mut static_groups: BTreeMap<(i32, HSlot, String), Vec<(usize, usize)>> = BTreeMap::new();
    for (pos, summary) in summaries.iter().enumerate() {
        if !zone_ok[pos] {
            continue;
        }
        let segs = if is_top {
            &summary.top_segs
        } else {
            &summary.bot_segs
        };
        for (si, seg) in segs.iter().enumerate() {
            let y_edge = if is_top {
                seg.baseline_y
            } else {
                summary.height_pt - seg.baseline_y
            };
            let y_bucket = (y_edge / 6.0).round() as i32;
            let slot = classify_h_slot(seg, summary.width_pt);
            static_groups
                .entry((y_bucket, slot, seg.plain.clone()))
                .or_default()
                .push((pos, si));
        }
    }

    for ((_, slot, _), hits) in static_groups {
        let mut by_page: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (pos, si) in hits {
            by_page.entry(pos).or_default().push(si);
        }
        // Only promote if each matched page has a unique segment at this slot and >= 2 pages match.
        if by_page.len() < 2 || by_page.values().any(|v| v.len() != 1) {
            continue;
        }
        let gid = *next_group_id;
        *next_group_id += 1;
        for (pos, sis) in by_page {
            let si = sis[0];
            if claimed[pos][si] {
                continue;
            }
            claimed[pos][si] = true;
            promoted[pos].push(PromotedEntry {
                group_id: gid,
                seg_idx: si,
                slot,
                kind: PromotedSegKind::Static,
            });
        }
    }

    // 2. Recognized page-number patterns (for unclaimed segments only).
    type PageNumHit = (usize, usize, ParsedPagePattern);
    let mut pn_groups: BTreeMap<(i32, HSlot, PageTemplateKey), Vec<PageNumHit>> = BTreeMap::new();
    for (pos, summary) in summaries.iter().enumerate() {
        if !zone_ok[pos] {
            continue;
        }
        let segs = if is_top {
            &summary.top_segs
        } else {
            &summary.bot_segs
        };
        for (si, seg) in segs.iter().enumerate() {
            if claimed[pos][si] {
                continue;
            }
            let Some(parsed) = parse_page_number_pattern(&seg.plain) else {
                continue;
            };
            let y_edge = if is_top {
                seg.baseline_y
            } else {
                summary.height_pt - seg.baseline_y
            };
            let y_bucket = (y_edge / 6.0).round() as i32;
            let slot = classify_h_slot(seg, summary.width_pt);
            let tpl = PageTemplateKey {
                prefix: parsed.prefix.clone(),
                middle: parsed.total.as_ref().map(|(m, _, _)| m.clone()),
                suffix: parsed.suffix.clone(),
                explicit_format: parsed.explicit_format,
            };
            pn_groups
                .entry((y_bucket, slot, tpl))
                .or_default()
                .push((pos, si, parsed));
        }
    }

    for ((_, slot, tpl), mut hits) in pn_groups {
        hits.sort_by_key(|(pos, _, _)| *pos);
        // Must have >= 2 distinct pages and at most 1 hit per page.
        if hits.len() < 2 {
            continue;
        }
        if hits.windows(2).any(|w| w[0].0 == w[1].0) {
            continue;
        }

        // Semantic check 1: every page's number must equal `src_page + 1 + delta` for a single
        // constant `delta` across all matched pages.
        let first_src_1 = i64::from(summaries[hits[0].0].src_page) + 1;
        let delta = i64::from(hits[0].2.page_num) - first_src_1;
        let consistent_src_offset = hits.iter().all(|(pos, _, parsed)| {
            let src_1 = i64::from(summaries[*pos].src_page) + 1;
            i64::from(parsed.page_num) - src_1 == delta
        });
        if !consistent_src_offset {
            continue;
        }
        // Bare unlabeled integers ("1", "2") require non-positive offset and <= src_doc_page_count
        // so bare serial numbers like "1001", "1002" are never mistaken for page numbers.
        if !tpl.explicit_format
            && (delta > 0 || hits.iter().any(|(_, _, p)| p.page_num > src_doc_page_count))
        {
            continue;
        }
        if delta > 10_000 {
            continue;
        }

        // Semantic check 2: if total is present, it must be identical on every matched page and
        // equal its expected source value.
        let mut total_val: Option<u32> = None;
        if tpl.middle.is_some() {
            let Some((_, _, first_tot)) = hits[0].2.total else {
                continue;
            };
            if !hits
                .iter()
                .all(|(_, _, p)| p.total.as_ref().is_some_and(|(_, _, t)| *t == first_tot))
            {
                continue;
            }
            let max_num = hits.iter().map(|(_, _, p)| p.page_num).max().unwrap_or(0);
            let expected_shifted = i64::from(src_doc_page_count) + delta;
            let total_matches_source = first_tot >= max_num
                && (i64::from(first_tot) == expected_shifted
                    || (delta < 0 && first_tot == src_doc_page_count));
            if !total_matches_source {
                continue;
            }
            total_val = Some(first_tot);
        }

        // Semantic check 3 (Bullet 3): exported pages must form a single contiguous ascending run
        // (`num[i] - num[0] == pos[i] - pos[0]`) so Word's `PAGE` field renders the exact original
        // page number on every page. Reversed or gapped exports stay literal in the body.
        let first_pos = hits[0].0;
        let first_num = hits[0].2.page_num;
        let contiguous_ascending = hits.iter().all(|(pos, _, parsed)| {
            i64::from(parsed.page_num) - i64::from(first_num) == (*pos as i64) - (first_pos as i64)
        });
        if !contiguous_ascending {
            continue;
        }

        // Only replace total with `NUMPAGES` when Word's `NUMPAGES` (= exported page count) equals
        // the original total; otherwise keep the total as literal text.
        let use_numpages_field = total_val.is_some_and(|t| t == n as u32);
        let gid = *next_group_id;
        *next_group_id += 1;

        for (pos, si, parsed) in hits {
            if claimed[pos][si] {
                continue;
            }
            claimed[pos][si] = true;
            promoted[pos].push(PromotedEntry {
                group_id: gid,
                seg_idx: si,
                slot,
                kind: PromotedSegKind::PageNumber {
                    parsed,
                    use_numpages_field,
                    first_page_num: first_num,
                    export_page_count: n,
                },
            });
        }
    }

    promoted
}

fn build_pieces_for_entry(seg: &TextSeg, kind: &PromotedSegKind) -> Vec<HfPiece> {
    match kind {
        PromotedSegKind::Static => seg.spans.iter().cloned().map(HfPiece::Span).collect(),
        PromotedSegKind::PageNumber {
            parsed,
            use_numpages_field,
            first_page_num,
            export_page_count,
        } => {
            let mut out = Vec::new();
            let (p0, p1) = parsed.page_range;
            for sp in slice_styled_spans(&seg.spans, 0, p0) {
                out.push(HfPiece::Span(sp));
            }
            out.push(HfPiece::PageField {
                style: style_at_byte(&seg.spans, p0),
                cached: first_page_num.to_string(),
            });
            if let Some((_, (t0, t1), _)) = &parsed.total {
                if *use_numpages_field {
                    for sp in slice_styled_spans(&seg.spans, p1, *t0) {
                        out.push(HfPiece::Span(sp));
                    }
                    out.push(HfPiece::NumPagesField {
                        style: style_at_byte(&seg.spans, *t0),
                        cached: export_page_count.to_string(),
                    });
                    for sp in slice_styled_spans(&seg.spans, *t1, seg.plain.len()) {
                        out.push(HfPiece::Span(sp));
                    }
                } else {
                    // Keep the original total as literal text so Word never shows the wrong count.
                    for sp in slice_styled_spans(&seg.spans, p1, seg.plain.len()) {
                        out.push(HfPiece::Span(sp));
                    }
                }
            } else {
                for sp in slice_styled_spans(&seg.spans, p1, seg.plain.len()) {
                    out.push(HfPiece::Span(sp));
                }
            }
            out
        }
    }
}

fn build_zone_part_spec(
    summary: &PageZoneSummary,
    entries: &[PromotedEntry],
    is_top: bool,
) -> Option<(HfPartSpec, Option<HSeg>, f32)> {
    if entries.is_empty() {
        return None;
    }
    let segs = if is_top {
        &summary.top_segs
    } else {
        &summary.bot_segs
    };
    let rules = if is_top {
        &summary.top_rules
    } else {
        &summary.bot_rules
    };

    // Group promoted entries into visual lines sorted top-to-bottom in page coordinates.
    let mut ordered: Vec<&PromotedEntry> = entries.iter().collect();
    ordered.sort_by(|a, b| {
        segs[a.seg_idx]
            .baseline_y
            .total_cmp(&segs[b.seg_idx].baseline_y)
            .then(segs[a.seg_idx].x0.total_cmp(&segs[b.seg_idx].x0))
    });

    let mut line_groups: Vec<Vec<&PromotedEntry>> = Vec::new();
    for entry in ordered {
        if let Some(last) = line_groups.last_mut()
            && (segs[last[0].seg_idx].baseline_y - segs[entry.seg_idx].baseline_y).abs() <= 5.0
        {
            last.push(entry);
        } else {
            line_groups.push(vec![entry]);
        }
    }
    if line_groups.len() > MAX_HF_LINES {
        return None;
    }

    let default_m = margin(summary.width_pt, summary.height_pt);
    let min_x = entries
        .iter()
        .map(|e| segs[e.seg_idx].x0)
        .fold(f32::INFINITY, f32::min);
    let max_x = entries
        .iter()
        .map(|e| segs[e.seg_idx].x1)
        .fold(f32::NEG_INFINITY, f32::max);
    let left_m = if min_x.is_finite() {
        min_x.clamp(24.0, 80.0)
    } else {
        default_m
    };
    let right_m = if max_x.is_finite() {
        (summary.width_pt - max_x).clamp(24.0, 80.0)
    } else {
        default_m
    };
    let content_w = (summary.width_pt - left_m - right_m).max(180.0);
    let right_tab = twips(content_w);
    let center_tab = twips(content_w * 0.5);

    let mut lines = Vec::with_capacity(line_groups.len());
    for mut group in line_groups {
        group.sort_by(|a, b| segs[a.seg_idx].x0.total_cmp(&segs[b.seg_idx].x0));
        if group.len() == 1 {
            let e = group[0];
            let align = match e.slot {
                HSlot::Left => Some("left"),
                HSlot::Center => Some("center"),
                HSlot::Right => Some("right"),
            };
            lines.push(HfLineSpec {
                align,
                center_tab_twips: None,
                right_tab_twips: None,
                pieces: build_pieces_for_entry(&segs[e.seg_idx], &e.kind),
            });
        } else {
            let has_center = group.iter().any(|e| e.slot == HSlot::Center);
            let has_right = group.iter().any(|e| e.slot == HSlot::Right);
            let mut pieces = Vec::new();
            let mut first = true;
            for e in &group {
                if !first || e.slot != HSlot::Left {
                    pieces.push(HfPiece::Tab);
                }
                first = false;
                pieces.extend(build_pieces_for_entry(&segs[e.seg_idx], &e.kind));
            }
            lines.push(HfLineSpec {
                align: None,
                center_tab_twips: has_center.then_some(center_tab),
                right_tab_twips: (has_right || group.len() >= 2).then_some(right_tab),
                pieces,
            });
        }
    }

    // Attach a divider rule only if ALL zone segments near the rule's baseline were promoted (so
    // a partially promoted line doesn't leave a lone body segment separated from its rule).
    let promoted_set: BTreeSet<usize> = entries.iter().map(|e| e.seg_idx).collect();
    let anchor_y = if is_top {
        entries
            .iter()
            .map(|e| segs[e.seg_idx].y1)
            .fold(f32::NEG_INFINITY, f32::max)
    } else {
        entries
            .iter()
            .map(|e| segs[e.seg_idx].y0)
            .fold(f32::INFINITY, f32::min)
    };
    let all_near_promoted = segs
        .iter()
        .enumerate()
        .all(|(idx, s)| promoted_set.contains(&idx) || (s.baseline_y - anchor_y).abs() > 12.0);
    let rule_match = if all_near_promoted {
        rules.iter().find(|h| {
            if is_top {
                h.y >= anchor_y - 4.0 && h.y <= anchor_y + 18.0
            } else {
                h.y <= anchor_y + 4.0 && h.y >= anchor_y - 18.0
            }
        })
    } else {
        None
    };

    let rule = rule_match.map(|h| (((h.width_pt * 8.0).round() as u32).clamp(2, 24), h.color));

    Some((
        HfPartSpec {
            kind: if is_top {
                HfKind::Header
            } else {
                HfKind::Footer
            },
            lines,
            rule,
        },
        rule_match.copied(),
        left_m + content_w,
    ))
}

/// How far the paragraph of `line` goes on into the margin on the right, in twips. Word (`SETTINGS`)
/// moves a tab that is past the end of the paragraph back to that end, so a paragraph with such a tab
/// ends where the header or footer does on the page. The divider rule is as long as the paragraph, so
/// one that `has_rule` ends where the page has the end of the rule if that is further.
fn into_margin(line: &HfLineSpec, has_rule: bool, fit: SectionFit) -> i64 {
    let tabs = [line.center_tab_twips, line.right_tab_twips];
    let last_tab = tabs.into_iter().flatten().max().unwrap_or(0);
    let past = last_tab - fit.text_width;
    if past <= 0 {
        return 0;
    }
    let past = past.min(fit.into_margin);
    let past = if has_rule {
        past.max(fit.rule_into_margin)
    } else {
        past
    };
    // Not off the paper.
    past.min(fit.right_margin)
}

fn render_hf_part_xml(spec: &HfPartSpec, fit: Option<SectionFit>) -> String {
    let root = match spec.kind {
        HfKind::Header => "hdr",
        HfKind::Footer => "ftr",
    };
    let mut out = String::from(XML_HEADER);
    let _ = write!(out, "<w:{root} {NAMESPACES}>");

    let line_count = spec.lines.len();
    for (idx, line) in spec.lines.iter().enumerate() {
        out.push_str("<w:p><w:pPr>");
        let has_rule = spec.rule.is_some()
            && match spec.kind {
                HfKind::Header => idx + 1 == line_count,
                HfKind::Footer => idx == 0,
            };
        // OOXML CT_PPr order: pBdr, tabs, spacing, ind, jc.
        if let Some((sz, color)) = spec.rule {
            if spec.kind == HfKind::Header && idx + 1 == line_count {
                let _ = write!(
                    out,
                    "<w:pBdr><w:bottom w:val=\"single\" w:sz=\"{sz}\" w:space=\"4\" w:color=\"{color:06X}\"/></w:pBdr>"
                );
            } else if spec.kind == HfKind::Footer && idx == 0 {
                let _ = write!(
                    out,
                    "<w:pBdr><w:top w:val=\"single\" w:sz=\"{sz}\" w:space=\"4\" w:color=\"{color:06X}\"/></w:pBdr>"
                );
            }
        }
        if line.center_tab_twips.is_some() || line.right_tab_twips.is_some() {
            out.push_str("<w:tabs>");
            if let Some(pos) = line.center_tab_twips {
                let _ = write!(out, "<w:tab w:val=\"center\" w:pos=\"{pos}\"/>");
            }
            if let Some(pos) = line.right_tab_twips {
                let _ = write!(out, "<w:tab w:val=\"right\" w:pos=\"{pos}\"/>");
            }
            out.push_str("</w:tabs>");
        }
        out.push_str("<w:spacing w:before=\"0\" w:after=\"0\"/>");
        let into_margin = fit.map_or(0, |fit| into_margin(line, has_rule, fit));
        if into_margin > 0 {
            let _ = write!(out, "<w:ind w:right=\"-{into_margin}\"/>");
        }
        if let Some(align) = line.align {
            let _ = write!(out, "<w:jc w:val=\"{align}\"/>");
        }
        out.push_str("</w:pPr>");

        for piece in &line.pieces {
            match piece {
                HfPiece::Span(sp) => {
                    if !sp.text.is_empty() {
                        write_run_xml(sp.style, &sp.text, &mut out);
                    }
                }
                HfPiece::Tab => out.push_str("<w:r><w:tab/></w:r>"),
                HfPiece::PageField { style, cached } => {
                    out.push_str("<w:fldSimple w:instr=\" PAGE \"><w:r>");
                    write_run_rpr(*style, &mut out);
                    out.push_str("<w:t>");
                    escape(cached, &mut out);
                    out.push_str("</w:t></w:r></w:fldSimple>");
                }
                HfPiece::NumPagesField { style, cached } => {
                    out.push_str("<w:fldSimple w:instr=\" NUMPAGES \"><w:r>");
                    write_run_rpr(*style, &mut out);
                    out.push_str("<w:t>");
                    escape(cached, &mut out);
                    out.push_str("</w:t></w:r></w:fldSimple>");
                }
            }
        }
        out.push_str("</w:p>");
    }

    let _ = write!(out, "</w:{root}>");
    out
}

struct PageNumberGroup {
    group_id: usize,
    is_top: bool,
    /// Sorted by exported page position ascending, with distinct positions.
    hits: Vec<(usize, u32)>,
}

fn collect_page_number_groups(
    top_promoted: &[Vec<PromotedEntry>],
    bot_promoted: &[Vec<PromotedEntry>],
) -> Vec<PageNumberGroup> {
    let mut map: BTreeMap<usize, (bool, Vec<(usize, u32)>)> = BTreeMap::new();
    for (pos, entries) in top_promoted.iter().enumerate() {
        for e in entries {
            if let PromotedSegKind::PageNumber { parsed, .. } = &e.kind {
                map.entry(e.group_id)
                    .or_insert_with(|| (true, Vec::new()))
                    .1
                    .push((pos, parsed.page_num));
            }
        }
    }
    for (pos, entries) in bot_promoted.iter().enumerate() {
        for e in entries {
            if let PromotedSegKind::PageNumber { parsed, .. } = &e.kind {
                map.entry(e.group_id)
                    .or_insert_with(|| (false, Vec::new()))
                    .1
                    .push((pos, parsed.page_num));
            }
        }
    }
    map.into_iter()
        .map(|(group_id, (is_top, hits))| PageNumberGroup {
            group_id,
            is_top,
            hits,
        })
        .collect()
}

/// Computes per-page `<w:pgNumType w:start="..."/>` directives for `groups` and simulates Word's
/// single document page counter from page 0 to `page_count - 1` (incrementing by 1 each page and
/// resetting whenever `w:start` is set). Returns `Some(pg_num_starts)` if and only if every
/// promoted `PAGE` occurrence in `groups` evaluates to its exact original PDF page number.
fn simulate_word_page_numbers(
    page_count: usize,
    groups: &[&PageNumberGroup],
) -> Option<Vec<Option<u32>>> {
    let mut first_page_target: Vec<Option<u32>> = vec![None; page_count];
    let mut expected_by_page: Vec<Vec<u32>> = vec![Vec::new(); page_count];

    for g in groups {
        let Some(&(first_pos, first_num)) = g.hits.first() else {
            continue;
        };
        if let Some(existing) = first_page_target[first_pos] {
            if existing != first_num {
                return None;
            }
        } else {
            first_page_target[first_pos] = Some(first_num);
        }
        for &(pos, num) in &g.hits {
            expected_by_page[pos].push(num);
        }
    }

    let mut pg_num_starts: Vec<Option<u32>> = vec![None; page_count];
    let mut counter: u32 = 0;
    for pos in 0..page_count {
        let natural = counter.saturating_add(1);
        if let Some(target) = first_page_target[pos] {
            if target != natural {
                pg_num_starts[pos] = Some(target);
                counter = target;
            } else {
                counter = natural;
            }
        } else {
            counter = natural;
        }

        if expected_by_page[pos].iter().any(|&exp| exp != counter) {
            return None;
        }
    }

    Some(pg_num_starts)
}

/// Jointly resolves all promoted page-number groups across headers and footers against Word's
/// single page counter. When two groups conflict, keeps the group covering more pages (breaking
/// ties in favour of headers) and demotes the conflicting group back to the page body. Returns the
/// verified per-page `pg_num_starts` and whether any group was demoted.
fn resolve_page_number_conflicts(
    page_count: usize,
    top_promoted: &mut [Vec<PromotedEntry>],
    bot_promoted: &mut [Vec<PromotedEntry>],
) -> (Vec<Option<u32>>, bool) {
    let mut groups = collect_page_number_groups(top_promoted, bot_promoted);
    if groups.is_empty() {
        return (vec![None; page_count], false);
    }

    let all_refs: Vec<&PageNumberGroup> = groups.iter().collect();
    if let Some(starts) = simulate_word_page_numbers(page_count, &all_refs) {
        return (starts, false);
    }

    groups.sort_by(|a, b| {
        b.hits
            .len()
            .cmp(&a.hits.len())
            .then_with(|| b.is_top.cmp(&a.is_top))
            .then_with(|| {
                a.hits
                    .first()
                    .map(|h| h.0)
                    .cmp(&b.hits.first().map(|h| h.0))
            })
            .then_with(|| a.group_id.cmp(&b.group_id))
    });

    let mut accepted: Vec<&PageNumberGroup> = Vec::new();
    let mut accepted_starts = vec![None; page_count];
    let mut rejected_ids: BTreeSet<usize> = BTreeSet::new();

    for g in &groups {
        accepted.push(g);
        if let Some(starts) = simulate_word_page_numbers(page_count, &accepted) {
            accepted_starts = starts;
        } else {
            accepted.pop();
            rejected_ids.insert(g.group_id);
        }
    }

    if rejected_ids.is_empty() {
        return (accepted_starts, false);
    }

    for pos in 0..page_count {
        top_promoted[pos].retain(|e| !rejected_ids.contains(&e.group_id));
        bot_promoted[pos].retain(|e| !rejected_ids.contains(&e.group_id));
    }

    let final_starts = simulate_word_page_numbers(page_count, &accepted)
        .expect("accepted page-number groups must satisfy Word counter");
    (final_starts, true)
}

/// Runs Pass 1 across `pages` (when `2 <= pages.len() <= MAX_HF_ANALYSIS_PAGES`) and produces a
/// complete `HfPlan` of deduplicated `header*.xml` / `footer*.xml` parts and per-page stripping
/// directives. Falls back cleanly to `HfPlan::empty` if limits are exceeded.
pub(super) fn analyze_headers_footers(
    doc: &PdfDocument,
    pages: &[u32],
    src_doc_page_count: u32,
) -> Result<HfPlan, EngineError> {
    if pages.len() < 2 || pages.len() > MAX_HF_ANALYSIS_PAGES {
        return Ok(HfPlan::empty(pages.len()));
    }

    let mut summaries = Vec::with_capacity(pages.len());
    for &index in pages {
        let page = doc.load_page(index)?;
        let bounds = page.bounds()?;
        let (w, h) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
        let (w, h) = if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            (w, h)
        } else {
            (612.0, 792.0)
        };
        summaries.push(extract_zone_summary(&page, index, w, h)?);
    }

    let mut next_group_id = 0usize;
    let mut top_promoted = analyze_zone(&summaries, true, src_doc_page_count, &mut next_group_id);
    let mut bot_promoted = analyze_zone(&summaries, false, src_doc_page_count, &mut next_group_id);

    // Jointly resolve page-number counter conflicts across headers and footers, enforce the
    // non-empty body guard and >= 2 surviving pages rule, and loop until a verified fixed point
    // is reached. Demoted groups are removed here before part building, stripping, and MAX_HF_PARTS
    // accounting.
    let pg_num_starts = loop {
        let (starts, demoted_any) =
            resolve_page_number_conflicts(pages.len(), &mut top_promoted, &mut bot_promoted);
        let mut changed = demoted_any;

        // Safety guard: never allow header/footer promotion to leave any page's body completely empty.
        for pos in 0..pages.len() {
            let s = &summaries[pos];
            let rem_top = s.top_segs.len().saturating_sub(top_promoted[pos].len());
            let rem_bot = s.bot_segs.len().saturating_sub(bot_promoted[pos].len());
            if s.body_item_count + rem_top + rem_bot == 0
                && (!top_promoted[pos].is_empty() || !bot_promoted[pos].is_empty())
            {
                top_promoted[pos].clear();
                bot_promoted[pos].clear();
                changed = true;
            }
        }

        // Drop any group that ended up with fewer than 2 surviving pages.
        let mut group_surviving: BTreeMap<usize, usize> = BTreeMap::new();
        for pos in 0..pages.len() {
            for e in top_promoted[pos].iter().chain(&bot_promoted[pos]) {
                *group_surviving.entry(e.group_id).or_insert(0) += 1;
            }
        }
        for pos in 0..pages.len() {
            let before_top = top_promoted[pos].len();
            let before_bot = bot_promoted[pos].len();
            top_promoted[pos]
                .retain(|e| group_surviving.get(&e.group_id).copied().unwrap_or(0) >= 2);
            bot_promoted[pos]
                .retain(|e| group_surviving.get(&e.group_id).copied().unwrap_or(0) >= 2);
            if top_promoted[pos].len() != before_top || bot_promoted[pos].len() != before_bot {
                changed = true;
            }
        }

        if !changed {
            break starts;
        }
    };

    // Build per-page HfPartSpecs and deduplicate identical specs.
    let mut specs: Vec<HfPartSpec> = Vec::new();
    let mut page_hdr_spec: Vec<Option<(usize, Option<HSeg>, f32)>> = vec![None; pages.len()];
    let mut page_ftr_spec: Vec<Option<(usize, Option<HSeg>, f32)>> = vec![None; pages.len()];

    let mut intern_spec = |spec: HfPartSpec| -> usize {
        if let Some(idx) = specs.iter().position(|existing| existing == &spec) {
            idx
        } else {
            specs.push(spec);
            specs.len() - 1
        }
    };

    for pos in 0..pages.len() {
        if let Some((spec, rule, text_x1)) =
            build_zone_part_spec(&summaries[pos], &top_promoted[pos], true)
        {
            let idx = intern_spec(spec);
            page_hdr_spec[pos] = Some((idx, rule, text_x1));
        } else {
            top_promoted[pos].clear();
        }
        if let Some((spec, rule, text_x1)) =
            build_zone_part_spec(&summaries[pos], &bot_promoted[pos], false)
        {
            let idx = intern_spec(spec);
            page_ftr_spec[pos] = Some((idx, rule, text_x1));
        } else {
            bot_promoted[pos].clear();
        }
    }

    // Collect surviving specs and enforce `MAX_HF_PARTS` (reserving up to 2 slots for potential
    // blank unlink header/footer parts).
    let mut parts: Vec<HfPart> = Vec::with_capacity(specs.len());
    let mut hdr_num = 0usize;
    let mut ftr_num = 0usize;
    let mut next_rid = 2usize; // rId1 is always styles.xml

    for spec in specs {
        let target = match spec.kind {
            HfKind::Header => {
                hdr_num += 1;
                format!("header{hdr_num}.xml")
            }
            HfKind::Footer => {
                ftr_num += 1;
                format!("footer{ftr_num}.xml")
            }
        };
        let rid = format!("rId{next_rid}");
        next_rid += 1;
        parts.push(HfPart {
            kind: spec.kind,
            target,
            rid,
            spec,
            fit: None,
        });
    }

    let has_any_header = hdr_num > 0;
    let has_any_footer = ftr_num > 0;
    let reserved_blanks = usize::from(has_any_header) + usize::from(has_any_footer);
    if parts.len() + reserved_blanks > MAX_HF_PARTS {
        return Ok(HfPlan::empty(pages.len()));
    }

    let mut directives = Vec::with_capacity(pages.len());
    for pos in 0..pages.len() {
        let mut dir = PageHfDirective::default();
        if let Some((idx, rule, text_x1)) = page_hdr_spec[pos] {
            dir.hdr_part = Some(idx);
            dir.strip_top_rule_y = rule.map(|h| h.y);
            dir.hdr_ends = PartEnds {
                text_x1,
                rule_x1: rule.map(|h| h.x1),
            };
            for entry in &top_promoted[pos] {
                let seg = &summaries[pos].top_segs[entry.seg_idx];
                dir.strip_segs.push(StripSegTarget {
                    plain: seg.plain.clone(),
                    x0: seg.x0,
                    y0: seg.y0,
                });
            }
        }
        if let Some((idx, rule, text_x1)) = page_ftr_spec[pos] {
            dir.ftr_part = Some(idx);
            dir.strip_bot_rule_y = rule.map(|h| h.y);
            dir.ftr_ends = PartEnds {
                text_x1,
                rule_x1: rule.map(|h| h.x1),
            };
            for entry in &bot_promoted[pos] {
                let seg = &summaries[pos].bot_segs[entry.seg_idx];
                dir.strip_segs.push(StripSegTarget {
                    plain: seg.plain.clone(),
                    x0: seg.x0,
                    y0: seg.y0,
                });
            }
        }
        // Only keep `pg_num_start` if this page actually ended up with a promoted header/footer.
        if dir.hdr_part.is_some() || dir.ftr_part.is_some() {
            dir.pg_num_start = pg_num_starts[pos];
        }
        directives.push(dir);
    }

    Ok(HfPlan {
        parts,
        pages: directives,
        image_rid_base: next_rid - 1, // image N gets rId(image_rid_base + N) = rId(next_rid + N - 1)
    })
}
