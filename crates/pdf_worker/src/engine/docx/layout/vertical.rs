//! Vertical writing that is vertical in Word, too (#949): from top to bottom, the lines from right
//! to left.
//!
//! - A page of nothing but one row of vertical lines is a section of vertical writing
//!   (`w:textDirection` in `w:sectPr`). Its headers and footers stay horizontal, and text that is
//!   added goes on on the next page.
//! - A row of vertical lines on any other page is a table of one cell without borders whose text is
//!   vertical. Word cannot change the direction in the middle of a page any other way, and it hides
//!   what a cell of vertical text has no room for, whatever the height rule of the row says. So a
//!   row is written like that only if its text surely fits; otherwise its paragraphs stay
//!   horizontal, as in #879. No letter may be out of sight.

use super::{
    BorderEdge, Numbering, PageItem, PageSection, ParaDoc, StyledSpan, TableCell, TableDoc,
    TextSeg, is_wide, write_edge, write_para,
};
use std::fmt::Write as _;

/// How far the lines stand from one another if the page does not show it, in sizes of the letters,
/// and the least that shows the letters whole.
const DEFAULT_PITCH: f32 = 1.5;
const LEAST_PITCH: f32 = 1.15;
/// Lines further apart than this are paragraphs with room between them, in sizes of the letters.
const MAX_PITCH: f32 = 2.2;
/// The room behind the longest line, in sizes of the letters: enough for what is rounded, too
/// little for one more letter.
const END_ROOM: f32 = 0.4;
/// An indent is at least this much, in sizes of the letters.
const LEAST_INDENT: f32 = 0.6;
/// A single line that begins at most this far below the others is indented like the first line of a
/// paragraph; further below, the whole paragraph is.
const MAX_FIRST_INDENT: f32 = 2.6;
/// The least that vertical writing keeps from the edges of the page, in points.
const PAGE_EDGE_PT: f32 = 14.0;
/// The longest side of a page or a row in Word, in points. A larger page is made smaller, so what
/// fits there is not known.
const MAX_SIDE_PT: f32 = 1584.0;
/// The direction of the text in a section (`w:sectPr`): from top to bottom, the lines from right to
/// left.
pub(super) const SECTION_DIRECTION: &str = "<w:textDirection w:val=\"tbRl\"/>";
/// The same in a cell (`w:tcPr`), where `tbRl` would lay every letter on its side.
pub(super) const CELL_DIRECTION: &str = "<w:textDirection w:val=\"tbRlV\"/>";
/// Before the spacing of a vertical paragraph (`w:pPr`): without the room that Word adds between
/// Chinese and Latin letters or numbers by itself, which the lines on the page do not show.
pub(super) const NO_AUTOMATIC_SPACE: &str =
    "<w:autoSpaceDE w:val=\"0\"/><w:autoSpaceDN w:val=\"0\"/>";
/// What a cell is larger than its text needs in both directions, in points. Word counts in
/// twentieths of a point.
const ROUNDING_PT: f32 = 0.5;
/// The cell margins of `write_table`, both sides together, in points.
const CELL_MARGINS_PT: (f32, f32) = (10.0, 6.0);
/// The paragraph Word needs after a table, in points.
const PARAGRAPH_AFTER_PT: f32 = 16.0;
/// How high a horizontal line is in Word, in sizes of its letters. Those of Microsoft JhengHei can be a
/// little higher; `PARAGRAPH_AFTER_PT` has room for that.
const LINE_HEIGHT: f32 = 1.4;
/// The room below the paragraph of a picture, in points.
const PICTURE_AFTER_PT: f32 = 10.0;
/// The empty paragraph between two tables, in points (`ParaDoc::spacer`).
const SPACER_PT: f32 = 1.0;
/// How much higher than the text on the page a cell of a table may become so that all of it fits.
const MAX_CELL_GROWTH: f32 = 1.25;
/// The most room kept between what stands above one another, in points.
const MAX_GAP_PT: f32 = 30.0;

/// The room of a page, in points.
#[derive(Clone, Copy)]
pub(super) struct Room {
    pub(super) width: f32,
    pub(super) height: f32,
    /// Where the text begins and ends from left to right.
    pub(super) x0: f32,
    pub(super) x1: f32,
    /// The margins above and below.
    pub(super) top: f32,
    pub(super) bottom: f32,
}

/// The vertical lines of a paragraph, from right to left.
#[derive(Clone)]
pub(super) struct Standing {
    lines: Vec<StandingLine>,
    /// The size of the letters in Word, which counts in half points, and how much that is of theirs
    /// on the page.
    size: f32,
    scale: f32,
    pieces: Vec<Piece>,
    longest_letter: f32,
}

/// Letters that Word may keep on one line.
#[derive(Clone)]
struct Piece {
    /// The most they take up along the line.
    length: f32,
    /// Whether they are one word, which Word parts at any letter, but only where a line is full.
    one_word: bool,
}

#[derive(Clone, Copy)]
struct StandingLine {
    center_x: f32,
    y0: f32,
    y1: f32,
}

impl Standing {
    /// The lines of a paragraph with the text `spans` if they are vertical.
    pub(super) fn of(lines: &[TextSeg], spans: &[StyledSpan]) -> Option<Self> {
        if lines.is_empty() || !lines.iter().all(|line| line.vertical) {
            return None;
        }
        let on_page = lines.iter().map(|line| line.size_pt).fold(1.0, f32::max);
        let size_of = |span: &StyledSpan| span.style.half_points as f32 / 2.0;
        let size = spans.iter().map(size_of).fold(1.0, f32::max);

        let mut pieces: Vec<Piece> = Vec::new();
        let mut longest_letter: f32 = 0.0;
        let mut last = None;
        for span in spans {
            for c in span.text.chars() {
                let length = letter_length(c) * size_of(span);
                let one_word = c.is_ascii_alphanumeric();
                longest_letter = longest_letter.max(length);
                match pieces.last_mut() {
                    Some(piece) if last.is_some_and(|last| stay_together(last, c)) => {
                        piece.length += length;
                        piece.one_word &= one_word;
                    }
                    _ => pieces.push(Piece { length, one_word }),
                }
                last = Some(c);
            }
        }
        Some(Self {
            lines: lines
                .iter()
                .map(|line| StandingLine {
                    center_x: line.center_x(),
                    y0: line.y0,
                    y1: line.y1,
                })
                .collect(),
            size,
            scale: (size / on_page).max(1.0),
            pieces,
            longest_letter,
        })
    }

    fn first(&self) -> StandingLine {
        self.lines[0]
    }

    fn last(&self) -> StandingLine {
        self.lines[self.lines.len() - 1]
    }

    /// From one line to the next where the page shows it.
    fn pitches(&self) -> impl Iterator<Item = f32> {
        self.lines
            .windows(2)
            .map(|two| two[0].center_x - two[1].center_x)
            .filter(|&pitch| pitch > 0.0 && pitch <= self.size * MAX_PITCH)
    }

    /// The most lines Word may need for the text in a room of `height`, of which the first line
    /// gives up `first` and every line `left`. Infinite if there is no room for text at all.
    ///
    /// The lines are filled like Word fills them. As no letter is longer in Word than here, and no
    /// two letters stay together there that do not here, Word needs no more lines than this.
    fn lines_in(&self, height: f32, first: f32, left: f32) -> f32 {
        let room = height - left - ROUNDING_PT;
        if room < self.longest_letter.max(self.size) * 2.0 {
            return f32::INFINITY;
        }
        let mut lines = 1.0;
        let mut at = first;
        for piece in &self.pieces {
            if at + piece.length <= room {
                at += piece.length;
                continue;
            }
            if at > 0.0 {
                lines += 1.0;
            }
            at = piece.length;
            if piece.length > room {
                let full = (piece.length / (room - self.longest_letter)).ceil();
                // Word may part it after all, and end a line before what does not fit in it. Then two
                // lines in a row hold more than one has room for, but for a letter.
                let most = if piece.one_word {
                    full
                } else {
                    full * 2.0 - 1.0
                };
                lines += most - 1.0;
                at = room;
            }
        }
        lines
    }
}

/// The most a letter takes up along the line in the fonts of Word, in sizes of the letters. Infinite
/// for letters of which that is not known.
fn letter_length(c: char) -> f32 {
    match c {
        // Pictures among the Chinese letters.
        '\u{3030}' | '\u{303D}' | '\u{3297}' | '\u{3299}' => 1.4,
        _ if is_wide(c) => 1.0,
        'A'..='Z' | 'm' | 'w' | '@' | '%' | '&' | '\u{FB00}'..='\u{FB06}' => 1.05,
        ' '..='~' => 0.7,
        // Dashes, quotation marks and dots.
        '\u{2010}'..='\u{2027}' => 1.1,
        // Roman numerals in one letter, up to VIII.
        '\u{2100}'..='\u{218F}' => 1.9,
        '\u{00A0}'..='\u{052F}'
        | '\u{2030}'..='\u{27BF}'
        | '\u{E000}'..='\u{F8FF}'
        | '\u{1F000}'..='\u{1FAFF}' => 1.65,
        _ => f32::INFINITY,
    }
}

/// Whether Word may refuse to end a line between two letters: within a word, before a mark that
/// may not begin a line and after one that may not end one. True for some it does part.
fn stay_together(a: char, b: char) -> bool {
    let opens = |c: char| {
        matches!(
            c,
            '(' | '['
                | '{'
                | '$'
                | '£'
                | '¥'
                | '‘'
                | '“'
                | '‵'
                | '〈'
                | '《'
                | '「'
                | '『'
                | '【'
                | '〔'
                | '〖'
                | '〘'
                | '〚'
                | '〝'
                | '︵'
                | '︷'
                | '︹'
                | '︻'
                | '︽'
                | '︿'
                | '﹁'
                | '﹃'
                | '﹙'
                | '﹛'
                | '﹝'
                | '＄'
                | '（'
                | '［'
                | '｛'
                | '｢'
                | '￡'
                | '￥'
        )
    };
    // Quotation marks, dashes and dots may be either.
    let either = |c: char| {
        matches!(
            c,
            '"' | '\'' | '\u{2010}'..='\u{2015}' | '\u{2025}' | '\u{2026}'
        )
    };
    let closes = |c: char| {
        !(c.is_alphanumeric() || c.is_whitespace() || opens(c))
            || matches!(c, '々' | '〻' | 'ー' | '\u{309D}'..='\u{309F}' | '\u{30FD}'..='\u{30FF}')
            // Small letters of Japanese.
            || "ぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶ".contains(c)
            || matches!(c, '\u{31F0}'..='\u{31FF}' | '\u{FF67}'..='\u{FF70}')
    };
    // Korean has spaces between its words.
    let in_word = |c: char| {
        !(c.is_whitespace() || is_wide(c))
            || matches!(c, '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7AF}')
    };
    closes(b) || opens(a) || either(a) || b.is_whitespace() || (in_word(a) && in_word(b))
}

/// What Word counts in: twentieths of a point.
fn twentieths(points: f32) -> i64 {
    (f64::from(points) * 20.0).round().clamp(0.0, 31_680.0) as i64
}

/// `points` up to the next twentieth: how far the lines are from one another in the document.
fn rounded_up(points: f32) -> f32 {
    (points * 20.0).ceil() / 20.0
}

/// How a paragraph stands among the others of its row, in points.
struct Place {
    pitch: f32,
    before: f32,
    first: f32,
    left: f32,
}

/// The paragraphs of a row of vertical lines, from right to left.
struct Row {
    paras: Vec<(ParaDoc, Standing)>,
    places: Vec<Place>,
    top: f32,
    /// From the top to the end of the longest line, in Word.
    height: f32,
}

/// Where the topmost of vertical `paras` begins on the page, and how far down they go in Word.
fn top_and_height<'a>(paras: impl Iterator<Item = &'a Standing> + Clone) -> (f32, f32) {
    let lines = paras.clone().flat_map(|standing| &standing.lines);
    let top = lines.map(|line| line.y0).fold(f32::INFINITY, f32::min);
    let height = paras
        .flat_map(|standing| {
            standing.lines.iter().map(move |line| {
                line.y0 - top + (line.y1 - line.y0) * standing.scale + standing.size * END_ROOM
            })
        })
        .fold(0.0, f32::max);
    (top, height)
}

impl Row {
    fn new(paras: Vec<(ParaDoc, Standing)>) -> Self {
        let (top, height) = top_and_height(paras.iter().map(|(_, standing)| standing));

        let shown = median(paras.iter().flat_map(|(_, s)| s.pitches()).collect());
        let mut places: Vec<Place> = Vec::with_capacity(paras.len());
        for (at, (_, standing)) in paras.iter().enumerate() {
            let size = standing.size;
            let pitch = median(standing.pitches().collect())
                .or(shown)
                .unwrap_or(size * DEFAULT_PITCH)
                .clamp(size * LEAST_PITCH, size * MAX_PITCH);
            let pitch = rounded_up(pitch);
            let before = at.checked_sub(1).map_or(0.0, |prev| {
                let between = paras[prev].1.last().center_x - standing.first().center_x;
                (between - (places[prev].pitch + pitch) / 2.0).max(0.0)
            });
            let indent = |points: f32| {
                if points >= size * LEAST_INDENT {
                    points
                } else {
                    0.0
                }
            };
            let first = standing.first().y0 - top;
            let rest = standing.lines[1..]
                .iter()
                .map(|line| line.y0 - top)
                .fold(f32::INFINITY, f32::min);
            let (first, left) = if rest.is_finite() {
                let left = indent(rest.min(first));
                (indent(first - left), left)
            } else if first <= size * MAX_FIRST_INDENT {
                (indent(first), 0.0)
            } else {
                (0.0, first)
            };
            places.push(Place {
                pitch,
                before,
                first,
                left,
            });
        }
        Self {
            paras,
            places,
            top,
            height,
        }
    }

    /// What the lines take up at most from right to left in a room of `height`, without the room
    /// between the paragraphs.
    fn width_in(&self, height: f32) -> f32 {
        self.paras
            .iter()
            .zip(&self.places)
            .map(|((_, standing), place)| {
                standing.lines_in(height, place.first, place.left) * place.pitch
            })
            .sum::<f32>()
            + ROUNDING_PT
    }

    /// From the right edge of the first line to its middle.
    fn first_half(&self) -> f32 {
        self.places[0].pitch / 2.0
    }

    fn first_center_x(&self) -> f32 {
        self.paras[0].1.first().center_x
    }

    /// Puts the lines as close together as they may be.
    fn tighten(&mut self) {
        for ((_, standing), place) in self.paras.iter().zip(&mut self.places) {
            place.pitch = rounded_up(standing.size * LEAST_PITCH);
        }
    }

    /// Takes away room between the paragraphs until it is at most `most`.
    fn limit_gaps(&mut self, most: f32) {
        let gaps: f32 = self.places.iter().map(|place| place.before).sum();
        if gaps > most {
            for place in &mut self.places {
                place.before *= most.max(0.0) / gaps;
            }
        }
    }

    /// The paragraphs as they are written horizontally.
    fn lying(self) -> impl Iterator<Item = ParaDoc> {
        self.paras.into_iter().map(|(para, _)| para)
    }

    /// The paragraphs as they are written vertically: their "left" is the top.
    fn standing(self) -> Vec<ParaDoc> {
        self.paras
            .into_iter()
            .zip(self.places)
            .map(|((para, _), place)| ParaDoc {
                before_twips: (place.before * 20.0).floor() as i64,
                after_twips: 0,
                left_ind_twips: twentieths(place.left),
                first_line_twips: twentieths(place.first),
                line_twips: Some(twentieths(place.pitch)),
                border_top: None,
                border_bottom: None,
                ..para
            })
            .collect()
    }
}

/// The middle one of `values`.
fn median(mut values: Vec<f32>) -> Option<f32> {
    values.sort_by(f32::total_cmp);
    values.get(values.len() / 2).copied()
}

/// A row of vertical lines among other things on a page.
pub(super) struct StandingBlock {
    /// From the left margin; negative if it begins in the margin.
    left: f32,
    width: f32,
    height: f32,
    /// Where it ends on the page.
    y1: f32,
    /// The horizontal rules above and below it.
    top: Option<BorderEdge>,
    bottom: Option<BorderEdge>,
    paras: Vec<ParaDoc>,
}

impl StandingBlock {
    /// The block of `row` on the page `room`, where it may be `most` points high. The row itself if
    /// it is not sure that all of it would be seen.
    fn new(mut row: Row, room: &Room, most: f32) -> Result<Self, Box<Row>> {
        let right = room
            .x1
            .max(row.first_center_x() + row.first_half())
            .min(room.width - PAGE_EDGE_PT);
        let widest = right - PAGE_EDGE_PT;
        // As high as on the page, or higher if that is what it takes.
        let fitting = [row.height.min(most), most].into_iter().find_map(|height| {
            let least = row.width_in(height);
            (least <= widest).then_some((height, least))
        });
        let Some((height, least)) = fitting else {
            return Err(Box::new(row));
        };
        row.places[0].before = (right - row.first_center_x() - row.first_half()).max(0.0);
        row.limit_gaps(widest - least);
        let gaps: f32 = row.places.iter().map(|place| place.before).sum();
        let left = (right - least - gaps).min(room.x0).max(PAGE_EDGE_PT);
        let rule = |edge: fn(&ParaDoc) -> Option<BorderEdge>| {
            row.paras.iter().find_map(|(para, _)| edge(para))
        };
        Ok(Self {
            left: left - room.x0,
            width: right - left,
            height,
            y1: row.top + row.height,
            top: rule(|para| para.border_top),
            bottom: rule(|para| para.border_bottom),
            paras: row.standing(),
        })
    }

    pub(super) fn write(&self, numbering: &mut Numbering, out: &mut String) {
        let width = twentieths(self.width);
        let indent = (f64::from(self.left) * 20.0).round() as i64;
        let _ = write!(
            out,
            "<w:tbl><w:tblPr><w:tblW w:w=\"{width}\" w:type=\"dxa\"/>\
<w:tblInd w:w=\"{indent}\" w:type=\"dxa\"/><w:tblLayout w:type=\"fixed\"/>\
<w:tblCellMar><w:top w:w=\"0\" w:type=\"dxa\"/><w:left w:w=\"0\" w:type=\"dxa\"/>\
<w:bottom w:w=\"0\" w:type=\"dxa\"/><w:right w:w=\"0\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr>\
<w:tblGrid><w:gridCol w:w=\"{width}\"/></w:tblGrid><w:tr>"
        );
        write_row_height(self.height, out);
        let _ = write!(out, "<w:tc><w:tcPr><w:tcW w:w=\"{width}\" w:type=\"dxa\"/>");
        if self.top.is_some() || self.bottom.is_some() {
            out.push_str("<w:tcBorders>");
            for (tag, edge) in [("top", self.top), ("bottom", self.bottom)] {
                if let Some(edge) = edge {
                    write_edge(tag, edge, out);
                }
            }
            out.push_str("</w:tcBorders>");
        }
        out.push_str(CELL_DIRECTION);
        out.push_str("</w:tcPr>");
        for para in &self.paras {
            write_para(para, None, None, numbering, out);
        }
        out.push_str("</w:tc></w:tr></w:tbl>");
    }
}

/// The height of a row with vertical text, which has none of its own.
pub(super) fn write_row_height(height: f32, out: &mut String) {
    let _ = write!(
        out,
        "<w:trPr><w:cantSplit/><w:trHeight w:val=\"{}\" w:hRule=\"atLeast\"/></w:trPr>",
        twentieths(height)
    );
}

/// Makes the vertical writing in `sections`, which are a page, vertical in Word. The margins (left,
/// right, above and below) if the page is a section of vertical writing.
pub(super) fn stand_up(sections: &mut [PageSection], room: &Room) -> Option<(f32, f32, f32, f32)> {
    if room.width.max(room.height) > MAX_SIDE_PT {
        return None;
    }
    if let [PageSection::Flow(items)] = sections
        && is_one_row(items)
    {
        let paras = std::mem::take(items)
            .into_iter()
            .filter_map(|item| match item {
                PageItem::Para(mut para) => para.standing.take().map(|standing| (para, standing)),
                _ => None,
            });
        let row = Row::new(paras.collect());
        let margins = page_margins(&row, room);
        items.extend(row.standing().into_iter().map(PageItem::Para));
        return Some(margins);
    }
    for section in sections {
        if let PageSection::Flow(items) = section {
            let all = std::mem::take(items);
            *items = stand_rows(all, room);
        }
    }
    None
}

/// Whether `items` are nothing but one row of vertical lines, without a rule above or below.
fn is_one_row(items: &[PageItem]) -> bool {
    let mut row: Vec<&Standing> = Vec::with_capacity(items.len());
    for item in items {
        let PageItem::Para(para) = item else {
            return false;
        };
        let Some(standing) = &para.standing else {
            return false;
        };
        if para.border_top.is_some()
            || para.border_bottom.is_some()
            || !(row.is_empty() || goes_on_in_row(&row, standing))
        {
            return false;
        }
        row.push(standing);
    }
    !row.is_empty()
}

/// Whether a paragraph is in the `row` of the ones before it: on their left, at their height.
fn goes_on_in_row(row: &[&Standing], next: &Standing) -> bool {
    let ends = |all: &mut dyn Iterator<Item = &StandingLine>| {
        all.fold((f32::INFINITY, f32::NEG_INFINITY), |(y0, y1), line| {
            (y0.min(line.y0), y1.max(line.y1))
        })
    };
    let above = ends(&mut row.iter().flat_map(|standing| &standing.lines));
    let own = ends(&mut next.lines.iter());
    row.last()
        .is_some_and(|last| next.first().center_x < last.last().center_x)
        && own.0 < above.1
        && above.0 < own.1
}

/// The margins of a page that is the section of `row`: its lines are where they are on the page and
/// as long as there, with room for one more line. Text that needs more goes on on the next page.
fn page_margins(row: &Row, room: &Room) -> (f32, f32, f32, f32) {
    // `margin`, or less if there is less left, but on the page.
    let within = |margin: f32, left: f32| margin.min(left).max(PAGE_EDGE_PT);
    let top = within(row.top, room.height - PAGE_EDGE_PT - row.height);
    let below = room.height - row.top - row.height;
    // Only a paragraph of more than one line shows where the lines end.
    let shown = row.paras.iter().any(|(_, s)| s.lines.len() > 1);
    let bottom = if shown { below } else { below.min(room.bottom) };
    let bottom = within(bottom, room.height - top - row.height);

    let gaps: f32 = row.places.iter().map(|place| place.before).sum();
    let mut width = row.width_in(room.height - top - bottom);
    if width.is_infinite() {
        // As on the page if that is not known.
        let last = &row.paras[row.paras.len() - 1].1;
        width = row.first_center_x() - last.last().center_x + row.places[0].pitch - gaps;
    }
    let needed = width + gaps + row.places[0].pitch;
    let right = within(
        room.width - row.first_center_x() - row.first_half(),
        room.width - PAGE_EDGE_PT - needed,
    );
    let left = within(room.x0, room.width - right - needed);
    (left, right, top, bottom)
}

/// How high Word makes the horizontal `paras` at most, if they have as many lines there.
fn height_of_paras<'a>(paras: impl IntoIterator<Item = &'a ParaDoc>) -> f32 {
    paras
        .into_iter()
        .map(|para| {
            (para.y1 - para.y0) * LINE_HEIGHT + (para.before_twips + para.after_twips) as f32 / 20.0
        })
        .sum()
}

/// Whether the text of `cell` is vertical on the page and was not made so in Word yet.
fn may_stand(cell: &TableCell) -> bool {
    !cell.paras.is_empty() && cell.paras.iter().all(|para| para.standing.is_some())
}

/// How high Word makes each row of `table` at most. The cells that may stand yet are as high as
/// their lines if they are `expected` to, and otherwise as high as with horizontal text.
fn row_heights(table: &TableDoc, expected: bool) -> Vec<f32> {
    let height_of = |cell: &TableCell| {
        let text = if expected && may_stand(cell) {
            top_and_height(cell.paras.iter().filter_map(|para| para.standing.as_ref())).1
        } else {
            height_of_paras(&cell.paras)
        };
        text + CELL_MARGINS_PT.1
    };
    let mut heights: Vec<f32> = (table.rows.iter().enumerate())
        .map(|(number, cells)| {
            let least = table.least_heights.get(&number).copied();
            cells
                .iter()
                .filter(|cell| cell.v_merge.is_none() && !cell.standing)
                .map(height_of)
                .fold(least.unwrap_or(0.0), f32::max)
        })
        .collect();
    // Word makes the last row of a cell over more than one higher if its text needs that.
    for (first, cells) in table.rows.iter().enumerate() {
        let mut column = 0;
        for cell in cells {
            if cell.v_merge == Some(true) && !cell.standing {
                let last = last_row(table, first, column);
                let others: f32 = heights[first..last].iter().sum();
                heights[last] = heights[last].max(height_of(cell) - others);
            }
            column += cell.col_span;
        }
    }
    heights
}

/// The same of a table, which is at least as high as on the page.
fn height_of_table(table: &TableDoc) -> f32 {
    let rows: f32 = row_heights(table, false).iter().sum();
    rows.max(table.bounds.y1 - table.bounds.y0)
}

/// The cell of `table` that begins at `column` in `row`.
fn cell_at(table: &TableDoc, row: usize, column: usize) -> Option<&TableCell> {
    let mut at = 0;
    let mut cells = table.rows.get(row)?.iter();
    cells.find(|cell| {
        let here = at == column;
        at += cell.col_span;
        here
    })
}

/// The last row of the cell that begins at `column` in the row `first`.
fn last_row(table: &TableDoc, first: usize, column: usize) -> usize {
    let goes_on =
        |row: &usize| cell_at(table, *row, column).is_some_and(|cell| cell.v_merge == Some(false));
    first + (first + 1..table.rows.len()).take_while(goes_on).count()
}

/// Stands the rows of vertical lines among `items` up, and the text of cells that is vertical.
fn stand_rows(mut items: Vec<PageItem>, room: &Room) -> Vec<PageItem> {
    let highest = room.height - room.top - room.bottom - PARAGRAPH_AFTER_PT;
    for item in &mut items {
        if let PageItem::Table(table) = item {
            stand_in_cells(table, highest);
        }
    }
    let height_of = |item: &PageItem| match item {
        PageItem::Para(para) if para.standing.is_none() => height_of_paras([para]),
        PageItem::Para(_) | PageItem::Standing(_) => 0.0,
        PageItem::Table(table) => height_of_table(table),
        PageItem::Image(img) => img.y1 - img.y0 + PICTURE_AFTER_PT,
        PageItem::Floating(img, _, para) => (img.y1 - img.y0).max(height_of_paras([para])),
    };
    // What is left of the page for all rows of vertical lines together.
    let mut left = highest - items.iter().map(height_of).sum::<f32>();

    let mut out: Vec<PageItem> = Vec::with_capacity(items.len());
    let mut row: Vec<(ParaDoc, Standing)> = Vec::new();
    for item in items {
        match item {
            PageItem::Para(mut para) if para.standing.is_some() => {
                let standing = para.standing.take().expect("just seen");
                let before: Vec<&Standing> = row.iter().map(|(_, standing)| standing).collect();
                if !row.is_empty() && !goes_on_in_row(&before, &standing) {
                    push_row(std::mem::take(&mut row), room, &mut left, &mut out);
                }
                row.push((para, standing));
            }
            item => {
                push_row(std::mem::take(&mut row), room, &mut left, &mut out);
                // Word makes one table of two in a row, and its columns narrower (#951).
                let above = match (&item, out.last()) {
                    (PageItem::Table(_), Some(PageItem::Standing(above))) => Some(above.y1),
                    (PageItem::Table(_), Some(PageItem::Table(above))) => Some(above.bounds.y1),
                    _ => None,
                };
                if let (PageItem::Table(table), Some(y1)) = (&item, above) {
                    let gap = gap(y1, table.bounds.y0).min(left - SPACER_PT).max(0.0);
                    left -= gap + SPACER_PT;
                    out.push(PageItem::Para(ParaDoc::spacer(twentieths(gap))));
                }
                out.push(item);
            }
        }
    }
    push_row(row, room, &mut left, &mut out);
    out
}

/// The room between what ends at `y1` and what begins at `y0`, in points.
fn gap(y1: f32, y0: f32) -> f32 {
    (y0 - y1).clamp(0.0, MAX_GAP_PT)
}

/// Puts the paragraphs of a row behind `out`: as a block if there is room for it on the page, which
/// has `left` points for it, otherwise as horizontal paragraphs.
fn push_row(paras: Vec<(ParaDoc, Standing)>, room: &Room, left: &mut f32, out: &mut Vec<PageItem>) {
    if paras.is_empty() {
        return;
    }
    let row = Row::new(paras);
    // The room that has to be added above it, and what is needed for that besides.
    let (above, spacer) = match out.last() {
        // Two tables in a row would be one.
        Some(PageItem::Table(table)) => (gap(table.bounds.y1, row.top), SPACER_PT),
        Some(PageItem::Standing(block)) => (gap(block.y1, row.top), SPACER_PT),
        // A table has no room above it of its own.
        Some(PageItem::Para(para)) if para.y1 > para.y0 => {
            let after = para.after_twips as f32 / 20.0;
            ((gap(para.y1, row.top) - after).max(0.0), 0.0)
        }
        _ => (0.0, 0.0),
    };
    let most = *left - spacer;
    let (block, above) = match StandingBlock::new(row, room, most - above) {
        Ok(block) => (block, above),
        // Without that room, perhaps.
        Err(row) => match StandingBlock::new(*row, room, most) {
            Ok(block) => {
                let above = above.min(most - block.height);
                (block, above)
            }
            Err(row) => return out.extend(row.lying().map(PageItem::Para)),
        },
    };
    *left = most - above - block.height - PARAGRAPH_AFTER_PT;
    match out.last_mut() {
        Some(PageItem::Table(_) | PageItem::Standing(_)) => {
            out.push(PageItem::Para(ParaDoc::spacer(twentieths(above))));
        }
        Some(PageItem::Para(para)) => para.after_twips += twentieths(above),
        _ => {}
    }
    out.push(PageItem::Standing(block));
}

/// Stands the text of cells that is vertical up where it surely fits, in rows of at most `highest`
/// points.
fn stand_in_cells(table: &mut TableDoc, highest: f32) {
    stand_in_cells_of(table, false, false, highest);
    // The cells over more than one row come last: how high the rows are for the others is known then.
    // Each expects the ones after it to stand up too.
    if !(table.rows.iter().flatten()).any(|cell| cell.v_merge.is_some() && may_stand(cell)) {
        return;
    }
    let before = table.clone();
    stand_in_cells_of(table, true, true, highest);
    if !kept_rows_fit(table, highest) {
        // One of them did not, and needs more room so.
        *table = before;
        stand_in_cells_of(table, true, false, highest);
    }
}

/// Whether the rows that stay on one page are never higher together than `highest` points.
fn kept_rows_fit(table: &TableDoc, highest: f32) -> bool {
    let heights = row_heights(table, false);
    let mut together = 0.0;
    (table.rows.iter().zip(heights)).all(|(cells, height)| {
        together += height;
        let goes_on = keeps_next(cells);
        let fits = together <= highest || (!goes_on && together == height);
        if !goes_on {
            together = 0.0;
        }
        fits
    })
}

/// Whether the row of `cells` stays on the page of the one after it.
fn keeps_next(cells: &[TableCell]) -> bool {
    let mut paras = cells.iter().flat_map(|cell| &cell.paras);
    paras.any(|para| para.keep_next)
}

/// Does that for the cells over more than one row (`merged`) or for the others.
fn stand_in_cells_of(table: &mut TableDoc, merged: bool, expected: bool, highest: f32) {
    for number in 0..table.rows.len() {
        let mut right = table.bounds.x0;
        let mut column = 0;
        for at in 0..table.rows[number].len() {
            let cell = &table.rows[number][at];
            let begins = column;
            right += cell.width_pt;
            column += cell.col_span;
            if cell.v_merge.is_some() == merged && may_stand(cell) {
                let last = last_row(table, number, begins);
                stand_in_cell(
                    table,
                    (number, last),
                    (at, begins),
                    right,
                    (highest, expected),
                );
            }
        }
    }
}

/// Does that for the cell `at` its place in the row `first`, which goes on until the row `last`,
/// begins at `column` and ends at `right` on the page.
fn stand_in_cell(
    table: &mut TableDoc,
    (first, last): (usize, usize),
    (at, column): (usize, usize),
    right: f32,
    (highest, expected): (f32, bool),
) {
    let on_page: f32 = match table.row_heights_pt.get(first..=last) {
        Some(heights) if last > first => heights.iter().sum(),
        _ => 0.0,
    };
    let cell = &mut table.rows[first][at];
    let paras = std::mem::take(&mut cell.paras)
        .into_iter()
        .filter_map(|mut para| Some((para.standing.take()?, para)))
        .map(|(standing, para)| (para, standing))
        .collect();
    let mut row = Row::new(paras);
    let widest = cell.width_pt - CELL_MARGINS_PT.0;
    let mut height = row.height;
    if row.width_in(height) > widest {
        row.tighten();
    }
    if row.width_in(height) > widest {
        height = (height * MAX_CELL_GROWTH).max(on_page - CELL_MARGINS_PT.1);
    }
    let least = row.width_in(height);
    let height = height + CELL_MARGINS_PT.1;
    if least > widest
        || height > highest
        || !make_room(table, (first, last), height, highest, expected)
    {
        table.rows[first][at].paras = row.lying().collect();
        return;
    }
    let edge = right - CELL_MARGINS_PT.0 / 2.0;
    row.places[0].before = (edge - row.first_center_x() - row.first_half()).max(0.0);
    row.limit_gaps(widest - least);
    let cell = &mut table.rows[first][at];
    cell.paras = row.standing();
    cell.standing = true;
    for cells in &mut table.rows[first + 1..=last] {
        let mut begins = 0;
        for cell in cells {
            cell.standing |= begins == column;
            begins += cell.col_span;
        }
    }
    // A cell that is parted at the end of a page has less room on both.
    for cell in table.rows[first..last].iter_mut().flatten() {
        if cell.paras.is_empty() {
            cell.paras.push(ParaDoc::empty());
        }
        for para in &mut cell.paras {
            para.keep_next = true;
        }
    }
}

/// Makes the rows from `first` to `last` at least `height` points high together. Not if they, with
/// the rows that have to be on the same page, are higher than `highest` points then.
fn make_room(
    table: &mut TableDoc,
    (first, last): (usize, usize),
    height: f32,
    highest: f32,
    expected: bool,
) -> bool {
    let before = table.least_heights.clone();
    let set = |table: &mut TableDoc, row: usize, height: f32| {
        let least = table.least_heights.entry(row).or_insert(0.0);
        *least = least.max(height);
    };
    if first == last {
        set(table, first, height);
        return true;
    }
    // As high as on the page, and higher in proportion if that is not enough.
    let Some(on_page) = table.row_heights_pt.get(first..=last).map(<[f32]>::to_vec) else {
        return false;
    };
    let more = (height / on_page.iter().sum::<f32>()).max(1.0);
    for (row, on_page) in (first..).zip(on_page) {
        set(table, row, on_page * more);
    }
    let kept = |row: usize| keeps_next(&table.rows[row]);
    let from = (0..first).rev().take_while(|row| kept(*row)).count();
    let to = (last..table.rows.len())
        .take_while(|row| kept(*row))
        .count();
    let together: f32 = row_heights(table, expected)[first - from..=last + to]
        .iter()
        .sum();
    if together > highest {
        table.least_heights = before;
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::super::{Family, Style};
    use super::*;

    fn text_of(text: &str, size: f32) -> Standing {
        let line = TextSeg {
            x0: 100.0,
            y0: 100.0,
            x1: 100.0 + size,
            y1: 200.0,
            baseline_y: 100.0,
            size_pt: size,
            vertical: true,
            spans: Vec::new(),
            plain: text.to_owned(),
            first_gap: None,
            limit: f32::INFINITY,
        };
        let style = Style {
            family: Family::Sans,
            half_points: (size * 2.0) as u32,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            color: 0,
        };
        let span = StyledSpan {
            style,
            text: text.to_owned(),
        };
        Standing::of(&[line], &[span]).expect("vertical")
    }

    /// The lines Word 16 sets each text in, counted in the program on 2026-12-25: 12 points Arial in
    /// lines of 12 letters, 14 points Times New Roman Bold in lines of 7 with the first one 2
    /// letters shorter, and 10.5 points Arial Bold in lines of 21, each line with 0.4 letters more.
    #[test]
    fn word_needs_no_more_lines_than_the_estimate() {
        let in_word: [(&str, [u32; 3]); 17] = [
            (
                "「好。」「走。」「來。」「去。」「好。」「走。」「來。」「去。」「好。」「走。」「來。」「去。」「好。」「走。」「來。」「去。」「好。」「走。」「來。」「去。」「好。」「走。」「來。」「去。」",
                [8, 24, 5],
            ),
            (
                "「來了！」「誰？」「我。」他說：「走吧。」我又問：「去哪裡？」「回家。」「來了！」「誰？」「我。」他說：「走吧。」我又問：「去哪裡？」「回家。」",
                [7, 13, 4],
            ),
            (
                "依第3條第1項及第5條第2項規定，於2月1日至3月1日以書面向第4科申請，逾期依第9條處理。",
                [4, 6, 2],
            ),
            (
                "（甲）、（乙）、（丙）、（丁）、（戊）、（己）、（庚）、（辛）。",
                [3, 8, 2],
            ),
            ("他想了很久……最後說——好吧……就這樣——", [2, 4, 1]),
            (
                "《書》〈一〉【注】〔二〕『是』《書》〈一〉【注】〔二〕『是』",
                [3, 6, 2],
            ),
            (
                "真的？！！！！！！！！！！！！！！！！！！！！不會吧",
                [4, 5, 3],
            ),
            (
                "我們用Microsoft Word開啟DOCUMENT檔案，再存成PDF。",
                [3, 6, 2],
            ),
            ("WWWWWWWWWWWWWWWWWWWWWWWWWWWWWW很長的字", [3, 6, 2]),
            (
                "a lowercase sentence in the middle of 中文 with several words in it",
                [3, 5, 2],
            ),
            ("1,234.56元加上50%等於R&D的3.14倍，A/B與C++", [2, 4, 2]),
            (
                "ちょっとキャッチボールをしよう、コーヒーもね。人々が待っている",
                [3, 5, 2],
            ),
            (
                "대한민국 사람들은 한국어로 말합니다 그리고 씁니다",
                [3, 5, 2],
            ),
            ("第Ⅷ章與第Ⅻ節，第ⅩⅡ條，Ⅷ、Ⅷ、Ⅷ、Ⅷ、Ⅷ", [2, 4, 2]),
            ("ЩЩЩЩ Ёлка в лесу Щука", [1, 3, 1]),
            ("①②③○○○◎★※→←±×÷°§·●", [2, 3, 1]),
            ("“引號”與‘單引號’在中間，“引號”與‘單引號’", [2, 4, 2]),
        ];
        let mut exact = 0;
        for (text, lines) in in_word {
            for ((size, letters, first), in_word) in
                [(12.0, 12.4, 0.0), (14.0, 7.4, 28.0), (10.5, 21.4, 0.0)]
                    .into_iter()
                    .zip(lines)
            {
                let estimate = text_of(text, size).lines_in(size * letters, first, 0.0);
                let in_word = in_word as f32;
                assert!(estimate >= in_word, "{estimate} for {in_word}: {text}");
                assert!(
                    estimate <= in_word * 4.0,
                    "{estimate} for {in_word}: {text}"
                );
                exact += u32::from(estimate == in_word);
            }
        }
        // It is not merely large.
        assert!(exact >= 24, "{exact}");
    }

    #[test]
    fn no_letter_is_longer_in_a_font_of_word_than_the_estimate() {
        // The widest of their kind in Arial, Times New Roman, Courier New, in all styles, and the
        // fonts Word takes for what these do not have.
        for (c, widest) in [
            ('W', 1.0),
            ('@', 1.015),
            ('%', 1.0),
            ('m', 0.889),
            ('w', 0.778),
            ('&', 0.833),
            ('=', 0.675),
            ('+', 0.675),
            ('u', 0.611),
            ('?', 0.611),
            ('0', 0.6),
            ('\u{FB03}', 1.012),
            ('\u{2014}', 1.08),
            ('\u{2167}', 1.86),
            ('\u{2031}', 1.6),
            ('\u{A9}', 1.373),
            ('\u{52A}', 1.465),
            ('\u{E0CC}', 1.638),
            ('\u{1F600}', 1.373),
            ('\u{3299}', 1.373),
            ('中', 1.0),
            ('。', 1.0),
        ] {
            assert!(letter_length(c) >= widest, "{c}");
            assert!(letter_length(c) <= widest * 1.75, "{c}");
        }
        // Longer than any of these, and unknown.
        for c in ['\u{2E3B}', '\u{FDFD}', 'ก', '\u{1242B}'] {
            assert!(letter_length(c).is_infinite(), "{c}");
            assert!(
                text_of(&format!("天{c}地"), 12.0)
                    .lines_in(700.0, 0.0, 0.0)
                    .is_infinite()
            );
        }
    }

    #[test]
    fn what_word_may_keep_on_one_line_is_one_piece() {
        for together in [
            "天。", "天」", "「天", "（天", "？」", "——", "……", "—天", "\"天", "天\"", "ab", "2a",
            "a ", "天々", "ちょ", "コー", "한국", "한2", "①②",
        ] {
            let mut letters = together.chars();
            let (a, b) = (letters.next().unwrap(), letters.next().unwrap());
            assert!(stay_together(a, b), "{together}");
        }
        for apart in [
            "天地", "。天", "」「", "天a", "2月", " a", "二〇", "天「", "かな",
        ] {
            let mut letters = apart.chars();
            let (a, b) = (letters.next().unwrap(), letters.next().unwrap());
            assert!(!stay_together(a, b), "{apart}");
        }
    }

    #[test]
    fn a_room_too_small_for_two_letters_is_none() {
        let text = text_of("天地", 12.0);
        assert!(text.lines_in(24.0, 0.0, 0.0).is_infinite());
        assert_eq!(text.lines_in(25.0, 0.0, 0.0), 1.0);
        assert!(text.lines_in(25.0, 0.0, 12.0).is_infinite());
        assert!(text.lines_in(-5.0, 0.0, 0.0).is_infinite());
    }

    #[test]
    fn letters_that_stay_together_over_more_than_a_line_do_not_fill_it() {
        // Two of 14 points in a line of almost three.
        let text = text_of(&"「".repeat(20), 14.0);
        assert!(text.lines_in(41.9, 0.0, 0.0) >= 10.0);
        // One word fills the lines, but for the same.
        let word = text_of(&"W".repeat(20), 14.0).lines_in(43.0, 0.0, 0.0);
        assert!((10.0..19.0).contains(&word), "{word}");
        // Word parts these after their marks, so that the lines are not full.
        for (text, room, lines) in [
            ("咚——咚——咚——咚——咚——", 64.8, 5.0),
            ("一……二……三……四……五……六……七……", 64.8, 7.0),
            ("一……二……三……", 71.9, 3.0),
            ("34396830-89369580-74020381", 52.6, 6.0),
            // The last line of a long word has no room left that is sure.
            ("MMWWW黃玄黃玄", 53.8, 3.0),
        ] {
            let estimate = text_of(text, 12.0).lines_in(room, 0.0, 0.0);
            assert!(estimate >= lines, "{text}: {estimate}");
        }
    }

    #[test]
    fn horizontal_lines_are_as_high_as_in_the_highest_font() {
        let mut para = ParaDoc::spacer(100);
        (para.y1, para.after_twips) = (12.0, 80);
        // 1.33 sizes in Microsoft JhengHei.
        let height = height_of_paras([&para, &para]);
        assert!(height >= 2.0 * (12.0 * 1.33 + 5.0 + 4.0), "{height}");
    }
}
