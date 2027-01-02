//! Layout reconstruction for Word export (ADR 0041, #877 Card A, #878 Card B & #879 Card C):
//! paragraphs (alignment, indents, spacing, horizontal divider rules), tables (bordered tables
//! from `Page::drawings()` with borders, shading, `gridSpan` and `vMerge`, plus conservative
//! borderless tables from aligned text columns), multi-column sections (`w:cols` with continuous
//! section breaks), mixed page sizes/orientations, lists (`w:numPr`, see `list.rs`), pictures with
//! text beside them (`wp:anchor` with `wp:wrapSquare`), and vertical writing as whole paragraphs.
//!
//! Best-effort by design: if a page exceeds any complexity limit, contains non-finite geometry,
//! or cannot be analyzed safely, this module returns `Ok(None)` so the caller falls back to the
//! plain paragraph-and-picture path without failing, panicking, or dropping text.

pub(super) mod grid;
mod rows;
mod vertical;

use std::fmt::Write as _;
use std::ops::Range;

use mupdf::drawing::{DrawingItem, DrawingType};
use mupdf::text_page::TextBlockType;
use mupdf::{ImageFormat, Page, Point, Quad, Rect, TextLine, TextPageFlags, WriteMode};

use super::list::{LineRole, ListItem, Numbering, follows, is_item, join_markers, line_roles};
use super::{
    EngineError, MAX_DOCX_BYTES, MAX_PICTURE_BYTES, MAX_PICTURE_PIXELS, MAX_PICTURES, Pictures,
    Style, emu, is_kept, is_wide, margin, space_between, twips, write_run_xml,
};

/// Maximum raw drawing primitives (`Line`, `Rect`, `Quad`, `Curve`) inspected on a page before
/// falling back to plain paragraphs. Protects against CAD drawings and adversarial vector PDFs.
pub(super) const MAX_LAYOUT_DRAWING_ITEMS: usize = 20_000;
/// Maximum axis-aligned line segments and filled background rectangles collected on a page.
pub(super) const MAX_LAYOUT_DRAWING_SEGMENTS: usize = 4_000;
/// Maximum text segments extracted on a page for layout analysis.
pub(super) const MAX_LAYOUT_TEXT_SEGMENTS: usize = 4_000;
/// Maximum rows in a single reconstructed table.
pub(in crate::engine) const MAX_TABLE_ROWS: usize = 200;
/// Maximum columns in a single reconstructed table.
pub(in crate::engine) const MAX_TABLE_COLS: usize = 32;
/// Maximum cells (`rows * cols`) in a single reconstructed table.
pub(in crate::engine) const MAX_TABLE_CELLS: usize = 2_000;
/// Maximum tables (bordered + borderless) reconstructed on a single page.
pub(super) const MAX_TABLES_PER_PAGE: usize = 16;
/// Maximum text columns reconstructed in a single multi-column section (`w:cols`).
/// Bands with more detected columns fall back to single-column paragraphs.
pub(super) const MAX_COLUMNS: usize = 4;
/// Minimum horizontal whitespace gutter (in points) required between adjacent text columns.
const MIN_COLUMN_GUTTER_PT: f32 = 16.0;
/// Maximum pictures on a page that float beside their text (`wp:anchor`). On a page with more, all
/// of them stay in paragraphs of their own, as on a sheet of icons or thumbnails.
pub(super) const MAX_FLOATING_PICTURES: usize = 16;
/// The smallest picture that floats, in points on either side: a smaller one is a bullet or an icon.
const MIN_FLOATING_PT: f32 = 24.0;
/// The narrowest room for the text beside a picture: Word sets none into less than an inch.
const MIN_BESIDE_PT: f32 = 72.0;
/// The height of a line in Word, in sizes of its letters: Arial's 1.15 by the 1.08 of `STYLES`.
const WORD_LINE_HEIGHT: f32 = 1.24;
/// How far below the top of a letter of vertical writing MuPDF's box for it begins, in sizes of the
/// letter: at the origin for horizontal writing, which a PDF puts there unless it says otherwise.
const VERTICAL_ORIGIN: f32 = 0.88;
/// The room behind a line that shows its paragraph is over, beyond the first word of the next line,
/// in sizes of the letters: a space, and what else may have kept the word off the line (a mark that
/// must not begin or end one, a number that belongs to the word before it).
const SPARE_ROOM: f32 = 2.0;
/// The marks that must not end a line, and those that must not begin one.
const OPENING_MARKS: &str = "（「『《〈【〔［｛([{“‘";
const CLOSING_MARKS: &str = "）」』》〉】〕］｝，。、；：？！…—・．)]}”’,.;:?!";
/// How much of a line is looked at for its first word.
const MAX_WORD_LETTERS: usize = 200;
/// How many lines before and after a line show whether it is full though the lines of its block go
/// further, and how many of them must be.
const NEAR_LINES: usize = 12;
const LEAST_FULL_LINES: usize = 3;
/// How exactly the width of a word is known, with the space before it, in sizes of the letters.
const SLACK: f32 = 1.0;
/// The narrowest text beside something unseen, in sizes of its letters. Lines that end alike and are
/// shorter than that are an address or a list of names.
const MIN_NARROW_TEXT: f32 = 12.0;
/// The furthest that vertical lines stand from one another, in sizes of their letters. Letters
/// further apart are in the columns of a table.
const MAX_VERTICAL_PITCH: f32 = 4.0;
/// The least a picture beside text stands below the top of the paragraph it is anchored to, in
/// points. At 0 it touches the paragraph above, and Word, by its rules of before 2013, then moves the
/// last line of that paragraph beside the picture, too. By those these files ask for (`SETTINGS`) it
/// does not, but programs that do not read them may.
const MIN_BELOW_PARAGRAPH_TOP_PT: f32 = 1.0;

/// The furthest a picture may stand from what it is anchored to, in EMU: `wp:posOffset` is an
/// `xsd:int`.
const MAX_DISTANCE_EMU: f64 = i32::MAX as f64;

/// Returned internally when a page exceeds a layout complexity bound and should fall back to
/// plain paragraphs.
struct LayoutLimitExceeded;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct StyledSpan {
    pub(super) style: Style,
    pub(super) text: String,
}

#[derive(Clone)]
pub(super) struct TextSeg {
    pub(super) x0: f32,
    pub(super) y0: f32,
    pub(super) x1: f32,
    pub(super) y1: f32,
    pub(super) baseline_y: f32,
    pub(super) size_pt: f32,
    pub(super) vertical: bool,
    pub(super) spans: Vec<StyledSpan>,
    pub(super) plain: String,
    /// The first space of the line: where what precedes it ends, and where the text goes on.
    pub(super) first_gap: Option<(f32, f32)>,
    /// Where the nearest picture or drawing on the right of the line begins; infinite without one.
    pub(super) limit: f32,
    /// Whether something about its letters makes a number of them doubtful: see `Doubts`. Only
    /// looked for in the tables for Excel.
    pub(super) doubtful: bool,
}

impl TextSeg {
    fn center_x(&self) -> f32 {
        0.5 * (self.x0 + self.x1)
    }

    fn center_y(&self) -> f32 {
        0.5 * (self.y0 + self.y1)
    }

    /// Puts `next` behind this line, after a space if `spaced`.
    pub(super) fn append(&mut self, next: TextSeg, spaced: bool) {
        if spaced && let Some(last) = self.spans.last_mut() {
            last.text.push(' ');
            self.plain.push(' ');
        }
        for span in next.spans {
            match self.spans.last_mut() {
                Some(last) if last.style == span.style => last.text.push_str(&span.text),
                _ => self.spans.push(span),
            }
        }
        self.plain.push_str(&next.plain);
        self.first_gap = self.first_gap.or(Some((self.x1, next.x0)));
        self.x0 = self.x0.min(next.x0);
        self.x1 = self.x1.max(next.x1);
        self.y0 = self.y0.min(next.y0);
        self.y1 = self.y1.max(next.y1);
        self.limit = next.limit;
        self.doubtful |= next.doubtful;
    }

    pub(super) fn is_bold(&self) -> bool {
        self.spans.iter().all(|span| span.style.bold)
    }

    /// How wide the first word is: in Chinese, a letter. With the brackets and quotes that open
    /// before it and the marks behind it, which cannot be on another line than the word.
    fn first_word_width(&self) -> f32 {
        let letters: Vec<char> = self.plain.chars().take(MAX_WORD_LETTERS).collect();
        let run = |from: usize, of: &dyn Fn(char) -> bool| {
            from + letters[from..].iter().take_while(|&&c| of(c)).count()
        };
        let opened = run(0, &|c| OPENING_MARKS.contains(c));
        let word = match letters.get(opened) {
            Some(&c) if is_wide(c) => opened + 1,
            _ => run(opened, &|c| !c.is_whitespace() && !is_wide(c)),
        };
        let word = run(word, &|c| CLOSING_MARKS.contains(c));
        let units = |of: &mut dyn Iterator<Item = char>| {
            of.map(|c| if is_wide(c) { 2.0 } else { 1.0 }).sum::<f32>()
        };
        match (letters.get(word), self.first_gap) {
            _ if letters[..word].iter().all(|&c| is_wide(c)) => self.size_pt * word as f32,
            (Some(c), Some((end, _))) if c.is_whitespace() => end - self.x0,
            // Chinese follows without a space: by the number of letters.
            _ => {
                (self.x1 - self.x0) * units(&mut letters[..word].iter().copied())
                    / units(&mut self.plain.chars()).max(1.0)
            }
        }
    }

    /// Whether the first word of `next` would have fitted behind this line, where full lines end at
    /// `edge`: it is on a line of its own because it begins another paragraph. Not if it begins with
    /// a small letter, for a sentence goes on there: some programs even out the lines of a paragraph.
    fn has_room_for(&self, next: &TextSeg, edge: f32) -> bool {
        !self.vertical
            && !next.vertical
            && !self.plain.ends_with(['-', '\u{AD}', '\u{2010}'])
            && !next.plain.starts_with(char::is_lowercase)
            && self.end_with(next, SPARE_ROOM) <= edge.min(self.limit)
    }

    /// Where this line would end with the first word of `next`, and `spare` sizes of the letters.
    fn end_with(&self, next: &TextSeg, spare: f32) -> f32 {
        self.x1 + next.first_word_width() + next.size_pt * spare
    }

    /// Moves the ends of the line; the room for it is another one than on the page.
    fn move_ends(&mut self, left: f32, right: f32) {
        self.x0 += left;
        self.x1 += right;
        self.limit += right;
        if let Some((x1, x0)) = &mut self.first_gap {
            *x1 += left;
            *x0 += left;
        }
    }

    fn is_cjk_heavy(&self) -> bool {
        let total = self.plain.chars().filter(|c| !c.is_whitespace()).count();
        if total == 0 {
            return false;
        }
        let wide = self.plain.chars().filter(|&c| is_wide(c)).count();
        wide * 2 >= total
    }
}

struct ImgItem {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    png_bytes: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(super) struct HSeg {
    pub(super) y: f32,
    pub(super) x0: f32,
    pub(super) x1: f32,
    pub(super) width_pt: f32,
    pub(super) color: u32,
}

#[derive(Clone, Copy)]
pub(super) struct VSeg {
    pub(super) x: f32,
    pub(super) y0: f32,
    pub(super) y1: f32,
    pub(super) width_pt: f32,
    pub(super) color: u32,
}

#[derive(Clone, Copy)]
struct BgRect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    fill_rgb: u32,
}

struct RawPage {
    width_pt: f32,
    height_pt: f32,
    segs: Vec<TextSeg>,
    imgs: Vec<ImgItem>,
    hlines: Vec<HSeg>,
    vlines: Vec<VSeg>,
    bg_rects: Vec<BgRect>,
}

#[derive(Clone, Copy)]
struct BorderEdge {
    present: bool,
    /// Border thickness in eighths of a point (Word's `w:sz`), clamped to `2..=48`.
    eighths: u32,
    /// 0xRRGGBB.
    color: u32,
}

impl BorderEdge {
    const NONE: Self = Self {
        present: false,
        eighths: 0,
        color: 0,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
    Both,
}

impl Align {
    fn as_ooxml(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::Both => "both",
        }
    }
}

struct ParaDoc {
    y0: f32,
    y1: f32,
    align: Option<Align>,
    left_ind_twips: i64,
    first_line_twips: i64,
    before_twips: i64,
    after_twips: i64,
    border_top: Option<BorderEdge>,
    border_bottom: Option<BorderEdge>,
    col_break_after: bool,
    /// What follows starts below the picture beside this paragraph.
    clear_after: bool,
    /// The list it is an item of. `spans` still has the bullet or number.
    list: Option<ListItem>,
    /// From one line to the next, exactly; Word's own for the letters without it.
    line_twips: Option<i64>,
    /// Its lines on the page if they are vertical, until it is decided whether they are in Word.
    standing: Option<vertical::Standing>,
    spans: Vec<StyledSpan>,
}

impl ParaDoc {
    fn empty() -> Self {
        Self {
            y0: 0.0,
            y1: 0.0,
            align: None,
            left_ind_twips: 0,
            first_line_twips: 0,
            before_twips: 0,
            after_twips: 0,
            border_top: None,
            border_bottom: None,
            col_break_after: false,
            clear_after: false,
            list: None,
            line_twips: None,
            standing: None,
            spans: Vec::new(),
        }
    }

    /// An empty paragraph as low as Word lets one be, below `before_twips` of room.
    fn spacer(before_twips: i64) -> Self {
        Self {
            before_twips,
            line_twips: Some(20),
            ..Self::empty()
        }
    }
}

struct TableCell {
    col_span: usize,
    /// `Some(true)` = `w:vMerge w:val="restart"`, `Some(false)` = `w:vMerge/` (continue).
    v_merge: Option<bool>,
    width_pt: f32,
    fill_rgb: Option<u32>,
    top: BorderEdge,
    bottom: BorderEdge,
    left: BorderEdge,
    right: BorderEdge,
    /// How high the row must be for the text, which is vertical, in points.
    standing_height: Option<f32>,
    /// Whether its text is one piece that is within the cell and has nothing doubtful, so that it
    /// may be read as a number.
    one_piece: bool,
    paras: Vec<ParaDoc>,
}

struct TableDoc {
    bounds: Rect,
    col_widths_pt: Vec<f32>,
    rows: Vec<Vec<TableCell>>,
    borderless: bool,
}

enum PageItem {
    Para(ParaDoc),
    Table(TableDoc),
    Image(ImgItem),
    /// Vertical lines.
    Standing(vertical::StandingBlock),
    /// A picture with this paragraph, and the ones after it, beside it.
    Floating(ImgItem, FloatingPlace, ParaDoc),
}

/// Where a picture floats.
#[derive(Clone, Copy)]
struct FloatingPlace {
    /// The text is on its right.
    on_left: bool,
    /// From the left margin, and from the top of the paragraph it is anchored to, in points.
    x: f32,
    y: f32,
    /// Between the picture and the text.
    gap: f32,
}

enum PageSection {
    Flow(Vec<PageItem>),
    Columns {
        col_widths_pt: Vec<f32>,
        gutters_pt: Vec<f32>,
        columns: Vec<Vec<ParaDoc>>,
    },
}

/// A page as the sections it is in the document.
pub(super) struct RenderedPage {
    pub(super) xml: String,
    /// The margins of its sections on the left and on the right, in points.
    pub(super) side_margins: (f32, f32),
}

pub(super) struct PageSectionMeta<'a> {
    pub(super) hdr_rid: Option<&'a str>,
    pub(super) ftr_rid: Option<&'a str>,
    pub(super) pg_num_start: Option<u32>,
    pub(super) is_first_page: bool,
    pub(super) is_last_page: bool,
    pub(super) image_rid_base: usize,
    pub(super) strip_segs: &'a [super::hf::StripSegTarget],
    pub(super) strip_top_rule_y: Option<f32>,
    pub(super) strip_bot_rule_y: Option<f32>,
}

pub(super) fn rgb_from_floats(rgb: [f32; 3]) -> u32 {
    let r = (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 16) | (g << 8) | b
}

pub(super) fn finite_quad_bounds(q: &Quad, ox: f32, oy: f32) -> Option<(f32, f32, f32, f32)> {
    let xs = [q.ul.x - ox, q.ur.x - ox, q.ll.x - ox, q.lr.x - ox];
    let ys = [q.ul.y - oy, q.ur.y - oy, q.ll.y - oy, q.lr.y - oy];
    if !xs.iter().all(|v| v.is_finite()) || !ys.iter().all(|v| v.is_finite()) {
        return None;
    }
    let x0 = xs.into_iter().fold(f32::INFINITY, f32::min);
    let x1 = xs.into_iter().fold(f32::NEG_INFINITY, f32::max);
    let y0 = ys.into_iter().fold(f32::INFINITY, f32::min);
    let y1 = ys.into_iter().fold(f32::NEG_INFINITY, f32::max);
    Some((x0, y0, x1, y1))
}

pub(super) fn push_axis_segment(
    pts: (Point, Point),
    origin: (f32, f32),
    stroke: (f32, u32),
    hlines: &mut Vec<HSeg>,
    vlines: &mut Vec<VSeg>,
) {
    let (p0, p1) = pts;
    let (ox, oy) = origin;
    let (w_pt, color) = stroke;
    let (x0, y0) = (p0.x - ox, p0.y - oy);
    let (x1, y1) = (p1.x - ox, p1.y - oy);
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return;
    }
    if (y0 - y1).abs() <= 1.2 && (x1 - x0).abs() >= 10.0 {
        hlines.push(HSeg {
            y: 0.5 * (y0 + y1),
            x0: x0.min(x1),
            x1: x0.max(x1),
            width_pt: w_pt,
            color,
        });
    } else if (x0 - x1).abs() <= 1.2 && (y1 - y0).abs() >= 10.0 {
        vlines.push(VSeg {
            x: 0.5 * (x0 + x1),
            y0: y0.min(y1),
            y1: y0.max(y1),
            width_pt: w_pt,
            color,
        });
    }
}

pub(super) struct SegAccum {
    pub(super) spans: Vec<StyledSpan>,
    pub(super) x0: f32,
    pub(super) y0: f32,
    pub(super) x1: f32,
    pub(super) y1: f32,
    pub(super) baseline_y: f32,
    pub(super) size_sum: f32,
    pub(super) glyph_count: usize,
    vertical: bool,
    first_gap: Option<(f32, f32)>,
    /// Where the last letter that shows ended.
    ink_x1: Option<f32>,
    doubtful: bool,
}

impl SegAccum {
    pub(super) fn new(vertical: bool) -> Self {
        Self {
            spans: Vec::new(),
            x0: f32::INFINITY,
            y0: f32::INFINITY,
            x1: f32::NEG_INFINITY,
            y1: f32::NEG_INFINITY,
            baseline_y: 0.0,
            size_sum: 0.0,
            glyph_count: 0,
            vertical,
            first_gap: None,
            ink_x1: None,
            doubtful: false,
        }
    }

    pub(super) fn reset_bounds(&mut self) {
        self.x0 = f32::INFINITY;
        self.y0 = f32::INFINITY;
        self.x1 = f32::NEG_INFINITY;
        self.y1 = f32::NEG_INFINITY;
        self.size_sum = 0.0;
        self.glyph_count = 0;
        self.first_gap = None;
        self.ink_x1 = None;
        self.doubtful = false;
    }

    /// Notes where the first space is, before the letter `c` from `x0` to `x1` is added.
    fn note_gap(&mut self, c: char, x0: f32, x1: f32) {
        if c.is_whitespace() {
            return;
        }
        if let Some(ink_x1) = self.ink_x1
            && self.first_gap.is_none()
            && self
                .spans
                .last()
                .is_some_and(|span| span.text.ends_with(char::is_whitespace))
        {
            self.first_gap = Some((ink_x1, x0));
        }
        self.ink_x1 = Some(x1);
    }

    /// Leaves the spaces behind the last letter out of the bounds, as `flush` does out of the text.
    fn end_at_ink(&mut self) {
        if let Some(x1) = self.ink_x1 {
            self.x1 = x1;
        }
    }

    pub(super) fn flush(&mut self, out: &mut Vec<TextSeg>) {
        while let Some(last) = self.spans.last_mut() {
            let trimmed_len = last.text.trim_end_matches(' ').len();
            last.text.truncate(trimmed_len);
            if last.text.is_empty() {
                self.spans.pop();
            } else {
                break;
            }
        }
        while let Some(first) = self.spans.first_mut() {
            let trimmed = first.text.trim_start_matches(' ');
            if trimmed.is_empty() {
                self.spans.remove(0);
            } else {
                if trimmed.len() != first.text.len() {
                    first.text = trimmed.to_owned();
                }
                break;
            }
        }
        if self.spans.is_empty() {
            return;
        }
        let taken = std::mem::take(&mut self.spans);
        let mut merged: Vec<StyledSpan> = Vec::with_capacity(taken.len());
        for span in taken {
            if let Some(prev) = merged.last_mut()
                && prev.style == span.style
            {
                prev.text.push_str(&span.text);
                continue;
            }
            merged.push(span);
        }
        let plain: String = merged.iter().map(|s| s.text.as_str()).collect();
        if plain.trim().is_empty() {
            return;
        }
        if !(self.x0.is_finite()
            && self.y0.is_finite()
            && self.x1.is_finite()
            && self.y1.is_finite()
            && self.baseline_y.is_finite())
        {
            return;
        }
        let avg_size = if self.glyph_count > 0 {
            (self.size_sum / (self.glyph_count as f32)).clamp(4.0, 200.0)
        } else {
            11.0
        };
        out.push(TextSeg {
            x0: self.x0,
            y0: self.y0,
            x1: self.x1,
            y1: self.y1,
            baseline_y: self.baseline_y,
            size_pt: avg_size,
            vertical: self.vertical,
            spans: merged,
            plain,
            first_gap: self.first_gap,
            limit: f32::INFINITY,
            doubtful: self.doubtful,
        });
    }
}

/// What a page is read for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// The Word export: what is not taken for part of a table stays a paragraph, and letters that
    /// are nothing in the text everywhere else (`is_kept`) are left out.
    Word,
    /// The tables for Excel (#964), where what is not in a table is lost, and a letter less can make
    /// another number: every row is kept that can be told, and every letter that is seen.
    Tables,
}

/// Looks for what makes a number of some letters doubtful, letter by letter.
#[derive(Default)]
struct Doubts {
    last: Option<Glyph>,
}

/// A letter that shows: where it is and how large, in points.
#[derive(Clone, Copy)]
struct Glyph {
    x0: f32,
    x1: f32,
    baseline_y: f32,
    size: f32,
}

impl Doubts {
    /// Whether `next` does not go on with the number the letters before it may be: it is of another
    /// size or raised (as the number of a footnote is), or away from them or over them (as the
    /// number of the next column is).
    fn between(&mut self, next: Glyph) -> bool {
        self.last.replace(next).is_some_and(|last| {
            let size = last.size.max(next.size);
            let gap = next.x0 - last.x1;
            (last.size - next.size).abs() > size * 0.01
                || (last.baseline_y - next.baseline_y).abs() > size * 0.05
                || gap > size * 0.1
                || gap < -size * 0.3
        })
    }
}

/// The least space at the border between two cells, in parts of the size of the letters.
const MIN_CELL_GAP: f32 = 0.04;

/// Which letters of `line` begin what is in another cell: the ones with one of `vlines` before
/// them, in a space wider than the ones on both sides of it. Without such a space the letters are
/// one word or number that goes over the border.
fn cell_starts(line: &TextLine<'_>, vlines: &[VSeg], (ox, oy): (f32, f32)) -> Vec<usize> {
    let glyphs: Vec<(usize, Glyph)> = line
        .chars()
        .enumerate()
        .filter(|(_, ch)| !ch.char().is_some_and(char::is_whitespace))
        .filter_map(|(at, ch)| {
            let (x0, _, x1, _) = finite_quad_bounds(&ch.quad(), ox, oy)?;
            let glyph = Glyph {
                x0,
                x1,
                baseline_y: ch.origin().y - oy,
                size: ch.size(),
            };
            Some((at, glyph))
        })
        .collect();
    let gaps: Vec<(f32, bool)> = glyphs
        .windows(2)
        .map(|two| {
            let (last, next) = (two[0].1, two[1].1);
            let slack = next.size * 0.1;
            let y = next.baseline_y - next.size * 0.3;
            let border = vlines.iter().any(|line| {
                (last.x1 - slack..=next.x0 + slack).contains(&line.x)
                    && (line.y0..=line.y1).contains(&y)
            });
            (next.x0 - last.x1, border)
        })
        .collect();
    let within = |at: Option<usize>| match at.and_then(|at| gaps.get(at)) {
        Some(&(gap, false)) => gap.max(0.0),
        _ => 0.0,
    };
    (0..gaps.len())
        .filter(|&at| {
            let (gap, border) = gaps[at];
            let least = glyphs[at + 1].1.size * MIN_CELL_GAP;
            border && gap >= least + within(at.checked_sub(1)).max(within(Some(at + 1)))
        })
        .map(|at| glyphs[at + 1].0)
        .collect()
}

fn extract_page_raw(
    page: &Page,
    width_pt: f32,
    height_pt: f32,
    pictures_so_far: &Pictures,
    purpose: Purpose,
) -> Result<Option<RawPage>, EngineError> {
    let bounds = page.bounds()?;
    let (ox, oy) = if bounds.x0.is_finite() && bounds.y0.is_finite() {
        (bounds.x0, bounds.y0)
    } else {
        (0.0, 0.0)
    };

    let flags = TextPageFlags::PRESERVE_IMAGES | TextPageFlags::COLLECT_STYLES;
    let tp = page.to_text_page(flags)?;

    let lines = extract_lines(page, (ox, oy), (width_pt, height_pt));

    let mut segs = Vec::new();
    let mut imgs = Vec::new();
    let mut local_pic_bytes = pictures_so_far.bytes;
    let mut local_pic_count = pictures_so_far.files.len();

    for block in tp.blocks() {
        match block.r#type() {
            TextBlockType::Text => {
                for line in block.lines() {
                    let vertical = line.wmode() == WriteMode::Vertical;
                    let mut acc = SegAccum::new(vertical);
                    let mut prev_char: Option<(char, f32)> = None;
                    let mut doubts = Doubts::default();
                    let starts = match &lines {
                        Some(lines) if purpose == Purpose::Tables && !vertical => {
                            cell_starts(&line, &lines.vlines, (ox, oy))
                        }
                        _ => Vec::new(),
                    };

                    for (at, ch) in line.chars().enumerate() {
                        // Before the letter is looked at: one that is not shown can be the first of
                        // a cell too.
                        if starts.contains(&at) {
                            let unseen_before = acc.spans.is_empty() && acc.doubtful;
                            acc.end_at_ink();
                            acc.flush(&mut segs);
                            acc.reset_bounds();
                            acc.doubtful = unseen_before;
                            if segs.len() > MAX_LAYOUT_TEXT_SEGMENTS {
                                return Ok(None);
                            }
                            prev_char = None;
                            doubts = Doubts::default();
                        }
                        let c = match (ch.char(), purpose) {
                            (Some(c), _) if is_kept(c) => c,
                            (_, Purpose::Word) => continue,
                            // Some fonts draw the minus of a number with a soft hyphen.
                            (Some('\u{00AD}'), Purpose::Tables) => '\u{2010}',
                            // Something is seen there, and the file does not say what.
                            (_, Purpose::Tables) => {
                                let wide = finite_quad_bounds(&ch.quad(), ox, oy)
                                    .is_some_and(|(x0, _, x1, _)| x1 - x0 > ch.size() * 0.05);
                                if !wide {
                                    acc.doubtful = true;
                                    continue;
                                }
                                char::REPLACEMENT_CHARACTER
                            }
                        };
                        let Some((gx0, mut gy0, gx1, mut gy1)) =
                            finite_quad_bounds(&ch.quad(), ox, oy)
                        else {
                            return Ok(None);
                        };
                        let style = Style::of(&ch, c);
                        let raw_size = ch.size();
                        let char_size = if raw_size.is_finite() {
                            raw_size.clamp(4.0, 200.0)
                        } else {
                            11.0
                        };
                        let origin_y = ch.origin().y - oy;
                        let cur_y = if origin_y.is_finite() { origin_y } else { gy1 };
                        if vertical {
                            gy0 -= char_size * VERTICAL_ORIGIN;
                            gy1 -= char_size * VERTICAL_ORIGIN;
                        }

                        if purpose == Purpose::Tables && c.is_whitespace() && acc.spans.is_empty() {
                            continue;
                        }
                        if !vertical && let Some((pc, px1)) = prev_char {
                            let gap = gx0 - px1;
                            let split_thresh = (char_size * 1.65).max(14.0);
                            if gap > split_thresh && !acc.spans.is_empty() {
                                if purpose == Purpose::Tables {
                                    acc.end_at_ink();
                                }
                                acc.flush(&mut segs);
                                acc.reset_bounds();
                                doubts = Doubts::default();
                                if segs.len() > MAX_LAYOUT_TEXT_SEGMENTS {
                                    return Ok(None);
                                }
                            } else if gap > char_size * 0.18
                                && space_between(pc, c)
                                && let Some(last) = acc.spans.last_mut()
                            {
                                last.text.push(' ');
                            }
                        }

                        if purpose == Purpose::Tables && !c.is_whitespace() {
                            acc.doubtful |= doubts.between(Glyph {
                                x0: gx0,
                                x1: gx1,
                                baseline_y: cur_y,
                                size: raw_size,
                            });
                        }
                        acc.note_gap(c, gx0, gx1);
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

                    if purpose == Purpose::Tables {
                        acc.end_at_ink();
                    }
                    acc.flush(&mut segs);
                    if segs.len() > MAX_LAYOUT_TEXT_SEGMENTS {
                        return Ok(None);
                    }
                }
            }
            TextBlockType::Image => {
                if purpose == Purpose::Word && local_pic_count >= MAX_PICTURES {
                    continue;
                }
                let b = block.bounds();
                let (x0, y0, x1, y1) = (b.x0 - ox, b.y0 - oy, b.x1 - ox, b.y1 - oy);
                if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
                    continue;
                }
                if (x1 - x0) < 2.0 || (y1 - y0) < 2.0 {
                    continue;
                }
                let Some(img) = block.image() else {
                    continue;
                };
                if u64::from(img.width()) * u64::from(img.height()) > MAX_PICTURE_PIXELS {
                    continue;
                }
                if purpose == Purpose::Tables {
                    // Only where it is matters, so it is not decoded. A mask, and a picture in the
                    // colours of a printer, are none for the Word export either.
                    if (img.color_space()).is_some_and(|colors| !colors.is_cmyk()) {
                        imgs.push(ImgItem {
                            x0,
                            y0,
                            x1,
                            y1,
                            png_bytes: Vec::new(),
                        });
                    }
                    continue;
                }
                let Ok(pix) = img.to_pixmap() else {
                    continue;
                };
                let Some(cs) = pix.color_space() else {
                    continue;
                };
                if !(cs.is_gray() || cs.is_rgb()) {
                    continue;
                }
                let mut png = Vec::new();
                if pix.write_to(&mut png, ImageFormat::PNG).is_err() {
                    continue;
                }
                if local_pic_bytes.saturating_add(png.len()) > MAX_PICTURE_BYTES {
                    continue;
                }
                local_pic_bytes += png.len();
                local_pic_count += 1;
                imgs.push(ImgItem {
                    x0,
                    y0,
                    x1,
                    y1,
                    png_bytes: png,
                });
            }
            _ => {}
        }
    }

    let Some(Lines {
        hlines,
        vlines,
        bg_rects,
    }) = lines
    else {
        return Ok(None);
    };

    Ok(Some(RawPage {
        width_pt,
        height_pt,
        segs,
        imgs,
        hlines,
        vlines,
        bg_rects,
    }))
}

/// The lines and coloured areas a page draws that borders and backgrounds of tables can be.
struct Lines {
    hlines: Vec<HSeg>,
    vlines: Vec<VSeg>,
    bg_rects: Vec<BgRect>,
}

/// The lines of `page`, `width_pt` by `height_pt` with its corner at `(ox, oy)`. Nothing if it draws
/// more than is looked at.
fn extract_lines(
    page: &Page,
    (ox, oy): (f32, f32),
    (width_pt, height_pt): (f32, f32),
) -> Option<Lines> {
    let Ok(drawings) = page.drawings() else {
        return None;
    };

    let mut hlines = Vec::new();
    let mut vlines = Vec::new();
    let mut bg_rects = Vec::new();
    let mut item_count = 0usize;

    for d in drawings {
        let is_stroked = matches!(
            d.drawing_type,
            DrawingType::Stroke | DrawingType::FillStroke
        );
        let is_filled = matches!(d.drawing_type, DrawingType::Fill | DrawingType::FillStroke);
        let stroke_rgb = d.color.map(rgb_from_floats).unwrap_or(0);
        let stroke_w = d
            .width
            .filter(|w| w.is_finite())
            .unwrap_or(0.75)
            .clamp(0.25, 6.0);

        for item in &d.items {
            item_count += 1;
            if item_count > MAX_LAYOUT_DRAWING_ITEMS {
                return None;
            }

            if is_stroked && d.stroke_opacity.unwrap_or(1.0) > 0.05 {
                match item {
                    DrawingItem::Line(p0, p1) => {
                        push_axis_segment(
                            (*p0, *p1),
                            (ox, oy),
                            (stroke_w, stroke_rgb),
                            &mut hlines,
                            &mut vlines,
                        );
                    }
                    DrawingItem::Rect { rect, .. } => {
                        let (rx0, ry0, rx1, ry1) =
                            (rect.x0 - ox, rect.y0 - oy, rect.x1 - ox, rect.y1 - oy);
                        if rx0.is_finite() && ry0.is_finite() && rx1.is_finite() && ry1.is_finite()
                        {
                            let (ax0, ax1) = (rx0.min(rx1), rx0.max(rx1));
                            let (ay0, ay1) = (ry0.min(ry1), ry0.max(ry1));
                            if (ax1 - ax0) >= 10.0 {
                                hlines.push(HSeg {
                                    y: ay0,
                                    x0: ax0,
                                    x1: ax1,
                                    width_pt: stroke_w,
                                    color: stroke_rgb,
                                });
                                hlines.push(HSeg {
                                    y: ay1,
                                    x0: ax0,
                                    x1: ax1,
                                    width_pt: stroke_w,
                                    color: stroke_rgb,
                                });
                            }
                            if (ay1 - ay0) >= 10.0 {
                                vlines.push(VSeg {
                                    x: ax0,
                                    y0: ay0,
                                    y1: ay1,
                                    width_pt: stroke_w,
                                    color: stroke_rgb,
                                });
                                vlines.push(VSeg {
                                    x: ax1,
                                    y0: ay0,
                                    y1: ay1,
                                    width_pt: stroke_w,
                                    color: stroke_rgb,
                                });
                            }
                        }
                    }
                    DrawingItem::Quad(q) => {
                        for (a, b) in [(q.ul, q.ur), (q.ur, q.lr), (q.lr, q.ll), (q.ll, q.ul)] {
                            push_axis_segment(
                                (a, b),
                                (ox, oy),
                                (stroke_w, stroke_rgb),
                                &mut hlines,
                                &mut vlines,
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
                    if rx0.is_finite() && ry0.is_finite() && rx1.is_finite() && ry1.is_finite() {
                        let (ax0, ax1) = (rx0.min(rx1), rx0.max(rx1));
                        let (ay0, ay1) = (ry0.min(ry1), ry0.max(ry1));
                        let (rw, rh) = (ax1 - ax0, ay1 - ay0);
                        if rh <= 3.5 && rw >= 12.0 {
                            hlines.push(HSeg {
                                y: 0.5 * (ay0 + ay1),
                                x0: ax0,
                                x1: ax1,
                                width_pt: rh.max(0.5),
                                color: fill_rgb,
                            });
                        } else if rw <= 3.5 && rh >= 12.0 {
                            vlines.push(VSeg {
                                x: 0.5 * (ax0 + ax1),
                                y0: ay0,
                                y1: ay1,
                                width_pt: rw.max(0.5),
                                color: fill_rgb,
                            });
                        } else if rw >= 12.0
                            && rh >= 8.0
                            && !(rw > width_pt * 0.92 && rh > height_pt * 0.92)
                        {
                            bg_rects.push(BgRect {
                                x0: ax0,
                                y0: ay0,
                                x1: ax1,
                                y1: ay1,
                                fill_rgb,
                            });
                        }
                    }
                }
            }

            if hlines.len() + vlines.len() + bg_rects.len() > MAX_LAYOUT_DRAWING_SEGMENTS {
                return None;
            }
        }
    }

    Some(Lines {
        hlines,
        vlines,
        bg_rects,
    })
}

fn cluster_coords(vals: &[f32], tol: f32) -> Vec<f32> {
    let mut sorted = vals.to_vec();
    sorted.sort_by(f32::total_cmp);
    let mut out: Vec<f32> = Vec::new();
    for v in sorted {
        if let Some(&last) = out.last()
            && (v - last).abs() <= tol
        {
            let n = out.len();
            out[n - 1] = 0.5 * (last + v);
        } else {
            out.push(v);
        }
    }
    out
}

fn nearest_idx(coords: &[f32], val: f32, tol: f32) -> Option<usize> {
    coords
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1 - val).abs().total_cmp(&(b.1 - val).abs()))
        .and_then(|(i, &c)| {
            if (c - val).abs() <= tol {
                Some(i)
            } else {
                None
            }
        })
}

fn has_h_segment(hlines: &[HSeg], y: f32, x0: f32, x1: f32) -> Option<BorderEdge> {
    let target = (x1 - x0).max(1.0);
    let mut covered = 0.0_f32;
    let mut best: Option<&HSeg> = None;
    for h in hlines {
        if (h.y - y).abs() <= 3.0 {
            let ov = (h.x1.min(x1) - h.x0.max(x0)).max(0.0);
            if ov > 0.0 {
                covered += ov;
                best = Some(h);
            }
        }
    }
    if covered >= target * 0.65
        && let Some(h) = best
    {
        Some(BorderEdge {
            present: true,
            eighths: ((h.width_pt * 8.0).round() as u32).clamp(2, 48),
            color: h.color,
        })
    } else {
        None
    }
}

fn has_v_segment(vlines: &[VSeg], x: f32, y0: f32, y1: f32) -> Option<BorderEdge> {
    let target = (y1 - y0).max(1.0);
    let mut covered = 0.0_f32;
    let mut best: Option<&VSeg> = None;
    for v in vlines {
        if (v.x - x).abs() <= 3.0 {
            let ov = (v.y1.min(y1) - v.y0.max(y0)).max(0.0);
            if ov > 0.0 {
                covered += ov;
                best = Some(v);
            }
        }
    }
    if covered >= target * 0.65
        && let Some(v) = best
    {
        Some(BorderEdge {
            present: true,
            eighths: ((v.width_pt * 8.0).round() as u32).clamp(2, 48),
            color: v.color,
        })
    } else {
        None
    }
}

fn hv_intersect(h: &HSeg, v: &VSeg) -> bool {
    h.x0 - 4.0 <= v.x && v.x <= h.x1 + 4.0 && v.y0 - 4.0 <= h.y && h.y <= v.y1 + 4.0
}

/// Whether two lines in the same direction, each at a place across it and from one end to the other,
/// are parts of one: as near to each other as the lines of a table that cross.
fn goes_on_in_line(one: (f32, f32, f32), two: (f32, f32, f32)) -> bool {
    (one.0 - two.0).abs() <= 2.5 && one.1 - 4.0 <= two.2 && two.1 - 4.0 <= one.2
}

fn find_root(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn union_roots(parent: &mut [usize], a: usize, b: usize) {
    let ra = find_root(parent, a);
    let rb = find_root(parent, b);
    if ra != rb {
        parent[rb] = ra;
    }
}

/// Which grids of lines are taken for tables.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Grids {
    /// For Word: at least two rows and two columns, with lines on all sides.
    Word,
    /// For Excel, as are the ones below: at least two rows and two columns. The outer sides may be
    /// open: the text beyond the last line is in the table if its lines go on there.
    Full,
    /// One row or one column, unless a table without lines could be in one of the cells.
    Narrow,
    /// One row or one column.
    Framed,
}

/// Adds the sides of a table that have no line of their own to the `edges` of its columns (or
/// rows): where at least two of the lines across them, which go from and to `ends`, begin or end
/// together, with text in between.
fn add_open_sides(edges: &mut Vec<f32>, ends: &[(f32, f32)], has_text: impl Fn(f32, f32) -> bool) {
    let (Some(&first), Some(&last)) = (edges.first(), edges.last()) else {
        return;
    };
    let shared = |at: f32, end: fn(&(f32, f32)) -> f32| {
        ends.iter()
            .filter(|two| (end(two) - at).abs() <= 2.5)
            .count()
            >= 2
    };
    let start = (ends.iter().map(|two| two.0))
        .filter(|&at| at < first - 10.0 && shared(at, |two| two.0))
        .fold(f32::INFINITY, f32::min);
    let end = (ends.iter().map(|two| two.1))
        .filter(|&at| at > last + 10.0 && shared(at, |two| two.1))
        .fold(f32::NEG_INFINITY, f32::max);
    if start.is_finite() && has_text(start, first) {
        edges.insert(0, start);
    }
    if end.is_finite() && has_text(last, end) {
        edges.push(end);
    }
}

/// Whether a table without lines could be among `segs`, the text of a cell: three lines of it are
/// in pieces.
fn may_hold_a_table(segs: &[&TextSeg]) -> bool {
    let mut lines: Vec<(f32, usize)> = Vec::new();
    for seg in segs {
        match (lines.iter_mut()).find(|line| (line.0 - seg.baseline_y).abs() <= seg.size_pt * 0.55)
        {
            Some(line) => line.1 += 1,
            None => lines.push((seg.baseline_y, 1)),
        }
    }
    lines.iter().filter(|line| line.1 >= 2).count() >= 3
}

/// Takes away the divider at `ry` that went with a header or footer, also when it is drawn as two
/// lines, but not the border of a table that is as close.
fn strip_rule(raw: &mut RawPage, ry: f32, min_w: f32) {
    let vlines = &raw.vlines;
    raw.hlines.retain(|h| {
        let off = (h.y - ry).abs();
        (h.x1 - h.x0) < min_w || off > 3.0 || (off > 0.5 && meets_verticals(h, vlines))
    });
}

/// Whether at least two vertical lines meet `h` itself, not only a line close to it.
pub(super) fn meets_verticals(h: &HSeg, vlines: &[VSeg]) -> bool {
    vlines
        .iter()
        .filter(|v| {
            h.x0 - 1.0 <= v.x && v.x <= h.x1 + 1.0 && v.y0 - 1.0 <= h.y && h.y <= v.y1 + 1.0
        })
        .count()
        >= 2
}

/// The places of the grids that `detect_bordered_tables` may take for tables: at least three
/// horizontal and three vertical lines that hang together.
pub(super) fn grid_boxes(hlines: &[HSeg], vlines: &[VSeg]) -> Vec<Rect> {
    let mut boxes = Vec::new();
    if hlines.len() < 3 || vlines.len() < 3 {
        return boxes;
    }
    let mut seen_h = vec![false; hlines.len()];
    let mut seen_v = vec![false; vlines.len()];
    for start in 0..hlines.len() {
        if seen_h[start] {
            continue;
        }
        seen_h[start] = true;
        let mut hs = vec![start];
        let mut vs = Vec::new();
        let mut next = 0;
        while next < hs.len() {
            let h = &hlines[hs[next]];
            next += 1;
            for (vi, v) in vlines.iter().enumerate() {
                if seen_v[vi] || !hv_intersect(h, v) {
                    continue;
                }
                seen_v[vi] = true;
                vs.push(vi);
                for (hi, other) in hlines.iter().enumerate() {
                    if !seen_h[hi] && hv_intersect(other, v) {
                        seen_h[hi] = true;
                        hs.push(hi);
                    }
                }
            }
        }
        // As for a table: a line that meets only one other is no row or column of it.
        let ys: Vec<f32> = hs
            .iter()
            .map(|&hi| &hlines[hi])
            .filter(|h| {
                vs.iter()
                    .filter(|&&vi| hv_intersect(h, &vlines[vi]))
                    .count()
                    >= 2
            })
            .map(|h| h.y)
            .collect();
        let xs: Vec<f32> = vs
            .iter()
            .map(|&vi| &vlines[vi])
            .filter(|v| {
                hs.iter()
                    .filter(|&&hi| hv_intersect(&hlines[hi], v))
                    .count()
                    >= 2
            })
            .map(|v| v.x)
            .collect();
        let (ys, xs) = (cluster_coords(&ys, 2.5), cluster_coords(&xs, 2.5));
        if ys.len() >= 3 && xs.len() >= 3 {
            boxes.push(Rect {
                x0: xs[0],
                y0: ys[0],
                x1: xs[xs.len() - 1],
                y1: ys[ys.len() - 1],
            });
        }
    }
    boxes
}

/// Detects bordered tables from intersecting horizontal and vertical line segments, supporting
/// multiple separate tables per page as well as `gridSpan` and `vMerge` merged cells. The page has
/// `existing_tables` already.
fn detect_bordered_tables(
    page: &mut RawPage,
    grids: Grids,
    existing_tables: usize,
) -> Result<Vec<TableDoc>, LayoutLimitExceeded> {
    let least = if grids == Grids::Word { 3 } else { 2 };
    let nh = page.hlines.len();
    let nv = page.vlines.len();
    if nh < least || nv < least {
        return Ok(Vec::new());
    }

    // Group intersecting H and V segments into connected components so separate tables on the
    // same page are analyzed independently.
    let total = nh + nv;
    let mut parent: Vec<usize> = (0..total).collect();
    for (hi, h) in page.hlines.iter().enumerate() {
        for (vi, v) in page.vlines.iter().enumerate() {
            if hv_intersect(h, v) {
                union_roots(&mut parent, hi, nh + vi);
            }
        }
    }
    if grids != Grids::Word {
        // Borders drawn cell by cell: where cells of all columns go on over a row, no line across
        // holds the pieces of the lines down together. What is above would be lost.
        for (a, one) in page.vlines.iter().enumerate() {
            for (b, two) in page.vlines.iter().enumerate().skip(a + 1) {
                if goes_on_in_line((one.x, one.y0, one.y1), (two.x, two.y0, two.y1)) {
                    union_roots(&mut parent, nh + a, nh + b);
                }
            }
        }
        for (a, one) in page.hlines.iter().enumerate() {
            for (b, two) in page.hlines.iter().enumerate().skip(a + 1) {
                if goes_on_in_line((one.y, one.x0, one.x1), (two.y, two.x0, two.x1)) {
                    union_roots(&mut parent, a, b);
                }
            }
        }
    }

    let mut comp_h: std::collections::BTreeMap<usize, Vec<usize>> =
        std::collections::BTreeMap::new();
    let mut comp_v: std::collections::BTreeMap<usize, Vec<usize>> =
        std::collections::BTreeMap::new();
    for hi in 0..nh {
        let root = find_root(&mut parent, hi);
        comp_h.entry(root).or_default().push(hi);
    }
    for vi in 0..nv {
        let root = find_root(&mut parent, nh + vi);
        comp_v.entry(root).or_default().push(vi);
    }

    let mut candidates: Vec<(f32, Vec<HSeg>, Vec<VSeg>)> = Vec::new();
    for (root, h_indices) in comp_h {
        let Some(v_indices) = comp_v.get(&root) else {
            continue;
        };
        if h_indices.len() < least || v_indices.len() < least {
            continue;
        }
        let hs: Vec<HSeg> = h_indices.iter().map(|&i| page.hlines[i]).collect();
        let vs: Vec<VSeg> = v_indices.iter().map(|&i| page.vlines[i]).collect();
        let min_y = hs.iter().map(|h| h.y).fold(f32::INFINITY, f32::min);
        candidates.push((min_y, hs, vs));
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut consumed_segs = vec![false; page.segs.len()];
    let mut consumed_boxes: Vec<Rect> = Vec::new();
    let mut tables = Vec::new();

    for (_, hs, vs) in candidates {
        let ys_raw: Vec<f32> = hs.iter().map(|h| h.y).collect();
        let xs_raw: Vec<f32> = vs.iter().map(|v| v.x).collect();
        let row_ys = cluster_coords(&ys_raw, 2.5);
        let col_xs = cluster_coords(&xs_raw, 2.5);
        if row_ys.len() < least || col_xs.len() < least {
            continue;
        }

        let mut ys: Vec<f32> = row_ys
            .into_iter()
            .filter(|&y| {
                vs.iter()
                    .filter(|v| {
                        v.y0 - 4.0 <= y
                            && y <= v.y1 + 4.0
                            && hs.iter().any(|h| {
                                (h.y - y).abs() <= 2.5 && h.x0 - 4.0 <= v.x && v.x <= h.x1 + 4.0
                            })
                    })
                    .count()
                    >= 2
            })
            .collect();
        let mut xs: Vec<f32> = col_xs
            .into_iter()
            .filter(|&x| {
                hs.iter()
                    .filter(|h| {
                        h.x0 - 4.0 <= x
                            && x <= h.x1 + 4.0
                            && vs.iter().any(|v| {
                                (v.x - x).abs() <= 2.5 && v.y0 - 4.0 <= h.y && h.y <= v.y1 + 4.0
                            })
                    })
                    .count()
                    >= 2
            })
            .collect();

        if ys.len() < least || xs.len() < least {
            continue;
        }
        if grids != Grids::Word {
            let has_text = |x0: f32, x1: f32, y0: f32, y1: f32| {
                (page.segs.iter().enumerate()).any(|(si, seg)| {
                    !consumed_segs[si]
                        && (x0..=x1).contains(&seg.center_x())
                        && (y0..=y1).contains(&seg.center_y())
                })
            };
            let across: Vec<(f32, f32)> = hs.iter().map(|h| (h.x0, h.x1)).collect();
            let (top, bottom) = (ys[0], ys[ys.len() - 1]);
            add_open_sides(&mut xs, &across, |x0, x1| has_text(x0, x1, top, bottom));
            let down: Vec<(f32, f32)> = vs.iter().map(|v| (v.y0, v.y1)).collect();
            let (left, right) = (xs[0], xs[xs.len() - 1]);
            add_open_sides(&mut ys, &down, |y0, y1| has_text(left, right, y0, y1));
        }

        let rows_n = ys.len() - 1;
        let cols_n = xs.len() - 1;
        let full = rows_n >= 2 && cols_n >= 2;
        match grids {
            Grids::Word | Grids::Full if !full => continue,
            Grids::Narrow | Grids::Framed => {
                // One box is no table, and a high one is a frame round part of the page.
                let high = |two: &[f32]| two[1] - two[0] > page.height_pt / 3.0;
                if full || (rows_n, cols_n) == (1, 1) || ys.windows(2).any(high) {
                    continue;
                }
                let holds_a_table = |x: &[f32], y: &[f32]| {
                    let inside: Vec<&TextSeg> = (page.segs.iter())
                        .filter(|seg| {
                            (x[0]..=x[1]).contains(&seg.center_x())
                                && (y[0]..=y[1]).contains(&seg.center_y())
                        })
                        .collect();
                    may_hold_a_table(&inside)
                };
                if grids == Grids::Narrow
                    && (ys.windows(2)).any(|y| xs.windows(2).any(|x| holds_a_table(x, y)))
                {
                    continue;
                }
            }
            _ => {}
        }
        if rows_n > MAX_TABLE_ROWS
            || cols_n > MAX_TABLE_COLS
            || rows_n.saturating_mul(cols_n) > MAX_TABLE_CELLS
        {
            return Err(LayoutLimitExceeded);
        }

        let gx0 = xs[0];
        let gx1 = xs[cols_n];
        let gy0 = ys[0];
        let gy1 = ys[rows_n];

        let has_cells_text = page.segs.iter().enumerate().any(|(si, s)| {
            if consumed_segs[si] {
                return false;
            }
            let cx = 0.5 * (s.x0 + s.x1);
            let cy = 0.5 * (s.y0 + s.y1);
            cx >= gx0 - 2.0 && cx <= gx1 + 2.0 && cy >= gy0 - 2.0 && cy <= gy1 + 2.0
        });
        if !has_cells_text {
            continue;
        }

        if existing_tables + tables.len() >= MAX_TABLES_PER_PAGE {
            return Err(LayoutLimitExceeded);
        }

        // Precompute horizontal spans for every row so vertical merges only join cells with the
        // exact same `(start_col, col_span)`, matching OOXML's `<w:vMerge>` rules.
        let mut row_spans: Vec<Vec<(usize, usize)>> = Vec::with_capacity(rows_n);
        for r in 0..rows_n {
            let mut spans = vec![(0, 1); cols_n];
            let mut c = 0;
            while c < cols_n {
                let mut c_end = c;
                while c_end + 1 < cols_n
                    && has_v_segment(&vs, xs[c_end + 1], ys[r], ys[r + 1]).is_none()
                {
                    c_end += 1;
                }
                let span = c_end - c + 1;
                for slot in &mut spans[c..=c_end] {
                    *slot = (c, span);
                }
                c = c_end + 1;
            }
            row_spans.push(spans);
        }

        let mut table_rows = Vec::with_capacity(rows_n);
        for r in 0..rows_n {
            let mut row_cells = Vec::new();
            let mut c = 0;
            while c < cols_n {
                let (_, span) = row_spans[r][c];
                let cx0 = xs[c];
                let cx1 = xs[c + span];
                let cy0 = ys[r];
                let cy1 = ys[r + 1];

                let merged_above = r > 0
                    && row_spans[r - 1][c] == (c, span)
                    && has_h_segment(&hs, ys[r], cx0, cx1).is_none();

                let mut r_end = r;
                if !merged_above {
                    while r_end + 1 < rows_n
                        && row_spans[r_end + 1][c] == (c, span)
                        && has_h_segment(&hs, ys[r_end + 1], cx0, cx1).is_none()
                    {
                        r_end += 1;
                    }
                }
                let merged_below = !merged_above && r_end > r;

                let top = has_h_segment(&hs, cy0, cx0, cx1).unwrap_or(BorderEdge::NONE);
                let bottom = has_h_segment(&hs, cy1, cx0, cx1).unwrap_or(BorderEdge::NONE);
                let left = has_v_segment(&vs, cx0, cy0, cy1).unwrap_or(BorderEdge::NONE);
                let right = has_v_segment(&vs, cx1, cy0, cy1).unwrap_or(BorderEdge::NONE);

                let fill_rgb = page.bg_rects.iter().find_map(|bg| {
                    let ov_w = (bg.x1.min(cx1) - bg.x0.max(cx0)).max(0.0);
                    let ov_h = (bg.y1.min(cy1) - bg.y0.max(cy0)).max(0.0);
                    if ov_w >= (cx1 - cx0) * 0.5 && ov_h >= (cy1 - cy0) * 0.5 {
                        Some(bg.fill_rgb)
                    } else {
                        None
                    }
                });

                let (v_merge, one_piece, paras) = if merged_above {
                    // Continuation cell of a vertical merge: content lives in the restart cell.
                    (Some(false), false, vec![ParaDoc::empty()])
                } else {
                    let merge_y1 = ys[r_end + 1];
                    let mut cell_segs = Vec::new();
                    for (si, seg) in page.segs.iter().enumerate() {
                        if consumed_segs[si] {
                            continue;
                        }
                        let sx = 0.5 * (seg.x0 + seg.x1);
                        let sy = 0.5 * (seg.y0 + seg.y1);
                        if sx >= cx0 - 2.0
                            && sx <= cx1 + 2.0
                            && sy >= cy0 - 2.0
                            && sy <= merge_y1 + 2.0
                        {
                            consumed_segs[si] = true;
                            cell_segs.push(seg.clone());
                        }
                    }
                    let one_piece = match cell_segs.as_slice() {
                        [seg] => {
                            let slack = seg.size_pt * 0.1;
                            !seg.doubtful && seg.x0 >= cx0 - slack && seg.x1 <= cx1 + slack
                        }
                        _ => false,
                    };
                    let paras = build_flow_paragraphs(
                        &cell_segs,
                        cx0 + 4.0,
                        (cx1 - 4.0).max(cx0 + 8.0),
                        page.width_pt,
                        true,
                    );
                    (merged_below.then_some(true), one_piece, paras)
                };

                row_cells.push(TableCell {
                    col_span: span,
                    v_merge,
                    width_pt: (cx1 - cx0).max(12.0),
                    fill_rgb,
                    top,
                    bottom,
                    left,
                    right,
                    standing_height: None,
                    one_piece,
                    paras,
                });
                c += span;
            }
            table_rows.push(row_cells);
        }

        let col_widths_pt: Vec<f32> = (0..cols_n).map(|c| (xs[c + 1] - xs[c]).max(12.0)).collect();
        let bounds = Rect {
            x0: gx0,
            y0: gy0,
            x1: gx1,
            y1: gy1,
        };
        consumed_boxes.push(bounds);
        tables.push(TableDoc {
            bounds,
            col_widths_pt,
            rows: table_rows,
            borderless: false,
        });
    }

    if !tables.is_empty() {
        let mut keep_segs = Vec::new();
        for (i, seg) in page.segs.drain(..).enumerate() {
            if !consumed_segs[i] {
                keep_segs.push(seg);
            }
        }
        page.segs = keep_segs;
        for b in &consumed_boxes {
            page.hlines.retain(|h| {
                h.y < b.y0 - 3.0 || h.y > b.y1 + 3.0 || h.x1 < b.x0 - 3.0 || h.x0 > b.x1 + 3.0
            });
            page.vlines.retain(|v| {
                v.x < b.x0 - 3.0 || v.x > b.x1 + 3.0 || v.y1 < b.y0 - 3.0 || v.y0 > b.y1 + 3.0
            });
            page.bg_rects
                .retain(|bg| bg.x1 <= b.x0 || bg.x0 >= b.x1 || bg.y1 <= b.y0 || bg.y0 >= b.y1);
        }
    }

    Ok(tables)
}

/// A piece of a row, after the column it begins in and how many it goes over.
type Piece<'a> = (usize, usize, &'a TextSeg);

/// Conservatively checks whether a consecutive run of multi-segment rows forms a borderless table.
/// Prefers returning `Ok(None)` (leave as paragraphs) whenever the structure looks like two-column
/// prose or lacks clean column alignment. `others` are lines among or next to the rows (none for
/// Word) with their pieces from left to right: they take no part in the decision, and are a row each
/// of the table.
fn try_detect_borderless_table(
    segs: &[TextSeg],
    others: &[Vec<&TextSeg>],
    page_w: f32,
) -> Result<Option<(TableDoc, rows::Columns)>, LayoutLimitExceeded> {
    if segs.len() < 6 {
        return Ok(None);
    }

    let mut ordered: Vec<&TextSeg> = segs.iter().collect();
    ordered.sort_by(|a, b| {
        a.baseline_y
            .total_cmp(&b.baseline_y)
            .then(a.x0.total_cmp(&b.x0))
    });
    let mut y_rows: Vec<Vec<&TextSeg>> = Vec::new();
    for seg in ordered {
        if let Some(last_row) = y_rows.last_mut()
            && (last_row[0].baseline_y - seg.baseline_y).abs() <= seg.size_pt * 0.55
        {
            last_row.push(seg);
        } else {
            y_rows.push(vec![seg]);
        }
    }
    if y_rows.len() < 3 {
        return Ok(None);
    }
    let rows_n = y_rows.len() + others.len();
    if rows_n > MAX_TABLE_ROWS {
        return Err(LayoutLimitExceeded);
    }
    let multi_cell_rows = y_rows.iter().filter(|r| r.len() >= 2).count();
    if multi_cell_rows < 3 || multi_cell_rows * 2 < y_rows.len() {
        return Ok(None);
    }

    // Detect aligned column starts from segment x0 positions.
    let mut col_starts = cluster_coords(&segs.iter().map(|s| s.x0).collect::<Vec<_>>(), 16.0);
    col_starts.retain(|&cx| segs.iter().filter(|s| (s.x0 - cx).abs() <= 16.0).count() >= 2);
    if col_starts.len() < 2 {
        return Ok(None);
    }
    let cols_n = col_starts.len();
    if cols_n > MAX_TABLE_COLS || rows_n.saturating_mul(cols_n) > MAX_TABLE_CELLS {
        return Err(LayoutLimitExceeded);
    }

    // Reject vertical CJK glyph columns that were not stitched together.
    let tiny_cjk_glyphs = segs
        .iter()
        .all(|s| s.plain.chars().count() <= 2 && s.is_cjk_heavy());
    if tiny_cjk_glyphs {
        return Ok(None);
    }

    // Conservative 2-column guard: never misclassify two-column articles (English or CJK) as a
    // borderless table.
    if cols_n == 2 {
        let max_chars = segs
            .iter()
            .map(|s| s.plain.chars().count())
            .max()
            .unwrap_or(0);
        let avg_chars = segs.iter().map(|s| s.plain.chars().count()).sum::<usize>() / segs.len();
        if max_chars > 30 || avg_chars > 20 {
            return Ok(None);
        }
        let col0_segs: Vec<&TextSeg> = segs
            .iter()
            .filter(|s| (s.x0 - col_starts[0]).abs() <= (s.x0 - col_starts[1]).abs())
            .collect();
        let col1_segs: Vec<&TextSeg> = segs
            .iter()
            .filter(|s| (s.x0 - col_starts[1]).abs() < (s.x0 - col_starts[0]).abs())
            .collect();
        if !col0_segs.is_empty() && !col1_segs.is_empty() {
            let avg_w0 =
                col0_segs.iter().map(|s| s.x1 - s.x0).sum::<f32>() / col0_segs.len() as f32;
            let avg_w1 =
                col1_segs.iter().map(|s| s.x1 - s.x0).sum::<f32>() / col1_segs.len() as f32;
            if avg_w0 > page_w * 0.28 && avg_w1 > page_w * 0.28 {
                return Ok(None);
            }
            let prose_like = |col: &[&TextSeg]| {
                let avg_words = col
                    .iter()
                    .map(|s| s.plain.split_whitespace().count())
                    .sum::<usize>()
                    / col.len();
                let avg_cjk = col
                    .iter()
                    .map(|s| s.plain.chars().filter(|&c| is_wide(c)).count())
                    .sum::<usize>()
                    / col.len();
                avg_words >= 4 || avg_cjk >= 10
            };
            if prose_like(&col0_segs) && prose_like(&col1_segs) {
                return Ok(None);
            }
        }
    } else if cols_n >= 3 {
        // Conservative 3+ column prose guard: only reject as borderless table if every column
        // clearly carries long flowing prose lines (never triggered by compact tabular fields).
        let avg_chars = segs.iter().map(|s| s.plain.chars().count()).sum::<usize>() / segs.len();
        if avg_chars > 24 {
            let mut col_buckets: Vec<Vec<&TextSeg>> = vec![Vec::new(); cols_n];
            for seg in segs {
                if let Some(ci) = nearest_idx(&col_starts, seg.x0, 28.0) {
                    col_buckets[ci].push(seg);
                }
            }
            let all_prose = col_buckets.iter().all(|col| {
                if col.is_empty() {
                    return false;
                }
                let avg_w = col.iter().map(|s| s.x1 - s.x0).sum::<f32>() / col.len() as f32;
                let avg_words = col
                    .iter()
                    .map(|s| s.plain.split_whitespace().count())
                    .sum::<usize>()
                    / col.len();
                let avg_cjk = col
                    .iter()
                    .map(|s| s.plain.chars().filter(|&c| is_wide(c)).count())
                    .sum::<usize>()
                    / col.len();
                avg_w > page_w * 0.18 && (avg_words >= 4 || avg_cjk >= 10)
            });
            if all_prose {
                return Ok(None);
            }
        }
    }

    // Verify clean column assignment and non-overlapping column bands.
    let mut aligned_count = 0usize;
    let mut col_max_x1 = vec![f32::NEG_INFINITY; cols_n];
    let mut col_min_x0 = vec![f32::INFINITY; cols_n];
    // Where each row is, and its pieces.
    let mut row_assignments: Vec<(f32, Vec<Piece<'_>>)> = Vec::with_capacity(rows_n);

    for y_row in &y_rows {
        let mut assigned = Vec::with_capacity(y_row.len());
        for &seg in y_row {
            let Some(ci) = nearest_idx(&col_starts, seg.x0, 28.0) else {
                continue;
            };
            if (seg.x0 - col_starts[ci]).abs() <= 20.0 {
                aligned_count += 1;
            }
            col_max_x1[ci] = col_max_x1[ci].max(seg.x1);
            col_min_x0[ci] = col_min_x0[ci].min(seg.x0);
            assigned.push((ci, 1, seg));
        }
        if assigned.len() != y_row.len() {
            // A segment did not fit any column cleanly: reject rather than misplacing text.
            return Ok(None);
        }
        row_assignments.push((y_row[0].baseline_y, assigned));
    }

    if aligned_count * 100 < segs.len() * 85 {
        return Ok(None);
    }
    for c in 0..cols_n - 1 {
        if col_max_x1[c].is_finite()
            && col_min_x0[c + 1].is_finite()
            && col_max_x1[c] > col_min_x0[c + 1] + 4.0
        {
            return Ok(None);
        }
    }

    let columns = rows::Columns {
        starts: col_starts,
        taken: col_min_x0.into_iter().zip(col_max_x1).collect(),
    };
    let col_starts = &columns.starts;
    if !others.is_empty() {
        for row in others {
            row_assignments.push((row[0].baseline_y, columns.cells_of(row)));
        }
        row_assignments.sort_by(|a, b| a.0.total_cmp(&b.0));
    }

    let all = || segs.iter().chain(others.iter().flatten().copied());
    let gx0 = all().map(|s| s.x0).fold(f32::INFINITY, f32::min);
    let gx1 = all().map(|s| s.x1).fold(f32::NEG_INFINITY, f32::max);
    let gy0 = all().map(|s| s.y0).fold(f32::INFINITY, f32::min);
    let gy1 = all().map(|s| s.y1).fold(f32::NEG_INFINITY, f32::max);

    let mut bounds_x = Vec::with_capacity(cols_n + 1);
    bounds_x.push(col_starts[0].min(gx0));
    bounds_x.extend_from_slice(&col_starts[1..]);
    bounds_x.push(gx1.max(col_starts[cols_n - 1] + 48.0));
    let col_widths_pt: Vec<f32> = (0..cols_n)
        .map(|c| (bounds_x[c + 1] - bounds_x[c]).max(24.0))
        .collect();

    let mut rows_out = Vec::with_capacity(rows_n);
    for (_, assigned) in row_assignments {
        // The columns a cell goes over are its own, and have none.
        let mut buckets: Vec<Option<(usize, Vec<TextSeg>)>> = vec![Some((1, Vec::new())); cols_n];
        for (ci, span, seg) in assigned {
            match &mut buckets[ci] {
                Some((over, csegs)) if *over == span => csegs.push(seg.clone()),
                _ => {
                    buckets[ci..ci + span].fill(None);
                    buckets[ci] = Some((span, vec![seg.clone()]));
                }
            }
        }
        let cells: Vec<TableCell> = buckets
            .into_iter()
            .enumerate()
            .filter_map(|(ci, bucket)| bucket.map(|(span, csegs)| (ci, span, csegs)))
            .map(|(ci, span, csegs)| {
                let paras =
                    build_flow_paragraphs(&csegs, bounds_x[ci], bounds_x[ci + span], page_w, true);
                TableCell {
                    col_span: span,
                    v_merge: None,
                    width_pt: col_widths_pt[ci..ci + span].iter().sum(),
                    fill_rgb: None,
                    top: BorderEdge::NONE,
                    bottom: BorderEdge::NONE,
                    left: BorderEdge::NONE,
                    right: BorderEdge::NONE,
                    standing_height: None,
                    one_piece: matches!(csegs.as_slice(), [seg] if !seg.doubtful),
                    paras,
                }
            })
            .collect();
        rows_out.push(cells);
    }

    let table = TableDoc {
        bounds: Rect {
            x0: gx0,
            y0: gy0,
            x1: gx1,
            y1: gy1,
        },
        col_widths_pt,
        rows: rows_out,
        borderless: true,
    };
    Ok(Some((table, columns)))
}

/// The horizontal lines of text of `segs`, from the top down: the pieces of each, with their places
/// in `segs`.
fn lines_of_text(segs: &[TextSeg]) -> Vec<Vec<(usize, &TextSeg)>> {
    let mut indexed: Vec<(usize, &TextSeg)> = segs.iter().enumerate().collect();
    indexed.sort_by(|a, b| {
        a.1.baseline_y
            .total_cmp(&b.1.baseline_y)
            .then(a.1.x0.total_cmp(&b.1.x0))
    });

    let mut y_rows: Vec<Vec<(usize, &TextSeg)>> = Vec::new();
    for (idx, seg) in indexed {
        if seg.vertical {
            continue;
        }
        if let Some(last) = y_rows.last_mut()
            && (last[0].1.baseline_y - seg.baseline_y).abs() <= seg.size_pt * 0.55
        {
            last.push((idx, seg));
        } else {
            y_rows.push(vec![(idx, seg)]);
        }
    }
    y_rows
}

/// Whether one of the pictures `imgs` is at the height of the line `row`.
fn overlaps_image(row: &[(usize, &TextSeg)], imgs: &[ImgItem]) -> bool {
    let ry0 = row.iter().map(|(_, s)| s.y0).fold(f32::INFINITY, f32::min);
    let ry1 = row
        .iter()
        .map(|(_, s)| s.y1)
        .fold(f32::NEG_INFINITY, f32::max);
    imgs.iter().any(|im| im.y0 < ry1 && ry0 < im.y1)
}

/// The most between the baselines of two rows of a table without lines, in points.
const MAX_ROW_PITCH: f32 = 42.0;

fn detect_borderless_tables(
    page: &mut RawPage,
    existing_tables: usize,
) -> Result<Vec<TableDoc>, LayoutLimitExceeded> {
    if page.segs.len() < 6 {
        return Ok(Vec::new());
    }
    let y_rows = lines_of_text(&page.segs);
    let overlaps_image = |row: &[(usize, &TextSeg)]| overlaps_image(row, &page.imgs);

    let mut consumed = vec![false; page.segs.len()];
    let mut tables = Vec::new();
    let mut r = 0usize;
    while r < y_rows.len() {
        if y_rows[r].len() < 2 || overlaps_image(&y_rows[r]) {
            r += 1;
            continue;
        }
        let start = r;
        let mut end = r + 1;
        while end < y_rows.len()
            && y_rows[end].len() >= 2
            && !overlaps_image(&y_rows[end])
            && (y_rows[end][0].1.baseline_y - y_rows[end - 1][0].1.baseline_y) <= MAX_ROW_PITCH
        {
            end += 1;
        }
        if end - start >= 3 {
            let run_segs: Vec<TextSeg> = y_rows[start..end]
                .iter()
                .flat_map(|row| row.iter().map(|(_, s)| (*s).clone()))
                .collect();
            if let Some((tbl, _)) = try_detect_borderless_table(&run_segs, &[], page.width_pt)? {
                if existing_tables + tables.len() >= MAX_TABLES_PER_PAGE {
                    return Err(LayoutLimitExceeded);
                }
                for row in &y_rows[start..end] {
                    for &(idx, _) in row {
                        consumed[idx] = true;
                    }
                }
                tables.push(tbl);
            }
        }
        r = end;
    }

    if !tables.is_empty() {
        let mut keep = Vec::new();
        for (idx, seg) in page.segs.drain(..).enumerate() {
            if !consumed[idx] {
                keep.push(seg);
            }
        }
        page.segs = keep;
    }
    Ok(tables)
}

/// Takes the tables of the page out of it: the ones with borders, then the ones without, each from
/// top to bottom. For Excel, also the ones with one row or column, and the lines of a table without
/// borders that have only one piece.
fn find_tables(raw: &mut RawPage, purpose: Purpose) -> Result<Vec<TableDoc>, LayoutLimitExceeded> {
    let mut tables = match purpose {
        Purpose::Word => detect_bordered_tables(raw, Grids::Word, 0)?,
        Purpose::Tables => {
            let mut tables = detect_bordered_tables(raw, Grids::Full, 0)?;
            tables.extend(detect_bordered_tables(raw, Grids::Narrow, tables.len())?);
            tables
        }
    };
    // After the tables with borders, whose cells hold their text together, and before the ones
    // without, which would take a column of numbers or of Chinese letters for a cell each.
    stack_vertical_letters(&mut raw.segs);
    join_vertical_lines(&mut raw.segs);
    join_markers(&mut raw.segs);
    match purpose {
        Purpose::Word => tables.extend(detect_borderless_tables(raw, tables.len())?),
        Purpose::Tables => {
            tables.extend(rows::detect_borderless_tables(raw, tables.len())?);
            tables.extend(detect_bordered_tables(raw, Grids::Framed, tables.len())?);
        }
    }
    Ok(tables)
}

fn merge_same_line(segs: &[TextSeg]) -> Vec<TextSeg> {
    let mut sorted = segs.to_vec();
    if sorted.iter().any(|s| s.vertical) {
        return order_vertical_lines(sorted);
    }
    sorted.sort_by(|a, b| {
        a.baseline_y
            .total_cmp(&b.baseline_y)
            .then(a.x0.total_cmp(&b.x0))
    });
    let mut out: Vec<TextSeg> = Vec::new();
    for seg in sorted {
        if let Some(prev) = out.last_mut()
            && !prev.vertical
            && (prev.baseline_y - seg.baseline_y).abs() <= seg.size_pt * 0.45
            && seg.x0 >= prev.x1 - 2.0
            && (seg.x0 - prev.x1) <= (seg.size_pt * 2.0).max(16.0)
        {
            let spaced = match (prev.plain.chars().last(), seg.plain.chars().next()) {
                (Some(last), Some(next)) => space_between(last, next),
                _ => false,
            };
            prev.append(seg, spaced);
        } else {
            out.push(seg);
        }
    }
    out
}

fn build_flow_paragraphs(
    raw_segs: &[TextSeg],
    col_x0: f32,
    col_x1: f32,
    page_w: f32,
    in_table: bool,
) -> Vec<ParaDoc> {
    let lines = merge_same_line(raw_segs);
    if lines.is_empty() {
        return vec![ParaDoc::empty()];
    }
    let roles = line_roles(&lines, col_x0, col_x1);

    let col_mid = 0.5 * (col_x0 + col_x1);
    let col_w = (col_x1 - col_x0).max(40.0);

    // First the lines that stand together, then the paragraphs among them: only a block of lines
    // shows where a full one ends.
    let mut ended = vec![false; lines.len()];
    let mut groups = group_lines(&lines, &roles, (col_x0, col_w), in_table, &ended);
    if !in_table {
        for block in groups {
            mark_ended(&lines[block.clone()], &mut ended[block]);
        }
        groups = group_lines(&lines, &roles, (col_x0, col_w), in_table, &ended);
    }

    let printable_right = page_w - 72.0;
    let mut paras = Vec::with_capacity(groups.len());
    let mut prev_bottom_y: Option<f32> = None;

    for group in groups {
        let list = match &roles[group.start] {
            LineRole::Item(item) => Some(item.clone()),
            _ => None,
        };
        let g = &lines[group];
        let first = &g[0];
        let last_seg = g.last().expect("non-empty");
        let min_x0 = g.iter().map(|s| s.x0).fold(f32::INFINITY, f32::min);
        let max_x1 = g.iter().map(|s| s.x1).fold(f32::NEG_INFINITY, f32::max);
        let para_y0 = g.iter().map(|s| s.y0).fold(f32::INFINITY, f32::min);
        let para_y1 = g.iter().map(|s| s.y1).fold(f32::NEG_INFINITY, f32::max);
        let line_mid = 0.5 * (min_x0 + max_x1);

        let align = if g.len() == 1 && list.is_some() {
            Some(Align::Left)
        } else if g.len() == 1 && !first.vertical {
            let single_w = first.x1 - first.x0;
            if in_table {
                if (first.x0 - col_x0) > 12.0 && (col_x1 - first.x1) <= 18.0 {
                    Some(Align::Right)
                } else if (line_mid - col_mid).abs() <= 10.0 && single_w < col_w * 0.72 {
                    Some(Align::Center)
                } else {
                    Some(Align::Left)
                }
            } else {
                let near_right =
                    (printable_right - first.x1).abs() <= 45.0 || (col_x1 - first.x1).abs() <= 24.0;
                if (first.x0 - col_x0) > col_w * 0.35 && near_right && single_w < col_w * 0.65 {
                    Some(Align::Right)
                } else if (first.x0 - col_x0) > 18.0
                    && (col_x1 - first.x1) > 18.0
                    && (line_mid - col_mid).abs() <= 22.0
                    && single_w < col_w * 0.85
                {
                    Some(Align::Center)
                } else {
                    Some(Align::Left)
                }
            }
        } else if g.len() >= 2 && !first.vertical && !in_table {
            let all_centered = g.iter().all(|s| {
                let m = 0.5 * (s.x0 + s.x1);
                (s.x0 - col_x0) > 12.0 && (col_x1 - s.x1) > 12.0 && (m - col_mid).abs() <= 12.0
            });
            let all_right = g
                .iter()
                .all(|s| (col_x1 - s.x1).abs() <= 10.0 && (s.x0 - col_x0) > 24.0);
            if all_centered {
                Some(Align::Center)
            } else if all_right {
                Some(Align::Right)
            } else {
                let non_last = &g[..g.len() - 1];
                let nl_min = non_last.iter().map(|s| s.x1).fold(f32::INFINITY, f32::min);
                let nl_max = non_last
                    .iter()
                    .map(|s| s.x1)
                    .fold(f32::NEG_INFINITY, f32::max);
                let spans_col = non_last.iter().any(|s| (s.x1 - s.x0) >= col_w * 0.72);
                if spans_col && (nl_max - nl_min) <= 5.0 && (col_x1 - nl_max).abs() <= 14.0 {
                    Some(Align::Both)
                } else {
                    Some(Align::Left)
                }
            }
        } else {
            Some(Align::Left)
        };

        let (left_ind_twips, first_line_twips) =
            if matches!(align, Some(Align::Center | Align::Right)) || in_table || first.vertical {
                (0, 0)
            } else {
                let left_pt = (min_x0 - col_x0).max(0.0);
                let first_pt = (first.x0 - min_x0).max(0.0);
                let left_tw = if left_pt > 6.0 {
                    (f64::from(left_pt) * 20.0).round().clamp(0.0, 15_840.0) as i64
                } else {
                    0
                };
                let first_tw = if first_pt > 6.0 {
                    (f64::from(first_pt) * 20.0).round().clamp(0.0, 7_200.0) as i64
                } else {
                    0
                };
                (left_tw, first_tw)
            };

        let before_twips = if let Some(py) = prev_bottom_y {
            let gap = (para_y0 - py - 4.0).clamp(0.0, 30.0);
            if gap > 4.0 {
                (f64::from(gap) * 20.0).round().clamp(0.0, 600.0) as i64
            } else {
                0
            }
        } else {
            0
        };
        prev_bottom_y = Some(last_seg.y1);

        let mut spans: Vec<StyledSpan> = Vec::new();
        for (idx, seg) in g.iter().enumerate() {
            if idx > 0
                && let Some(prev_s) = spans.last_mut()
                && let (Some(lc), Some(fc)) = (prev_s.text.chars().last(), seg.plain.chars().next())
                && space_between(lc, fc)
            {
                prev_s.text.push(' ');
            }
            for sp in &seg.spans {
                if let Some(prev_s) = spans.last_mut()
                    && prev_s.style == sp.style
                {
                    prev_s.text.push_str(&sp.text);
                } else {
                    spans.push(sp.clone());
                }
            }
        }

        paras.push(ParaDoc {
            y0: para_y0,
            y1: para_y1,
            align,
            left_ind_twips,
            first_line_twips,
            before_twips,
            after_twips: if in_table { 40 } else { 80 },
            border_top: None,
            border_bottom: None,
            col_break_after: false,
            clear_after: false,
            list,
            line_twips: None,
            standing: vertical::Standing::of(g, &spans),
            spans,
        });
    }

    paras
}

/// The lines of each paragraph: an item of a list with what is wrapped, or lines that go on from one
/// another. `ended` are the ones known to be the last of theirs.
fn group_lines(
    lines: &[TextSeg],
    roles: &[LineRole],
    (col_x0, col_w): (f32, f32),
    in_table: bool,
    ended: &[bool],
) -> Vec<Range<usize>> {
    let vertical_ends = vertical_ends(lines);
    let mut groups: Vec<Range<usize>> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let goes_on = groups.last().is_some_and(|group| match &roles[at] {
            LineRole::Item(_) => false,
            LineRole::Wrapped => true,
            LineRole::Plain => {
                !matches!(roles[group.start], LineRole::Item(_))
                    && !ended[at - 1]
                    && goes_on_in_paragraph(
                        &lines[group.clone()],
                        line,
                        vertical_ends[at],
                        (col_x0, col_w),
                        in_table,
                    )
            }
        });
        match groups.last_mut() {
            Some(group) if goes_on => group.end = at + 1,
            _ => groups.push(at..at + 1),
        }
    }
    groups
}

/// Whether `line` goes on with the paragraph of the lines `group` above it, by its place, size and
/// weight. First-line indentation is carefully recognized, so an indented first line stays joined
/// with its following body lines.
fn goes_on_in_paragraph(
    group: &[TextSeg],
    line: &TextSeg,
    ends: (f32, f32),
    (col_x0, col_w): (f32, f32),
    in_table: bool,
) -> bool {
    let prev_last = group.last().expect("non-empty group");
    let dy = line.baseline_y - prev_last.baseline_y;
    let size_diff = (line.size_pt - prev_last.size_pt).abs() > 0.9;
    let style_break = prev_last.is_bold() != line.is_bold() && group.len() == 1;

    // Body left edge of the current paragraph: if the paragraph already has >= 2 lines, line 2 sets
    // the body edge; if only 1 line, allow a first-line indent when line 1 started slightly to the
    // right of line 2 and filled most of the column width.
    let indent_break = if group.len() == 1 {
        let first = &group[0];
        let delta_left = first.x0 - line.x0;
        let is_first_line_indent = !in_table
            && delta_left > 4.0
            && delta_left <= line.size_pt * 4.5
            && first.x1 >= col_x0 + col_w * 0.65;
        !is_first_line_indent && (line.x0 - first.x0).abs() > line.size_pt * 0.9
    } else {
        (line.x0 - group[1].x0).abs() > line.size_pt * 0.9
    };

    if line.vertical && prev_last.vertical {
        goes_on_vertically(prev_last, line, ends) && !size_diff && !style_break
    } else {
        !(line.vertical
            || prev_last.vertical
            || dy > line.size_pt * 1.65
            || dy < -2.0
            || size_diff
            || style_break
            || indent_break)
    }
}

/// Marks the lines of a `block` that end a paragraph though nothing but their length shows it: the
/// first word of the next line would have fitted behind them.
///
/// The edge is the one of the block itself, for the column may be wider than its text. A paragraph
/// whose last line is nearly full is still not told from the next one.
fn mark_ended(block: &[TextSeg], ended: &mut [bool]) {
    let edge = right_edge(block);
    for at in 1..block.len() {
        ended[at - 1] =
            block[at - 1].has_room_for(&block[at], edge) && !is_full_among_its_lines(block, at - 1);
    }
    // A bold line that ends there is a heading, also under a line that is full.
    for at in 1..block.len() {
        if ended[at] && block[at].is_bold() && !block[at - 1].is_bold() {
            ended[at - 1] = true;
        }
    }
}

/// Whether the line `at` is as full as the lines around it, though others of the block go further:
/// something the page does not tell of may stand beside them. Most of these lines, and at least
/// three, must have no room for the first word of the next one where the longest of them ends.
fn is_full_among_its_lines(block: &[TextSeg], at: usize) -> bool {
    // As far as the longest of them: less than what `has_room_for` spares.
    let no_room = |line: usize, edge: f32| {
        block
            .get(line + 1)
            .is_some_and(|next| block[line].end_with(next, SLACK) > edge)
    };
    let alike = |&line: &usize| no_room(at, block[line].x1);
    let from = at
        - (at.saturating_sub(NEAR_LINES)..at)
            .rev()
            .take_while(alike)
            .count();
    let to = at
        + (at + 1..block.len().min(at + 1 + NEAR_LINES))
            .take_while(alike)
            .count();
    let edge = block[from..=to]
        .iter()
        .map(|line| line.x1)
        .fold(f32::NEG_INFINITY, f32::max);
    let full = (from..=to).filter(|&line| no_room(line, edge)).count();
    full >= LEAST_FULL_LINES
        && full * 2 > to - from
        && edge - block[at].x0 >= block[at].size_pt * MIN_NARROW_TEXT
}

/// Where the full lines of a block end: where a third of them do, so that the few that stick out of
/// justified text do not count; otherwise the furthest any does.
fn right_edge(block: &[TextSeg]) -> f32 {
    let mut ends: Vec<f32> = block.iter().map(|line| line.x1).collect();
    ends.sort_by(|a, b| b.total_cmp(a));
    let least = (ends.len() / 3).max(3);
    ends.windows(least)
        .take(ends.len() / 4 + 1)
        .find(|same| same[0] - same[least - 1] <= 1.5)
        .map_or(ends[0], |same| same[0])
}

/// Notes for each line where the nearest picture or drawing on its right begins: the lines beside it
/// end there, not where those of the column do.
fn limit_lines(page: &mut RawPage) {
    let things: Vec<(f32, f32, f32)> = page
        .imgs
        .iter()
        .map(|img| (img.x0, img.y0, img.y1))
        .chain(page.vlines.iter().map(|line| (line.x, line.y0, line.y1)))
        .chain(page.bg_rects.iter().map(|rect| (rect.x0, rect.y0, rect.y1)))
        .collect();
    for seg in &mut page.segs {
        // What is just above or below the line keeps it short as well.
        let near = seg.size_pt * 0.5;
        seg.limit = things
            .iter()
            .filter(|&&(x0, y0, y1)| {
                x0 >= seg.x1 - 2.0 && y0 <= seg.y1 + near && y1 >= seg.y0 - near
            })
            .map(|&(x0, ..)| x0)
            .fold(f32::INFINITY, f32::min);
    }
}

/// Puts Chinese letters of a font for horizontal text that are drawn one under another together to a
/// vertical line.
///
/// At least three letters of one size, right under each other, and most of them without anything at
/// their height but the letters of the next vertical line: the rows of a table have other text
/// there, or letters that are further away.
fn stack_vertical_letters(segs: &mut [TextSeg]) {
    let is_letter = |seg: &TextSeg| {
        let mut letters = seg.plain.chars();
        !seg.vertical && letters.next().is_some_and(is_wide) && letters.next().is_none()
    };
    let letters: Vec<usize> = (0..segs.len()).filter(|&at| is_letter(&segs[at])).collect();
    if letters.len() < 3 {
        return;
    }
    // The height and place of everything horizontal, and whether it is such a letter.
    let mut row_mates: Vec<(f32, f32, bool)> = segs
        .iter()
        .filter(|seg| !seg.vertical)
        .map(|seg| (seg.baseline_y, seg.center_x(), is_letter(seg)))
        .collect();
    row_mates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let is_in_row = |seg: &TextSeg| {
        let near = seg.size_pt * 0.3;
        let from = row_mates.partition_point(|&(y, ..)| y < seg.baseline_y - near);
        let mut nearest = f32::INFINITY;
        for &(_, x, letter) in row_mates[from..]
            .iter()
            .take_while(|&&(y, ..)| y <= seg.baseline_y + near)
        {
            if !letter {
                return true;
            }
            let apart = (x - seg.center_x()).abs();
            if apart > seg.size_pt * 0.5 {
                nearest = nearest.min(apart);
            }
        }
        nearest.is_finite() && nearest > seg.size_pt * MAX_VERTICAL_PITCH
    };

    let mut stacked: Vec<usize> = Vec::new();
    for column in columns_of(segs, letters) {
        for stack in column.chunk_by(|&above, &letter| {
            let (above, letter) = (&segs[above], &segs[letter]);
            let down = letter.y0 - above.y0;
            (above.size_pt - letter.size_pt).abs() <= 0.9
                && (letter.size_pt * 0.7..=letter.size_pt * 1.35).contains(&down)
        }) {
            let in_rows = stack.iter().filter(|&&at| is_in_row(&segs[at])).count();
            if stack.len() >= 3 && in_rows * 2 < stack.len() {
                stacked.extend_from_slice(stack);
            }
        }
    }
    for at in stacked {
        segs[at].vertical = true;
    }
}

/// The segments `which` by the column of letters they stand in, from left to right, those of a
/// column from top to bottom.
fn columns_of(segs: &[TextSeg], mut which: Vec<usize>) -> Vec<Vec<usize>> {
    which.sort_by(|&a, &b| segs[a].center_x().total_cmp(&segs[b].center_x()));
    let mut columns: Vec<Vec<usize>> = Vec::new();
    for at in which {
        match columns.last_mut() {
            Some(column)
                if segs[at].center_x() - segs[column[0]].center_x() <= segs[at].size_pt * 0.5 =>
            {
                column.push(at);
            }
            _ => columns.push(vec![at]),
        }
    }
    for column in &mut columns {
        column.sort_by(|&a, &b| segs[a].y0.total_cmp(&segs[b].y0));
    }
    columns
}

/// Puts the pieces of vertical lines together: MuPDF gives every letter of vertical writing as a
/// line of its own. A number set upright between the letters, which is a horizontal piece as narrow
/// as the line, is one of them.
fn join_vertical_lines(segs: &mut Vec<TextSeg>) {
    let vertical: Vec<usize> = (0..segs.len()).filter(|&at| segs[at].vertical).collect();
    if vertical.is_empty() {
        return;
    }
    let mut columns = columns_of(segs, vertical);
    for (at, piece) in segs.iter().enumerate() {
        if piece.vertical {
            continue;
        }
        let stands_in = |column: &Vec<usize>| {
            let line = &segs[column[0]];
            let size = line.size_pt;
            piece.x1 - piece.x0 <= size * 1.6
                && piece.size_pt <= size * 1.5
                && (line.center_x() - piece.center_x()).abs() <= size * 0.5
                && column.iter().any(|&letter| {
                    let letter = &segs[letter];
                    piece.y1 >= letter.y0 - size * 0.6 && piece.y0 <= letter.y1 + size * 0.6
                })
        };
        if let Some(column) = columns.iter().position(stands_in) {
            columns[column].push(at);
        }
    }

    let mut gone = vec![false; segs.len()];
    for mut column in columns {
        column.sort_by(|&a, &b| segs[a].center_y().total_cmp(&segs[b].center_y()));
        let mut line: Option<usize> = None;
        for at in column {
            segs[at].vertical = true;
            if let Some(line) = line
                && goes_on_below(&segs[line], &segs[at])
            {
                let piece = segs[at].clone();
                segs[line].append(piece, false);
                gone[at] = true;
            } else {
                line = Some(at);
            }
        }
    }
    let mut at = 0;
    segs.retain(|_| {
        at += 1;
        !gone[at - 1]
    });
}

/// Whether `seg` goes on in the column of letters right where `prev` ends.
fn goes_on_below(prev: &TextSeg, seg: &TextSeg) -> bool {
    let size = prev.size_pt.max(seg.size_pt);
    (prev.size_pt - seg.size_pt).abs() <= size * 0.5
        && (-size * 0.5..=size).contains(&(seg.y0 - prev.y1))
}

/// Puts the pieces of a page or cell with vertical writing in the order they are read: the vertical
/// lines from right to left, and what is written in a second row of them, or horizontally above or
/// below them, by its height on the page.
fn order_vertical_lines(mut segs: Vec<TextSeg>) -> Vec<TextSeg> {
    join_vertical_lines(&mut segs);
    let (mut vertical, horizontal): (Vec<TextSeg>, Vec<TextSeg>) =
        segs.into_iter().partition(|seg| seg.vertical);

    // The rows of lines: the heights that vertical lines take up together.
    vertical.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    let mut rows: Vec<((f32, f32), Vec<TextSeg>)> = Vec::new();
    for seg in vertical {
        match rows.last_mut() {
            Some((ends, row)) if seg.y0 < ends.1 => {
                ends.1 = ends.1.max(seg.y1);
                row.push(seg);
            }
            _ => rows.push(((seg.y0, seg.y1), vec![seg])),
        }
    }

    // What is written horizontally above each row, or at its height; at last what is below them.
    let mut above = vec![Vec::new(); rows.len() + 1];
    let mut within = vec![Vec::new(); rows.len()];
    for seg in horizontal {
        let y = seg.center_y();
        let row = rows.iter().filter(|(ends, _)| ends.1 < y).count();
        if rows.get(row).is_none_or(|(ends, _)| y < ends.0) {
            above[row].push(seg);
        } else {
            within[row].push(seg);
        }
    }

    let mut ordered = Vec::new();
    let mut above = above.into_iter();
    for (((_, mut row), beside), above) in rows.into_iter().zip(within).zip(above.by_ref()) {
        ordered.extend(merge_same_line(&above));
        row.sort_by(|a, b| b.center_x().total_cmp(&a.center_x()));
        // Horizontal lines beside the vertical ones stay together, at their place among them.
        let block_x = beside.iter().map(TextSeg::center_x).sum::<f32>() / beside.len() as f32;
        let mut block = merge_same_line(&beside);
        for line in row {
            if line.center_x() < block_x {
                ordered.append(&mut block);
            }
            ordered.push(line);
        }
        ordered.append(&mut block);
    }
    for below in above {
        ordered.extend(merge_same_line(&below));
    }
    ordered
}

/// At which height each of `segs` is read: in its middle, and vertical lines beside one another
/// together, in the middle of their row.
fn reading_heights(segs: &[TextSeg]) -> Vec<f32> {
    let mut heights: Vec<f32> = segs.iter().map(TextSeg::center_y).collect();
    let mut vertical: Vec<usize> = (0..segs.len()).filter(|&at| segs[at].vertical).collect();
    vertical.sort_by(|&a, &b| segs[a].y0.total_cmp(&segs[b].y0));
    let mut rest = vertical.as_slice();
    while let Some(&first) = rest.first() {
        let (top, mut bottom) = (segs[first].y0, segs[first].y1);
        let mut in_row = 1;
        while let Some(&next) = rest.get(in_row).filter(|&&next| segs[next].y0 < bottom) {
            bottom = bottom.max(segs[next].y1);
            in_row += 1;
        }
        for &at in &rest[..in_row] {
            heights[at] = 0.5 * (top + bottom);
        }
        rest = &rest[in_row..];
    }
    heights
}

/// Where the columns beside each vertical line begin and end, itself among them.
fn vertical_ends(lines: &[TextSeg]) -> Vec<(f32, f32)> {
    lines
        .iter()
        .map(|line| {
            let beside = if line.vertical { lines } else { &[] };
            beside
                .iter()
                .filter(|other| other.vertical && other.y0 < line.y1 && line.y0 < other.y1)
                .fold((line.y0, line.y1), |(y0, y1), other| {
                    (y0.min(other.y0), y1.max(other.y1))
                })
        })
        .collect()
}

/// Whether the vertical `line` goes on with the paragraph of the one on its right: that one is full
/// and this one begins at the top, where the columns beside it are from `top` to `bottom`.
fn goes_on_vertically(prev: &TextSeg, line: &TextSeg, (top, bottom): (f32, f32)) -> bool {
    let left = prev.center_x() - line.center_x();
    left > 0.0
        && left <= line.size_pt * 2.2
        && prev.y1 >= bottom - line.size_pt * 1.5
        && line.y0 <= top + line.size_pt * 0.5
}

fn infer_page_margins(page: &RawPage, tables: &[TableDoc]) -> (f32, f32, f32, f32) {
    let default = margin(page.width_pt, page.height_pt);
    if page.segs.is_empty() && page.imgs.is_empty() && tables.is_empty() {
        return (default, default, default, default);
    }
    let min_x = page
        .segs
        .iter()
        .map(|s| s.x0)
        .chain(page.imgs.iter().map(|i| i.x0))
        .chain(tables.iter().map(|t| t.bounds.x0))
        .fold(f32::INFINITY, f32::min);
    let max_x = page
        .segs
        .iter()
        .map(|s| s.x1)
        .chain(page.imgs.iter().map(|i| i.x1))
        .chain(tables.iter().map(|t| t.bounds.x1))
        .fold(f32::NEG_INFINITY, f32::max);
    let left = if min_x.is_finite() {
        min_x.clamp(24.0, 80.0)
    } else {
        default
    };
    let right = if max_x.is_finite() {
        (page.width_pt - max_x).clamp(24.0, 80.0)
    } else {
        default
    };
    let vert = 36.0_f32.max(default * 0.65);
    (left, right, vert, vert)
}

fn attach_divider_rules(
    paras: &mut [ParaDoc],
    hlines: &[HSeg],
    used_hlines: &mut [bool],
    min_rule_width: f32,
) {
    for (idx, para) in paras.iter_mut().enumerate() {
        if para.spans.is_empty() {
            continue;
        }
        // Check for a horizontal rule directly below this paragraph.
        let mut best_below: Option<(usize, f32)> = None;
        for (hi, h) in hlines.iter().enumerate() {
            if used_hlines[hi] || (h.x1 - h.x0) < min_rule_width {
                continue;
            }
            if h.y >= para.y1 - 3.0 && h.y <= para.y1 + 20.0 {
                let dist = (h.y - para.y1).abs();
                if best_below.is_none_or(|(_, d)| dist < d) {
                    best_below = Some((hi, dist));
                }
            }
        }
        if let Some((hi, _)) = best_below {
            used_hlines[hi] = true;
            let h = hlines[hi];
            para.border_bottom = Some(BorderEdge {
                present: true,
                eighths: ((h.width_pt * 8.0).round() as u32).clamp(2, 24),
                color: h.color,
            });
        }

        // For the first paragraph of a band, also check for a divider rule directly above it.
        if idx == 0 {
            let mut best_above: Option<(usize, f32)> = None;
            for (hi, h) in hlines.iter().enumerate() {
                if used_hlines[hi] || (h.x1 - h.x0) < min_rule_width {
                    continue;
                }
                if h.y >= para.y0 - 20.0 && h.y <= para.y0 + 3.0 {
                    let dist = (para.y0 - h.y).abs();
                    if best_above.is_none_or(|(_, d)| dist < d) {
                        best_above = Some((hi, dist));
                    }
                }
            }
            if let Some((hi, _)) = best_above {
                used_hlines[hi] = true;
                let h = hlines[hi];
                para.border_top = Some(BorderEdge {
                    present: true,
                    eighths: ((h.width_pt * 8.0).round() as u32).clamp(2, 24),
                    color: h.color,
                });
            }
        }
    }
}

struct SectPrSpec<'a> {
    width: f32,
    height: f32,
    margins: (f32, f32, f32, f32),
    sect_type: Option<&'static str>,
    cols: Option<(&'a [f32], &'a [f32])>,
    hdr_rid: Option<&'a str>,
    ftr_rid: Option<&'a str>,
    pg_num_start: Option<u32>,
    vertical: bool,
}

fn render_sect_pr(spec: SectPrSpec<'_>) -> String {
    let SectPrSpec {
        width,
        height,
        margins,
        sect_type,
        cols,
        hdr_rid,
        ftr_rid,
        pg_num_start,
        vertical,
    } = spec;
    let (w, h) = (twips(width), twips(height));
    let (ml, mr, mt, mb) = (
        twips(margins.0),
        twips(margins.1),
        twips(margins.2),
        twips(margins.3),
    );
    let hdr_dist = if hdr_rid.is_some() {
        twips((margins.2 * 0.5).clamp(18.0, 36.0))
    } else {
        mt
    };
    let ftr_dist = if ftr_rid.is_some() {
        twips((margins.3 * 0.5).clamp(18.0, 36.0))
    } else {
        mb
    };
    let orientation = if width > height {
        " w:orient=\"landscape\""
    } else {
        ""
    };
    // OOXML CT_SectPr child order: headerReference, footerReference, type, pgSz, pgMar, pgNumType, cols,
    // textDirection.
    let mut out = String::from("<w:sectPr>");
    if let Some(rid) = hdr_rid {
        let _ = write!(
            out,
            "<w:headerReference w:type=\"default\" r:id=\"{rid}\"/>"
        );
    }
    if let Some(rid) = ftr_rid {
        let _ = write!(
            out,
            "<w:footerReference w:type=\"default\" r:id=\"{rid}\"/>"
        );
    }
    if let Some(kind) = sect_type {
        let _ = write!(out, "<w:type w:val=\"{kind}\"/>");
    }
    let _ = write!(
        out,
        "<w:pgSz w:w=\"{w}\" w:h=\"{h}\"{orientation}/>\
<w:pgMar w:top=\"{mt}\" w:right=\"{mr}\" w:bottom=\"{mb}\" w:left=\"{ml}\" w:header=\"{hdr_dist}\" w:footer=\"{ftr_dist}\" w:gutter=\"0\"/>"
    );
    // Continuous section breaks must never restart page numbering.
    if sect_type != Some("continuous")
        && let Some(start) = pg_num_start
    {
        let _ = write!(out, "<w:pgNumType w:start=\"{start}\"/>");
    }
    if let Some((col_widths_pt, gutters_pt)) = cols
        && col_widths_pt.len() >= 2
        && gutters_pt.len() + 1 == col_widths_pt.len()
    {
        let avg_g_pt = gutters_pt.iter().sum::<f32>() / gutters_pt.len() as f32;
        let _ = write!(
            out,
            "<w:cols w:num=\"{}\" w:space=\"{}\" w:equalWidth=\"0\">",
            col_widths_pt.len(),
            twips(avg_g_pt)
        );
        for (idx, &cw) in col_widths_pt.iter().enumerate() {
            if let Some(&g) = gutters_pt.get(idx) {
                let _ = write!(
                    out,
                    "<w:col w:w=\"{}\" w:space=\"{}\"/>",
                    twips(cw),
                    twips(g)
                );
            } else {
                let _ = write!(out, "<w:col w:w=\"{}\"/>", twips(cw));
            }
        }
        out.push_str("</w:cols>");
    }
    if vertical {
        out.push_str(vertical::SECTION_DIRECTION);
    }
    out.push_str("</w:sectPr>");
    out
}

/// Writes a paragraph. `picture` is the run of the picture that floats beside it.
fn write_para(
    para: &ParaDoc,
    picture: Option<&str>,
    sect_pr: Option<&str>,
    numbering: &mut Numbering,
    out: &mut String,
) {
    let list = para
        .list
        .as_ref()
        .and_then(|item| Some((item, numbering.id(item)?)));
    out.push_str("<w:p>");
    let has_ppr = sect_pr.is_some()
        || list.is_some()
        || para.border_top.is_some()
        || para.border_bottom.is_some()
        || para.before_twips > 0
        || para.after_twips != 120
        || para.line_twips.is_some()
        || para.left_ind_twips > 0
        || para.first_line_twips > 0
        || para.align.is_some();

    if has_ppr {
        out.push_str("<w:pPr>");
        // OOXML CT_PPr child order: numPr, pBdr, autoSpaceDE, autoSpaceDN, spacing, ind, jc, sectPr.
        if let Some((item, num_id)) = list {
            let _ = write!(
                out,
                "<w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"{num_id}\"/></w:numPr>",
                item.level()
            );
        }
        if para.border_top.is_some() || para.border_bottom.is_some() {
            out.push_str("<w:pBdr>");
            if let Some(edge) = para.border_top {
                let _ = write!(
                    out,
                    "<w:top w:val=\"single\" w:sz=\"{}\" w:space=\"4\" w:color=\"{:06X}\"/>",
                    edge.eighths, edge.color
                );
            }
            if let Some(edge) = para.border_bottom {
                let _ = write!(
                    out,
                    "<w:bottom w:val=\"single\" w:sz=\"{}\" w:space=\"4\" w:color=\"{:06X}\"/>",
                    edge.eighths, edge.color
                );
            }
            out.push_str("</w:pBdr>");
        }
        if para.line_twips.is_some() {
            out.push_str(vertical::NO_AUTOMATIC_SPACE);
        }
        if para.before_twips > 0 || para.after_twips != 120 || para.line_twips.is_some() {
            let _ = write!(
                out,
                "<w:spacing w:before=\"{}\" w:after=\"{}\"",
                para.before_twips, para.after_twips
            );
            if let Some(line) = para.line_twips {
                let _ = write!(out, " w:line=\"{line}\" w:lineRule=\"exact\"");
            }
            out.push_str("/>");
        }
        // The indents of a list are in `word/numbering.xml`.
        if list.is_none() && (para.left_ind_twips > 0 || para.first_line_twips > 0) {
            out.push_str("<w:ind");
            if para.left_ind_twips > 0 {
                let _ = write!(out, " w:left=\"{}\"", para.left_ind_twips);
            }
            if para.first_line_twips > 0 {
                let _ = write!(out, " w:firstLine=\"{}\"", para.first_line_twips);
            }
            out.push_str("/>");
        }
        if let Some(align) = para.align {
            let _ = write!(out, "<w:jc w:val=\"{}\"/>", align.as_ooxml());
        }
        if let Some(sp) = sect_pr {
            out.push_str(sp);
        }
        out.push_str("</w:pPr>");
    }

    if let Some(picture) = picture {
        out.push_str(picture);
    }
    // Word writes the bullet or number of an item itself.
    let mut skip = list.map_or(0, |(item, _)| item.marker_len());
    for span in &para.spans {
        let text = &span.text[skip.min(span.text.len())..];
        skip -= span.text.len() - text.len();
        if !text.is_empty() {
            write_run_xml(span.style, text, out);
        }
    }
    if para.clear_after {
        out.push_str("<w:r><w:br w:type=\"textWrapping\" w:clear=\"all\"/></w:r>");
    }
    if para.col_break_after {
        out.push_str("<w:r><w:br w:type=\"column\"/></w:r>");
    }
    out.push_str("</w:p>");
}

fn write_edge(tag: &str, edge: BorderEdge, out: &mut String) {
    if edge.present {
        let _ = write!(
            out,
            "<w:{tag} w:val=\"single\" w:sz=\"{}\" w:space=\"0\" w:color=\"{:06X}\"/>",
            edge.eighths, edge.color
        );
    } else {
        let _ = write!(out, "<w:{tag} w:val=\"nil\"/>");
    }
}

fn write_table(tbl: &TableDoc, numbering: &mut Numbering, out: &mut String) {
    let total_w_pt: f32 = tbl.col_widths_pt.iter().sum();
    let total_tw = twips(total_w_pt);
    out.push_str("<w:tbl><w:tblPr>");
    let _ = write!(out, "<w:tblW w:w=\"{total_tw}\" w:type=\"dxa\"/>");
    if tbl.borderless {
        // Word puts the edge of a table at the margin, whatever the mode. Here it is the text that is
        // there on the page, so the edge is as far outside as the margin of the cell is wide.
        out.push_str(
            "<w:tblInd w:w=\"-100\" w:type=\"dxa\"/><w:tblBorders>\
<w:top w:val=\"none\" w:sz=\"0\" w:space=\"0\" w:color=\"auto\"/>\
<w:left w:val=\"none\" w:sz=\"0\" w:space=\"0\" w:color=\"auto\"/>\
<w:bottom w:val=\"none\" w:sz=\"0\" w:space=\"0\" w:color=\"auto\"/>\
<w:right w:val=\"none\" w:sz=\"0\" w:space=\"0\" w:color=\"auto\"/>\
<w:insideH w:val=\"none\" w:sz=\"0\" w:space=\"0\" w:color=\"auto\"/>\
<w:insideV w:val=\"none\" w:sz=\"0\" w:space=\"0\" w:color=\"auto\"/>\
</w:tblBorders>",
        );
    }
    out.push_str("<w:tblLayout w:type=\"fixed\"/>");
    out.push_str(
        "<w:tblCellMar><w:top w:w=\"60\" w:type=\"dxa\"/><w:left w:w=\"100\" w:type=\"dxa\"/>\
<w:bottom w:w=\"60\" w:type=\"dxa\"/><w:right w:w=\"100\" w:type=\"dxa\"/></w:tblCellMar>",
    );
    out.push_str("</w:tblPr><w:tblGrid>");
    for &cw in &tbl.col_widths_pt {
        let _ = write!(out, "<w:gridCol w:w=\"{}\"/>", twips(cw));
    }
    out.push_str("</w:tblGrid>");

    for row in &tbl.rows {
        out.push_str("<w:tr>");
        let standing_height = row.iter().filter_map(|cell| cell.standing_height);
        if let Some(height) = standing_height.max_by(f32::total_cmp) {
            vertical::write_row_height(height, out);
        }
        for cell in row {
            out.push_str("<w:tc><w:tcPr>");
            let _ = write!(
                out,
                "<w:tcW w:w=\"{}\" w:type=\"dxa\"/>",
                twips(cell.width_pt)
            );
            if cell.col_span > 1 {
                let _ = write!(out, "<w:gridSpan w:val=\"{}\"/>", cell.col_span);
            }
            if let Some(restart) = cell.v_merge {
                if restart {
                    out.push_str("<w:vMerge w:val=\"restart\"/>");
                } else {
                    out.push_str("<w:vMerge/>");
                }
            }
            if !tbl.borderless {
                out.push_str("<w:tcBorders>");
                write_edge("top", cell.top, out);
                write_edge("left", cell.left, out);
                write_edge("bottom", cell.bottom, out);
                write_edge("right", cell.right, out);
                out.push_str("</w:tcBorders>");
            }
            if let Some(fill) = cell.fill_rgb {
                let _ = write!(
                    out,
                    "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{fill:06X}\"/>"
                );
            }
            if cell.standing_height.is_some() {
                out.push_str(vertical::CELL_DIRECTION);
            }
            out.push_str("</w:tcPr>");
            if cell.paras.is_empty() {
                out.push_str("<w:p/>");
            } else {
                for p in &cell.paras {
                    write_para(p, None, None, numbering, out);
                }
            }
            out.push_str("</w:tc>");
        }
        out.push_str("</w:tr>");
    }
    out.push_str("</w:tbl>");
}

/// Puts `png` into the document's pictures: its number.
fn add_picture(png: Vec<u8>, pictures: &mut Pictures) -> usize {
    pictures.bytes += png.len();
    pictures.files.push(png);
    pictures.files.len()
}

/// The part of a drawing that is the picture `number` itself, `cx` by `cy` EMU.
fn graphic_xml(number: usize, image_rid_base: usize, (cx, cy): (i64, i64)) -> String {
    format!(
        "<a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
<pic:pic><pic:nvPicPr><pic:cNvPr id=\"{number}\" name=\"image{number}.png\"/><pic:cNvPicPr/></pic:nvPicPr>\
<pic:blipFill><a:blip r:embed=\"rId{id}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
<pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm>\
<a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic>\
</a:graphicData></a:graphic>",
        id = image_rid_base + number
    )
}

fn write_inline_picture(
    img: ImgItem,
    limit: f32,
    pictures: &mut Pictures,
    image_rid_base: usize,
    sect_pr: Option<&str>,
    out: &mut String,
) {
    let (mut width, mut height) = (img.x1 - img.x0, img.y1 - img.y0);
    if width > limit && width > 0.0 {
        height *= limit / width;
        width = limit;
    }
    let number = add_picture(img.png_bytes, pictures);
    let (cx, cy) = (emu(width), emu(height));
    out.push_str("<w:p>");
    if let Some(sp) = sect_pr {
        let _ = write!(out, "<w:pPr>{sp}</w:pPr>");
    }
    let _ = write!(
        out,
        "<w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">\
<wp:extent cx=\"{cx}\" cy=\"{cy}\"/><wp:docPr id=\"{number}\" name=\"Picture {number}\"/>\
{}</wp:inline></w:drawing></w:r></w:p>",
        graphic_xml(number, image_rid_base, (cx, cy))
    );
}

/// The run of a picture that floats beside the paragraph it is in, the text around its square.
fn floating_picture_run(
    img: ImgItem,
    place: FloatingPlace,
    pictures: &mut Pictures,
    image_rid_base: usize,
) -> String {
    // Unlike `emu`, which measures a side and is never 0.
    let distance = |points: f32| {
        (f64::from(points) * 12_700.0)
            .round()
            .clamp(0.0, MAX_DISTANCE_EMU) as i64
    };
    let (cx, cy) = (emu(img.x1 - img.x0), emu(img.y1 - img.y0));
    let number = add_picture(img.png_bytes, pictures);
    let (x, y, gap) = (distance(place.x), distance(place.y), distance(place.gap));
    let (left, right, text_side) = if place.on_left {
        (0, gap, "right")
    } else {
        (gap, 0, "left")
    };
    // In the order the schema asks for: position, size, wrapping, names, picture.
    format!(
        "<w:r><w:drawing><wp:anchor distT=\"0\" distB=\"0\" distL=\"{left}\" distR=\"{right}\" \
simplePos=\"0\" relativeHeight=\"{number}\" behindDoc=\"0\" locked=\"0\" layoutInCell=\"1\" allowOverlap=\"1\">\
<wp:simplePos x=\"0\" y=\"0\"/>\
<wp:positionH relativeFrom=\"margin\"><wp:posOffset>{x}</wp:posOffset></wp:positionH>\
<wp:positionV relativeFrom=\"paragraph\"><wp:posOffset>{y}</wp:posOffset></wp:positionV>\
<wp:extent cx=\"{cx}\" cy=\"{cy}\"/><wp:effectExtent l=\"0\" t=\"0\" r=\"0\" b=\"0\"/>\
<wp:wrapSquare wrapText=\"{text_side}\"/>\
<wp:docPr id=\"{number}\" name=\"Picture {number}\"/>\
<wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect=\"1\"/></wp:cNvGraphicFramePr>\
{}</wp:anchor></w:drawing></w:r>",
        graphic_xml(number, image_rid_base, (cx, cy))
    )
}

struct VisualChunk {
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
    size_pt: f32,
    segs: Vec<TextSeg>,
}

struct VisualRow {
    y0: f32,
    y1: f32,
    size_pt: f32,
    chunks: Vec<VisualChunk>,
}

fn build_visual_rows(segs: Vec<TextSeg>) -> Vec<VisualRow> {
    let mut sorted = segs;
    sorted.sort_by(|a, b| {
        a.baseline_y
            .total_cmp(&b.baseline_y)
            .then(a.x0.total_cmp(&b.x0))
    });

    let mut raw_rows: Vec<Vec<TextSeg>> = Vec::new();
    for seg in sorted {
        if let Some(last_row) = raw_rows.last_mut()
            && (last_row[0].baseline_y - seg.baseline_y).abs() <= seg.size_pt * 0.55
        {
            last_row.push(seg);
        } else {
            raw_rows.push(vec![seg]);
        }
    }

    let mut rows = Vec::with_capacity(raw_rows.len());
    for mut r in raw_rows {
        r.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let mut chunks: Vec<VisualChunk> = Vec::new();
        for seg in r {
            if let Some(prev) = chunks.last_mut()
                && seg.x0 >= prev.x1 - 2.0
                && (seg.x0 - prev.x1) < MIN_COLUMN_GUTTER_PT
            {
                prev.x1 = prev.x1.max(seg.x1);
                prev.y0 = prev.y0.min(seg.y0);
                prev.y1 = prev.y1.max(seg.y1);
                prev.size_pt = prev.size_pt.max(seg.size_pt);
                prev.segs.push(seg);
            } else {
                chunks.push(VisualChunk {
                    x0: seg.x0,
                    x1: seg.x1,
                    y0: seg.y0,
                    y1: seg.y1,
                    size_pt: seg.size_pt,
                    segs: vec![seg],
                });
            }
        }
        let y0 = chunks.iter().map(|c| c.y0).fold(f32::INFINITY, f32::min);
        let y1 = chunks
            .iter()
            .map(|c| c.y1)
            .fold(f32::NEG_INFINITY, f32::max);
        let size_pt = chunks
            .iter()
            .map(|c| c.size_pt)
            .fold(0.0_f32, f32::max)
            .max(4.0);
        rows.push(VisualRow {
            y0,
            y1,
            size_pt,
            chunks,
        });
    }
    rows
}

fn find_column_bands(rows: &[VisualRow], page_w: f32) -> Option<Vec<(f32, f32)>> {
    let multi_rows: Vec<&VisualRow> = rows.iter().filter(|r| r.chunks.len() >= 2).collect();
    if multi_rows.len() < 2 {
        return None;
    }
    let mut intervals: Vec<(f32, f32)> = multi_rows
        .iter()
        .flat_map(|r| r.chunks.iter().map(|c| (c.x0, c.x1)))
        .collect();
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut merged: Vec<(f32, f32)> = Vec::new();
    for (x0, x1) in intervals {
        if let Some(last) = merged.last_mut()
            && x0 <= last.1 + 2.0
        {
            last.1 = last.1.max(x1);
        } else {
            merged.push((x0, x1));
        }
    }

    if merged.len() < 2 || merged.len() > MAX_COLUMNS {
        return None;
    }
    let total_span = merged.last().expect("non-empty").1 - merged[0].0;
    if total_span < page_w * 0.40 {
        return None;
    }
    for pair in merged.windows(2) {
        if pair[1].0 - pair[0].1 < MIN_COLUMN_GUTTER_PT {
            return None;
        }
    }
    if merged.iter().any(|&(x0, x1)| (x1 - x0) < 24.0) {
        return None;
    }
    Some(merged)
}

fn assign_chunk_to_column(chunk: &VisualChunk, col_bands: &[(f32, f32)]) -> Option<usize> {
    let mid = 0.5 * (chunk.x0 + chunk.x1);
    let mut chosen: Option<usize> = None;
    for (ci, &(cx0, cx1)) in col_bands.iter().enumerate() {
        let left_ok = if ci == 0 {
            true
        } else {
            chunk.x0 >= cx0 - 6.0 && chunk.x0 > col_bands[ci - 1].1 + 4.0
        };
        let right_ok = if ci + 1 == col_bands.len() {
            true
        } else {
            chunk.x1 <= cx1 + 6.0 && chunk.x1 < col_bands[ci + 1].0 - 4.0
        };
        if left_ok && right_ok && mid >= cx0 - 6.0 && mid <= cx1 + 6.0 {
            if chosen.is_some() {
                return None;
            }
            chosen = Some(ci);
        }
    }
    chosen
}

struct BandLayoutCtx<'a> {
    col_x0: f32,
    col_x1: f32,
    page_w: f32,
    hlines: &'a [HSeg],
    used_hlines: &'a mut [bool],
    min_rule_width: f32,
}

fn push_flow_paras(sections: &mut Vec<PageSection>, segs: &[TextSeg], ctx: &mut BandLayoutCtx<'_>) {
    if segs.is_empty() {
        return;
    }
    let mut paras = build_flow_paragraphs(segs, ctx.col_x0, ctx.col_x1, ctx.page_w, false);
    attach_divider_rules(&mut paras, ctx.hlines, ctx.used_hlines, ctx.min_rule_width);
    let items = paras.into_iter().map(PageItem::Para);
    if let Some(PageSection::Flow(existing)) = sections.last_mut() {
        existing.extend(items);
    } else {
        sections.push(PageSection::Flow(items.collect()));
    }
}

fn try_emit_column_run(
    rows: &[VisualRow],
    col_bands: &[(f32, f32)],
    ctx: &mut BandLayoutCtx<'_>,
    sections: &mut Vec<PageSection>,
) {
    if rows.is_empty() {
        return;
    }
    let k = col_bands.len();
    let row_cols: Vec<Vec<(usize, &VisualChunk)>> = rows
        .iter()
        .map(|r| {
            r.chunks
                .iter()
                .filter_map(|ch| assign_chunk_to_column(ch, col_bands).map(|ci| (ci, ch)))
                .collect()
        })
        .collect();

    // Trim leading single-column rows that sit above the multi-column start with a clear gap or
    // larger heading size (e.g., a short left-aligned title above two columns).
    let mut start = 0usize;
    while start < rows.len() {
        let cols_in_row = &row_cols[start];
        let is_single_col = cols_in_row.len() == 1;
        let next_multi = rows[start + 1..]
            .iter()
            .zip(&row_cols[start + 1..])
            .find(|(_, rc)| rc.len() >= 2);
        if is_single_col
            && let Some((nm_row, _)) = next_multi
            && rows[start].y1 < nm_row.y0
        {
            let gap = nm_row.y0 - rows[start].y1;
            let bigger = rows[start].size_pt > nm_row.size_pt + 1.5;
            if gap > rows[start].size_pt * 1.8 || bigger {
                start += 1;
                continue;
            }
        }
        break;
    }

    // Trim trailing single-column rows separated by a large vertical gap below all columns.
    let mut end = rows.len();
    while end > start {
        let last_idx = end - 1;
        if row_cols[last_idx].len() == 1 && last_idx > start {
            let gap = rows[last_idx].y0 - rows[last_idx - 1].y1;
            if gap > 32.0 {
                end -= 1;
                continue;
            }
        }
        break;
    }

    let emit_rows_as_flow =
        |slice: &[VisualRow], ctx: &mut BandLayoutCtx<'_>, sections: &mut Vec<PageSection>| {
            let flat: Vec<TextSeg> = slice
                .iter()
                .flat_map(|r| r.chunks.iter().flat_map(|c| c.segs.iter().cloned()))
                .collect();
            push_flow_paras(sections, &flat, ctx);
        };

    if start > 0 {
        emit_rows_as_flow(&rows[..start], ctx, sections);
    }

    let core = &rows[start..end];
    let core_cols = &row_cols[start..end];
    let mut col_line_counts = vec![0usize; k];
    let mut col_min_y = vec![f32::INFINITY; k];
    let mut col_max_y = vec![f32::NEG_INFINITY; k];
    let mut col_segs: Vec<Vec<TextSeg>> = vec![Vec::new(); k];

    for (r, rc) in core.iter().zip(core_cols) {
        let mut seen_in_row = vec![false; k];
        for &(ci, ch) in rc {
            seen_in_row[ci] = true;
            col_min_y[ci] = col_min_y[ci].min(r.y0);
            col_max_y[ci] = col_max_y[ci].max(r.y1);
            col_segs[ci].extend(ch.segs.iter().cloned());
        }
        for ci in 0..k {
            if seen_in_row[ci] {
                col_line_counts[ci] += 1;
            }
        }
    }

    let min_lines = col_line_counts.iter().copied().min().unwrap_or(0);
    let max_lines = col_line_counts.iter().copied().max().unwrap_or(0);
    let total_chars: usize = col_segs
        .iter()
        .flat_map(|cs| cs.iter())
        .map(|s| s.plain.chars().count())
        .sum();
    let total_segs: usize = col_segs.iter().map(Vec::len).sum();
    let avg_chars = total_chars.checked_div(total_segs).unwrap_or(0);
    let vertical_overlap_ok = (0..k - 1).all(|c| {
        col_min_y[c].is_finite()
            && col_min_y[c + 1].is_finite()
            && col_min_y[c] < col_max_y[c + 1]
            && col_min_y[c + 1] < col_max_y[c]
    });

    let valid_multi_col = min_lines >= 2
        && (max_lines >= 3 || avg_chars >= 20)
        && vertical_overlap_ok
        && col_segs.iter().all(|cs| !cs.is_empty());

    if valid_multi_col {
        let body_w = (ctx.col_x1 - ctx.col_x0).max(120.0);
        let raw_gutters: Vec<f32> = col_bands
            .windows(2)
            .map(|w| (w[1].0 - w[0].1).clamp(12.0, body_w * 0.25))
            .collect();
        let total_gutters: f32 = raw_gutters.iter().sum();
        let avail_for_cols = (body_w - total_gutters).max(36.0 * (k as f32));
        let raw_widths: Vec<f32> = col_bands
            .iter()
            .map(|&(x0, x1)| (x1 - x0).max(36.0))
            .collect();
        let raw_w_sum: f32 = raw_widths.iter().sum();
        let col_widths_pt: Vec<f32> = raw_widths
            .iter()
            .map(|&w| (w / raw_w_sum * avail_for_cols).max(36.0))
            .collect();

        let columns: Vec<Vec<ParaDoc>> = col_segs
            .into_iter()
            .enumerate()
            .map(|(ci, segs)| {
                let (cx0, cx1) = col_bands[ci];
                build_flow_paragraphs(&segs, cx0, cx1.max(cx0 + 40.0), ctx.page_w, false)
            })
            .collect();

        sections.push(PageSection::Columns {
            col_widths_pt,
            gutters_pt: raw_gutters,
            columns,
        });
    } else {
        emit_rows_as_flow(core, ctx, sections);
    }

    if end < rows.len() {
        emit_rows_as_flow(&rows[end..], ctx, sections);
    }
}

fn segment_text_band(
    segs: Vec<TextSeg>,
    ctx: &mut BandLayoutCtx<'_>,
    sections: &mut Vec<PageSection>,
) {
    if segs.is_empty() {
        return;
    }
    if segs.iter().any(|s| s.vertical) {
        push_flow_paras(sections, &segs, ctx);
        return;
    }

    let content_w = (ctx.col_x1 - ctx.col_x0).max(40.0);
    let rows = build_visual_rows(segs);

    // Split rows into sub-slices at full-width horizontal divider rules or clearly full-width
    // single-chunk lines (> 70% of content width) so distinct regions (e.g., 2-col and 3-col,
    // or full-width title/conclusion) are analyzed independently.
    let mut rule_ys: Vec<f32> = ctx
        .hlines
        .iter()
        .filter(|h| (h.x1 - h.x0) >= content_w * 0.45)
        .map(|h| h.y)
        .collect();
    rule_ys.sort_by(f32::total_cmp);

    let mut slices: Vec<(bool, Vec<VisualRow>)> = Vec::new(); // (is_forced_full_width, rows)
    let mut cur: Vec<VisualRow> = Vec::new();
    for row in rows {
        let is_wide_single =
            row.chunks.len() == 1 && (row.chunks[0].x1 - row.chunks[0].x0) > content_w * 0.70;
        let separated_by_rule = cur.last().is_some_and(|prev| {
            rule_ys
                .iter()
                .any(|&ry| ry >= prev.y1 - 2.0 && ry <= row.y0 + 2.0)
        });
        if is_wide_single {
            if !cur.is_empty() {
                slices.push((false, std::mem::take(&mut cur)));
            }
            if let Some((true, prev_full)) = slices.last_mut()
                && !separated_by_rule
            {
                prev_full.push(row);
            } else {
                slices.push((true, vec![row]));
            }
        } else {
            if separated_by_rule && !cur.is_empty() {
                slices.push((false, std::mem::take(&mut cur)));
            }
            cur.push(row);
        }
    }
    if !cur.is_empty() {
        slices.push((false, cur));
    }

    // Text without columns flows on from slice to slice up to a rule: a paragraph, or an item of a
    // list, has wide lines and a narrow last one.
    let mut flow: Vec<TextSeg> = Vec::new();
    for (forced_full, slice) in slices {
        let col_bands = if forced_full {
            None
        } else {
            find_column_bands(&slice, ctx.page_w)
        };
        let Some(col_bands) = col_bands else {
            let below_rule = flow.last().zip(slice.first()).is_some_and(|(last, row)| {
                rule_ys
                    .iter()
                    .any(|&ry| ry >= last.y1 - 2.0 && ry <= row.y0 + 2.0)
            });
            if below_rule {
                push_flow_paras(sections, &flow, ctx);
                flow.clear();
            }
            flow.extend(
                slice
                    .into_iter()
                    .flat_map(|r| r.chunks.into_iter().flat_map(|c| c.segs)),
            );
            continue;
        };
        push_flow_paras(sections, &flow, ctx);
        flow.clear();

        // Partition the slice into alternating full-width rows (rows with any chunk straddling a
        // gutter) and column-compatible runs.
        let mut full_acc: Vec<VisualRow> = Vec::new();
        let mut col_acc: Vec<VisualRow> = Vec::new();

        for row in slice {
            let fits_cols = row
                .chunks
                .iter()
                .all(|ch| assign_chunk_to_column(ch, &col_bands).is_some());
            if fits_cols {
                if !full_acc.is_empty() {
                    let flat: Vec<TextSeg> = full_acc
                        .drain(..)
                        .flat_map(|r| r.chunks.into_iter().flat_map(|c| c.segs))
                        .collect();
                    push_flow_paras(sections, &flat, ctx);
                }
                col_acc.push(row);
            } else {
                if !col_acc.is_empty() {
                    try_emit_column_run(&col_acc, &col_bands, ctx, sections);
                    col_acc.clear();
                }
                full_acc.push(row);
            }
        }
        if !full_acc.is_empty() {
            let flat: Vec<TextSeg> = full_acc
                .into_iter()
                .flat_map(|r| r.chunks.into_iter().flat_map(|c| c.segs))
                .collect();
            push_flow_paras(sections, &flat, ctx);
        }
        if !col_acc.is_empty() {
            try_emit_column_run(&col_acc, &col_bands, ctx, sections);
        }
    }
    push_flow_paras(sections, &flow, ctx);
}

/// The text of the band under a picture that stands beside it.
struct TextBeside {
    /// The text is on the right of the picture.
    on_left: bool,
    /// Whether each line of the band is beside the picture.
    lines: Vec<bool>,
}

/// Finds the text beside `img` among the lines of its `band`, which are beside and below it.
/// Nothing if it is not sure what belongs to what: text on both sides or on the picture itself, no
/// room for it in Word, vertical writing, or text in columns above or below, where what is beside
/// the picture may be the next column.
fn find_text_beside(
    img: &ImgItem,
    band: &[TextSeg],
    above: &[TextSeg],
    (col_x0, col_x1): (f32, f32),
    page_w: f32,
) -> Option<TextBeside> {
    if img.x1 - img.x0 < MIN_FLOATING_PT || img.y1 - img.y0 < MIN_FLOATING_PT {
        return None;
    }
    let lines: Vec<bool> = band
        .iter()
        .map(|seg| (img.y0..=img.y1).contains(&seg.center_y()))
        .collect();
    let beside = || {
        band.iter()
            .zip(&lines)
            .filter(|(_, beside)| **beside)
            .map(|(seg, _)| seg)
    };
    beside().next()?;
    if beside().any(|seg| seg.vertical) {
        return None;
    }
    let text_x0 = beside().map(|seg| seg.x0).fold(f32::INFINITY, f32::min);
    let text_x1 = beside().map(|seg| seg.x1).fold(f32::NEG_INFINITY, f32::max);
    let (on_left, room) = if text_x0 >= img.x1 - 2.0 {
        (true, col_x1 - text_x0)
    } else if text_x1 <= img.x0 + 2.0 {
        (false, img.x0 - col_x0)
    } else {
        return None;
    };
    let in_columns =
        |segs: &[TextSeg]| find_column_bands(&build_visual_rows(segs.to_vec()), page_w).is_some();
    if room < MIN_BESIDE_PT || in_columns(band) || in_columns(above) {
        return None;
    }
    Some(TextBeside { on_left, lines })
}

/// The paragraphs beside the picture `img`, the first of them with the picture, and the lines of
/// `band` that are left for below it.
fn float_picture(
    img: ImgItem,
    band: Vec<TextSeg>,
    beside: &TextBeside,
    ctx: &mut BandLayoutCtx<'_>,
) -> (Vec<PageItem>, Vec<TextSeg>) {
    let (col_x0, col_x1, page_w) = (ctx.col_x0, ctx.col_x1, ctx.page_w);
    let (mut text, mut below) = (Vec::new(), Vec::new());
    for (seg, &is_beside) in band.into_iter().zip(&beside.lines) {
        if is_beside { &mut text } else { &mut below }.push(seg);
    }
    let mut text = merge_same_line(&text);
    let text_x0 = text
        .iter()
        .map(|line| line.x0)
        .fold(f32::INFINITY, f32::min);
    let text_x1 = text
        .iter()
        .map(|line| line.x1)
        .fold(f32::NEG_INFINITY, f32::max);
    let place = FloatingPlace {
        on_left: beside.on_left,
        x: img.x0 - col_x0,
        y: (img.y0
            - text
                .iter()
                .map(|line| line.y0)
                .fold(f32::INFINITY, f32::min))
        .max(MIN_BELOW_PARAGRAPH_TOP_PT),
        gap: if beside.on_left {
            text_x0 - img.x1
        } else {
            (img.x0 - text_x1).min(9.0)
        },
    };
    let (room_x0, room_x1) = if beside.on_left {
        (text_x0, col_x1)
    } else {
        (col_x0, img.x0 - place.gap.max(0.0))
    };

    // Lines below the picture that belong to the paragraph beside it: the text flows around it.
    let beside_count = text.len();
    let below = merge_same_line(&below);
    let below_x1 = below
        .iter()
        .map(|line| line.x1)
        .fold(f32::NEG_INFINITY, f32::max);
    let mut rest = below.into_iter().peekable();
    let mut around = Vec::new();
    while let Some(line) = rest.peek() {
        let prev = around
            .last()
            .or(text.last())
            .expect("text beside the picture");
        let (from, to, edge) = if around.is_empty() {
            (room_x0, room_x1, text_x1)
        } else {
            (col_x0, col_x1, below_x1)
        };
        let near = line.size_pt * 0.9;
        let goes_on = follows(prev, line)
            && !is_item(line)
            && prev.x1 >= from + (to - from) * 0.65
            && !prev.has_room_for(line, edge)
            && ((line.x0 - col_x0).abs() <= near || (line.x0 - text_x0).abs() <= near);
        if !goes_on {
            break;
        }
        around.extend(rest.next());
    }

    let height = img.y1 - img.y0;
    let size = text.last().map_or(11.0, |line| line.size_pt);
    let mut paras = if around.is_empty() {
        build_flow_paragraphs(&text, room_x0, room_x1, page_w, false)
    } else {
        // As if the picture were not there: the lines beside it as wide as those below it.
        for line in &mut text {
            line.move_ends(
                if beside.on_left {
                    col_x0 - room_x0
                } else {
                    0.0
                },
                if beside.on_left {
                    0.0
                } else {
                    // The picture may stick out of the text.
                    let ends = if below_x1 > text_x1 { below_x1 } else { col_x1 };
                    ends - text_x1
                },
            );
        }
        for line in &mut around {
            if beside.on_left && line.x0 > col_x0 + line.size_pt * 0.9 {
                line.move_ends(col_x0 - room_x0, 0.0);
            }
        }
        text.append(&mut around);
        build_flow_paragraphs(&text, col_x0, col_x1, page_w, false)
    };
    attach_divider_rules(&mut paras, ctx.hlines, ctx.used_hlines, ctx.min_rule_width);
    // What follows starts below the picture, unless the text already gets there in Word.
    let gets_there = text.len() > beside_count
        && text.len() as f32 * size * WORD_LINE_HEIGHT > height + size * WORD_LINE_HEIGHT;
    if !gets_there && let Some(last) = paras.last_mut() {
        last.clear_after = true;
    }

    let mut paras = paras.into_iter();
    let first = paras.next().unwrap_or_else(ParaDoc::empty);
    let items = std::iter::once(PageItem::Floating(img, place, first))
        .chain(paras.map(PageItem::Para))
        .collect();
    (items, rest.collect())
}

/// Attempts to render one page with layout reconstruction (paragraphs, tables, and multi-column
/// sections). Returns `Ok(None)` when the page exceeds complexity limits or cannot be reconstructed
/// cleanly, signalling the caller to fall back to the plain paragraph path.
pub(super) fn render_page(
    page: &Page,
    width_pt: f32,
    height_pt: f32,
    pictures: &mut Pictures,
    numbering: &mut Numbering,
    body_bytes_so_far: usize,
    meta: &PageSectionMeta<'_>,
) -> Result<Option<RenderedPage>, EngineError> {
    let raw = extract_page_raw(page, width_pt, height_pt, pictures, Purpose::Word)?;
    let Some(mut raw) = raw else {
        return Ok(None);
    };

    // Strip exact segments and divider rules promoted to `header*.xml` / `footer*.xml` in Pass 1.
    if !meta.strip_segs.is_empty() {
        let mut target_used = vec![false; meta.strip_segs.len()];
        raw.segs.retain(|seg| {
            for (ti, target) in meta.strip_segs.iter().enumerate() {
                if !target_used[ti]
                    && seg.plain == target.plain
                    && (seg.x0 - target.x0).abs() <= 1.5
                    && (seg.y0 - target.y0).abs() <= 1.5
                {
                    target_used[ti] = true;
                    return false;
                }
            }
            true
        });
    }
    if let Some(ry) = meta.strip_top_rule_y {
        let min_w = width_pt * 0.40;
        strip_rule(&mut raw, ry, min_w);
    }
    if let Some(ry) = meta.strip_bot_rule_y {
        let min_w = width_pt * 0.40;
        strip_rule(&mut raw, ry, min_w);
    }

    limit_lines(&mut raw);
    let tables = match find_tables(&mut raw, Purpose::Word) {
        Ok(tables) => tables,
        Err(LayoutLimitExceeded) => return Ok(None),
    };

    let margins = infer_page_margins(&raw, &tables);
    let col_x0 = margins.0;
    let col_x1 = (width_pt - margins.1).max(col_x0 + 40.0);
    let content_w = (col_x1 - col_x0).max(36.0);

    // Order tables and inline images top-to-bottom as fixed vertical anchors, then group the
    // remaining text segments into vertical bands around them so paragraphs and columns never
    // merge across a table or picture.
    enum Anchor {
        Table(TableDoc),
        Image(ImgItem),
    }
    impl Anchor {
        fn y0(&self) -> f32 {
            match self {
                Self::Table(t) => t.bounds.y0,
                Self::Image(i) => i.y0,
            }
        }
        fn y1(&self) -> f32 {
            match self {
                Self::Table(t) => t.bounds.y1,
                Self::Image(i) => i.y1,
            }
        }
    }

    let mut anchors: Vec<Anchor> = Vec::with_capacity(tables.len() + raw.imgs.len());
    for t in tables {
        anchors.push(Anchor::Table(t));
    }
    for im in raw.imgs.drain(..) {
        anchors.push(Anchor::Image(im));
    }
    anchors.sort_by(|a, b| a.y0().total_cmp(&b.y0()));

    let mut seg_bands: Vec<Vec<TextSeg>> = vec![Vec::new(); anchors.len() + 1];
    let heights = reading_heights(&raw.segs);
    for (seg, cy) in raw.segs.drain(..).zip(heights) {
        let mut target_band = anchors.len();
        for (idx, anchor) in anchors.iter().enumerate() {
            if cy < anchor.y0() {
                target_band = idx;
                break;
            }
            if cy <= anchor.y1() {
                target_band = idx + 1;
                break;
            }
        }
        seg_bands[target_band].push(seg);
    }

    // The pictures with text beside them, and nothing else at their height.
    let mut beside: Vec<Option<TextBeside>> = anchors
        .iter()
        .enumerate()
        .map(|(idx, anchor)| {
            let Anchor::Image(img) = anchor else {
                return None;
            };
            let alone = anchors.iter().enumerate().all(|(other_idx, other)| {
                other_idx == idx || other.y1() <= img.y0 + 2.0 || other.y0() >= img.y1 - 2.0
            });
            alone
                .then(|| {
                    find_text_beside(
                        img,
                        &seg_bands[idx + 1],
                        &seg_bands[idx],
                        (col_x0, col_x1),
                        width_pt,
                    )
                })
                .flatten()
        })
        .collect();
    if beside.iter().flatten().count() > MAX_FLOATING_PICTURES {
        beside.fill_with(|| None);
    }

    let mut used_hlines = vec![false; raw.hlines.len()];
    let mut band_ctx = BandLayoutCtx {
        col_x0,
        col_x1,
        page_w: width_pt,
        hlines: &raw.hlines,
        used_hlines: &mut used_hlines,
        min_rule_width: content_w * 0.4,
    };
    let mut sections: Vec<PageSection> = Vec::new();
    let mut band_iter = seg_bands.into_iter();

    if let Some(first_band) = band_iter.next()
        && !first_band.is_empty()
    {
        segment_text_band(first_band, &mut band_ctx, &mut sections);
    }

    for ((anchor, mut band), beside) in anchors.into_iter().zip(band_iter).zip(beside) {
        let items = match (anchor, beside) {
            (Anchor::Table(t), _) => vec![PageItem::Table(t)],
            (Anchor::Image(im), None) => vec![PageItem::Image(im)],
            (Anchor::Image(im), Some(beside)) => {
                let (items, below) = float_picture(im, band, &beside, &mut band_ctx);
                band = below;
                items
            }
        };
        if let Some(PageSection::Flow(existing)) = sections.last_mut() {
            existing.extend(items);
        } else {
            sections.push(PageSection::Flow(items));
        }
        if !band.is_empty() {
            segment_text_band(band, &mut band_ctx, &mut sections);
        }
    }

    if sections.is_empty() {
        sections.push(PageSection::Flow(vec![PageItem::Para(ParaDoc::empty())]));
    }

    let room = vertical::Room {
        width: width_pt,
        height: height_pt,
        x0: col_x0,
        x1: col_x1,
        top: margins.2,
        bottom: margins.3,
    };
    let standing_margins = vertical::stand_up(&mut sections, &room);
    let margins = standing_margins.unwrap_or(margins);

    let mut page_xml = String::new();
    let sect_count = sections.len();
    for (s_idx, section) in sections.into_iter().enumerate() {
        let is_last_sect_on_page = s_idx + 1 == sect_count;
        let ends_doc = meta.is_last_page && is_last_sect_on_page;
        let sect_type = if s_idx > 0 {
            Some("continuous")
        } else if !meta.is_first_page {
            Some("nextPage")
        } else {
            None
        };
        // Only the first section of a page may carry `w:pgNumType w:start`.
        let pg_num_start = (s_idx == 0).then_some(meta.pg_num_start).flatten();

        match section {
            PageSection::Flow(mut items) => {
                // Word requires a paragraph after a trailing table (and for an empty section) so
                // the section break or body sectPr has a valid anchor.
                match items.last() {
                    None | Some(PageItem::Table(_)) => {
                        items.push(PageItem::Para(ParaDoc::empty()));
                    }
                    Some(PageItem::Standing(_)) => {
                        items.push(PageItem::Para(ParaDoc::spacer(0)));
                    }
                    _ => {}
                }
                let sect_xml = render_sect_pr(SectPrSpec {
                    width: width_pt,
                    height: height_pt,
                    margins,
                    sect_type,
                    cols: None,
                    hdr_rid: meta.hdr_rid,
                    ftr_rid: meta.ftr_rid,
                    pg_num_start,
                    vertical: standing_margins.is_some(),
                });
                let last_idx = items.len() - 1;
                for (idx, item) in items.into_iter().enumerate() {
                    let attach = (!ends_doc && idx == last_idx).then_some(sect_xml.as_str());
                    match item {
                        PageItem::Para(p) => {
                            write_para(&p, None, attach, numbering, &mut page_xml);
                        }
                        PageItem::Table(t) => write_table(&t, numbering, &mut page_xml),
                        PageItem::Standing(block) => block.write(numbering, &mut page_xml),
                        PageItem::Floating(im, place, p) => {
                            let run =
                                floating_picture_run(im, place, pictures, meta.image_rid_base);
                            write_para(&p, Some(&run), attach, numbering, &mut page_xml);
                        }
                        PageItem::Image(im) => {
                            write_inline_picture(
                                im,
                                content_w,
                                pictures,
                                meta.image_rid_base,
                                attach,
                                &mut page_xml,
                            );
                        }
                    }
                    if body_bytes_so_far.saturating_add(page_xml.len()) > MAX_DOCX_BYTES {
                        return Err(EngineError::OutputTooLarge);
                    }
                }
                if ends_doc {
                    page_xml.push_str(&sect_xml);
                }
            }
            PageSection::Columns {
                col_widths_pt,
                gutters_pt,
                mut columns,
            } => {
                let sect_xml = render_sect_pr(SectPrSpec {
                    width: width_pt,
                    height: height_pt,
                    margins,
                    sect_type,
                    cols: Some((&col_widths_pt, &gutters_pt)),
                    hdr_rid: meta.hdr_rid,
                    ftr_rid: meta.ftr_rid,
                    pg_num_start,
                    vertical: false,
                });
                let col_count = columns.len();
                for (c_idx, col_paras) in columns.iter_mut().enumerate() {
                    if col_paras.is_empty() {
                        col_paras.push(ParaDoc::empty());
                    }
                    if c_idx + 1 < col_count
                        && let Some(last_p) = col_paras.last_mut()
                    {
                        last_p.col_break_after = true;
                    }
                }
                for (c_idx, col_paras) in columns.into_iter().enumerate() {
                    let is_last_col = c_idx + 1 == col_count;
                    let last_p_idx = col_paras.len() - 1;
                    for (p_idx, p) in col_paras.into_iter().enumerate() {
                        let attach = (is_last_col && !ends_doc && p_idx == last_p_idx)
                            .then_some(sect_xml.as_str());
                        write_para(&p, None, attach, numbering, &mut page_xml);
                        if body_bytes_so_far.saturating_add(page_xml.len()) > MAX_DOCX_BYTES {
                            return Err(EngineError::OutputTooLarge);
                        }
                    }
                }
                if ends_doc {
                    page_xml.push_str(&sect_xml);
                }
            }
        }
    }

    Ok(Some(RenderedPage {
        xml: page_xml,
        side_margins: (margins.0, margins.1),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line of 10 points that ends at `x1`, its letters 5 points wide, Chinese ones 10.
    fn line(x1: f32, text: &str, bold: bool) -> TextSeg {
        let width = |text: &str| -> f32 {
            text.chars()
                .map(|c| if is_wide(c) { 10.0 } else { 5.0 })
                .sum()
        };
        let x0 = x1 - width(text);
        let style = Style {
            family: super::super::Family::Sans,
            bold,
            italic: false,
            underline: false,
            strike: false,
            color: 0,
            half_points: 20,
        };
        TextSeg {
            x0,
            y0: 0.0,
            x1,
            y1: 10.0,
            baseline_y: 8.0,
            size_pt: 10.0,
            vertical: false,
            spans: vec![StyledSpan {
                style,
                text: text.to_owned(),
            }],
            plain: text.to_owned(),
            first_gap: text.split_once(' ').map(|(word, _)| {
                let end = x0 + width(word);
                (end, end + 5.0)
            }),
            limit: f32::INFINITY,
            doubtful: false,
        }
    }

    /// Which lines of the block end a paragraph.
    fn ended(block: &[(f32, &str)]) -> Vec<bool> {
        let lines: Vec<TextSeg> = block
            .iter()
            .map(|&(x1, text)| line(x1, text, false))
            .collect();
        let mut ended = vec![false; lines.len()];
        mark_ended(&lines, &mut ended);
        ended
    }

    #[test]
    fn a_line_ends_its_paragraph_if_the_next_word_would_have_fitted_with_room_to_spare() {
        // The edge is at 500; the word and two sizes of the letters are the room it takes.
        for (next, last) in [("Next one", 460.0), ("次の段落", 470.0), ("PDF檔案", 465.0)] {
            let block = |x1| ended(&[(500.0, "A full line"), (x1, "The last one."), (500.0, next)]);
            assert_eq!(block(last), [false, true, false], "{next}");
            assert_eq!(block(last + 1.0), [false, false, false], "{next}");
        }
        for (line, next) in [
            // A word broken in two, and a sentence that goes on.
            ("in Schleswig-", "Holstein"),
            ("in Schleswig\u{2010}", "Holstein"),
            ("in Schleswig\u{AD}", "Holstein"),
            ("at its end and", "it still goes on"),
        ] {
            let block = [(500.0, "A full line"), (300.0, line), (500.0, next)];
            assert_eq!(ended(&block), [false; 3], "{line}");
        }
    }

    #[test]
    fn the_edge_is_where_the_lines_of_the_block_end() {
        // One line that sticks out of justified text does not make the others short.
        let full = (500.0, "A full line");
        let out = (580.0, "A line that sticks out");
        assert_eq!(
            ended(&[full, out, full, full, (300.0, "The end.")]),
            [false; 5]
        );
        // Three short lines that end alike are not the edge of a block of ragged lines.
        let ragged = [500.0, 480.0, 470.0, 400.0, 400.0, 400.0, 390.0, 500.0];
        let ragged: Vec<(f32, &str)> = ragged.into_iter().map(|x1| (x1, "A line")).collect();
        assert!(ended(&ragged)[3]);
    }

    #[test]
    fn lines_that_end_alike_are_full_though_others_of_the_block_go_further() {
        // Text of 200 points beside something the page does not tell of, and then below it.
        let beside = |last: f32| {
            [
                (200.0, "這一行文字寫到旁邊那張圖的左邊"),
                (190.0, "這一行文字也是這樣，但是第三行"),
                (last, "這是這一段最後的一行文字在這裡結束。"),
                (200.0, "下一段的第一行也寫到圖的左邊"),
                (200.0, "這是最後一行還在圖的旁邊的文字"),
                (500.0, "圖下面的行"),
                (500.0, "圖下面的行"),
            ]
        };
        assert_eq!(ended(&beside(190.0)), [false; 7]);
        // The end of a paragraph is still one there.
        let mut third = [false; 7];
        third[2] = true;
        assert_eq!(ended(&beside(150.0)), third);
        // Two lines are too few to tell, and short ones are an address.
        let full = (500.0, "A full line");
        assert_eq!(
            ended(&[
                (200.0, "Two lines of a list that"),
                (200.0, "End alike and are no text"),
                full
            ]),
            [true, true, false]
        );
        assert_eq!(
            ended(&[
                (100.0, "Jane Smith"),
                (95.0, "Mill Lane"),
                (85.0, "Oxford"),
                full
            ]),
            [true, true, true, false]
        );
    }

    #[test]
    fn the_first_word_is_as_wide_as_what_must_stay_on_one_line() {
        // The letters are 5 points wide, Chinese ones and their marks 10.
        for (text, width) in [
            ("中文", 10.0),
            ("Word and more", 20.0),
            ("PDF檔案", 15.0),
            ("（JavaScript）此", 70.0),
            ("「Kubernetes」此", 70.0),
            ("（Adobe Acrobat）此", 35.0),
            ("「中文」", 20.0),
            ("字，然後", 20.0),
            ("字」。然後", 30.0),
            ("“中文”", 15.0),
        ] {
            let word = line(500.0, text, false).first_word_width();
            assert!((word - width).abs() < 0.1, "{text}: {word}");
        }
    }

    #[test]
    fn what_stands_on_the_right_of_a_line_limits_it() {
        let rect = |x0: f32, y0: f32, y1: f32| BgRect {
            x0,
            y0,
            x1: x0 + 50.0,
            y1,
            fill_rgb: 0,
        };
        // The line is from 0 to 10 points down and ends at 200.
        let limit = |img: Option<f32>, vline: Option<f32>, bg_rects: Vec<BgRect>| {
            let mut page = RawPage {
                width_pt: 612.0,
                height_pt: 792.0,
                segs: vec![line(200.0, "A line", false)],
                imgs: img
                    .map(|x0| ImgItem {
                        x0,
                        y0: 0.0,
                        x1: x0 + 50.0,
                        y1: 90.0,
                        png_bytes: Vec::new(),
                    })
                    .into_iter()
                    .collect(),
                hlines: Vec::new(),
                vlines: vline
                    .map(|x| VSeg {
                        x,
                        y0: 0.0,
                        y1: 90.0,
                        width_pt: 1.0,
                        color: 0,
                    })
                    .into_iter()
                    .collect(),
                bg_rects,
            };
            limit_lines(&mut page);
            page.segs[0].limit
        };
        assert_eq!(limit(Some(400.0), None, vec![]), 400.0);
        assert_eq!(limit(Some(400.0), Some(300.0), vec![]), 300.0);
        assert_eq!(limit(None, None, vec![rect(250.0, 5.0, 90.0)]), 250.0);
        // On the left, and further down.
        let others = vec![rect(100.0, 0.0, 90.0), rect(250.0, 20.0, 90.0)];
        assert_eq!(limit(None, None, others), f32::INFINITY);
    }

    #[test]
    fn a_bold_line_that_ends_there_is_a_heading_also_under_a_full_line() {
        let block = |heading: f32| {
            let lines = [
                line(500.0, "A full line", false),
                line(heading, "Methods", true),
                line(500.0, "A full line", false),
            ];
            let mut ended = vec![false; 3];
            mark_ended(&lines, &mut ended);
            ended
        };
        assert_eq!(block(200.0), [true, true, false]);
        // A sentence with a whole line of bold letters goes on.
        assert_eq!(block(490.0), [false, false, false]);
    }
}
