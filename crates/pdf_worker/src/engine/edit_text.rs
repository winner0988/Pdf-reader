//! Editing a line of the text on a page in place (B7-13, Issue #750, ADR 0036,
//! `docs/architecture/edit-page-text.md`).
//!
//! **Listing.** MuPDF's structured text of the page's content (its annotations are not read) gives
//! the lines. A line of it is cut where the font, size, colour, fill or baseline changes and where
//! a gap wider than [`LINE_GAP_EM`] starts another column: each piece is one editable line, set
//! in one font, size and colour. Each character is then matched to the glyph of the page's content
//! that draws it, through the fork's content filter walked without changing anything
//! (`no_update`) and without making copies of the page's forms (`instance_forms: false`, so only
//! the page's own content is walked): the filter tells how each glyph is painted (`Tr`), which
//! structured text cannot (it merges a glyph drawn twice into one character, and does not see the
//! stroke of text that is filled and then stroked). A line whose characters were not all found
//! there is drawn by a form; it is checked when it is edited.
//!
//! **Editing.** The line is listed again and must still say what the page saw. Its glyphs are
//! matched again; when they are all in the page's own content they are taken out by a walk that
//! leaves the page's forms alone, else by a walk that gives the page its own copy of each form it
//! draws (MuPDF's `instance_forms`; other pages keep the originals). Every glyph taken out must be
//! the one listed (its characters and where it starts). The new words are then written in the
//! page's content from where the line started, in the first glyph's matrix (direction, size,
//! skew and horizontal scaling), fill colour and opacity: in the line's own font when it can set
//! them ([`own_font_text`]), else in a subset of an installed font, the model the main process
//! prepared (ADR 0018). Last the page is read again: the new words must start where the line
//! started. A check that fails after the page was changed is an internal error, so the main
//! process opens the document again without the edit (ADR 0013).
//!
//! `pdf_redact_page` is never used: it removes every link and annotation that reaches into the
//! area, and any other text under it (POC #725).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use ipc_contract::limits::{
    MAX_EDITABLE_LINE_BYTES, MAX_EDITABLE_LINES_PER_PAGE, MAX_FONT_NAME_BYTES, MAX_OCR_EDIT_LINES,
    MAX_PAGE_SIDE_PT,
};
use ipc_contract::text::clean_display_text;
use ipc_contract::types::{
    EditableLine, EditableLineFont, EditableLineRefusal, EditableLinesPage, EditableLinesUnusable,
    PageText, Point, Quad, Rect, Rgb, TextLine,
};
use ipc_contract::validate::{
    check_annotated_page, check_editable_line_text, check_ocr_edit_lines,
};
use ipc_contract::worker::{EditableLineCheck, TextBoxModel};
use mupdf::pdf::{
    PdfDocument as MuPdfDocument, PdfObject, PdfPage, TextFilterAction, TextFilterOptions,
};
use mupdf::text_page::TextBlockType;
use mupdf::{Buffer, Font, Matrix, StrokeState, TextCharFlags, TextPage, TextPageFlags, WriteMode};

use super::ocr::OcrEditState;
use super::text_box::{clean_model_subset, model_glyph_ids, needs_layout, write_model_font};
use super::{EngineError, PdfDocument};
use crate::compress;

/// A gap between two characters wider than this many times the size of the text starts another
/// line: the next cell of a table, the next column.
const LINE_GAP_EM: f32 = 1.5;
/// Characters whose baselines are further apart than this (in sizes of the text) are on two lines:
/// a superscript, a subscript.
const BASELINE_EM: f32 = 0.1;
/// How far from where a character starts its glyph may start, in sizes of the text.
const MATCH_EM: f32 = 0.15;
/// A glyph's box is taken in this much at the top and at the bottom before it must lie on the
/// line: lines set close together overlap by their boxes (POC #725: 15 %).
const INSET: f32 = 0.15;
/// How much a glyph's size may differ from its character's (both are the expansion of the same
/// matrix; this is for rounding).
const SIZE_TOLERANCE: f32 = 0.02;
/// The least cosine between the way a glyph runs and the way its line runs (about 2.5 degrees).
const SAME_WAY: f32 = 0.999;
/// Text whose matrix has a determinant smaller than this cannot be placed again.
const MIN_DETERMINANT: f32 = 1e-6;
/// The most times a line may be drawn over itself (bold made by drawing it again a little aside).
const MAX_DRAWINGS: usize = 8;
/// The most glyphs one walk of a page keeps; a page with more is too complex.
const MAX_PAGE_GLYPHS: usize = 500_000;
/// The most fonts looked at to find the object of a line's font.
const MAX_FONT_CANDIDATES: usize = 512;
/// The most resource dictionaries and forms looked at to find them.
const MAX_RESOURCE_NODES: usize = 4_096;
/// How deep forms in forms are followed to find them.
const MAX_FORM_DEPTH: usize = 8;
/// The largest `ToUnicode` map or `CIDToGIDMap` read.
const MAX_MAP_BYTES: usize = 1024 * 1024;
/// The most entries read from a `ToUnicode` map, a `/W` array or a `/Widths` array.
const MAX_MAP_ENTRIES: usize = 65_536;
/// The names the edit gives the font and the graphics state it adds to a page's resources.
const FONT_KEY: &str = "PdfReaderEditFont";
const STATE_KEY: &str = "PdfReaderEditState";
/// Pixels padded around a scanned line's mapped pixel box before filling with paper colour
/// (measured on 200 dpi realistic scan: 1 px clears anti-aliased edge pixels, 2 px adds margin
/// without reaching neighbouring lines).
const SCAN_FILL_PAD_PX: usize = 2;
/// Width (in pixels) of the border ring outside the fill box sampled for median paper colour.
const SCAN_RING_PX: usize = 4;
/// Maximum pixels sampled for paper (`ring`) and ink (`inside`) colour estimation so memory
/// stays bounded even when a line box covers the whole image (#783).
const SCAN_MAX_COLOR_SAMPLES: usize = 16_384;
/// Ratio from a scanned line's quad height to the visible replacement font size (measured between
/// standard 3 Tr font quad height ~0.73x and tight OCR GlyphLessFont height ~1.04x).
const SCAN_FONT_SIZE_RATIO: f32 = 0.80;
/// Fallback JPEG quality when the source JPEG's DQT/SOF parameters cannot be parsed.
const SCAN_FALLBACK_JPEG_QUALITY: u8 = 90;
/// Maximum sin(angle) from horizontal/vertical for an editable line on a scanned page (~0.57 deg).
const SCAN_AXIS_TOLERANCE: f32 = 0.01;
/// Relative off-diagonal tolerance for a right-angle image placement matrix.
const SCAN_MATRIX_TOLERANCE: f32 = 1e-3;

// ------------------------------------------------------------------------------------------------
// Geometry
// ------------------------------------------------------------------------------------------------

type Vec2 = (f32, f32);

fn sub(a: Vec2, b: Vec2) -> Vec2 {
    (a.0 - b.0, a.1 - b.1)
}

fn dot(a: Vec2, b: Vec2) -> f32 {
    a.0 * b.0 + a.1 * b.1
}

fn unit(v: Vec2) -> Option<Vec2> {
    let len = v.0.hypot(v.1);
    (len.is_finite() && len > 1e-4).then(|| (v.0 / len, v.1 / len))
}

fn finite_on_page(value: f32) -> bool {
    value.is_finite() && value.abs() <= MAX_PAGE_SIDE_PT
}

fn quad_of(quad: mupdf::Quad) -> Quad {
    let point = |p: mupdf::Point| Point { x: p.x, y: p.y };
    Quad {
        ul: point(quad.ul),
        ur: point(quad.ur),
        ll: point(quad.ll),
        lr: point(quad.lr),
    }
}

fn quad_points(quad: &Quad) -> [Vec2; 4] {
    [
        (quad.ul.x, quad.ul.y),
        (quad.ur.x, quad.ur.y),
        (quad.ll.x, quad.ll.y),
        (quad.lr.x, quad.lr.y),
    ]
}

fn valid_quad(quad: &Quad) -> bool {
    quad_points(quad)
        .iter()
        .all(|&(x, y)| finite_on_page(x) && finite_on_page(y))
}

/// The direction of writing of a quad (from `ul` to `ur`) and the direction across it, down from
/// the ascender side (from `ul` to `ll`).
fn axes(quad: &Quad) -> Option<(Vec2, Vec2)> {
    let along = unit((quad.ur.x - quad.ul.x, quad.ur.y - quad.ul.y))
        .or_else(|| unit((quad.lr.x - quad.ll.x, quad.lr.y - quad.ll.y)))?;
    // Across is at right angles to the writing, pointing to the side `ll` is on.
    let left = (-along.1, along.0);
    let down = (quad.ll.x - quad.ul.x, quad.ll.y - quad.ul.y);
    let across = if dot(left, down) >= 0.0 {
        left
    } else {
        (along.1, -along.0)
    };
    Some((along, across))
}

// ------------------------------------------------------------------------------------------------
// The characters of the page, from structured text
// ------------------------------------------------------------------------------------------------

/// What can be told of a font from MuPDF's loaded font and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FontFacts {
    /// The name MuPDF gave the font: the `BaseFont` of the PDF's font (a Type 0's descendant), or
    /// a Type 3's `/Name`, cut to 31 bytes. Bytes, as the file has them: a name in a legacy
    /// encoding (Big5, GBK) or one cut inside a character is not UTF-8 (#858).
    raw: Vec<u8>,
    traits: EditableLineFont,
}

fn has_any(name: &str, words: &[&str]) -> bool {
    let lower = name.to_ascii_lowercase();
    words.iter().any(|word| lower.contains(word))
}

/// A font's name without the `ABCDEF+` tag of a subset.
fn without_subset_tag(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() > 7 && bytes[6] == b'+' && bytes[..6].iter().all(u8::is_ascii_uppercase) {
        &name[7..]
    } else {
        name
    }
}

fn font_facts(font: &Font) -> FontFacts {
    let raw = font.name_bytes().to_vec();
    let text = String::from_utf8_lossy(&raw);
    let name = without_subset_tag(&text);
    // MuPDF says serif when a font does not say (OS/2 `sFamilyClass` 0, POC #725): a name that
    // says it decides first.
    let serif = if has_any(
        name,
        &[
            "sans",
            "gothic",
            "hei",
            "arial",
            "helvetica",
            "calibri",
            "verdana",
            "tahoma",
            "segoe",
            "yahei",
            "jhenghei",
            "meiryo",
            "dotum",
            "gulim",
        ],
    ) {
        false
    } else if has_any(
        name,
        &[
            "serif", "times", "mincho", "ming", "song", "georgia", "garamond", "cambria",
            "palatino", "batang", "kai",
        ],
    ) {
        true
    } else {
        font.is_serif()
    };
    let traits = EditableLineFont {
        name: clean_display_text(name, MAX_FONT_NAME_BYTES - 1),
        bold: font.is_bold() || has_any(name, &["bold", "black", "heavy"]),
        italic: font.is_italic() || has_any(name, &["italic", "oblique"]),
        serif,
        monospaced: font.is_monospaced()
            || has_any(
                name,
                &["mono", "courier", "consolas", "mingliu", "msgothic"],
            ),
    };
    FontFacts { raw, traits }
}

/// One character of the page's structured text.
#[derive(Debug, Clone)]
struct PageChar {
    c: char,
    /// Where its glyph starts (page space).
    origin: Vec2,
    quad: Quad,
    size: f32,
    argb: u32,
    flags: TextCharFlags,
    /// Index into [`PageChars::fonts`].
    font: usize,
}

impl PageChar {
    fn synthetic(&self) -> bool {
        self.flags.contains(TextCharFlags::SYNTHETIC)
    }

    /// How it is painted, as structured text tells: filled, stroked, clipping.
    fn paint(&self) -> TextCharFlags {
        self.flags & (TextCharFlags::FILLED | TextCharFlags::STROKED | TextCharFlags::CLIPPED)
    }
}

/// A line of the structured text: its characters, and whether it is written vertically.
struct PageLine {
    chars: Vec<PageChar>,
    vertical: bool,
}

struct PageChars {
    lines: Vec<PageLine>,
    fonts: Vec<FontFacts>,
}

/// The structured text of the page's content, without its annotations, keeping image blocks so
/// scanned pages (`3 Tr` text over one image) can be told apart in the same pass.
fn content_text(page: &PdfPage) -> Result<TextPage, EngineError> {
    let list = page.to_display_list(false)?;
    Ok(list.to_text_page(
        TextPageFlags::PRESERVE_LIGATURES
            | TextPageFlags::PRESERVE_WHITESPACE
            | TextPageFlags::PRESERVE_IMAGES,
    )?)
}

#[derive(Debug, Clone)]
struct PageImageBlock {
    bounds: mupdf::Rect,
    ctm: Option<Matrix>,
    dimensions: Option<(usize, usize)>,
}

fn page_images(text: &TextPage) -> Vec<PageImageBlock> {
    text.blocks()
        .filter(|block| block.r#type() == TextBlockType::Image)
        .map(|block| PageImageBlock {
            bounds: block.bounds(),
            ctm: block.ctm(),
            dimensions: block
                .image()
                .map(|image| (image.width() as usize, image.height() as usize)),
        })
        .collect()
}

fn page_chars(text: &TextPage) -> PageChars {
    let mut fonts: Vec<FontFacts> = Vec::new();
    let mut lines = Vec::new();
    let mut count = 0usize;
    for block in text.blocks() {
        if block.r#type() != TextBlockType::Text {
            continue;
        }
        for line in block.lines() {
            let vertical = line.wmode() == WriteMode::Vertical;
            let mut chars = Vec::new();
            for ch in line.chars() {
                count += 1;
                if count > MAX_PAGE_GLYPHS {
                    break;
                }
                let Some(c) = ch.char() else { continue };
                let facts = ch.font().map_or_else(
                    || FontFacts {
                        raw: Vec::new(),
                        traits: EditableLineFont {
                            name: String::new(),
                            bold: false,
                            italic: false,
                            serif: false,
                            monospaced: false,
                        },
                    },
                    |font| font_facts(&font),
                );
                let font = match fonts.iter().position(|known| *known == facts) {
                    Some(at) => at,
                    None => {
                        fonts.push(facts);
                        fonts.len() - 1
                    }
                };
                let origin = ch.origin();
                chars.push(PageChar {
                    c,
                    origin: (origin.x, origin.y),
                    quad: quad_of(ch.quad()),
                    size: ch.size(),
                    argb: ch.argb(),
                    flags: ch.flags(),
                    font,
                });
            }
            if !chars.is_empty() {
                lines.push(PageLine { chars, vertical });
            }
        }
    }
    PageChars { lines, fonts }
}

// ------------------------------------------------------------------------------------------------
// Lines
// ------------------------------------------------------------------------------------------------

/// A line as listed, with what the edit needs.
#[derive(Debug, Clone)]
struct ScannedLine {
    id: u32,
    text: String,
    quad: Quad,
    rect: Rect,
    /// Where its first character starts, and the directions along and across it.
    origin: Vec2,
    along: Vec2,
    across: Vec2,
    size: f32,
    argb: u32,
    /// Index into [`PageChars::fonts`].
    font: usize,
    room: f32,
    /// Invisible `3 Tr` line lying on a supported single-image scanned page (B7-14, #751).
    scanned: bool,
    refusal: Option<EditableLineRefusal>,
    /// The characters that have glyphs: not those MuPDF put in for a gap.
    chars: Vec<PageChar>,
}

fn char_height(ch: &PageChar) -> f32 {
    let dx = ch.quad.ll.x - ch.quad.ul.x;
    let dy = ch.quad.ll.y - ch.quad.ul.y;
    dx.hypot(dy).max(0.1)
}

/// Whether `next` goes on the line of `last` in the same style.
fn continues(last: &PageChar, next: &PageChar, along: Vec2, across: Vec2) -> bool {
    // Invisible `3 Tr` OCR layers (e.g. ADR 0028 `GlyphLessFont`) vary `Tz` per character to align
    // widths, which changes `ch.size()` (`sqrt(|det|)`) across the same visual line. Group those
    // by quad height, baseline and gap instead.
    if last.paint().is_empty() && next.paint().is_empty() {
        let last_h = char_height(last);
        let next_h = char_height(next);
        let h = last_h.max(next_h);
        if (last_h - next_h).abs() > 0.25 * h {
            return false;
        }
        let offset = sub(next.origin, last.origin);
        if dot(offset, across).abs() > 0.25 * h {
            return false;
        }
        let end = (last.quad.ur.x, last.quad.ur.y);
        let gap = dot(sub((next.quad.ul.x, next.quad.ul.y), end), along);
        return gap <= LINE_GAP_EM * h && dot(offset, along) > -0.5 * h;
    }
    let size = last.size.max(next.size).max(0.1);
    if last.font != next.font
        || (last.size - next.size).abs() > 0.01 * size
        || last.argb != next.argb
        || last.paint() != next.paint()
        || last.flags.contains(TextCharFlags::BOLD) != next.flags.contains(TextCharFlags::BOLD)
    {
        return false;
    }
    let offset = sub(next.origin, last.origin);
    if dot(offset, across).abs() > BASELINE_EM * size {
        return false;
    }
    // The gap from where the last character ends.
    let end = (last.quad.ur.x, last.quad.ur.y);
    let gap = dot(sub((next.quad.ul.x, next.quad.ul.y), end), along);
    gap <= LINE_GAP_EM * size && dot(offset, along) > -0.5 * size
}

/// Cuts the lines of structured text into lines of one style.
fn segments(chars: &PageChars) -> Vec<(Vec<PageChar>, bool)> {
    let mut out = Vec::new();
    for line in &chars.lines {
        if line.vertical {
            out.push((line.chars.clone(), true));
            continue;
        }
        let mut current: Vec<PageChar> = Vec::new();
        for ch in &line.chars {
            // A space MuPDF put in for a gap belongs to whatever comes after it.
            if let Some(last) = current.iter().rev().find(|c| !c.synthetic())
                && let Some((along, across)) = axes(&last.quad)
                && !ch.synthetic()
                && !continues(last, ch, along, across)
            {
                out.push((std::mem::take(&mut current), false));
            }
            current.push(ch.clone());
        }
        if !current.is_empty() {
            out.push((current, false));
        }
    }
    out
}

/// Ligatures as the letters they join, so that the line says what it reads.
fn push_letters(text: &mut String, c: char) {
    match c {
        '\u{FB00}' => text.push_str("ff"),
        '\u{FB01}' => text.push_str("fi"),
        '\u{FB02}' => text.push_str("fl"),
        '\u{FB03}' => text.push_str("ffi"),
        '\u{FB04}' => text.push_str("ffl"),
        '\u{FB06}' => text.push_str("st"),
        _ => text.push(c),
    }
}

fn line_of(chars: Vec<PageChar>, vertical: bool, page: &PageChars) -> Option<ScannedLine> {
    // Spaces at the ends are left where they are: they draw nothing.
    let first = chars.iter().position(|c| !c.c.is_whitespace())?;
    let last = chars.iter().rposition(|c| !c.c.is_whitespace())?;
    let chars = chars[first..=last].to_vec();
    let mut raw = String::new();
    for ch in &chars {
        push_letters(&mut raw, ch.c);
    }
    if raw.len() > MAX_EDITABLE_LINE_BYTES as usize {
        return None;
    }
    let text = clean_display_text(&raw, MAX_EDITABLE_LINE_BYTES as usize);
    if text.trim().is_empty() || check_editable_line_text("line", &text).is_err() {
        return None;
    }
    let head = chars.iter().find(|c| !c.synthetic())?.clone();
    let (along, across) = axes(&head.quad)?;
    // The line's box, along and across its direction.
    let (mut u0, mut u1, mut v0, mut v1) = (
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
    );
    let (mut x0, mut y0, mut x1, mut y1) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for ch in &chars {
        for p in quad_points(&ch.quad) {
            let (u, v) = (dot(p, along), dot(p, across));
            u0 = u0.min(u);
            u1 = u1.max(u);
            v0 = v0.min(v);
            v1 = v1.max(v);
            x0 = x0.min(p.0);
            y0 = y0.min(p.1);
            x1 = x1.max(p.0);
            y1 = y1.max(p.1);
        }
    }
    let at = |u: f32, v: f32| Point {
        x: u * along.0 + v * across.0,
        y: u * along.1 + v * across.1,
    };
    let quad = Quad {
        ul: at(u0, v0),
        ur: at(u1, v0),
        ll: at(u0, v1),
        lr: at(u1, v1),
    };
    let rect = Rect { x0, y0, x1, y1 };
    // One the main process would refuse is left out, not the whole page's list.
    if !valid_quad(&quad)
        || ![rect.x0, rect.y0, rect.x1, rect.y1]
            .into_iter()
            .all(finite_on_page)
        || !finite_on_page(head.origin.0)
        || !finite_on_page(head.origin.1)
        || !(head.size.is_finite() && head.size > 0.0 && head.size <= MAX_PAGE_SIDE_PT)
    {
        return None;
    }
    let glyphs: Vec<PageChar> = chars.into_iter().filter(|c| !c.synthetic()).collect();
    let refusal = if vertical {
        Some(EditableLineRefusal::Vertical)
    } else if page.fonts[head.font].raw.starts_with(b"Type3 (") {
        Some(EditableLineRefusal::Type3Font)
    } else if glyphs.iter().any(|c| {
        c.c == '\u{FFFD}'
            || c.flags
                .intersects(TextCharFlags::UNICODE_IS_CID | TextCharFlags::UNICODE_IS_GID)
    }) {
        Some(EditableLineRefusal::UnknownCharacters)
    } else if glyphs
        .iter()
        .any(|c| c.paint() != TextCharFlags::FILLED && !c.c.is_whitespace())
    {
        Some(EditableLineRefusal::RenderMode)
    } else {
        None
    };
    Some(ScannedLine {
        id: 0,
        text,
        quad,
        rect,
        origin: head.origin,
        along,
        across,
        size: head.size,
        argb: head.argb,
        font: head.font,
        room: 0.0,
        scanned: false,
        refusal,
        chars: glyphs,
    })
}

/// How far from where `line` starts, along it, there is room: up to the next line on the same
/// baseline ahead of it, or the edge of the page.
fn room_of(line: &ScannedLine, lines: &[ScannedLine], width: f32, height: f32) -> f32 {
    let (o, d) = (line.origin, line.along);
    let mut room = f32::INFINITY;
    for (value, speed, limit) in [(o.0, d.0, width), (o.1, d.1, height)] {
        if speed > 1e-6 {
            room = room.min((limit - value) / speed);
        } else if speed < -1e-6 {
            room = room.min(-value / speed);
        }
    }
    let own = dot(sub((line.quad.ur.x, line.quad.ur.y), o), d).max(0.0);
    for other in lines {
        if std::ptr::eq(other, line) {
            continue;
        }
        let offset = sub(other.origin, o);
        let ahead = dot(offset, d);
        if dot(offset, line.across).abs() < 0.6 * line.size && ahead > 0.5 * line.size.min(own) {
            room = room.min(ahead);
        }
    }
    if room.is_finite() {
        room.clamp(0.0, MAX_PAGE_SIDE_PT)
    } else {
        0.0
    }
}

// ------------------------------------------------------------------------------------------------
// The glyphs of the page's content, from the content filter
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ContentGlyph {
    chars: Vec<char>,
    /// Where it starts (page space).
    origin: Vec2,
    quad: Quad,
    render_mode: i32,
    fill_alpha: f32,
    /// From glyph space to the page's PDF user space: the text rendering matrix, then the current
    /// transformation matrix.
    matrix: Matrix,
    /// The size of the text, as the structured text measures it (the matrix's expansion).
    size: f32,
}

/// The glyphs of a walk of the page, and those of each character by where they start across
/// the page, to find those near a point without going through them all.
struct PageGlyphs {
    list: Vec<ContentGlyph>,
    by_char: HashMap<char, Vec<(f32, usize)>>,
}

impl PageGlyphs {
    fn new(list: Vec<ContentGlyph>) -> Self {
        let mut by_char: HashMap<char, Vec<(f32, usize)>> = HashMap::new();
        for (at, glyph) in list.iter().enumerate() {
            if let Some(&first) = glyph.chars.first() {
                by_char.entry(first).or_default().push((glyph.origin.0, at));
            }
        }
        for starts in by_char.values_mut() {
            starts.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        PageGlyphs { list, by_char }
    }

    /// The glyphs whose first character is `c` and that start less than `distance` across the
    /// page from `x`.
    fn near(&self, c: char, x: f32, distance: f32) -> impl Iterator<Item = usize> + '_ {
        let starts = self.by_char.get(&c).map_or(&[][..], Vec::as_slice);
        let from = starts.partition_point(|&(start, _)| start < x - distance);
        starts[from..]
            .iter()
            .take_while(move |&&(start, _)| start <= x + distance)
            .map(|&(_, at)| at)
    }
}

fn filter_options(instance_forms: bool, no_update: bool) -> TextFilterOptions {
    TextFilterOptions {
        recurse: false,
        instance_forms,
        ascii: false,
        no_update,
        newlines: false,
    }
}

/// Every glyph of the page's content, in the order it is drawn; forms are walked only with
/// `instance_forms`. Nothing is changed (forms copied by `instance_forms` are referenced by
/// nothing, and a full save drops them).
fn content_glyphs(
    page: &mut PdfPage,
    page_ctm: &Matrix,
    instance_forms: bool,
) -> Result<PageGlyphs, EngineError> {
    let mut glyphs = Vec::new();
    let mut too_many = false;
    page.filter_text(filter_options(instance_forms, true), |glyph| {
        if glyphs.len() >= MAX_PAGE_GLYPHS {
            too_many = true;
            return TextFilterAction::Keep;
        }
        let matrix = glyph.trm() * glyph.ctm();
        let (x, y) = (&matrix * page_ctm.clone()).transform_xy(0.0, 0.0);
        let size = (matrix.a * matrix.d - matrix.b * matrix.c).abs().sqrt();
        glyphs.push(ContentGlyph {
            chars: glyph.unicode().to_vec(),
            origin: (x, y),
            quad: quad_of(glyph.quad()),
            render_mode: glyph.raw_render_mode(),
            fill_alpha: glyph.fill_alpha(),
            matrix,
            size,
        });
        TextFilterAction::Keep
    })?;
    if too_many {
        return Err(EngineError::TooComplex);
    }
    Ok(PageGlyphs::new(glyphs))
}

/// Whether `glyph` draws the character `ch` of a line that runs along `along` and whose band
/// across it runs from `band.0` to `band.1` along `across`: the same character, starting where
/// it starts, of its size, running the same way, with its middle in the band.
fn draws_char(
    glyph: &ContentGlyph,
    ch: &PageChar,
    band: (f32, f32),
    (along, across): (Vec2, Vec2),
) -> bool {
    let tolerance = (MATCH_EM * ch.size).max(0.05);
    let offset = sub(glyph.origin, ch.origin);
    let center = (
        (glyph.quad.ul.x + glyph.quad.lr.x) / 2.0,
        (glyph.quad.ul.y + glyph.quad.lr.y) / 2.0,
    );
    let v = dot(center, across);
    glyph.chars.first() == Some(&ch.c)
        && offset.0.hypot(offset.1) <= tolerance
        && (glyph.size - ch.size).abs() <= SIZE_TOLERANCE * ch.size
        && axes(&glyph.quad).is_none_or(|(way, _)| dot(way, along) > SAME_WAY)
        && (band.0..=band.1).contains(&v)
}

/// The glyphs that draw each character of `line`, as indices into `glyphs`, in the order of the
/// line's characters (none for a letter of a ligature after its first); `None` unless every
/// character has one. A character drawn twice (bold made by drawing it again a little aside) has
/// all its glyphs.
fn match_glyphs(line: &ScannedLine, glyphs: &PageGlyphs) -> Option<Vec<Vec<usize>>> {
    // The line's band, taken in at the top and the bottom.
    let v_top = dot((line.quad.ul.x, line.quad.ul.y), line.across);
    let v_bottom = dot((line.quad.ll.x, line.quad.ll.y), line.across);
    let inset = INSET * (v_bottom - v_top).abs();
    let band = (v_top.min(v_bottom) + inset, v_top.max(v_bottom) - inset);
    let mut found: Vec<Vec<usize>> = Vec::with_capacity(line.chars.len());
    let mut taken: HashSet<usize> = HashSet::new();
    // Letters still owed by the last glyph found: a ligature's glyph stands for several.
    let mut owed: Vec<char> = Vec::new();
    for ch in &line.chars {
        let distance = (MATCH_EM * ch.size).max(0.05);
        let near: Vec<usize> = glyphs
            .near(ch.c, ch.origin.0, distance)
            .filter(|&at| {
                !taken.contains(&at)
                    && draws_char(&glyphs.list[at], ch, band, (line.along, line.across))
            })
            .collect();
        if near.is_empty() {
            if owed.first() == Some(&ch.c) {
                owed.remove(0);
                found.push(Vec::new());
                continue;
            }
            return None;
        }
        owed = glyphs.list[near[0]].chars.iter().skip(1).copied().collect();
        taken.extend(near.iter().copied());
        found.push(near);
    }
    Some(found)
}

/// Whether text drawn in `matrix` can be drawn again in it: finite, and not flattened.
fn placeable(matrix: &Matrix) -> bool {
    let determinant = matrix.a * matrix.d - matrix.b * matrix.c;
    [matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f]
        .into_iter()
        .all(f32::is_finite)
        && determinant.abs() >= MIN_DETERMINANT
}

/// Why the glyphs `found` of a line ([`match_glyphs`]) cannot be edited, if they cannot: painted
/// otherwise than filled; or drawn more often over themselves than a line to look bold is, or in
/// a matrix that cannot be drawn in again.
fn glyphs_refusal(found: &[Vec<usize>], glyphs: &PageGlyphs) -> Option<EditableLineRefusal> {
    if found
        .iter()
        .flatten()
        .any(|&at| glyphs.list[at].render_mode != 0)
    {
        return Some(EditableLineRefusal::RenderMode);
    }
    let first = found.first().map_or(&[][..], Vec::as_slice);
    if first.is_empty()
        || first.len() > MAX_DRAWINGS
        || first.iter().any(|&at| !placeable(&glyphs.list[at].matrix))
    {
        return Some(EditableLineRefusal::Unplaceable);
    }
    None
}

/// Whether a glyph the removal walk meets is the one the scan found in its place: the same
/// characters, starting at the same point. The two walks go the same way; this makes sure.
fn is_listed_glyph(listed: &ContentGlyph, chars: &[char], origin: Vec2) -> bool {
    chars == listed.chars.as_slice()
        && (origin.0 - listed.origin.0).abs() < 1e-2
        && (origin.1 - listed.origin.1).abs() < 1e-2
}

/// Whether `line` draws again the words of `of` a little aside, in the same style: bold made by
/// drawing a line twice. Its glyphs are found with those of `of`.
fn is_copy(line: &ScannedLine, of: &ScannedLine) -> bool {
    let offset = sub(line.origin, of.origin);
    line.text == of.text
        && line.font == of.font
        && (line.size - of.size).abs() <= 0.01 * of.size.max(0.1)
        && line.argb == of.argb
        && dot(line.along, of.along) > 0.999
        && offset.0.hypot(offset.1) <= (MATCH_EM * of.size).max(0.05)
}

/// The lines without those that copy a line before them.
fn without_copies(lines: Vec<ScannedLine>) -> Vec<ScannedLine> {
    let mut kept: Vec<ScannedLine> = Vec::with_capacity(lines.len());
    let mut by_text: HashMap<String, Vec<usize>> = HashMap::new();
    for line in lines {
        let earlier = by_text.entry(line.text.clone()).or_default();
        if earlier.iter().any(|&at| is_copy(&line, &kept[at])) {
            continue;
        }
        earlier.push(kept.len());
        kept.push(line);
    }
    kept
}

// ------------------------------------------------------------------------------------------------
// Scanned-page detection, pixel editing and replacement placement (B7-14, #751)
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanImageEncoding {
    /// 8-bit Gray or RGB, `/Filter /DCTDecode`.
    Jpeg { channels: usize },
    /// 8-bit Gray or RGB, `/Filter /FlateDecode`.
    Flate8 { channels: usize },
    /// 1-bit Gray, uncompressed or `/Filter /FlateDecode`.
    Bit1,
}

#[derive(Debug, Clone)]
struct ScanImage {
    /// Resource name under `/Resources /XObject` (e.g. `"Im1"`).
    name: String,
    /// Indirect object number of the source image XObject.
    obj_num: i32,
    width: usize,
    height: usize,
    encoding: ScanImageEncoding,
    /// Top-down image `[0, 1] x [0, 1]` -> MuPDF page space.
    ctm: Matrix,
    bounds: mupdf::Rect,
}

enum ScanPageImage {
    /// Page has no image blocks.
    None,
    /// Single-image scanned page passing layout, size and format checks.
    Usable(ScanImage),
    /// Page has image blocks, but any `3 Tr` line falling on them must be refused for `reason`.
    Refused {
        reason: EditableLineRefusal,
        blocks: Vec<PageImageBlock>,
    },
}

fn blank_font() -> EditableLineFont {
    EditableLineFont {
        name: String::new(),
        bold: false,
        italic: false,
        serif: false,
        monospaced: false,
    }
}

fn is_right_angle_matrix(m: &Matrix) -> bool {
    let vals = [m.a, m.b, m.c, m.d, m.e, m.f];
    if !vals.into_iter().all(f32::is_finite) {
        return false;
    }
    let det = m.a * m.d - m.b * m.c;
    if det.abs() < MIN_DETERMINANT {
        return false;
    }
    let upright_or_180 = m.a.abs() > 1e-4
        && m.d.abs() > 1e-4
        && m.b.abs() <= SCAN_MATRIX_TOLERANCE * m.a.abs()
        && m.c.abs() <= SCAN_MATRIX_TOLERANCE * m.d.abs();
    let rot_90_or_270 = m.b.abs() > 1e-4
        && m.c.abs() > 1e-4
        && m.a.abs() <= SCAN_MATRIX_TOLERANCE * m.b.abs()
        && m.d.abs() <= SCAN_MATRIX_TOLERANCE * m.c.abs();
    upright_or_180 || rot_90_or_270
}

fn is_default_unit_range(array: &PdfObject, channels: usize) -> Result<bool, EngineError> {
    if !array.is_array()? || array.len()? != channels * 2 {
        return Ok(false);
    }
    for i in 0..channels {
        let Some(lo) = array.get_array((i * 2) as i32)? else {
            return Ok(false);
        };
        let Some(hi) = array.get_array((i * 2 + 1) as i32)? else {
            return Ok(false);
        };
        let (Ok(lo), Ok(hi)) = (lo.as_float(), hi.as_float()) else {
            return Ok(false);
        };
        if lo.abs() > 1e-5 || (hi - 1.0).abs() > 1e-5 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Checks whether `object` has a supported format for scanned-page pixel editing (B7-14, #751):
/// 8-bit Gray/RGB (including 1/3-channel `ICCBased`) JPEG or Flate, or 1-bit Gray uncompressed or
/// Flate; rejects `/SMask`, `/Mask`, `/ImageMask`, non-default `/Decode` (or `ICCBased /Range`),
/// Indexed, CMYK, Lab, 16-bit, JBIG2, CCITT, JPX, RunLength, etc.
fn classify_scan_image(
    object: &PdfObject,
) -> Result<Result<(usize, usize, ScanImageEncoding), EditableLineRefusal>, EngineError> {
    // Dimensions and pixel cap first so oversized images are rejected before format inspection.
    let (Some(w_raw), Some(h_raw)) = (
        compress::whole_number(object, "Width")?,
        compress::whole_number(object, "Height")?,
    ) else {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    };
    let (Ok(w_u64), Ok(h_u64)) = (u64::try_from(w_raw), u64::try_from(h_raw)) else {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    };
    if w_u64 == 0 || h_u64 == 0 {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    }
    if w_u64 > compress::MAX_SIDE
        || h_u64 > compress::MAX_SIDE
        || w_u64.saturating_mul(h_u64) > compress::MAX_PIXELS
    {
        return Ok(Err(EditableLineRefusal::ScanImageTooLarge));
    }
    let (Ok(width), Ok(height)) = (usize::try_from(w_u64), usize::try_from(h_u64)) else {
        return Ok(Err(EditableLineRefusal::ScanImageTooLarge));
    };

    // Masks / stencils are refused.
    if let Some(mask) = object.get_dict("SMask")?
        && !mask.is_null()?
    {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    }
    if let Some(mask) = object.get_dict("Mask")?
        && !mask.is_null()?
    {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    }
    if let Some(stencil) = object.get_dict("ImageMask")?
        && stencil.is_bool()?
        && stencil.as_bool()?
    {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    }

    // Colour space: 1-channel Gray or 3-channel RGB (including ICCBased with N = 1 or 3).
    let Some(channels_u64) = compress::components(object)? else {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    };
    let channels = channels_u64 as usize;

    // For ICCBased, reject a non-default `/Range` on the profile stream.
    if let Some(space) = object.get_dict("ColorSpace")?
        && space.is_array()?
        && let Some(family) = space.get_array(0)?
        && family.as_name().is_ok_and(|n| n == b"ICCBased")
        && let Some(profile) = space.get_array(1)?
        && let Some(range) = profile.get_dict("Range")?
        && !range.is_null()?
        && !is_default_unit_range(&range, channels)?
    {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    }

    // Non-default `/Decode` array is refused.
    if let Some(decode) = object.get_dict("Decode")?
        && !decode.is_null()?
        && !is_default_unit_range(&decode, channels)?
    {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    }

    let Some(filters) = compress::filters(object)? else {
        return Ok(Err(EditableLineRefusal::ScanImageFormat));
    };
    let bpc = compress::whole_number(object, "BitsPerComponent")?;
    let encoding = match (channels, bpc, filters.as_slice()) {
        (1 | 3, Some(8) | None, [filter]) if filter == b"DCTDecode" => {
            ScanImageEncoding::Jpeg { channels }
        }
        (1 | 3, Some(8), [filter]) if filter == b"FlateDecode" => {
            ScanImageEncoding::Flate8 { channels }
        }
        (1, Some(1), []) => ScanImageEncoding::Bit1,
        (1, Some(1), [filter]) if filter == b"FlateDecode" => ScanImageEncoding::Bit1,
        _ => return Ok(Err(EditableLineRefusal::ScanImageFormat)),
    };

    Ok(Ok((width, height, encoding)))
}

fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

/// The operators and numbers of a decoded PDF content stream, in order: what is outside literal
/// and hex strings, names, comments and the data of inline images.
pub(super) struct ContentWords<'a> {
    stream: &'a [u8],
    at: usize,
    /// After `BI`, until the data of the image.
    in_image: bool,
    /// How many dictionaries are open.
    dictionaries: usize,
    /// What ends the string or the image the content ends in.
    unclosed: String,
}

impl<'a> ContentWords<'a> {
    pub(super) fn new(stream: &'a [u8]) -> Self {
        Self {
            stream,
            at: 0,
            in_image: false,
            dictionaries: 0,
            unclosed: String::new(),
        }
    }

    /// What has to follow the content, once all of it was read, to end a string, a dictionary or
    /// an inline image it leaves open; nothing for content that leaves none.
    pub(super) fn unclosed(&self) -> String {
        let mut end = self.unclosed.clone();
        end.push_str(&">>".repeat(self.dictionaries));
        if self.in_image || self.dictionaries > 0 {
            // Cut off after a key, `>>` is taken for its value, and the entries of an image have
            // no end of their own. Both are given up at an operator, which is lost with them:
            // these two do nothing.
            end.push_str("\nn\nn");
        }
        end
    }

    /// Past the data of an inline image: to its `EI`, which has white space or the end after it
    /// and then no binary data, and before it white space too if there is such a one.
    fn skip_image(&mut self) {
        let rest = &self.stream[self.at..];
        let text = |b: &u8| matches!(b, b'\t' | b'\n' | b'\r' | b' '..=b'~');
        let ends_at = |at: usize| {
            let after = &rest[at + 2..];
            &rest[at..at + 2] == b"EI"
                && after.first().is_none_or(|&b| is_pdf_whitespace(b))
                && after.iter().take(15).all(text)
        };
        let places = 1..rest.len().saturating_sub(1);
        let end = places
            .clone()
            .find(|&at| is_pdf_whitespace(rest[at - 1]) && ends_at(at))
            .or_else(|| places.clone().find(|&at| ends_at(at)));
        if end.is_none() {
            "\nEI".clone_into(&mut self.unclosed);
        }
        self.at += end.unwrap_or(rest.len());
    }
}

impl<'a> Iterator for ContentWords<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let stream = self.stream;
        let mut i = self.at;
        while i < stream.len() {
            let b = stream[i];
            if is_pdf_whitespace(b) {
                i += 1;
                continue;
            }
            match b {
                b'%' => {
                    i += 1;
                    while i < stream.len() && !matches!(stream[i], b'\n' | b'\r') {
                        i += 1;
                    }
                }
                b'(' => {
                    i += 1;
                    let mut depth = 1usize;
                    while i < stream.len() && depth > 0 {
                        match stream[i] {
                            b'\\' => i = (i + 2).min(stream.len()),
                            b'(' => {
                                depth += 1;
                                i += 1;
                            }
                            b')' => {
                                depth -= 1;
                                i += 1;
                            }
                            _ => i += 1,
                        }
                    }
                    self.unclosed = ")".repeat(depth);
                }
                b'<' => {
                    if stream[i..].starts_with(b"<<") {
                        self.dictionaries += 1;
                        i += 2;
                    } else {
                        i += 1;
                        while i < stream.len() && stream[i] != b'>' {
                            i += 1;
                        }
                        if i < stream.len() {
                            i += 1;
                        } else {
                            ">".clone_into(&mut self.unclosed);
                        }
                    }
                }
                b'>' => {
                    if stream[i..].starts_with(b">>") {
                        self.dictionaries = self.dictionaries.saturating_sub(1);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                b'[' | b']' | b'{' | b'}' | b')' => {
                    i += 1;
                }
                b'/' => {
                    i += 1;
                    while i < stream.len()
                        && !is_pdf_whitespace(stream[i])
                        && !is_pdf_delimiter(stream[i])
                    {
                        i += 1;
                    }
                }
                _ => {
                    let start = i;
                    i += 1;
                    while i < stream.len()
                        && !is_pdf_whitespace(stream[i])
                        && !is_pdf_delimiter(stream[i])
                    {
                        i += 1;
                    }
                    self.at = i;
                    let word = &stream[start..i];
                    if word == b"BI" {
                        self.in_image = true;
                    } else if word == b"ID" && self.in_image {
                        self.in_image = false;
                        self.skip_image();
                    }
                    return Some(word);
                }
            }
        }
        self.at = i;
        None
    }
}

/// Returns whether a decoded PDF content stream invokes the `BI` (begin inline image) operator
/// outside literal/hex strings, names and comments.
fn content_stream_has_inline_image(stream: &[u8]) -> bool {
    ContentWords::new(stream).any(|word| word == b"BI")
}

/// Returns whether the page's own `/Contents` stream(s) draw an inline image.
fn page_content_has_inline_image(page_object: &PdfObject) -> Result<bool, EngineError> {
    let Some(contents) = page_object.get_dict("Contents")? else {
        return Ok(false);
    };
    if contents.is_stream()? {
        return Ok(content_stream_has_inline_image(&contents.read_stream()?));
    }
    if contents.is_array()? {
        let len = contents.len()?;
        if len > MAX_RESOURCE_NODES {
            return Ok(true);
        }
        for i in 0..len {
            let Some(part) = contents.get_array(i as i32)? else {
                continue;
            };
            if part.is_stream()? && content_stream_has_inline_image(&part.read_stream()?) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Inspects a page's image blocks and `/Resources /XObject` (including inherited resources) to
/// decide whether `3 Tr` lines on the page's image can be edited as scanned-page lines.
fn inspect_scan_page(
    page_object: &PdfObject,
    blocks: Vec<PageImageBlock>,
) -> Result<ScanPageImage, EngineError> {
    if blocks.is_empty() {
        return Ok(ScanPageImage::None);
    }
    if blocks.len() != 1 || page_content_has_inline_image(page_object)? {
        return Ok(ScanPageImage::Refused {
            reason: EditableLineRefusal::ScanImageLayout,
            blocks,
        });
    }
    let Some(resources) = page_resources(page_object)? else {
        return Ok(ScanPageImage::Refused {
            reason: EditableLineRefusal::ScanImageLayout,
            blocks,
        });
    };
    let Some(xobjects) = resources.get_dict("XObject")? else {
        return Ok(ScanPageImage::Refused {
            reason: EditableLineRefusal::ScanImageLayout,
            blocks,
        });
    };
    if !xobjects.is_dict()? {
        return Ok(ScanPageImage::Refused {
            reason: EditableLineRefusal::ScanImageLayout,
            blocks,
        });
    }
    let mut found_image: Option<(String, i32, PdfObject)> = None;
    let mut count = 0usize;
    for item in xobjects.dict_iter()? {
        count += 1;
        if count > MAX_RESOURCE_NODES {
            return Ok(ScanPageImage::Refused {
                reason: EditableLineRefusal::ScanImageLayout,
                blocks,
            });
        }
        let Ok((key, val)) = item else {
            return Ok(ScanPageImage::Refused {
                reason: EditableLineRefusal::ScanImageLayout,
                blocks,
            });
        };
        if is_name(&val, "Subtype", b"Form") {
            return Ok(ScanPageImage::Refused {
                reason: EditableLineRefusal::ScanImageLayout,
                blocks,
            });
        }
        if compress::is_image(&val) {
            if found_image.is_some() {
                return Ok(ScanPageImage::Refused {
                    reason: EditableLineRefusal::ScanImageLayout,
                    blocks,
                });
            }
            let Ok(num) = val.as_indirect() else {
                return Ok(ScanPageImage::Refused {
                    reason: EditableLineRefusal::ScanImageLayout,
                    blocks,
                });
            };
            let Ok(name_bytes) = key.as_name() else {
                return Ok(ScanPageImage::Refused {
                    reason: EditableLineRefusal::ScanImageLayout,
                    blocks,
                });
            };
            let Ok(name) = String::from_utf8(name_bytes) else {
                return Ok(ScanPageImage::Refused {
                    reason: EditableLineRefusal::ScanImageLayout,
                    blocks,
                });
            };
            if num <= 0 {
                return Ok(ScanPageImage::Refused {
                    reason: EditableLineRefusal::ScanImageLayout,
                    blocks,
                });
            }
            found_image = Some((name, num, val));
        } else {
            return Ok(ScanPageImage::Refused {
                reason: EditableLineRefusal::ScanImageLayout,
                blocks,
            });
        }
    }
    let Some((name, obj_num, img_obj)) = found_image else {
        return Ok(ScanPageImage::Refused {
            reason: EditableLineRefusal::ScanImageLayout,
            blocks,
        });
    };
    let Some(ctm) = blocks[0].ctm.clone() else {
        return Ok(ScanPageImage::Refused {
            reason: EditableLineRefusal::ScanImageLayout,
            blocks,
        });
    };
    if !is_right_angle_matrix(&ctm) || ctm.invert().is_none() {
        return Ok(ScanPageImage::Refused {
            reason: EditableLineRefusal::ScanImageLayout,
            blocks,
        });
    }
    match classify_scan_image(&img_obj)? {
        Ok((width, height, encoding)) => {
            if blocks[0].dimensions != Some((width, height)) {
                return Ok(ScanPageImage::Refused {
                    reason: EditableLineRefusal::ScanImageLayout,
                    blocks,
                });
            }
            Ok(ScanPageImage::Usable(ScanImage {
                name,
                obj_num,
                width,
                height,
                encoding,
                ctm,
                bounds: blocks[0].bounds,
            }))
        }
        Err(reason) => Ok(ScanPageImage::Refused { reason, blocks }),
    }
}

/// Whether all four corners of `line.quad` fall inside at least one image block on the page.
fn line_on_image(line: &ScannedLine, blocks: &[PageImageBlock]) -> bool {
    let corners = quad_points(&line.quad);
    blocks.iter().any(|block| {
        if let Some(inv) = block.ctm.as_ref().and_then(Matrix::invert) {
            let w_pt = (block.bounds.x1 - block.bounds.x0).abs().max(1.0);
            let h_pt = (block.bounds.y1 - block.bounds.y0).abs().max(1.0);
            // Allow 1 pt rounding slack at image boundaries.
            let slack = (1.0 / w_pt.min(h_pt)).min(0.02);
            corners.iter().all(|&(x, y)| {
                let (u, v) = inv.transform_xy(x, y);
                u >= -slack && u <= 1.0 + slack && v >= -slack && v <= 1.0 + slack
            })
        } else {
            let b = block.bounds;
            corners.iter().all(|&(x, y)| {
                x >= b.x0 - 1.0 && x <= b.x1 + 1.0 && y >= b.y0 - 1.0 && y <= b.y1 + 1.0
            })
        }
    })
}

fn line_height(quad: &Quad, across: Vec2) -> f32 {
    dot((quad.ll.x - quad.ul.x, quad.ll.y - quad.ul.y), across).abs()
}

/// Whether a scanned line is tilted or sheared (not aligned with page axes).
fn is_skewed_line(line: &ScannedLine) -> bool {
    if line.along.0.abs().min(line.along.1.abs()) > SCAN_AXIS_TOLERANCE {
        return true;
    }
    let Some(down) = unit((
        line.quad.ll.x - line.quad.ul.x,
        line.quad.ll.y - line.quad.ul.y,
    )) else {
        return true;
    };
    if dot(down, line.along).abs() > SCAN_AXIS_TOLERANCE {
        return true;
    }
    let h = line_height(&line.quad, line.across);
    !(h.is_finite() && h >= 1.0)
}

/// Maps `quad` (page space) through `ctm.invert()` to top-down image pixel bounds
/// `[px0..px1, py0..py1]` padded by `pad_px` pixels on each side.
fn scan_pixel_box(
    quad: &Quad,
    ctm: &Matrix,
    width: usize,
    height: usize,
    pad_px: usize,
) -> Option<(usize, usize, usize, usize)> {
    let inv = ctm.invert()?;
    let (mut u0, mut u1, mut v0, mut v1) = (
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
    );
    for (x, y) in quad_points(quad) {
        let (u, v) = inv.transform_xy(x, y);
        if !(u.is_finite() && v.is_finite()) {
            return None;
        }
        u0 = u0.min(u);
        u1 = u1.max(u);
        v0 = v0.min(v);
        v1 = v1.max(v);
    }
    let px0 = ((u0 * width as f32).floor() as isize).clamp(0, width as isize) as usize;
    let px1 = ((u1 * width as f32).ceil() as isize).clamp(0, width as isize) as usize;
    let py0 = ((v0 * height as f32).floor() as isize).clamp(0, height as isize) as usize;
    let py1 = ((v1 * height as f32).ceil() as isize).clamp(0, height as isize) as usize;
    let px0 = px0.saturating_sub(pad_px);
    let py0 = py0.saturating_sub(pad_px);
    let px1 = (px1 + pad_px).min(width);
    let py1 = (py1 + pad_px).min(height);
    (px1 > px0 && py1 > py0).then_some((px0, py0, px1, py1))
}

fn median_u8(values: &mut [u8]) -> u8 {
    if values.is_empty() {
        return 255;
    }
    values.sort_unstable();
    values[values.len() / 2]
}

/// Visits at most `max_samples` pixels in the `SCAN_RING_PX`-wide ring around `[px0..px1,
/// py0..py1]` (clamped to `w x h`), visiting every ring pixel when `ring_count <= max_samples`.
#[allow(clippy::too_many_arguments)]
fn for_each_ring_pixel(
    px0: usize,
    py0: usize,
    px1: usize,
    py1: usize,
    w: usize,
    h: usize,
    max_samples: usize,
    mut visit: impl FnMut(usize, usize),
) {
    let rx0 = px0.saturating_sub(SCAN_RING_PX);
    let ry0 = py0.saturating_sub(SCAN_RING_PX);
    let rx1 = (px1 + SCAN_RING_PX).min(w);
    let ry1 = (py1 + SCAN_RING_PX).min(h);
    let outer_area = (rx1 - rx0).saturating_mul(ry1 - ry0);
    let inner_area = (px1 - px0).saturating_mul(py1 - py0);
    let ring_count = outer_area.saturating_sub(inner_area);
    if ring_count == 0 || max_samples == 0 {
        return;
    }
    let step = ring_count.div_ceil(max_samples).max(1);
    let mut seen = 0usize;
    let mut push = |x: usize, y: usize| {
        if seen.is_multiple_of(step) {
            visit(x, y);
        }
        seen += 1;
    };
    for y in ry0..py0 {
        for x in rx0..rx1 {
            push(x, y);
        }
    }
    for y in py0..py1 {
        for x in rx0..px0 {
            push(x, y);
        }
        for x in px1..rx1 {
            push(x, y);
        }
    }
    for y in py1..ry1 {
        for x in rx0..rx1 {
            push(x, y);
        }
    }
}

/// Chooses sample grid dimensions `(nx, ny)` within `bw x bh` such that `nx * ny <= max_samples`,
/// returning `(bw, bh)` unchanged when `bw * bh <= max_samples`.
fn box_sample_grid(bw: usize, bh: usize, max_samples: usize) -> (usize, usize) {
    let total = bw.saturating_mul(bh);
    if total <= max_samples || max_samples == 0 {
        return (bw, bh);
    }
    let scale = (max_samples as f64 / total as f64).sqrt();
    if bw >= bh {
        let ny = ((bh as f64 * scale).floor() as usize).clamp(1, bh.min(max_samples));
        let nx = (max_samples / ny).clamp(1, bw);
        (nx, ny)
    } else {
        let nx = ((bw as f64 * scale).floor() as usize).clamp(1, bw.min(max_samples));
        let ny = (max_samples / nx).clamp(1, bh);
        (nx, ny)
    }
}

/// Deflates `raw` into PDF `/FlateDecode` stream bytes using MuPDF's own writer on a scratch
/// document, so saved Flate/1-bit scans stay compressed without changing global save options.
/// Takes ownership of `raw` so the uncompressed buffer can be freed before reopening the output.
fn flate_compress(raw: Vec<u8>) -> Result<(Vec<u8>, bool), EngineError> {
    let mut scratch = MuPdfDocument::new();
    let buf = Buffer::from_bytes(&raw)?;
    drop(raw);
    let stream = scratch.add_stream(&buf, None, false)?;
    drop(buf);
    let num = stream.as_indirect()?;
    drop(stream);
    let mut opts = mupdf::pdf::PdfWriteOptions::default();
    opts.set_compress(true);
    let mut pdf = Vec::new();
    scratch.write_to_with_options(&mut pdf, opts)?;
    drop(scratch);
    let reopened = MuPdfDocument::try_from(mupdf::Document::from_bytes(&pdf, "application/pdf")?)?;
    drop(pdf);
    let obj = reopened.new_indirect(num, 0)?;
    if is_name(&obj, "Filter", b"FlateDecode") {
        Ok((obj.read_raw_stream()?, true))
    } else {
        Ok((obj.read_stream()?, false))
    }
}

struct PreparedScanImage {
    /// New image stream payload (JPEG, Flate-compressed, or raw bytes).
    stream_bytes: Vec<u8>,
    /// True when `stream_bytes` is already encoded under `dict /Filter`.
    compressed: bool,
    /// Dictionary for the new indirect image stream object.
    dict: PdfObject,
    /// Ink colour sampled from the darkest 5% inside the box before filling (or opposite of paper
    /// for 1-bit scans).
    ink: Rgb,
}

/// Decodes the scan image, samples paper & ink colours, fills the line box with paper colour, and
/// encodes the replacement image stream in the original format without mutating the document.
fn prepare_scan_image_edit(
    doc: &MuPdfDocument,
    scan: &ScanImage,
    quad: &Quad,
) -> Result<PreparedScanImage, EngineError> {
    let (px0, py0, px1, py1) =
        scan_pixel_box(quad, &scan.ctm, scan.width, scan.height, SCAN_FILL_PAD_PX).ok_or(
            EngineError::InvalidEdit("the line does not map to image pixels"),
        )?;
    let img_obj = doc.new_indirect(scan.obj_num, 0)?;
    let decoded = img_obj.read_stream()?;
    let (w, h) = (scan.width, scan.height);

    let (stream_bytes, compressed, ink) = match scan.encoding {
        ScanImageEncoding::Bit1 => {
            let row_bytes = w.div_ceil(8);
            if decoded.len() != row_bytes * h {
                return Err(EngineError::InvalidEdit(
                    "1-bit scan image stream length does not match its dimensions",
                ));
            }
            let get_bit = |buf: &[u8], x: usize, y: usize| -> u8 {
                if (buf[y * row_bytes + x / 8] & (0x80 >> (x % 8))) != 0 {
                    255
                } else {
                    0
                }
            };
            // Sample outer ring for paper colour (0 or 255).
            let mut ring = Vec::new();
            for_each_ring_pixel(px0, py0, px1, py1, w, h, SCAN_MAX_COLOR_SAMPLES, |x, y| {
                ring.push(get_bit(&decoded, x, y));
            });
            let paper = median_u8(&mut ring);
            let paper_bit = paper >= 128;
            // 1-bit has only two values: ink is the opposite of paper.
            let ink_v = if paper_bit { 0u8 } else { 255u8 };
            let ink = Rgb {
                r: ink_v,
                g: ink_v,
                b: ink_v,
            };
            // Mutate only the bits inside [px0..px1, py0..py1] on a clone of the packed bytes,
            // preserving all outside pixels and row-end padding bits verbatim.
            let mut out = decoded;
            for y in py0..py1 {
                let row_start = y * row_bytes;
                for x in px0..px1 {
                    let mask = 0x80u8 >> (x % 8);
                    let byte = &mut out[row_start + x / 8];
                    if paper_bit {
                        *byte |= mask;
                    } else {
                        *byte &= !mask;
                    }
                }
            }
            (out, false, ink)
        }
        ScanImageEncoding::Jpeg { channels } | ScanImageEncoding::Flate8 { channels } => {
            if decoded.len() != w * h * channels {
                return Err(EngineError::InvalidEdit(
                    "8-bit scan image stream length does not match its dimensions",
                ));
            }
            let mut pixels = decoded;
            let mut ch_samples: [Vec<u8>; 3] = [Vec::new(), Vec::new(), Vec::new()];
            for_each_ring_pixel(px0, py0, px1, py1, w, h, SCAN_MAX_COLOR_SAMPLES, |x, y| {
                let at = (y * w + x) * channels;
                for (c, bucket) in ch_samples.iter_mut().enumerate().take(channels) {
                    bucket.push(pixels[at + c]);
                }
            });
            let bg = if channels == 1 {
                let g = median_u8(&mut ch_samples[0]);
                [g, g, g]
            } else {
                [
                    median_u8(&mut ch_samples[0]),
                    median_u8(&mut ch_samples[1]),
                    median_u8(&mut ch_samples[2]),
                ]
            };

            // Sample ink colour before filling: median of the darkest 5% of sampled pixels in
            // the box (every pixel for normal lines; uniform grid for large boxes).
            let (bw, bh) = (px1 - px0, py1 - py0);
            let (nx, ny) = box_sample_grid(bw, bh, SCAN_MAX_COLOR_SAMPLES);
            let mut inside: Vec<(u32, [u8; 3])> = Vec::with_capacity(nx * ny);
            for j in 0..ny {
                let y = py0 + ((j as u64 * bh as u64 + (bh as u64) / 2) / ny as u64) as usize;
                for i in 0..nx {
                    let x = px0 + ((i as u64 * bw as u64 + (bw as u64) / 2) / nx as u64) as usize;
                    let at = (y * w + x) * channels;
                    let rgb = if channels == 1 {
                        let g = pixels[at];
                        [g, g, g]
                    } else {
                        [pixels[at], pixels[at + 1], pixels[at + 2]]
                    };
                    let luma =
                        u32::from(rgb[0]) * 299 + u32::from(rgb[1]) * 587 + u32::from(rgb[2]) * 114;
                    inside.push((luma, rgb));
                }
            }
            inside.sort_unstable();
            let ink = if inside.is_empty() {
                Rgb { r: 0, g: 0, b: 0 }
            } else {
                let take = (inside.len() / 20).max(1);
                let mut rs: Vec<u8> = inside[..take].iter().map(|(_, c)| c[0]).collect();
                let mut gs: Vec<u8> = inside[..take].iter().map(|(_, c)| c[1]).collect();
                let mut bs: Vec<u8> = inside[..take].iter().map(|(_, c)| c[2]).collect();
                Rgb {
                    r: median_u8(&mut rs),
                    g: median_u8(&mut gs),
                    b: median_u8(&mut bs),
                }
            };

            // Fill box with paper colour.
            for y in py0..py1 {
                for x in px0..px1 {
                    let at = (y * w + x) * channels;
                    pixels[at..at + channels].copy_from_slice(&bg[..channels]);
                }
            }

            if matches!(scan.encoding, ScanImageEncoding::Jpeg { .. }) {
                let orig_raw = img_obj.read_raw_stream()?;
                let jpeg = compress::encode_jpeg_preserving(
                    &pixels,
                    w,
                    h,
                    channels,
                    &orig_raw,
                    SCAN_FALLBACK_JPEG_QUALITY,
                )
                .ok_or(EngineError::InvalidEdit(
                    "could not re-encode scanned JPEG image",
                ))?;
                (jpeg, true, ink)
            } else {
                (pixels, false, ink)
            }
        }
    };

    let mut dict = img_obj.copy_dict()?;
    dict.dict_delete("DecodeParms")?;
    dict.dict_delete("Metadata")?;
    dict.dict_delete("Length")?;
    let (stream_bytes, compressed) = if compressed {
        dict.dict_put("Filter", PdfObject::new_name("DCTDecode")?)?;
        dict.dict_put("BitsPerComponent", PdfObject::new_int(8)?)?;
        (stream_bytes, true)
    } else {
        let (bytes, deflated) = flate_compress(stream_bytes)?;
        if deflated {
            dict.dict_put("Filter", PdfObject::new_name("FlateDecode")?)?;
        } else {
            dict.dict_delete("Filter")?;
        }
        (bytes, deflated)
    };

    Ok(PreparedScanImage {
        stream_bytes,
        compressed,
        dict,
        ink,
    })
}

/// Replaces `/Resources /XObject /<name>` on `page_object`'s own copy of `/Resources` and
/// `/XObject`, leaving any shared resources or other pages pointing to the original image object.
fn replace_page_xobject(
    doc: &mut MuPdfDocument,
    page_object: &mut PdfObject,
    name: &str,
    new_image: &PdfObject,
) -> Result<(), EngineError> {
    let mut resources = writable_resources(doc, page_object)?;
    let mut xobjects = match resources.get_dict("XObject")? {
        Some(entries) if entries.is_dict()? => entries.copy_dict()?,
        _ => return Err(EngineError::EditNotVerified("the page's xobjects")),
    };
    xobjects.dict_put(name, new_image.clone())?;
    resources.dict_put("XObject", xobjects)?;
    Ok(())
}

/// Computes the page-space baseline origin and PDF-space text matrix for visible replacement text
/// on a scanned line.
fn scan_text_placement(
    quad: &Quad,
    along: Vec2,
    across: Vec2,
    size: f32,
    ascent: i32,
    descent: i32,
    inv_page_ctm: &Matrix,
) -> Option<(Vec2, Matrix)> {
    let h = line_height(quad, across);
    if !(h.is_finite() && h > 0.0 && size.is_finite() && size > 0.0) {
        return None;
    }
    let span = f32::from((ascent - descent).max(1) as i16);
    let baseline_frac = (-descent as f32 / span).clamp(0.10, 0.30);
    // `across` points from `ul` toward `ll` (downward in reading space), so baseline sits
    // `baseline_frac * h` above `ll` (along `-across`).
    let baseline = (
        quad.ll.x - across.0 * (h * baseline_frac),
        quad.ll.y - across.1 * (h * baseline_frac),
    );
    let p0 = inv_page_ctm.transform_xy(baseline.0, baseline.1);
    let pu = inv_page_ctm.transform_xy(baseline.0 + along.0 * size, baseline.1 + along.1 * size);
    let pv = inv_page_ctm.transform_xy(baseline.0 - across.0 * size, baseline.1 - across.1 * size);
    let matrix = Matrix::new(
        pu.0 - p0.0,
        pu.1 - p0.1,
        pv.0 - p0.0,
        pv.1 - p0.1,
        p0.0,
        p0.1,
    );
    placeable(&matrix).then_some((baseline, matrix))
}

// ------------------------------------------------------------------------------------------------
// The lines of a page
// ------------------------------------------------------------------------------------------------

struct PageLines {
    lines: Vec<ScannedLine>,
    chars: PageChars,
    scan_page: ScanPageImage,
}

/// The lines of page `page`, numbered in reading order; with what the walk of the page's own
/// content says of how their glyphs are painted.
fn scan_lines(page: &mut PdfPage) -> Result<PageLines, EngineError> {
    let text = content_text(page)?;
    let image_blocks = page_images(&text);
    let chars = page_chars(&text);
    let mut lines: Vec<ScannedLine> = without_copies(
        segments(&chars)
            .into_iter()
            .filter_map(|(line, vertical)| line_of(line, vertical, &chars))
            .collect(),
    );
    let bounds = page.bounds()?;
    let (width, height) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
    let rooms: Vec<f32> = lines
        .iter()
        .map(|line| room_of(line, &lines, width, height))
        .collect();
    for (line, room) in lines.iter_mut().zip(rooms) {
        line.room = room;
    }
    // Characters MuPDF only guesses cannot be read either (ADR 0036: a custom encoding without
    // ToUnicode is refused). A line in a font named like none of the page's fonts was drawn by a
    // font MuPDF put in (a builtin or fallback font, under its own name), so it may stand for a
    // guessed one: refused too when the page has one.
    let page_object = page.object();
    let fonts = page_fonts(&page_object)?;
    let mut guessed: HashSet<&[u8]> = HashSet::new();
    for (font, _, name) in &fonts {
        if guesses_characters(font)? {
            guessed.insert(name.as_slice());
        }
    }
    if !guessed.is_empty() {
        let named: HashSet<&[u8]> = fonts.iter().map(|(_, _, name)| name.as_slice()).collect();
        for line in &mut lines {
            let raw = chars.fonts[line.font].raw.as_slice();
            if line.refusal.is_none() && (guessed.contains(raw) || !named.contains(raw)) {
                line.refusal = Some(EditableLineRefusal::UnknownCharacters);
            }
        }
    }
    let scan_page = inspect_scan_page(&page_object, image_blocks)?;
    // How the glyphs of the page's own content are painted. A line drawn by a form is checked
    // when it is edited.
    let page_ctm = page_object.page_ctm()?;
    let glyphs = content_glyphs(page, &page_ctm, false)?;
    for line in &mut lines {
        if line.refusal.is_none() {
            if let Some(found) = match_glyphs(line, &glyphs) {
                line.refusal = glyphs_refusal(&found, &glyphs);
            }
        } else if line.refusal == Some(EditableLineRefusal::RenderMode)
            && line
                .chars
                .iter()
                .all(|c| c.paint().is_empty() || c.c.is_whitespace())
            && let Some(found) = match_glyphs(line, &glyphs)
            && found.iter().flatten().next().is_some()
            && found
                .iter()
                .flatten()
                .all(|&at| glyphs.list[at].render_mode == 3)
        {
            match &scan_page {
                ScanPageImage::None => {}
                ScanPageImage::Refused { reason, blocks } => {
                    if line_on_image(line, blocks) {
                        line.refusal = Some(*reason);
                    }
                }
                ScanPageImage::Usable(img) => {
                    let single = [PageImageBlock {
                        bounds: img.bounds,
                        ctm: Some(img.ctm.clone()),
                        dimensions: Some((img.width, img.height)),
                    }];
                    if line_on_image(line, &single) {
                        if is_skewed_line(line) {
                            line.refusal = Some(EditableLineRefusal::ScanLineSkewed);
                        } else {
                            line.scanned = true;
                            line.refusal = None;
                            let h = line_height(&line.quad, line.across);
                            line.size = (h * SCAN_FONT_SIZE_RATIO).clamp(1.0, MAX_PAGE_SIDE_PT);
                        }
                    }
                }
            }
        }
    }
    // Reading order: bands from the top, and from the left in a band.
    lines.sort_by(|a, b| {
        let a_mid = (a.rect.y0 + a.rect.y1) * 0.5;
        let b_mid = (b.rect.y0 + b.rect.y1) * 0.5;
        let min_h = (a.rect.y1 - a.rect.y0).min(b.rect.y1 - b.rect.y0).max(4.0);
        if (a_mid - b_mid).abs() <= 0.5 * min_h {
            a.rect.x0.total_cmp(&b.rect.x0)
        } else {
            a_mid.total_cmp(&b_mid)
        }
    });
    if lines.len() > MAX_EDITABLE_LINES_PER_PAGE as usize {
        return Err(EngineError::TooComplex);
    }
    for (id, line) in lines.iter_mut().enumerate() {
        line.id = id as u32;
    }
    Ok(PageLines {
        lines,
        chars,
        scan_page,
    })
}

fn rgb_of(argb: u32) -> Rgb {
    Rgb {
        r: (argb >> 16) as u8,
        g: (argb >> 8) as u8,
        b: argb as u8,
    }
}

fn listed(line: &ScannedLine, chars: &PageChars) -> EditableLine {
    EditableLine {
        id: line.id,
        text: line.text.clone(),
        rect: line.rect,
        quad: line.quad,
        size: line.size,
        color: rgb_of(line.argb),
        font: if line.scanned {
            blank_font()
        } else {
            chars.fonts[line.font].traits.clone()
        },
        room: line.room,
        scanned: line.scanned,
        refusal: line.refusal,
    }
}

// ------------------------------------------------------------------------------------------------
// The line's own font
// ------------------------------------------------------------------------------------------------

fn name_of(object: &PdfObject, key: &str) -> Option<Vec<u8>> {
    object
        .get_dict(key)
        .ok()
        .flatten()
        .and_then(|value| value.as_name().ok())
}

fn is_name(object: &PdfObject, key: &str, expected: &[u8]) -> bool {
    name_of(object, key).is_some_and(|name| name == expected)
}

/// The name MuPDF gives a font of the file (`pdf-font.c`, `pdf-type3.c`), cut as MuPDF cuts it.
fn mupdf_name(font: &PdfObject, number: i32) -> Vec<u8> {
    let mut name = if is_name(font, "Subtype", b"Type3") {
        name_of(font, "Name").unwrap_or_else(|| format!("Type3 ({number} 0 R)").into_bytes())
    } else if is_name(font, "Subtype", b"Type0") {
        font.get_dict("DescendantFonts")
            .ok()
            .flatten()
            .and_then(|fonts| fonts.get_array(0).ok().flatten())
            .and_then(|descendant| name_of(&descendant, "BaseFont"))
            .unwrap_or_default()
    } else {
        name_of(font, "BaseFont").unwrap_or_default()
    };
    name.truncate(31);
    name
}

/// The resources of a page: its own, or those it takes from the page tree.
pub(super) fn page_resources(page_object: &PdfObject) -> Result<Option<PdfObject>, EngineError> {
    if let Some(resources) = page_object.get_dict("Resources")? {
        return Ok(Some(resources));
    }
    let mut parent = page_object.get_dict("Parent")?;
    let mut depth = 0;
    while let Some(node) = parent {
        depth += 1;
        if depth > ipc_contract::limits::MAX_PAGE_PARENT_DEPTH {
            break;
        }
        if let Some(resources) = node.get_dict("Resources")? {
            return Ok(Some(resources));
        }
        parent = node.get_dict("Parent")?;
    }
    Ok(None)
}

/// The fonts (indirect objects) the page's content and its forms use, with MuPDF's names.
fn page_fonts(page_object: &PdfObject) -> Result<Vec<(PdfObject, i32, Vec<u8>)>, EngineError> {
    let mut fonts: Vec<(PdfObject, i32, Vec<u8>)> = Vec::new();
    let mut seen_forms: Vec<i32> = Vec::new();
    let mut nodes = 0usize;
    let mut pending: Vec<(PdfObject, usize)> = Vec::new();
    if let Some(resources) = page_resources(page_object)? {
        pending.push((resources, 0));
    }
    while let Some((resources, depth)) = pending.pop() {
        nodes += 1;
        if nodes > MAX_RESOURCE_NODES || fonts.len() >= MAX_FONT_CANDIDATES {
            break;
        }
        if let Some(dict) = resources.get_dict("Font")?
            && dict.is_dict()?
        {
            for item in dict.dict_iter()?.take(MAX_FONT_CANDIDATES) {
                let Ok((_, font)) = item else { continue };
                let Ok(number) = font.as_indirect() else {
                    continue;
                };
                if number > 0 && fonts.iter().all(|(_, seen, _)| *seen != number) {
                    let name = mupdf_name(&font, number);
                    fonts.push((font, number, name));
                }
            }
        }
        if depth >= MAX_FORM_DEPTH {
            continue;
        }
        if let Some(xobjects) = resources.get_dict("XObject")?
            && xobjects.is_dict()?
        {
            for item in xobjects.dict_iter()?.take(MAX_RESOURCE_NODES) {
                let Ok((_, form)) = item else { continue };
                let number = form.as_indirect().unwrap_or(0);
                if number <= 0
                    || seen_forms.contains(&number)
                    || !is_name(&form, "Subtype", b"Form")
                {
                    continue;
                }
                seen_forms.push(number);
                if let Some(inner) = form.get_dict("Resources")? {
                    pending.push((inner, depth + 1));
                }
            }
        }
    }
    Ok(fonts)
}

/// Whether MuPDF can only guess the characters of `font`: a Type 0 font without a `ToUnicode`
/// stream whose CIDs belong to none of the character collections MuPDF has tables for
/// (`pdf_load_to_unicode`: Adobe-CNS1, -GB1, -Japan1 and -Korea1; without `CIDSystemInfo` it
/// takes Adobe-Identity). MuPDF then reads them back
/// from the font's own tables, or from those of a substitute when the font is not embedded,
/// where `<0041>` comes out as "^" (#750).
fn guesses_characters(font: &PdfObject) -> Result<bool, EngineError> {
    if !is_name(font, "Subtype", b"Type0") {
        return Ok(false);
    }
    if let Some(map) = font.get_dict("ToUnicode")?
        && map.is_stream()?
    {
        return Ok(false);
    }
    let info = font
        .get_dict("DescendantFonts")?
        .and_then(|fonts| fonts.get_array(0).ok().flatten())
        .and_then(|descendant| descendant.get_dict("CIDSystemInfo").ok().flatten());
    let part = |key: &str| -> Vec<u8> {
        info.as_ref()
            .and_then(|info| info.get_dict(key).ok().flatten())
            .and_then(|value| value.as_bytes().ok())
            .unwrap_or_default()
    };
    let known = part("Registry") == b"Adobe"
        && matches!(
            part("Ordering").as_slice(),
            b"CNS1" | b"GB1" | b"Japan1" | b"Korea1"
        );
    Ok(!known)
}

/// The font object of the page that MuPDF calls `raw`, when exactly one is.
fn font_object(page_object: &PdfObject, raw: &[u8]) -> Result<Option<PdfObject>, EngineError> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut matches = page_fonts(page_object)?
        .into_iter()
        .filter(|(_, _, name)| name.as_slice() == raw);
    let first = matches.next();
    Ok(match (first, matches.next()) {
        (Some((font, _, _)), None) => Some(font),
        _ => None,
    })
}

/// Reads the bytes of a code in a CMap: `<0041>`.
fn hex_bytes(token: &[u8]) -> Option<Vec<u8>> {
    let inner = token.strip_prefix(b"<")?.strip_suffix(b">")?;
    let digits: Vec<u8> = inner
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn code_of(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 2 {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0u32, |code, &b| (code << 8) | u32::from(b)),
    )
}

fn utf16_text(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

/// The tokens of a CMap that matter here: hexadecimal strings, `[`, `]` and keywords.
fn cmap_tokens(data: &[u8]) -> Vec<&[u8]> {
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let b = data[at];
        if b.is_ascii_whitespace() {
            at += 1;
        } else if b == b'%' {
            while at < data.len() && data[at] != b'\n' && data[at] != b'\r' {
                at += 1;
            }
        } else if b == b'<' {
            let start = at;
            while at < data.len() && data[at] != b'>' {
                at += 1;
            }
            at = (at + 1).min(data.len());
            tokens.push(&data[start..at]);
        } else if b == b'[' || b == b']' {
            tokens.push(&data[at..=at]);
            at += 1;
        } else if b == b'(' {
            // A literal string: skipped, with its nesting.
            let mut depth = 0usize;
            while at < data.len() {
                match data[at] {
                    b'\\' => at += 1,
                    b'(' => depth += 1,
                    b')' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            at += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
        } else {
            let start = at;
            while at < data.len()
                && !data[at].is_ascii_whitespace()
                && !matches!(data[at], b'<' | b'[' | b']' | b'(' | b'/' | b'%')
            {
                at += 1;
            }
            if at == start {
                at += 1;
            } else {
                tokens.push(&data[start..at]);
            }
        }
    }
    tokens
}

/// What a `ToUnicode` CMap says each code is; `None` if it is too large to read.
fn to_unicode_map(data: &[u8]) -> Option<BTreeMap<u32, String>> {
    if data.len() > MAX_MAP_BYTES {
        return None;
    }
    let tokens = cmap_tokens(data);
    let mut map = BTreeMap::new();
    let mut at = 0;
    let mut mode: Option<&[u8]> = None;
    while at < tokens.len() {
        let token = tokens[at];
        match token {
            b"beginbfchar" | b"beginbfrange" => {
                mode = Some(token);
                at += 1;
                continue;
            }
            b"endbfchar" | b"endbfrange" => {
                mode = None;
                at += 1;
                continue;
            }
            _ => {}
        }
        match mode {
            Some(b"beginbfchar") => {
                let (Some(source), Some(target)) = (tokens.get(at), tokens.get(at + 1)) else {
                    break;
                };
                if let (Some(code), Some(text)) = (
                    hex_bytes(source).as_deref().and_then(code_of),
                    hex_bytes(target).as_deref().and_then(utf16_text),
                ) {
                    map.insert(code, text);
                }
                at += 2;
            }
            Some(b"beginbfrange") => {
                let (Some(low), Some(high)) = (
                    tokens
                        .get(at)
                        .and_then(|t| hex_bytes(t))
                        .as_deref()
                        .and_then(code_of),
                    tokens
                        .get(at + 1)
                        .and_then(|t| hex_bytes(t))
                        .as_deref()
                        .and_then(code_of),
                ) else {
                    at += 1;
                    continue;
                };
                if high < low || high - low > MAX_MAP_ENTRIES as u32 {
                    return None;
                }
                if tokens.get(at + 2) == Some(&&b"["[..]) {
                    let mut item = at + 3;
                    let mut code = low;
                    while let Some(&token) = tokens.get(item) {
                        if token == b"]" {
                            break;
                        }
                        if code <= high
                            && let Some(text) = hex_bytes(token).as_deref().and_then(utf16_text)
                        {
                            map.insert(code, text);
                        }
                        code += 1;
                        item += 1;
                    }
                    at = item + 1;
                } else {
                    let Some(start) = tokens.get(at + 2).and_then(|t| hex_bytes(t)) else {
                        at += 3;
                        continue;
                    };
                    for (step, code) in (low..=high).enumerate() {
                        // The last unit goes up by one for each code (ISO 32000-2, 9.10.3).
                        let mut bytes = start.clone();
                        let Some(last) = bytes.len().checked_sub(2) else {
                            break;
                        };
                        let unit = u16::from_be_bytes([bytes[last], bytes[last + 1]])
                            .wrapping_add(step as u16);
                        bytes[last..].copy_from_slice(&unit.to_be_bytes());
                        if let Some(text) = utf16_text(&bytes) {
                            map.insert(code, text);
                        }
                    }
                    at += 3;
                }
            }
            _ => at += 1,
        }
        if map.len() > MAX_MAP_ENTRIES {
            return None;
        }
    }
    Some(map)
}

/// The decoded bytes of the stream at `key` of `object`, if it is one and not too large.
fn small_stream(object: &PdfObject, key: &str) -> Result<Option<Vec<u8>>, EngineError> {
    let Some(stream) = object.get_dict(key)? else {
        return Ok(None);
    };
    if !stream.is_stream()? {
        return Ok(None);
    }
    if let Some(length) = stream.get_dict("Length")?
        && let Ok(length) = length.as_int()
        && usize::try_from(length).map_or(true, |length| length > MAX_MAP_BYTES)
    {
        return Ok(None);
    }
    let bytes = stream.read_stream()?;
    Ok((bytes.len() <= MAX_MAP_BYTES).then_some(bytes))
}

/// The widths a CID font gives its CIDs (`/W`), in thousandths of the size of the text.
fn cid_widths(descendant: &PdfObject) -> BTreeMap<u32, f32> {
    let mut widths = BTreeMap::new();
    let Some(array) = descendant.get_dict("W").ok().flatten() else {
        return widths;
    };
    let len = array.len().unwrap_or(0).min(MAX_MAP_ENTRIES);
    let item = |at: usize| array.get_array(at as i32).ok().flatten();
    let mut at = 0;
    while at + 1 < len && widths.len() < MAX_MAP_ENTRIES {
        let (Some(first), Some(second)) = (item(at), item(at + 1)) else {
            break;
        };
        let Ok(first) = first.as_int().map(|v| v.max(0) as u32) else {
            break;
        };
        if second.is_array().unwrap_or(false) {
            let count = second.len().unwrap_or(0).min(MAX_MAP_ENTRIES);
            for step in 0..count {
                if let Some(width) = second.get_array(step as i32).ok().flatten()
                    && let Ok(width) = width.as_float()
                    && width.is_finite()
                {
                    widths.insert(first + step as u32, width);
                }
            }
            at += 2;
        } else if let (Ok(last), Some(width)) = (second.as_int(), item(at + 2)) {
            let last = last.max(0) as u32;
            if let Ok(width) = width.as_float()
                && width.is_finite()
                && last >= first
                && last - first < MAX_MAP_ENTRIES as u32
            {
                for cid in first..=last {
                    widths.insert(cid, width);
                }
            }
            at += 3;
        } else {
            break;
        }
    }
    widths
}

/// Windows-1252, which `WinAnsiEncoding` is for the characters a font can show: the code of `c`.
fn win_ansi(c: char) -> Option<u8> {
    let code = u32::from(c);
    match code {
        0x20..=0x7E | 0xA0..=0xFF => Some(code as u8),
        _ => {
            const HIGH: [(u8, char); 27] = [
                (0x80, '€'),
                (0x82, '‚'),
                (0x83, 'ƒ'),
                (0x84, '„'),
                (0x85, '…'),
                (0x86, '†'),
                (0x87, '‡'),
                (0x88, 'ˆ'),
                (0x89, '‰'),
                (0x8A, 'Š'),
                (0x8B, '‹'),
                (0x8C, 'Œ'),
                (0x8E, 'Ž'),
                (0x91, '‘'),
                (0x92, '’'),
                (0x93, '“'),
                (0x94, '”'),
                (0x95, '•'),
                (0x96, '–'),
                (0x97, '—'),
                (0x98, '˜'),
                (0x99, '™'),
                (0x9A, 'š'),
                (0x9B, '›'),
                (0x9C, 'œ'),
                (0x9E, 'ž'),
                (0x9F, 'Ÿ'),
            ];
            HIGH.iter().find(|(_, h)| *h == c).map(|(b, _)| *b)
        }
    }
}

/// Whether `font` draws `glyph`: its outline has an area.
fn draws(font: &Font, glyph: i32) -> bool {
    let Ok(Some(path)) = font.outline_glyph(glyph) else {
        return false;
    };
    path.bounds(&StrokeState::default(), &Matrix::IDENTITY)
        .is_ok_and(|b| b.x1 > b.x0 && b.y1 > b.y0)
}

/// `text` in the line's own font: the font object, the bytes of the string to show and how long
/// the text is in sizes of the text. `None` when the font cannot set it (ADR 0036: no glyph
/// missing, and the font's `ToUnicode` says every new character).
struct OwnFontText {
    font: PdfObject,
    string: Vec<u8>,
    width: f32,
}

fn own_font_text(
    font_object: &PdfObject,
    font: &Font,
    text: &str,
) -> Result<Option<OwnFontText>, EngineError> {
    if text.chars().any(needs_layout) {
        return Ok(None);
    }
    if is_name(font_object, "Subtype", b"Type0") {
        return type0_text(font_object, font, text);
    }
    simple_text(font_object, font, text)
}

/// A Type 0 font over a TrueType CID font with `Identity-H`, embedded, with a `ToUnicode` map:
/// the codes are the CIDs, and the CIDs are the glyphs (or the font's `CIDToGIDMap` says which).
fn type0_text(
    font_object: &PdfObject,
    font: &Font,
    text: &str,
) -> Result<Option<OwnFontText>, EngineError> {
    if !is_name(font_object, "Encoding", b"Identity-H") {
        return Ok(None);
    }
    let Some(descendant) = font_object
        .get_dict("DescendantFonts")?
        .and_then(|fonts| fonts.get_array(0).ok().flatten())
    else {
        return Ok(None);
    };
    if !is_name(&descendant, "Subtype", b"CIDFontType2") {
        return Ok(None);
    }
    let embedded = descendant
        .get_dict("FontDescriptor")?
        .and_then(|descriptor| descriptor.get_dict("FontFile2").ok().flatten())
        .is_some();
    if !embedded {
        return Ok(None);
    }
    // The CIDs' glyphs: the same numbers, unless a map says otherwise.
    let gid_map: Option<Vec<u8>> = match descendant.get_dict("CIDToGIDMap")? {
        None => None,
        Some(map) if map.as_name().is_ok_and(|name| name == b"Identity") => None,
        Some(_) => match small_stream(&descendant, "CIDToGIDMap")? {
            Some(bytes) => Some(bytes),
            None => return Ok(None),
        },
    };
    let Some(map) = small_stream(font_object, "ToUnicode")?.and_then(|data| to_unicode_map(&data))
    else {
        return Ok(None);
    };
    let mut cid_of: HashMap<char, u32> = HashMap::new();
    for (code, said) in &map {
        let mut chars = said.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            cid_of.entry(c).or_insert(*code);
        }
    }
    let widths = cid_widths(&descendant);
    let default_width = descendant
        .get_dict("DW")?
        .and_then(|width| width.as_float().ok())
        .filter(|width| width.is_finite())
        .unwrap_or(1000.0);
    let mut string = Vec::with_capacity(text.len() * 2);
    let mut width = 0.0f32;
    for c in text.chars() {
        let Some(&cid) = cid_of.get(&c) else {
            return Ok(None);
        };
        let gid = match &gid_map {
            None => cid,
            Some(bytes) => {
                let at = cid as usize * 2;
                match bytes.get(at..at + 2) {
                    Some(pair) => u32::from(u16::from_be_bytes([pair[0], pair[1]])),
                    None => return Ok(None),
                }
            }
        };
        if !c.is_whitespace() && !draws(font, gid as i32) {
            return Ok(None);
        }
        string.extend_from_slice(&(cid as u16).to_be_bytes());
        width += widths.get(&cid).copied().unwrap_or(default_width) / 1000.0;
    }
    Ok(Some(OwnFontText {
        font: font_object.clone(),
        string,
        width,
    }))
}

/// A simple font that is not embedded (the reader shows it in a font of its own) with
/// `WinAnsiEncoding` and no differences: every character of Windows-1252 has its code. A
/// `ToUnicode` map, if there is one, must say the same of every code written.
fn simple_text(
    font_object: &PdfObject,
    font: &Font,
    text: &str,
) -> Result<Option<OwnFontText>, EngineError> {
    let kind = name_of(font_object, "Subtype").unwrap_or_default();
    if !matches!(kind.as_slice(), b"Type1" | b"TrueType" | b"MMType1") {
        return Ok(None);
    }
    let descriptor = font_object.get_dict("FontDescriptor")?;
    if let Some(descriptor) = &descriptor {
        let embedded = ["FontFile", "FontFile2", "FontFile3"]
            .iter()
            .any(|key| descriptor.get_dict(*key).ok().flatten().is_some());
        let symbolic = descriptor
            .get_dict("Flags")?
            .and_then(|flags| flags.as_int().ok())
            .is_some_and(|flags| flags & 4 != 0);
        if embedded || symbolic {
            return Ok(None);
        }
    }
    let is_win_ansi = match font_object.get_dict("Encoding")? {
        Some(encoding) if encoding.as_name().is_ok() => encoding
            .as_name()
            .is_ok_and(|name| name == b"WinAnsiEncoding"),
        Some(encoding) if encoding.is_dict()? => {
            is_name(&encoding, "BaseEncoding", b"WinAnsiEncoding")
                && encoding.get_dict("Differences")?.is_none()
        }
        _ => false,
    };
    if !is_win_ansi {
        return Ok(None);
    }
    let to_unicode = match font_object.get_dict("ToUnicode")? {
        None => None,
        Some(_) => match small_stream(font_object, "ToUnicode")?.and_then(|d| to_unicode_map(&d)) {
            Some(map) => Some(map),
            None => return Ok(None),
        },
    };
    let first = font_object
        .get_dict("FirstChar")?
        .and_then(|v| v.as_int().ok())
        .unwrap_or(0);
    let widths = font_object.get_dict("Widths")?;
    let mut string = Vec::with_capacity(text.len());
    let mut width = 0.0f32;
    for c in text.chars() {
        let Some(code) = win_ansi(c) else {
            return Ok(None);
        };
        if let Some(map) = &to_unicode
            && let Some(said) = map.get(&u32::from(code))
            && *said != c.to_string()
        {
            return Ok(None);
        }
        string.push(code);
        let listed = widths
            .as_ref()
            .and_then(|w| w.get_array(i32::from(code) - first).ok().flatten())
            .and_then(|w| w.as_float().ok())
            .filter(|w| w.is_finite() && *w > 0.0)
            .map(|w| w / 1000.0);
        let advance = match listed {
            Some(advance) => advance,
            None => font
                .encode_character(u32::from(c) as i32)
                .and_then(|glyph| font.advance_glyph(glyph))
                .unwrap_or(0.5),
        };
        width += advance;
    }
    Ok(Some(OwnFontText {
        font: font_object.clone(),
        string,
        width,
    }))
}

// ------------------------------------------------------------------------------------------------
// Writing
// ------------------------------------------------------------------------------------------------

/// The resources of the page to add to: its own dictionary (a copy when it is shared through an
/// indirect object, or when the page takes it from the page tree). The dictionary given is the
/// one in the page: `PdfObject::clone` copies deeply, so what is put is fetched again.
pub(super) fn writable_resources(
    doc: &mut MuPdfDocument,
    page_object: &mut PdfObject,
) -> Result<PdfObject, EngineError> {
    let own = page_object.get_dict("Resources")?;
    let resources = match own {
        Some(resources) if resources.is_dict()? && !resources.is_indirect()? => {
            return Ok(resources);
        }
        Some(resources) if resources.is_dict()? => resources.copy_dict()?,
        _ => match page_resources(page_object)? {
            Some(inherited) if inherited.is_dict()? => inherited.copy_dict()?,
            _ => doc.new_dict()?,
        },
    };
    page_object.dict_put("Resources", resources)?;
    page_object
        .get_dict("Resources")?
        .ok_or(EngineError::EditNotVerified("the page's resources"))
}

/// Puts `object` in the page's resources of kind `kind` (`Font`, `ExtGState`) under a name of
/// its own, or the name it has there already; gives the name. The dictionary of that kind is
/// copied first: one copied with the page's resources is still shared with other pages.
pub(super) fn put_resource(
    doc: &mut MuPdfDocument,
    page_object: &mut PdfObject,
    kind: &str,
    prefix: &str,
    object: &PdfObject,
) -> Result<String, EngineError> {
    let mut resources = writable_resources(doc, page_object)?;
    let mut entries = match resources.get_dict(kind)? {
        Some(entries) if entries.is_dict()? => entries.copy_dict()?,
        _ => doc.new_dict()?,
    };
    if let Ok(number) = object.as_indirect()
        && number > 0
    {
        for item in entries.dict_iter()?.take(MAX_FONT_CANDIDATES) {
            if let Ok((key, value)) = item
                && value.as_indirect().ok() == Some(number)
                && let Ok(name) = key.as_name()
                && let Ok(name) = String::from_utf8(name)
            {
                resources.dict_put(kind, entries)?;
                return Ok(name);
            }
        }
    }
    let mut key = prefix.to_owned();
    let mut suffix = 1u32;
    while entries.get_dict(key.as_str())?.is_some() {
        key = format!("{prefix}{suffix}");
        suffix += 1;
    }
    entries.dict_put(key.as_str(), object.clone())?;
    resources.dict_put(kind, entries)?;
    Ok(key)
}

/// A number as the content stream writes it.
fn number(value: f32) -> String {
    let text = format!("{value:.6}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" || text.is_empty() {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02X}");
    }
    out
}

/// The content that writes the new words: in their own graphics state, in the matrix of the
/// line's first glyph (the font's size is in it, so the font is set at size 1), filled in the
/// line's colour.
fn line_content(
    matrix: &Matrix,
    font_key: &str,
    state_key: Option<&str>,
    color: Rgb,
    string: &[u8],
) -> Vec<u8> {
    let mut out = String::from("q\n");
    if let Some(state) = state_key {
        let _ = writeln!(out, "/{state} gs");
    }
    let channel = |value: u8| number(f32::from(value) / 255.0);
    let _ = write!(
        out,
        "BT\n0 Tr 0 Tc 0 Tw 100 Tz 0 Ts\n{} {} {} rg\n/{font_key} 1 Tf\n{} {} {} {} {} {} Tm\n<{}> Tj\nET\nQ\n",
        channel(color.r),
        channel(color.g),
        channel(color.b),
        number(matrix.a),
        number(matrix.b),
        number(matrix.c),
        number(matrix.d),
        number(matrix.e),
        number(matrix.f),
        hex(string),
    );
    out.into_bytes()
}

/// What the structured text reads for `text` set in the font of `model`: each character as the
/// font's `ToUnicode` map gives its glyph back, which is the model's first character with that
/// glyph (`text_box::pdf::to_unicode`; a font may draw two characters with one glyph).
fn model_reading(model: &TextBoxModel, text: &str) -> String {
    let mut first: HashMap<u16, char> = HashMap::new();
    for glyph in &model.glyphs {
        first.entry(glyph.cid).or_insert(glyph.ch);
    }
    let cids: HashMap<char, u16> = model.glyphs.iter().map(|g| (g.ch, g.cid)).collect();
    text.chars()
        .map(|c| {
            cids.get(&c)
                .and_then(|cid| first.get(cid))
                .copied()
                .unwrap_or(c)
        })
        .collect()
}

/// Whether the page now shows `text` from where the line started: the characters of a line of
/// the structured text, from one that starts there, spaces left aside.
fn shows(chars: &PageChars, origin: Vec2, size: f32, text: &str) -> bool {
    let wanted: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let Some(&first) = wanted.first() else {
        return false;
    };
    let tolerance = (MATCH_EM * size).max(0.05);
    chars.lines.iter().any(|line| {
        line.chars.iter().enumerate().any(|(at, ch)| {
            if ch.c != first {
                return false;
            }
            let offset = sub(ch.origin, origin);
            if offset.0.hypot(offset.1) > tolerance {
                return false;
            }
            let mut said = String::new();
            for ch in line.chars[at..].iter().filter(|c| !c.c.is_whitespace()) {
                push_letters(&mut said, ch.c);
                if said.chars().count() >= wanted.len() {
                    break;
                }
            }
            said.chars().eq(wanted.iter().copied())
        })
    })
}

// ------------------------------------------------------------------------------------------------
// The document
// ------------------------------------------------------------------------------------------------

/// The font MuPDF loaded for the character `c` that starts at `origin` on the page.
fn font_at(page: &PdfPage, c: char, origin: Vec2) -> Result<Option<Font>, EngineError> {
    let text = content_text(page)?;
    for block in text.blocks() {
        for line in block.lines() {
            for ch in line.chars() {
                let at = ch.origin();
                if ch.char() == Some(c)
                    && (at.x - origin.0).abs() < 1e-3
                    && (at.y - origin.1).abs() < 1e-3
                {
                    return Ok(ch.font());
                }
            }
        }
    }
    Ok(None)
}

/// What the edit of a line needs from the page before it changes anything.
struct Target {
    line: ScannedLine,
    /// The font of the line as MuPDF loaded it.
    font: Option<Font>,
    font_raw: Vec<u8>,
    /// The glyphs to take out: indices into a walk with or without forms, and what each is.
    instance_forms: bool,
    glyphs: Vec<(usize, ContentGlyph)>,
    /// Where each drawing of the line starts: the matrix of each glyph of its first character
    /// (more than one when the line is drawn again a little aside to look bold).
    starts: Vec<Matrix>,
    /// Present when editing a `3 Tr` line on a scanned page image (B7-14, #751).
    scan_image: Option<ScanImage>,
}

fn has_own_text(chars: &PageChars) -> bool {
    chars.lines.iter().any(|line| {
        line.chars
            .iter()
            .any(|ch| !ch.c.is_whitespace() && !ch.c.is_control())
    })
}

/// Converts in-memory OCR [`TextLine`]s into scanned-page [`ScannedLine`]s preserving each
/// line's index in `ocr_lines` as its `id` (ADR 0037, #751).
fn ocr_scanned_lines(
    ocr_lines: &[TextLine],
    scan_page: &ScanPageImage,
    bounds: mupdf::Rect,
) -> Result<Vec<ScannedLine>, EngineError> {
    if ocr_lines.len() > MAX_OCR_EDIT_LINES as usize
        || ocr_lines.len() > MAX_EDITABLE_LINES_PER_PAGE as usize
    {
        return Err(EngineError::TooComplex);
    }
    let mut lines: Vec<ScannedLine> = Vec::with_capacity(ocr_lines.len());
    for (idx, tl) in ocr_lines.iter().enumerate() {
        if check_editable_line_text("line", &tl.text).is_err() || !valid_quad(&tl.quad) {
            continue;
        }
        let Some((along, across)) = axes(&tl.quad) else {
            continue;
        };
        let pts = quad_points(&tl.quad);
        let x0 = pts.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
        let y0 = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        let x1 = pts.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max);
        let y1 = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
        let rect = Rect { x0, y0, x1, y1 };
        if ![rect.x0, rect.y0, rect.x1, rect.y1]
            .into_iter()
            .all(finite_on_page)
        {
            continue;
        }
        let h = line_height(&tl.quad, across);
        let size = (h * SCAN_FONT_SIZE_RATIO).clamp(1.0, MAX_PAGE_SIDE_PT);
        let mut line = ScannedLine {
            id: idx as u32,
            text: tl.text.clone(),
            quad: tl.quad,
            rect,
            origin: (tl.quad.ll.x, tl.quad.ll.y),
            along,
            across,
            size,
            argb: 0xFF00_0000,
            font: 0,
            room: 0.0,
            scanned: false,
            refusal: None,
            chars: Vec::new(),
        };
        if along.1.abs() > along.0.abs() {
            line.refusal = Some(EditableLineRefusal::Vertical);
        } else {
            match scan_page {
                ScanPageImage::None => {
                    line.refusal = Some(EditableLineRefusal::ScanImageLayout);
                }
                ScanPageImage::Refused { reason, .. } => {
                    line.refusal = Some(*reason);
                }
                ScanPageImage::Usable(img) => {
                    let single = [PageImageBlock {
                        bounds: img.bounds,
                        ctm: Some(img.ctm.clone()),
                        dimensions: Some((img.width, img.height)),
                    }];
                    if !line_on_image(&line, &single) {
                        line.refusal = Some(EditableLineRefusal::ScanImageLayout);
                    } else if is_skewed_line(&line) {
                        line.refusal = Some(EditableLineRefusal::ScanLineSkewed);
                    } else {
                        line.scanned = true;
                    }
                }
            }
        }
        lines.push(line);
    }
    let (width, height) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
    let rooms: Vec<f32> = lines
        .iter()
        .map(|line| room_of(line, &lines, width, height))
        .collect();
    for (line, room) in lines.iter_mut().zip(rooms) {
        line.room = room;
    }
    Ok(lines)
}

fn ocr_editable_line(line: &ScannedLine) -> EditableLine {
    EditableLine {
        id: line.id,
        text: line.text.clone(),
        rect: line.rect,
        quad: line.quad,
        size: line.size,
        color: Rgb { r: 0, g: 0, b: 0 },
        font: blank_font(),
        room: line.room,
        scanned: line.scanned,
        refusal: line.refusal,
    }
}

/// Validates and selects line `line_id` from `ocr_lines` on a page with no own text (ADR 0037).
fn memory_ocr_target(
    page: &PdfPage,
    ocr_lines: &[TextLine],
    line_id: u32,
    expected: &str,
) -> Result<(ScannedLine, ScanImage), EngineError> {
    let text_page = content_text(page)?;
    if has_own_text(&page_chars(&text_page)) {
        return Err(EngineError::InvalidEdit(
            "the page already has text of its own",
        ));
    }
    let scan_page = inspect_scan_page(&page.object(), page_images(&text_page))?;
    let lines = ocr_scanned_lines(ocr_lines, &scan_page, page.bounds()?)?;
    let line = lines
        .into_iter()
        .find(|line| line.id == line_id)
        .ok_or(EngineError::InvalidEdit("no such line on the page"))?;
    if line.text != expected {
        return Err(EngineError::InvalidEdit(
            "the line does not say what was expected",
        ));
    }
    if line.refusal.is_some() || !line.scanned {
        return Err(EngineError::InvalidEdit("the line cannot be edited"));
    }
    let ScanPageImage::Usable(scan_image) = scan_page else {
        return Err(EngineError::InvalidEdit(
            "the scanned page image cannot be edited",
        ));
    };
    Ok((line, scan_image))
}

impl PdfDocument {
    /// Returns in-memory OCR text for page `index` only when the page has no text of its own
    /// (ADR 0037, #751). Never returns page text or text-box annotations.
    pub fn ocr_page_text(&self, index: u32) -> Result<Option<PageText>, EngineError> {
        let page = self.pdf_page(index)?;
        let text_page = content_text(&page)?;
        if has_own_text(&page_chars(&text_page)) {
            return Ok(None);
        }
        let Some(ocr) = self.ocr_text(index) else {
            return Ok(None);
        };
        if ocr.lines.len() > MAX_OCR_EDIT_LINES as usize {
            return Err(EngineError::TooComplex);
        }
        Ok(Some(ocr.clone()))
    }

    /// The lines of text of page `index` that "edit text" lists, or why none can be edited
    /// (B7-13, #750; B7-14, #751; ADR 0036; ADR 0037). Nothing in the document changes.
    pub fn editable_lines(&self, index: u32) -> Result<EditableLinesPage, EngineError> {
        let mut page = self.pdf_page(index)?;
        if self.is_signed() {
            return Ok(EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::Signed,
            });
        }
        if !self.permissions().modify {
            return Ok(EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::NotAllowed,
            });
        }
        let scanned = scan_lines(&mut page)?;
        if scanned.lines.is_empty() && !has_own_text(&scanned.chars) {
            return match self.ocr_edit_state(index)? {
                OcrEditState::Text(ocr) => {
                    let ocr_lines =
                        ocr_scanned_lines(&ocr.lines, &scanned.scan_page, page.bounds()?)?;
                    let lines = ocr_lines.iter().map(ocr_editable_line).collect();
                    Ok(EditableLinesPage::Usable {
                        lines,
                        memory_ocr: true,
                    })
                }
                OcrEditState::Waiting => Ok(EditableLinesPage::Unusable {
                    reason: EditableLinesUnusable::OcrWaiting,
                }),
                OcrEditState::TimedOut => Ok(EditableLinesPage::Unusable {
                    reason: EditableLinesUnusable::OcrTimedOut,
                }),
                OcrEditState::Failed => Ok(EditableLinesPage::Unusable {
                    reason: EditableLinesUnusable::OcrFailed,
                }),
                OcrEditState::None => Ok(EditableLinesPage::Usable {
                    lines: Vec::new(),
                    memory_ocr: false,
                }),
            };
        }
        let fonts = page_fonts(&page.object())?;
        let lines = scanned
            .lines
            .iter()
            .map(|line| {
                let mut listed = listed(line, &scanned.chars);
                // A font of the page MuPDF names so that is a Type 3 font.
                let raw = &scanned.chars.fonts[line.font].raw;
                if listed.refusal.is_none()
                    && !listed.scanned
                    && fonts
                        .iter()
                        .any(|(font, _, name)| name == raw && is_name(font, "Subtype", b"Type3"))
                {
                    listed.refusal = Some(EditableLineRefusal::Type3Font);
                }
                listed
            })
            .collect();
        Ok(EditableLinesPage::Usable {
            lines,
            memory_ocr: false,
        })
    }

    /// Finds line `line_id` of page `index`, checks that it says `expected` and can be edited,
    /// and finds its glyphs. Changes nothing but forms copied by a walk and referenced by nothing.
    fn edit_target(&self, index: u32, line_id: u32, expected: &str) -> Result<Target, EngineError> {
        check_annotated_page(index).map_err(|_| EngineError::PageOutOfRange(index))?;
        check_editable_line_text("expected line text", expected)
            .map_err(|_| EngineError::InvalidEdit("the expected text of a line"))?;
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        if !self.permissions().modify {
            return Err(EngineError::NotAllowed(
                "modifying this document is not permitted",
            ));
        }
        let mut page = self.pdf_page(index)?;
        let scanned = scan_lines(&mut page)?;
        let line = scanned
            .lines
            .iter()
            .find(|line| line.id == line_id)
            .cloned()
            .ok_or(EngineError::InvalidEdit("no such line on the page"))?;
        if line.text != expected {
            return Err(EngineError::InvalidEdit(
                "the line does not say what was expected",
            ));
        }
        if line.refusal.is_some() {
            return Err(EngineError::InvalidEdit("the line cannot be edited"));
        }
        let page_object = page.object();
        let page_ctm = page_object.page_ctm()?;

        if line.scanned {
            let ScanPageImage::Usable(scan_image) = scanned.scan_page else {
                return Err(EngineError::InvalidEdit(
                    "the scanned page image cannot be edited",
                ));
            };
            let glyphs = content_glyphs(&mut page, &page_ctm, false)?;
            let found = match_glyphs(&line, &glyphs).ok_or(EngineError::InvalidEdit(
                "the line's glyphs cannot be told apart in the page's content",
            ))?;
            if found.iter().flatten().next().is_none()
                || !found
                    .iter()
                    .flatten()
                    .all(|&at| glyphs.list[at].render_mode == 3)
            {
                return Err(EngineError::InvalidEdit(
                    "the scanned line's glyphs are not all invisible 3 Tr text",
                ));
            }
            let glyphs = found
                .into_iter()
                .flatten()
                .map(|at| (at, glyphs.list[at].clone()))
                .collect();
            return Ok(Target {
                line,
                font: None,
                font_raw: Vec::new(),
                instance_forms: false,
                glyphs,
                starts: Vec::new(),
                scan_image: Some(scan_image),
            });
        }

        let font_raw = scanned.chars.fonts[line.font].raw.clone();
        let fonts = page_fonts(&page_object)?;
        if fonts.iter().any(|(font, _, name)| {
            name.as_slice() == font_raw.as_slice() && is_name(font, "Subtype", b"Type3")
        }) {
            return Err(EngineError::InvalidEdit("the line is set in a Type 3 font"));
        }
        let mut instance_forms = false;
        let mut glyphs = content_glyphs(&mut page, &page_ctm, false)?;
        let mut found = match_glyphs(&line, &glyphs);
        if found.is_none() {
            // Drawn by a form: walked again with the forms, in page space.
            instance_forms = true;
            glyphs = content_glyphs(&mut page, &page_ctm, true)?;
            found = match_glyphs(&line, &glyphs);
        }
        let found = found.ok_or(EngineError::InvalidEdit(
            "the line's glyphs cannot be told apart in the page's content",
        ))?;
        match glyphs_refusal(&found, &glyphs) {
            Some(EditableLineRefusal::RenderMode) => {
                return Err(EngineError::InvalidEdit(
                    "the line is not simply filled text",
                ));
            }
            Some(_) => {
                return Err(EngineError::InvalidEdit(
                    "the line's glyphs cannot be placed again",
                ));
            }
            None => {}
        }
        let mut first: Vec<usize> = found.first().cloned().unwrap_or_default();
        first.sort_unstable();
        let starts = first
            .iter()
            .map(|&at| glyphs.list[at].matrix.clone())
            .collect();
        let font = match line.chars.first() {
            Some(first) => font_at(&page, first.c, first.origin)?,
            None => None,
        };
        let glyphs = found
            .into_iter()
            .flatten()
            .map(|at| (at, glyphs.list[at].clone()))
            .collect();
        Ok(Target {
            line,
            font,
            font_raw,
            instance_forms,
            glyphs,
            starts,
            scan_image: None,
        })
    }

    /// Whether line `line_id` of page `index` still says `expected`, and whether its own font can
    /// set `text` (B7-13, #750; B7-14, #751; ADR 0036; ADR 0037). Nothing in the document changes.
    pub fn check_editable_line(
        &self,
        index: u32,
        line_id: u32,
        expected: &str,
        text: &str,
    ) -> Result<EditableLineCheck, EngineError> {
        check_annotated_page(index).map_err(|_| EngineError::PageOutOfRange(index))?;
        check_editable_line_text("expected line text", expected)
            .map_err(|_| EngineError::InvalidEdit("the expected text of a line"))?;
        check_editable_line_text("new line text", text)
            .map_err(|_| EngineError::InvalidEdit("the new text of a line"))?;
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        if !self.permissions().modify {
            return Err(EngineError::NotAllowed(
                "modifying this document is not permitted",
            ));
        }
        if let Some(ocr) = self.ocr_text(index) {
            let page = self.pdf_page(index)?;
            let text_page = content_text(&page)?;
            if !has_own_text(&page_chars(&text_page)) {
                let (line, _) = memory_ocr_target(&page, &ocr.lines, line_id, expected)?;
                return Ok(EditableLineCheck {
                    original: false,
                    font: blank_font(),
                    size: line.size,
                    width: None,
                });
            }
        }
        let target = self.edit_target(index, line_id, expected)?;
        if target.scan_image.is_some() {
            return Ok(EditableLineCheck {
                original: false,
                font: blank_font(),
                size: target.line.size,
                width: None,
            });
        }
        let page = self.pdf_page(index)?;
        let own = match (&target.font, font_object(&page.object(), &target.font_raw)?) {
            (Some(font), Some(object)) => own_font_text(&object, font, text)?,
            _ => None,
        };
        let traits = {
            let text_page = content_text(&page)?;
            let chars = page_chars(&text_page);
            chars
                .fonts
                .iter()
                .find(|facts| facts.raw == target.font_raw)
                .map(|facts| facts.traits.clone())
                .unwrap_or_else(blank_font)
        };
        let width = own
            .as_ref()
            .map(|own| (own.width * target.line.size).clamp(0.0, MAX_PAGE_SIDE_PT));
        Ok(EditableLineCheck {
            original: own.is_some(),
            font: traits,
            size: target.line.size,
            width,
        })
    }

    /// Edits one line on a memory-OCR-only scanned page (ADR 0037, #751): fills the edited line's
    /// box in the scan image with paper colour into a new image XObject, draws visible replacement
    /// text, writes the remaining horizontal lines of `ocr_lines` (excluding `line_id`) as an
    /// invisible `3 Tr` GlyphLessFont text layer, verifies readback, and forgets memory OCR for
    /// `index`. Never reads `self.ocr` so replays without memory OCR produce identical bytes.
    fn edit_memory_ocr_text_line(
        &mut self,
        index: u32,
        line_id: u32,
        expected: &str,
        text: &str,
        model: Option<&TextBoxModel>,
        ocr_lines: &[TextLine],
    ) -> Result<(), EngineError> {
        check_annotated_page(index).map_err(|_| EngineError::PageOutOfRange(index))?;
        check_editable_line_text("expected line text", expected)
            .map_err(|_| EngineError::InvalidEdit("the expected text of a line"))?;
        check_editable_line_text("new line text", text)
            .map_err(|_| EngineError::InvalidEdit("the new text of a line"))?;
        check_ocr_edit_lines(ocr_lines)
            .map_err(|_| EngineError::InvalidEdit("invalid recognised text lines"))?;
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        if !self.permissions().modify {
            return Err(EngineError::NotAllowed(
                "modifying this document is not permitted",
            ));
        }

        let model = model.ok_or(EngineError::InvalidEdit(
            "a scanned page line requires a prepared font",
        ))?;
        if model.text != text {
            return Err(EngineError::InvalidEdit(
                "the prepared font is for other words",
            ));
        }
        if text.chars().any(needs_layout) {
            return Err(EngineError::UnsupportedText);
        }
        let cids = model_glyph_ids(model)
            .ok_or(EngineError::InvalidEdit("the prepared font lacks a glyph"))?;
        let subset = clean_model_subset(model)?;
        let mut string = Vec::with_capacity(cids.len() * 2);
        for cid in cids {
            string.extend_from_slice(&cid.to_be_bytes());
        }

        let (target_line, scan_image) = {
            let page = self.pdf_page(index)?;
            memory_ocr_target(&page, ocr_lines, line_id, expected)?
        };
        let (_, inv_page_ctm) = self.page_to_pdf(index)?;
        let (baseline, text_matrix) = scan_text_placement(
            &target_line.quad,
            target_line.along,
            target_line.across,
            target_line.size,
            model.ascent,
            model.descent,
            &inv_page_ctm,
        )
        .ok_or(EngineError::InvalidEdit(
            "cannot compute placement matrix for scanned line",
        ))?;
        let scan_img = prepare_scan_image_edit(&self.doc, &scan_image, &target_line.quad)?;
        let reading = model_reading(model, text);

        // Other recognised lines (excluding the edited line) become an invisible `3 Tr` layer.
        let other_lines: Vec<TextLine> = ocr_lines
            .iter()
            .enumerate()
            .filter(|&(idx, _)| idx != line_id as usize)
            .map(|(_, line)| line.clone())
            .collect();
        let has_other_ocr_stream =
            super::searchable_copy::build_page_text_stream(&other_lines, &inv_page_ctm, "F")
                .is_some();
        // Look up any existing GlyphLessFont before put_resource / replace_page_xobject mutate
        // the page's resources (#782).
        let existing_glyphless = if has_other_ocr_stream {
            super::recognised_text::find_existing_glyphless_font(&self.doc)?
        } else {
            None
        };

        // All checks passed: apply image replacement, invisible text layer, and visible line.
        let (mut page_object, inv_page_ctm) = self.page_to_pdf(index)?;
        let (font_object, _) = write_model_font(&mut self.doc, model, &subset)?;
        let font_key = put_resource(
            &mut self.doc,
            &mut page_object,
            "Font",
            FONT_KEY,
            &font_object,
        )?;
        let new_image = self.doc.add_stream(
            &Buffer::from_bytes(&scan_img.stream_bytes)?,
            Some(&scan_img.dict),
            scan_img.compressed,
        )?;
        replace_page_xobject(
            &mut self.doc,
            &mut page_object,
            &scan_image.name,
            &new_image,
        )?;

        let mut content = Vec::new();
        if has_other_ocr_stream {
            let glyphless_font =
                super::recognised_text::resolve_glyphless_font(&mut self.doc, existing_glyphless)?;
            let glyphless_key = super::recognised_text::ensure_page_font_resource(
                &mut self.doc,
                &mut page_object,
                &glyphless_font,
            )?;
            if let Some(ocr_stream) = super::searchable_copy::build_page_text_stream(
                &other_lines,
                &inv_page_ctm,
                &glyphless_key,
            ) {
                content.extend_from_slice(b"q\n");
                content.extend_from_slice(ocr_stream.as_bytes());
                content.extend_from_slice(b"Q\n");
            }
        }
        content.extend_from_slice(&line_content(
            &text_matrix,
            &font_key,
            None,
            scan_img.ink,
            &string,
        ));

        super::recognised_text::append_page_content_isolated(
            &mut self.doc,
            &mut page_object,
            &content,
        )?;
        self.invalidate_page_text_cache(index);

        let page = self.pdf_page(index)?;
        let text_page = content_text(&page)?;
        if !shows(
            &page_chars(&text_page),
            baseline,
            target_line.size,
            &reading,
        ) {
            return Err(EngineError::EditNotVerified(
                "the new text does not read back where the line was",
            ));
        }
        self.ocr_forget_page(index);
        self.invalidate_page_text_cache(index);
        Ok(())
    }

    /// Replaces line `line_id` of page `index`, which must say `expected`, with `text`: in the
    /// line's own font without `model`, else in the font of `model` (B7-13, #750; B7-14, #751;
    /// ADR 0036; ADR 0037). On a scanned page line (`3 Tr` over a single image, or memory-OCR
    /// lines carried in `ocr_lines`), `model` is required, the image area is filled with paper
    /// colour into a new image XObject, and visible text is written in the sampled ink colour.
    pub fn edit_text_line(
        &mut self,
        index: u32,
        line_id: u32,
        expected: &str,
        text: &str,
        model: Option<&TextBoxModel>,
        ocr_lines: Option<&[TextLine]>,
    ) -> Result<(), EngineError> {
        if let Some(ocr_lines) = ocr_lines {
            return self
                .edit_memory_ocr_text_line(index, line_id, expected, text, model, ocr_lines);
        }
        check_editable_line_text("new line text", text)
            .map_err(|_| EngineError::InvalidEdit("the new text of a line"))?;
        let target = self.edit_target(index, line_id, expected)?;
        let alpha = target
            .glyphs
            .first()
            .map_or(1.0, |(_, glyph)| glyph.fill_alpha)
            .clamp(0.0, 1.0);

        // Everything about the new words (and scanned image pixels) is checked before the page
        // changes.
        enum Words {
            Own(OwnFontText),
            Model(TextBoxModel, Vec<u8>, Vec<u8>),
        }
        let words = match model {
            None => {
                if target.scan_image.is_some() {
                    return Err(EngineError::InvalidEdit(
                        "a scanned page line requires a prepared font",
                    ));
                }
                let page = self.pdf_page(index)?;
                let own = match (&target.font, font_object(&page.object(), &target.font_raw)?) {
                    (Some(font), Some(object)) => own_font_text(&object, font, text)?,
                    _ => None,
                };
                Words::Own(own.ok_or(EngineError::InvalidEdit(
                    "the line's own font cannot set the new text",
                ))?)
            }
            Some(model) => {
                if model.text != text {
                    return Err(EngineError::InvalidEdit(
                        "the prepared font is for other words",
                    ));
                }
                if text.chars().any(needs_layout) {
                    return Err(EngineError::UnsupportedText);
                }
                let cids = model_glyph_ids(model)
                    .ok_or(EngineError::InvalidEdit("the prepared font lacks a glyph"))?;
                let subset = clean_model_subset(model)?;
                let mut string = Vec::with_capacity(cids.len() * 2);
                for cid in cids {
                    string.extend_from_slice(&cid.to_be_bytes());
                }
                Words::Model(model.clone(), subset, string)
            }
        };

        let prepared_scan = match &target.scan_image {
            Some(scan) => {
                let Words::Model(model, ..) = &words else {
                    return Err(EngineError::InvalidEdit(
                        "a scanned page line requires a prepared font",
                    ));
                };
                let (_, inv_page_ctm) = self.page_to_pdf(index)?;
                let placement = scan_text_placement(
                    &target.line.quad,
                    target.line.along,
                    target.line.across,
                    target.line.size,
                    model.ascent,
                    model.descent,
                    &inv_page_ctm,
                )
                .ok_or(EngineError::InvalidEdit(
                    "cannot compute placement matrix for scanned line",
                ))?;
                let image = prepare_scan_image_edit(&self.doc, scan, &target.line.quad)?;
                Some((scan.name.clone(), image, placement))
            }
            None => None,
        };

        let reading = match &words {
            Words::Own(_) => text.to_owned(),
            Words::Model(model, ..) => model_reading(model, text),
        };

        // Take the line's glyphs out: each must be the one listed.
        let expect_tr3 = prepared_scan.is_some();
        let removed = {
            let mut page = self.pdf_page(index)?;
            let targets: HashMap<usize, &ContentGlyph> = target
                .glyphs
                .iter()
                .map(|(at, glyph)| (*at, glyph))
                .collect();
            let page_ctm = page.object().page_ctm()?;
            let mut next = 0usize;
            let mut removed = 0usize;
            page.filter_text(filter_options(target.instance_forms, false), |glyph| {
                let at = next;
                next += 1;
                let Some(listed) = targets.get(&at) else {
                    return TextFilterAction::Keep;
                };
                if expect_tr3 && glyph.raw_render_mode() != 3 {
                    return TextFilterAction::Keep;
                }
                let matrix = glyph.trm() * glyph.ctm();
                let origin = (&matrix * page_ctm.clone()).transform_xy(0.0, 0.0);
                if is_listed_glyph(listed, glyph.unicode(), origin) {
                    removed += 1;
                    TextFilterAction::Remove
                } else {
                    TextFilterAction::Keep
                }
            })?;
            removed
        };
        if removed != target.glyphs.len() {
            return Err(EngineError::EditNotVerified(
                "the line's glyphs were not all where they were listed",
            ));
        }

        // Write the replacement image (if scanned) and the new words.
        let (mut page_object, _) = self.page_to_pdf(index)?;
        let (font_object, string) = match words {
            Words::Own(own) => (own.font, own.string),
            Words::Model(model, subset, string) => {
                let (font, _) = write_model_font(&mut self.doc, &model, &subset)?;
                (font, string)
            }
        };
        let font_key = put_resource(
            &mut self.doc,
            &mut page_object,
            "Font",
            FONT_KEY,
            &font_object,
        )?;

        let (verify_origin, content) =
            if let Some((img_name, scan_img, (baseline, text_matrix))) = prepared_scan {
                let new_image = self.doc.add_stream(
                    &Buffer::from_bytes(&scan_img.stream_bytes)?,
                    Some(&scan_img.dict),
                    scan_img.compressed,
                )?;
                replace_page_xobject(&mut self.doc, &mut page_object, &img_name, &new_image)?;
                let bytes = line_content(&text_matrix, &font_key, None, scan_img.ink, &string);
                (baseline, bytes)
            } else {
                let state_key = if alpha < 0.999 {
                    let state = self.doc.new_object_from_str(&format!(
                        "<< /Type /ExtGState /ca {} >>",
                        number(alpha)
                    ))?;
                    let state = self.doc.add_object(&state)?;
                    Some(put_resource(
                        &mut self.doc,
                        &mut page_object,
                        "ExtGState",
                        STATE_KEY,
                        &state,
                    )?)
                } else {
                    None
                };
                let bytes: Vec<u8> = target
                    .starts
                    .iter()
                    .flat_map(|start| {
                        line_content(
                            start,
                            &font_key,
                            state_key.as_deref(),
                            rgb_of(target.line.argb),
                            &string,
                        )
                    })
                    .collect();
                (target.line.origin, bytes)
            };

        super::recognised_text::append_page_content_isolated(
            &mut self.doc,
            &mut page_object,
            &content,
        )?;
        self.invalidate_page_text_cache(index);

        // Read the page again: the new words start where the line was placed.
        let page = self.pdf_page(index)?;
        let text_page = content_text(&page)?;
        if !shows(
            &page_chars(&text_page),
            verify_origin,
            target.line.size,
            &reading,
        ) {
            return Err(EngineError::EditNotVerified(
                "the new text does not read back where the line was",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f32, y: f32, size: f32) -> Quad {
        Quad {
            ul: Point { x, y: y - size },
            ur: Point {
                x: x + size,
                y: y - size,
            },
            ll: Point { x, y },
            lr: Point { x: x + size, y },
        }
    }

    fn page_char(c: char, x: f32, y: f32) -> PageChar {
        PageChar {
            c,
            origin: (x, y),
            quad: square(x, y, 10.0),
            size: 10.0,
            argb: 0xFF00_0000,
            flags: TextCharFlags::FILLED,
            font: 0,
        }
    }

    fn page_of(text: &str, x: f32, y: f32) -> PageChars {
        PageChars {
            lines: vec![PageLine {
                chars: text
                    .chars()
                    .enumerate()
                    .map(|(at, c)| page_char(c, x + 10.0 * at as f32, y))
                    .collect(),
                vertical: false,
            }],
            fonts: Vec::new(),
        }
    }

    #[test]
    fn the_new_words_read_back_only_from_where_the_line_started() {
        let page = page_of("Hello Earth", 72.0, 100.0);
        assert!(shows(&page, (72.0, 100.0), 10.0, "Hello Earth"));
        // Spaces are left aside: the structured text puts its own in gaps.
        assert!(shows(&page, (72.0, 100.0), 10.0, "HelloEarth"));
        assert!(shows(&page, (72.5, 100.5), 10.0, "Hello Earth"));
        assert!(!shows(&page, (72.0, 100.0), 10.0, "Hello World"));
        assert!(!shows(&page, (72.0, 100.0), 10.0, "Hello Earthling"));
        assert!(!shows(&page, (90.0, 100.0), 10.0, "Hello Earth"));
        assert!(!shows(&page, (72.0, 100.0), 10.0, " "));
    }

    #[test]
    fn words_in_a_prepared_font_read_back_as_its_to_unicode_map_says() {
        use ipc_contract::worker::ModelGlyph;
        let glyph = |ch: char, cid: u16| ModelGlyph {
            ch,
            cid,
            advance: 500,
        };
        let model = TextBoxModel {
            text: "a-\u{2010}b".to_owned(),
            font: "Font".to_owned(),
            face: 0,
            view_only: false,
            base: "ABCDEF+Font".to_owned(),
            ascent: 800,
            descent: -200,
            cap_height: 700,
            step: 1200,
            bbox: [0, -200, 1000, 800],
            glyphs: vec![
                glyph('a', 1),
                glyph('-', 2),
                glyph('\u{2010}', 2),
                glyph('b', 3),
            ],
            subset: Vec::new(),
        };
        assert_eq!(model_reading(&model, "a-\u{2010}b"), "a--b");
        assert_eq!(model_reading(&model, "ba"), "ba");
    }

    fn glyph_in(matrix: Matrix, render_mode: i32) -> ContentGlyph {
        ContentGlyph {
            chars: vec!['a'],
            origin: (matrix.e, matrix.f),
            quad: square(matrix.e, matrix.f, 12.0),
            render_mode,
            fill_alpha: 1.0,
            size: 12.0,
            matrix,
        }
    }

    #[test]
    fn glyphs_drawn_otherwise_than_filled_too_often_or_flattened_are_refused() {
        let plain = Matrix::new(12.0, 0.0, 0.0, 12.0, 72.0, 700.0);
        let glyphs = |list: Vec<ContentGlyph>| PageGlyphs::new(list);
        let one = glyphs(vec![glyph_in(plain.clone(), 0), glyph_in(plain.clone(), 0)]);
        assert_eq!(glyphs_refusal(&[vec![0], vec![1]], &one), None);
        let stroked = glyphs(vec![glyph_in(plain.clone(), 0), glyph_in(plain.clone(), 1)]);
        assert_eq!(
            glyphs_refusal(&[vec![0], vec![1]], &stroked),
            Some(EditableLineRefusal::RenderMode)
        );
        let flat = glyphs(vec![glyph_in(
            Matrix::new(12.0, 0.0, 24.0, 0.0, 72.0, 700.0),
            0,
        )]);
        assert_eq!(
            glyphs_refusal(&[vec![0]], &flat),
            Some(EditableLineRefusal::Unplaceable)
        );
        let endless = glyphs(vec![glyph_in(
            Matrix::new(f32::INFINITY, 0.0, 0.0, 12.0, 72.0, 700.0),
            0,
        )]);
        assert_eq!(
            glyphs_refusal(&[vec![0]], &endless),
            Some(EditableLineRefusal::Unplaceable)
        );
        let many = glyphs(
            (0..=MAX_DRAWINGS)
                .map(|_| glyph_in(plain.clone(), 0))
                .collect(),
        );
        let all: Vec<usize> = (0..=MAX_DRAWINGS).collect();
        assert_eq!(
            glyphs_refusal(&[all], &many),
            Some(EditableLineRefusal::Unplaceable)
        );
        assert_eq!(
            glyphs_refusal(&[vec![]], &one),
            Some(EditableLineRefusal::Unplaceable)
        );
    }

    #[test]
    fn the_removal_walk_takes_only_the_glyph_the_scan_found_in_its_place() {
        let listed = ContentGlyph {
            chars: vec!['e'],
            origin: (80.0, 92.0),
            quad: square(80.0, 92.0, 12.0),
            render_mode: 0,
            fill_alpha: 1.0,
            matrix: Matrix::new(12.0, 0.0, 0.0, 12.0, 80.0, 700.0),
            size: 12.0,
        };
        assert!(is_listed_glyph(&listed, &['e'], (80.0, 92.0)));
        assert!(is_listed_glyph(&listed, &['e'], (80.005, 91.995)));
        assert!(!is_listed_glyph(&listed, &['a'], (80.0, 92.0)));
        assert!(!is_listed_glyph(&listed, &['e', 'a'], (80.0, 92.0)));
        assert!(!is_listed_glyph(&listed, &['e'], (80.05, 92.0)));
        assert!(!is_listed_glyph(&listed, &['e'], (80.0, 92.05)));
    }

    #[test]
    fn a_to_unicode_map_reads_chars_and_both_kinds_of_ranges() {
        let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
            1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
            2 beginbfchar\n<0003> <0020>\n<0024> <0041>\nendbfchar\n\
            2 beginbfrange\n<0044> <0046> <0061>\n<0050> <0051> [<4E2D> <6587>]\nendbfrange\n\
            endcmap CMapName currentdict /CMap defineresource pop end end";
        let map = to_unicode_map(cmap).expect("a map");
        assert_eq!(map.get(&3).map(String::as_str), Some(" "));
        assert_eq!(map.get(&0x24).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0x44).map(String::as_str), Some("a"));
        assert_eq!(map.get(&0x46).map(String::as_str), Some("c"));
        assert_eq!(map.get(&0x50).map(String::as_str), Some("中"));
        assert_eq!(map.get(&0x51).map(String::as_str), Some("文"));
        assert_eq!(map.len(), 7);
    }

    #[test]
    fn a_to_unicode_map_that_is_too_large_or_has_a_huge_range_is_not_read() {
        assert!(to_unicode_map(&vec![b' '; MAX_MAP_BYTES + 1]).is_none());
        let huge = b"1 beginbfrange\n<0000> <FFFF> <0041>\n<0000> <FFFF> <0041>\nendbfrange";
        // Two full ranges are 131,072 codes, more than a map holds.
        assert!(
            to_unicode_map(huge).is_none()
                || to_unicode_map(huge).unwrap().len() <= MAX_MAP_ENTRIES
        );
        let reversed = b"1 beginbfrange\n<0010> <0001> <0041>\nendbfrange";
        assert!(to_unicode_map(reversed).is_none());
    }

    #[test]
    fn windows_1252_codes_and_what_it_cannot_say() {
        assert_eq!(win_ansi('A'), Some(0x41));
        assert_eq!(win_ansi('é'), Some(0xE9));
        assert_eq!(win_ansi('€'), Some(0x80));
        assert_eq!(win_ansi('—'), Some(0x97));
        assert_eq!(win_ansi('中'), None);
        assert_eq!(win_ansi('\u{81}'), None);
    }

    #[test]
    fn numbers_in_content_are_short_and_never_negative_zero() {
        assert_eq!(number(1.0), "1");
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(-0.0), "0");
        assert_eq!(number(12.345678), "12.345678");
        assert_eq!(number(-3.25), "-3.25");
    }

    /// A Type 0 font over a TrueType CID font with `Identity-H`, of the collection `registry`-`ordering`.
    fn type0_font(doc: &MuPdfDocument, registry: &str, ordering: &str) -> PdfObject {
        doc.new_object_from_str(&format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /F /Encoding /Identity-H /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /F /CIDSystemInfo << /Registry ({registry}) /Ordering ({ordering}) /Supplement 0 >> >>] >>"
        ))
        .expect("font")
    }

    #[test]
    fn a_type0_font_without_to_unicode_outside_the_known_collections_is_guessed() {
        let mut doc = MuPdfDocument::new();
        assert!(guesses_characters(&type0_font(&doc, "Adobe", "Identity")).unwrap());
        for known in ["CNS1", "GB1", "Japan1", "Korea1"] {
            assert!(
                !guesses_characters(&type0_font(&doc, "Adobe", known)).unwrap(),
                "{known}"
            );
        }
        assert!(guesses_characters(&type0_font(&doc, "Other", "Japan1")).unwrap());
        // Without CIDSystemInfo MuPDF takes Adobe-Identity.
        let bare = doc
            .new_object_from_str(
                "<< /Type /Font /Subtype /Type0 /DescendantFonts [<< /Subtype /CIDFontType2 >>] >>",
            )
            .expect("font");
        assert!(guesses_characters(&bare).unwrap());
        // A ToUnicode stream says what the characters are; a ToUnicode name says nothing.
        let map = doc
            .add_stream(&mupdf::Buffer::from_bytes(b"").unwrap(), None, false)
            .expect("stream");
        let mut mapped = type0_font(&doc, "Adobe", "Identity");
        mapped.dict_put("ToUnicode", map).unwrap();
        assert!(!guesses_characters(&mapped).unwrap());
        let mut named = type0_font(&doc, "Adobe", "Identity");
        named
            .dict_put("ToUnicode", PdfObject::new_name("Identity-H").unwrap())
            .unwrap();
        assert!(guesses_characters(&named).unwrap());
        // A simple font's characters come from its encoding.
        let simple = doc
            .new_object_from_str("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
            .expect("font");
        assert!(!guesses_characters(&simple).unwrap());
    }

    #[test]
    fn a_subset_tag_is_taken_off_a_name() {
        assert_eq!(without_subset_tag("ABCDEF+Calibri"), "Calibri");
        assert_eq!(without_subset_tag("Calibri"), "Calibri");
        assert_eq!(without_subset_tag("ABCDEf+Calibri"), "ABCDEf+Calibri");
    }

    /// A one-page PDF that shows "Hello" in a simple font that is not embedded, with this
    /// `/BaseFont` (a PDF name: `#xx` escapes allowed).
    fn pdf_with_base_font(base_font: &str) -> Vec<u8> {
        let content = "BT /F1 12 Tf 72 700 Td (Hello) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
            format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base_font} >>"),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (at, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", at + 1).as_bytes());
        }
        let xref = pdf.len();
        let size = objects.len() + 1;
        pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n")
                .as_bytes(),
        );
        pdf
    }

    #[test]
    fn a_font_name_that_is_not_utf8_still_lists_the_line() {
        // #858: MuPDF names a font by the bytes of its `/BaseFont`, at most 31 of them. A name in
        // a legacy encoding (Big5 細明體) or one cut inside a character (eleven 3-byte
        // characters) is not UTF-8, and reading it as text panicked the worker.
        let mut cut = String::new();
        for byte in "一二三四五六七八九十百".bytes() {
            cut.push_str(&format!("#{byte:02X}"));
        }
        for base_font in ["#B2#D3#A9#FA#C5#E9".to_owned(), cut] {
            let bytes = pdf_with_base_font(&base_font);
            // The name MuPDF gives the font is really not UTF-8.
            let check = mupdf::Document::from_bytes(&bytes, "application/pdf").unwrap();
            let text = check
                .load_page(0)
                .unwrap()
                .to_text_page(mupdf::TextPageFlags::empty())
                .unwrap();
            let block = text.blocks().next().unwrap();
            let line = block.lines().next().unwrap();
            let font = line.chars().next().unwrap().font().unwrap();
            assert!(
                std::str::from_utf8(font.name_bytes()).is_err(),
                "{base_font}"
            );
            assert!(font.name().ends_with('\u{FFFD}'), "{base_font}");

            let doc = PdfDocument::from_bytes(&bytes).expect("open");
            let EditableLinesPage::Usable { lines, .. } = doc.editable_lines(0).unwrap() else {
                panic!("the page of {base_font} is not usable");
            };
            assert_eq!(lines.len(), 1, "{base_font}");
            assert_eq!(lines[0].text, "Hello", "{base_font}");
            assert_eq!(lines[0].refusal, None, "{base_font}");
        }
    }

    #[test]
    fn inline_image_operator_detection_ignores_strings_names_and_comments() {
        assert!(!content_stream_has_inline_image(
            b"q 612 0 0 792 0 0 cm /Im1 Do Q\nBT /F1 12 Tf (BI \\) BI) Tj <4249> Tj ET % BI\n/BI Do\nBIT"
        ));
        assert!(content_stream_has_inline_image(
            b"q 100 0 0 100 0 0 cm BI /W 1 /H 1 /CS /G /BPC 8 ID ~ EI Q"
        ));
        assert!(content_stream_has_inline_image(
            b"q 100 0 0 100 0 0 cm BI/W 1/H 1/CS/G/BPC 8 ID~EI Q"
        ));
        assert!(content_stream_has_inline_image(
            b"[1 2]BI /W 1 /H 1 ID ~ EI"
        ));
    }

    #[test]
    fn pixel_sampling_helpers_are_exact_when_small_and_bounded_when_large() {
        assert_eq!(box_sample_grid(100, 80, SCAN_MAX_COLOR_SAMPLES), (100, 80));
        let (nx, ny) = box_sample_grid(6000, 6000, SCAN_MAX_COLOR_SAMPLES);
        assert!(nx * ny <= SCAN_MAX_COLOR_SAMPLES);
        assert!(nx >= 64 && ny >= 64);

        let (nx_wide, ny_wide) = box_sample_grid(65_000, 1, SCAN_MAX_COLOR_SAMPLES);
        assert!(nx_wide * ny_wide <= SCAN_MAX_COLOR_SAMPLES);
        assert_eq!(ny_wide, 1);

        let mut small_ring = Vec::new();
        for_each_ring_pixel(10, 10, 20, 20, 40, 40, SCAN_MAX_COLOR_SAMPLES, |x, y| {
            small_ring.push((x, y));
        });
        assert_eq!(small_ring.len(), 18 * 18 - 10 * 10);

        let mut large_ring_count = 0usize;
        for_each_ring_pixel(
            4,
            4,
            5996,
            5996,
            6000,
            6000,
            SCAN_MAX_COLOR_SAMPLES,
            |_, _| {
                large_ring_count += 1;
            },
        );
        assert!(large_ring_count > 0 && large_ring_count <= SCAN_MAX_COLOR_SAMPLES);

        let mut empty_ring_count = 0usize;
        for_each_ring_pixel(0, 0, 612, 792, 612, 792, SCAN_MAX_COLOR_SAMPLES, |_, _| {
            empty_ring_count += 1;
        });
        assert_eq!(empty_ring_count, 0);
    }

    #[test]
    fn memory_ocr_unusable_states_and_line_refusals() {
        use mupdf::pdf::{InsertImageOptions, PageImageSource};
        use mupdf::{Colorspace, Pixmap, Rect as MuRect};

        let mut raw = MuPdfDocument::new();
        let mut page = raw.new_page((612.0, 792.0)).expect("new page");
        let mut white =
            Pixmap::new_with_w_h(&Colorspace::device_gray(), 100, 100, false).expect("pixmap");
        white.clear_with(255).expect("clear");
        page.insert_image(
            &mut raw,
            MuRect {
                x0: 0.0,
                y0: 0.0,
                x1: 612.0,
                y1: 792.0,
            },
            PageImageSource::Pixmap(&white),
            InsertImageOptions::default(),
        )
        .expect("insert image");
        drop(page);
        let mut bytes = Vec::new();
        raw.write_to(&mut bytes).expect("write");
        let mut doc = PdfDocument::from_bytes(&bytes).expect("open");

        // Waiting -> OcrWaiting
        let key = doc.doc.find_page(0).unwrap().as_indirect().unwrap();
        doc.ocr_waiting(key);
        assert_eq!(
            doc.editable_lines(0).unwrap(),
            EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::OcrWaiting,
            }
        );

        // Failed -> OcrFailed
        doc.ocr_set_failed_for_test(0, false);
        assert_eq!(
            doc.editable_lines(0).unwrap(),
            EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::OcrFailed,
            }
        );

        // Timed out -> OcrTimedOut
        doc.ocr_set_failed_for_test(0, true);
        assert_eq!(
            doc.editable_lines(0).unwrap(),
            EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::OcrTimedOut,
            }
        );

        // Recognised lines: horizontal OK, vertical refused, skewed refused, id preserves order.
        let horiz = TextLine {
            text: "Hello".to_owned(),
            quad: Quad {
                ul: Point { x: 72.0, y: 100.0 },
                ur: Point { x: 132.0, y: 100.0 },
                ll: Point { x: 72.0, y: 116.0 },
                lr: Point { x: 132.0, y: 116.0 },
            },
            edges: vec![0.0, 12.0, 24.0, 36.0, 48.0, 60.0],
        };
        let vert = TextLine {
            text: "直書".to_owned(),
            quad: Quad {
                ul: Point { x: 300.0, y: 100.0 },
                ur: Point { x: 300.0, y: 140.0 },
                ll: Point { x: 284.0, y: 100.0 },
                lr: Point { x: 284.0, y: 140.0 },
            },
            edges: vec![0.0, 20.0, 40.0],
        };
        let skewed = TextLine {
            text: "Tilt".to_owned(),
            quad: Quad {
                ul: Point { x: 72.0, y: 200.0 },
                ur: Point { x: 172.0, y: 226.0 },
                ll: Point { x: 68.0, y: 215.0 },
                lr: Point { x: 168.0, y: 241.0 },
            },
            edges: vec![0.0, 25.0, 50.0, 75.0, 103.0],
        };
        doc.ocr_set_text_for_test(
            0,
            PageText {
                lines: vec![horiz, vert, skewed],
                truncated: false,
                recognised: true,
            },
        );
        match doc.editable_lines(0).unwrap() {
            EditableLinesPage::Usable { lines, memory_ocr } => {
                assert!(memory_ocr);
                assert_eq!(lines.len(), 3);
                assert_eq!(lines[0].id, 0);
                assert!(lines[0].scanned && lines[0].refusal.is_none());
                assert_eq!(lines[1].id, 1);
                assert_eq!(lines[1].refusal, Some(EditableLineRefusal::Vertical));
                assert_eq!(lines[2].id, 2);
                assert_eq!(lines[2].refusal, Some(EditableLineRefusal::ScanLineSkewed));
            }
            other => panic!("expected Usable, got {other:?}"),
        }
    }
}
