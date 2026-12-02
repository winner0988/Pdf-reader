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
    MAX_EDITABLE_LINE_BYTES, MAX_EDITABLE_LINES_PER_PAGE, MAX_FONT_NAME_BYTES, MAX_PAGE_SIDE_PT,
};
use ipc_contract::text::clean_display_text;
use ipc_contract::types::{
    EditableLine, EditableLineFont, EditableLineRefusal, EditableLinesPage, EditableLinesUnusable,
    Point, Quad, Rect, Rgb,
};
use ipc_contract::validate::{check_annotated_page, check_editable_line_text};
use ipc_contract::worker::{EditableLineCheck, TextBoxModel};
use mupdf::pdf::{
    PdfDocument as MuPdfDocument, PdfObject, PdfPage, TextFilterAction, TextFilterOptions,
};
use mupdf::{Font, Matrix, StrokeState, TextCharFlags, TextPage, TextPageFlags, WriteMode};

use super::text_box::{clean_model_subset, model_glyph_ids, needs_layout, write_model_font};
use super::{EngineError, PdfDocument};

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
    /// a Type 3's `/Name`, cut to 31 bytes.
    raw: String,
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
    let raw = font.name().to_owned();
    let name = without_subset_tag(&raw);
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

/// The structured text of the page's content, without its annotations.
fn content_text(page: &PdfPage) -> Result<TextPage, EngineError> {
    let list = page.to_display_list(false)?;
    Ok(list.to_text_page(TextPageFlags::PRESERVE_LIGATURES | TextPageFlags::PRESERVE_WHITESPACE)?)
}

fn page_chars(text: &TextPage) -> PageChars {
    let mut fonts: Vec<FontFacts> = Vec::new();
    let mut lines = Vec::new();
    let mut count = 0usize;
    for block in text.blocks() {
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
                        raw: String::new(),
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
    refusal: Option<EditableLineRefusal>,
    /// The characters that have glyphs: not those MuPDF put in for a gap.
    chars: Vec<PageChar>,
}

/// Whether `next` goes on the line of `last` in the same style.
fn continues(last: &PageChar, next: &PageChar, along: Vec2, across: Vec2) -> bool {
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
    } else if page.fonts[head.font].raw.starts_with("Type3 (") {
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
// The lines of a page
// ------------------------------------------------------------------------------------------------

struct PageLines {
    lines: Vec<ScannedLine>,
    chars: PageChars,
}

/// The lines of page `page`, numbered in reading order; with what the walk of the page's own
/// content says of how their glyphs are painted.
fn scan_lines(page: &mut PdfPage) -> Result<PageLines, EngineError> {
    let text = content_text(page)?;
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
    let fonts = page_fonts(&page.object())?;
    let mut guessed: HashSet<&[u8]> = HashSet::new();
    for (font, _, name) in &fonts {
        if guesses_characters(font)? {
            guessed.insert(name.as_slice());
        }
    }
    if !guessed.is_empty() {
        let named: HashSet<&[u8]> = fonts.iter().map(|(_, _, name)| name.as_slice()).collect();
        for line in &mut lines {
            let raw = chars.fonts[line.font].raw.as_bytes();
            if line.refusal.is_none() && (guessed.contains(raw) || !named.contains(raw)) {
                line.refusal = Some(EditableLineRefusal::UnknownCharacters);
            }
        }
    }
    // How the glyphs of the page's own content are painted. A line drawn by a form is checked
    // when it is edited.
    let page_ctm = page.object().page_ctm()?;
    let glyphs = content_glyphs(page, &page_ctm, false)?;
    for line in &mut lines {
        if line.refusal.is_some() {
            continue;
        }
        if let Some(found) = match_glyphs(line, &glyphs) {
            line.refusal = glyphs_refusal(&found, &glyphs);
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
    Ok(PageLines { lines, chars })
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
        font: chars.fonts[line.font].traits.clone(),
        room: line.room,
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
fn page_resources(page_object: &PdfObject) -> Result<Option<PdfObject>, EngineError> {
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
fn font_object(page_object: &PdfObject, raw: &str) -> Result<Option<PdfObject>, EngineError> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut matches = page_fonts(page_object)?
        .into_iter()
        .filter(|(_, _, name)| name.as_slice() == raw.as_bytes());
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
fn writable_resources(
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
    font_raw: String,
    /// The glyphs to take out: indices into a walk with or without forms, and what each is.
    instance_forms: bool,
    glyphs: Vec<(usize, ContentGlyph)>,
    /// Where each drawing of the line starts: the matrix of each glyph of its first character
    /// (more than one when the line is drawn again a little aside to look bold).
    starts: Vec<Matrix>,
}

impl PdfDocument {
    /// The lines of text of page `index` that "edit text" lists, or why none can be edited
    /// (B7-13, #750, ADR 0036). Nothing in the document changes.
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
        let fonts = page_fonts(&page.object())?;
        let lines = scanned
            .lines
            .iter()
            .map(|line| {
                let mut listed = listed(line, &scanned.chars);
                // A font of the page MuPDF names so that is a Type 3 font.
                let raw = &scanned.chars.fonts[line.font].raw;
                if listed.refusal.is_none()
                    && fonts.iter().any(|(font, _, name)| {
                        name.as_slice() == raw.as_bytes() && is_name(font, "Subtype", b"Type3")
                    })
                {
                    listed.refusal = Some(EditableLineRefusal::Type3Font);
                }
                listed
            })
            .collect();
        Ok(EditableLinesPage::Usable { lines })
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
        let font_raw = scanned.chars.fonts[line.font].raw.clone();
        let page_object = page.object();
        let fonts = page_fonts(&page_object)?;
        if fonts.iter().any(|(font, _, name)| {
            name.as_slice() == font_raw.as_bytes() && is_name(font, "Subtype", b"Type3")
        }) {
            return Err(EngineError::InvalidEdit("the line is set in a Type 3 font"));
        }
        let page_ctm = page_object.page_ctm()?;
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
        })
    }

    /// Whether line `line_id` of page `index` still says `expected`, and whether its own font can
    /// set `text` (B7-13, #750, ADR 0036). Nothing in the document changes.
    pub fn check_editable_line(
        &self,
        index: u32,
        line_id: u32,
        expected: &str,
        text: &str,
    ) -> Result<EditableLineCheck, EngineError> {
        check_editable_line_text("new line text", text)
            .map_err(|_| EngineError::InvalidEdit("the new text of a line"))?;
        let target = self.edit_target(index, line_id, expected)?;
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
                .unwrap_or(EditableLineFont {
                    name: String::new(),
                    bold: false,
                    italic: false,
                    serif: false,
                    monospaced: false,
                })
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

    /// Replaces line `line_id` of page `index`, which must say `expected`, with `text`: in the
    /// line's own font without `model`, else in the font of `model` (B7-13, #750, ADR 0036).
    pub fn edit_text_line(
        &mut self,
        index: u32,
        line_id: u32,
        expected: &str,
        text: &str,
        model: Option<&TextBoxModel>,
    ) -> Result<(), EngineError> {
        check_editable_line_text("new line text", text)
            .map_err(|_| EngineError::InvalidEdit("the new text of a line"))?;
        let target = self.edit_target(index, line_id, expected)?;
        let alpha = target
            .glyphs
            .first()
            .map_or(1.0, |(_, glyph)| glyph.fill_alpha)
            .clamp(0.0, 1.0);

        // Everything about the new words is checked before the page changes.
        enum Words {
            Own(OwnFontText),
            Model(TextBoxModel, Vec<u8>, Vec<u8>),
        }
        let words = match model {
            None => {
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

        let reading = match &words {
            Words::Own(_) => text.to_owned(),
            Words::Model(model, ..) => model_reading(model, text),
        };

        // Take the line's glyphs out: each must be the one listed.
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

        // Write the new words where the line started.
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
        let state_key = if alpha < 0.999 {
            let state = self
                .doc
                .new_object_from_str(&format!("<< /Type /ExtGState /ca {} >>", number(alpha)))?;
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
        let content: Vec<u8> = target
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
        super::recognised_text::append_page_content_isolated(
            &mut self.doc,
            &mut page_object,
            &content,
        )?;
        self.invalidate_page_text_cache(index);

        // Read the page again: the new words start where the line started.
        let page = self.pdf_page(index)?;
        let text_page = content_text(&page)?;
        if !shows(
            &page_chars(&text_page),
            target.line.origin,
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
}
