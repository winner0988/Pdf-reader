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
    BorderEdge, Numbering, PageItem, PageSection, ParaDoc, Rect, TableDoc, TextSeg, is_wide,
    write_edge, write_para,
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
/// What the number of an item takes up at most, in sizes of the letters (`word/numbering.xml`).
const MARKER_ROOM: f32 = 3.0;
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
/// What the sizes of a cell may be off by, as Word counts in twentieths of a point, in points.
const ROUNDING_PT: f32 = 0.5;
/// The cell margins of `write_table`, both sides together, in points.
const CELL_MARGINS_PT: (f32, f32) = (10.0, 6.0);
/// The paragraph Word needs after a table, in points.
const PARAGRAPH_AFTER_PT: f32 = 16.0;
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
pub(super) struct Standing {
    lines: Vec<StandingLine>,
    /// The size of the letters in Word, which counts in half points, and how much that is of theirs
    /// on the page.
    size: f32,
    scale: f32,
    /// How long the text is on one line, and its longest word, which Word does not break.
    length: f32,
    longest_word: f32,
}

#[derive(Clone, Copy)]
struct StandingLine {
    center_x: f32,
    y0: f32,
    y1: f32,
}

impl Standing {
    /// The lines of a paragraph if they are vertical.
    pub(super) fn of(lines: &[TextSeg]) -> Option<Self> {
        if lines.is_empty() || !lines.iter().all(|line| line.vertical) {
            return None;
        }
        let largest = lines
            .iter()
            .max_by(|a, b| a.size_pt.total_cmp(&b.size_pt))?;
        let size = lines
            .iter()
            .flat_map(|line| &line.spans)
            .map(|span| span.style.half_points as f32 / 2.0)
            .fold(1.0, f32::max);
        let scale = (size / largest.size_pt.max(1.0)).max(1.0);
        let mut length = 0.0;
        let mut longest_word: f32 = 0.0;
        for line in lines {
            let mut letters = 0.0;
            let mut word = 0.0;
            for c in line.plain.chars() {
                letters += letter_length(c);
                if c.is_ascii() && !c.is_whitespace() {
                    word += letter_length(c);
                    longest_word = longest_word.max(word * size);
                } else {
                    word = 0.0;
                }
            }
            length += ((line.y1 - line.y0) * scale).max(letters * size);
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
            scale,
            length,
            longest_word,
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
    fn lines_in(&self, height: f32, first: f32, left: f32) -> f32 {
        let room = height - left;
        if first + self.length <= room {
            return 1.0;
        }
        // On each line, a mark or a word may have to go to the next one.
        let room = room - self.size - self.longest_word.min(room * 0.5);
        if room < self.size * 2.0 {
            return f32::INFINITY;
        }
        ((first + self.length) / room).ceil()
    }
}

/// The most a letter takes up along the line, in sizes of the letters. The page shows how long its
/// lines are as well, but in fonts of its own.
fn letter_length(c: char) -> f32 {
    match c {
        'A'..='Z' | 'm' | 'w' | '@' | '%' | '&' => 1.05,
        ' '..='~' => 0.65,
        _ if is_wide(c) => 1.0,
        _ => 1.05,
    }
}

/// What Word counts in: twentieths of a point.
fn twentieths(points: f32) -> i64 {
    (f64::from(points) * 20.0).round().clamp(0.0, 31_680.0) as i64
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

impl Row {
    fn new(paras: Vec<(ParaDoc, Standing)>) -> Self {
        let lines = || paras.iter().flat_map(|(_, standing)| &standing.lines);
        let top = lines().map(|line| line.y0).fold(f32::INFINITY, f32::min);
        let height = paras
            .iter()
            .flat_map(|(_, standing)| {
                standing.lines.iter().map(|line| {
                    line.y0 - top + (line.y1 - line.y0) * standing.scale + standing.size * END_ROOM
                })
            })
            .fold(0.0, f32::max);

        let shown = median(paras.iter().flat_map(|(_, s)| s.pitches()).collect());
        let mut places: Vec<Place> = Vec::with_capacity(paras.len());
        for (at, (para, standing)) in paras.iter().enumerate() {
            let size = standing.size;
            let pitch = median(standing.pitches().collect())
                .or(shown)
                .unwrap_or(size * DEFAULT_PITCH)
                .clamp(size * LEAST_PITCH, size * MAX_PITCH);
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
            let (first, left) = if para.list.is_some() {
                (0.0, 0.0)
            } else if rest.is_finite() {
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
            .map(|((para, standing), place)| {
                let marker = if para.list.is_some() {
                    standing.size * MARKER_ROOM
                } else {
                    0.0
                };
                standing.lines_in(height, place.first, place.left + marker) * place.pitch
            })
            .sum()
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
            place.pitch = standing.size * LEAST_PITCH;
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
                before_twips: twentieths(place.before),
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
        // As high as on the page, or higher if that is what it takes. Half a line more, for what is
        // rounded.
        let fitting = [row.height.min(most), most].into_iter().find_map(|height| {
            let least = row.width_in(height) + row.first_half();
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
    let right = (room.width - row.first_center_x() - row.first_half())
        .clamp(PAGE_EDGE_PT, (room.width * 0.5).max(PAGE_EDGE_PT));
    let top = row
        .top
        .clamp(PAGE_EDGE_PT, (room.height * 0.5).max(PAGE_EDGE_PT));
    // Only a paragraph of more than one line shows where the lines end.
    let shown = row.paras.iter().any(|(_, s)| s.lines.len() > 1);
    let below = room.height - row.top - row.height;
    let bottom = if shown { below } else { below.min(room.bottom) }.max(PAGE_EDGE_PT);
    let gaps: f32 = row.places.iter().map(|place| place.before).sum();
    let needed = row.width_in(room.height - top - bottom) + gaps + row.places[0].pitch;
    let left = (room.width - right - needed).min(room.x0).max(PAGE_EDGE_PT);
    (left, right, top, bottom)
}

/// Stands the rows of vertical lines among `items` up, and the text of cells that is vertical.
fn stand_rows(items: Vec<PageItem>, room: &Room) -> Vec<PageItem> {
    let height_of = |item: &PageItem| match item {
        PageItem::Para(para) if para.standing.is_none() => {
            para.y1 - para.y0 + (para.before_twips + para.after_twips) as f32 / 20.0
        }
        PageItem::Para(_) | PageItem::Standing(_) => 0.0,
        PageItem::Table(table) => table.bounds.y1 - table.bounds.y0,
        PageItem::Image(img) => img.y1 - img.y0,
        PageItem::Floating(img, _, para) => (img.y1 - img.y0).max(para.y1 - para.y0),
    };
    // What is left of the page for all rows of vertical lines together.
    let mut left = room.height
        - room.top
        - room.bottom
        - items.iter().map(height_of).sum::<f32>()
        - PARAGRAPH_AFTER_PT;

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
            mut item => {
                push_row(std::mem::take(&mut row), room, &mut left, &mut out);
                if let PageItem::Table(table) = &mut item {
                    stand_in_cells(table, room.height - room.top - room.bottom);
                    if let Some(PageItem::Standing(above)) = out.last() {
                        let gap = gap(above.y1, table.bounds.y0);
                        out.push(PageItem::Para(ParaDoc::spacer(gap)));
                    }
                }
                out.push(item);
            }
        }
    }
    push_row(row, room, &mut left, &mut out);
    out
}

/// The room between what ends at `y1` and what begins at `y0`, in twentieths of a point.
fn gap(y1: f32, y0: f32) -> i64 {
    twentieths((y0 - y1).clamp(0.0, MAX_GAP_PT))
}

/// Puts the paragraphs of a row behind `out`: as a block if there is room for it on the page, which
/// has `left` points for it, otherwise as horizontal paragraphs.
fn push_row(paras: Vec<(ParaDoc, Standing)>, room: &Room, left: &mut f32, out: &mut Vec<PageItem>) {
    if paras.is_empty() {
        return;
    }
    let row = Row::new(paras);
    let top = row.top;
    match StandingBlock::new(row, room, *left) {
        Ok(block) => {
            *left -= block.height + PARAGRAPH_AFTER_PT;
            match out.last_mut() {
                // Two tables in a row would be one.
                Some(PageItem::Table(TableDoc {
                    bounds: Rect { y1, .. },
                    ..
                }))
                | Some(PageItem::Standing(StandingBlock { y1, .. })) => {
                    let gap = gap(*y1, top);
                    out.push(PageItem::Para(ParaDoc::spacer(gap)));
                }
                // A table has no room above it of its own.
                Some(PageItem::Para(above)) if above.y1 > above.y0 => {
                    above.after_twips = above.after_twips.max(gap(above.y1, top));
                }
                _ => {}
            }
            out.push(PageItem::Standing(block));
        }
        Err(row) => out.extend(row.lying().map(PageItem::Para)),
    }
}

/// Stands the text of cells that is vertical up where it surely fits, in rows of at most `highest`
/// points.
fn stand_in_cells(table: &mut TableDoc, highest: f32) {
    for cells in &mut table.rows {
        let mut right = table.bounds.x0;
        for cell in cells {
            right += cell.width_pt;
            // The rows a cell goes on in are only as high as their own text.
            if cell.v_merge.is_some()
                || cell.paras.is_empty()
                || cell.paras.iter().any(|para| para.standing.is_none())
            {
                continue;
            }
            let paras = std::mem::take(&mut cell.paras)
                .into_iter()
                .filter_map(|mut para| Some((para.standing.take()?, para)))
                .map(|(standing, para)| (para, standing))
                .collect();
            let mut row = Row::new(paras);
            let widest = cell.width_pt - CELL_MARGINS_PT.0;
            let mut least = row.width_in(row.height) + ROUNDING_PT;
            if least > widest {
                row.tighten();
                least = row.width_in(row.height) + ROUNDING_PT;
            }
            let height = row.height + CELL_MARGINS_PT.1;
            if least <= widest && height <= highest {
                let edge = right - CELL_MARGINS_PT.0 / 2.0;
                row.places[0].before = (edge - row.first_center_x() - row.first_half()).max(0.0);
                row.limit_gaps(widest - least);
                cell.standing_height = Some(height);
                cell.paras = row.standing();
            } else {
                cell.paras = row.lying().collect();
            }
        }
    }
}
