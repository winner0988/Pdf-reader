//! Tables without borders for Excel (#964), with the lines of one piece among and next to their
//! rows: what is wrapped in a cell, the name of a section, a total. The Word export leaves these out
//! of its tables and writes them as paragraphs. Here they would be lost, so they are a row each.
//!
//! What a table is, is decided from the lines of several pieces alone, by the same test as for Word
//! (`try_detect_borderless_table`).

use std::ops::Range;

use super::{
    LayoutLimitExceeded, MAX_ROW_PITCH, MAX_TABLES_PER_PAGE, RawPage, TableDoc, TextSeg,
    cluster_coords, lines_of_text, nearest_idx, overlaps_image, try_detect_borderless_table,
};

/// How far a piece may be from the edge of a column and still stand at it, in points.
const EDGE_SLACK: f32 = 6.0;
/// How far apart the pieces of one column may begin, as in `try_detect_borderless_table`.
const COLUMN_SLACK: f32 = 28.0;
/// How much further than the rows of a table are from each other a line may be from the first or last
/// of them: in the first column, where the text around the table begins too, and in another one.
const FIRST_COLUMN_PITCH: f32 = 1.25;
const OTHER_COLUMN_PITCH: f32 = 2.5;

/// The columns of a table without borders.
pub(super) struct Columns {
    /// Where the pieces of each begin.
    pub(super) starts: Vec<f32>,
    /// From where to where the pieces of each go.
    pub(super) taken: Vec<(f32, f32)>,
}

impl Columns {
    /// The columns that `seg` stands under: the ones whose text is above or below it, or else the
    /// one it begins in.
    pub(super) fn under(&self, seg: &TextSeg) -> Range<usize> {
        let over = |&(x0, x1): &(f32, f32)| seg.x0 < x1 - 2.0 && seg.x1 > x0 + 2.0;
        match (
            self.taken.iter().position(over),
            self.taken.iter().rposition(over),
        ) {
            (Some(first), Some(last)) => first..last + 1,
            _ => {
                let col = (self.starts.iter())
                    .rposition(|&start| start <= seg.x0)
                    .unwrap_or(0);
                col..col + 1
            }
        }
    }

    /// Whether `seg`, in the column `col` alone, stands at an edge of it, in its middle or within
    /// it.
    fn aligned(&self, seg: &TextSeg, col: usize) -> bool {
        let (x0, x1) = self.taken[col];
        let near = |a: f32, b: f32| (a - b).abs() <= EDGE_SLACK;
        let within = seg.x0 >= x0 - 2.0 && seg.x1 <= x1 + 2.0;
        (self.starts.get(col + 1)).is_none_or(|&next| seg.x1 <= next)
            && (within
                || near(seg.x0, x0)
                || near(seg.x1, x1)
                || near(seg.center_x(), 0.5 * (x0 + x1)))
    }
}

/// A line of text of the page.
struct Row<'a> {
    pieces: Vec<(usize, &'a TextSeg)>,
    beside_picture: bool,
}

impl<'a> Row<'a> {
    fn y(&self) -> f32 {
        self.pieces[0].1.baseline_y
    }

    /// The piece of a line that has only one.
    fn single(&self) -> Option<&'a TextSeg> {
        match self.pieces.as_slice() {
            [(_, seg)] if !self.beside_picture => Some(seg),
            _ => None,
        }
    }
}

struct Lines<'a> {
    rows: Vec<Row<'a>>,
    page_w: f32,
}

type Found = Option<(TableDoc, Columns)>;

impl<'a> Lines<'a> {
    fn pitch(&self, row: usize) -> f32 {
        self.rows[row].y() - self.rows[row - 1].y()
    }

    /// Lines of several pieces that follow one another, as the Word export takes them.
    fn runs(&self) -> Vec<Range<usize>> {
        let mut runs: Vec<Range<usize>> = Vec::new();
        for (at, row) in self.rows.iter().enumerate() {
            if row.pieces.len() < 2 || row.beside_picture {
                continue;
            }
            match runs.last_mut() {
                Some(run) if run.end == at && self.pitch(at) <= MAX_ROW_PITCH => run.end = at + 1,
                _ => runs.push(at..at + 1),
            }
        }
        runs
    }

    /// Where the columns of the lines `run` begin.
    fn starts(&self, run: &Range<usize>) -> Vec<f32> {
        let starts: Vec<f32> = (self.rows[run.clone()].iter())
            .flat_map(|row| row.pieces.iter().map(|(_, seg)| seg.x0))
            .collect();
        cluster_coords(&starts, 16.0)
    }

    /// Whether two runs may be parts of one table: they have the same columns, and between them are
    /// only lines of one piece, as near as rows are and not a paragraph.
    fn may_go_on(&self, above: &Range<usize>, below: &Range<usize>) -> bool {
        let between = above.end..below.start;
        if between.is_empty()
            || (between.start..=between.end).any(|row| self.pitch(row) > MAX_ROW_PITCH)
            || !(between.clone()).all(|row| self.rows[row].single().is_some())
        {
            return false;
        }
        let (a, b) = (self.starts(above), self.starts(below));
        let (few, many) = if a.len() <= b.len() { (a, b) } else { (b, a) };
        // A line that begins in an earlier column and goes into the last one.
        let last = many[many.len() - 1];
        let across = |row: &usize| {
            (self.rows[*row].single())
                .is_some_and(|seg| seg.x0 < last - EDGE_SLACK && seg.x1 > last + EDGE_SLACK)
        };
        few.iter()
            .all(|&start| nearest_idx(&many, start, COLUMN_SLACK).is_some())
            && between.filter(across).count() < 2
    }

    /// The lines `range` as a table, if they are one.
    fn table(&self, range: Range<usize>) -> Result<Found, LayoutLimitExceeded> {
        let mut segs = Vec::new();
        let mut singles = Vec::new();
        for row in &self.rows[range] {
            match row.single() {
                Some(seg) => singles.push(seg),
                None => segs.extend(row.pieces.iter().map(|(_, seg)| (*seg).clone())),
            }
        }
        try_detect_borderless_table(&segs, &singles, self.page_w)
    }

    /// `range`, which is a table with `columns`, with the lines of one piece that go on with it
    /// below and, from `from` on, above.
    fn with_lines_around(
        &self,
        range: Range<usize>,
        columns: &Columns,
        from: usize,
    ) -> Range<usize> {
        let pitch = (range.start + 1..range.end)
            .map(|row| self.pitch(row))
            .fold(0.0, f32::max);
        let last_col = columns.starts.len() - 1;
        // Whether `row` is a line of one piece in the table if it is `away` from it. One that goes
        // over several columns may be a paragraph: it must leave the last one free, and be `alone`.
        let belongs = |row: usize, away: f32, alone: &dyn Fn() -> bool| {
            let Some(seg) = self.rows[row].single() else {
                return false;
            };
            let over = columns.under(seg);
            let times = if over.start == 0 {
                FIRST_COLUMN_PITCH
            } else {
                OTHER_COLUMN_PITCH
            };
            away <= (pitch * times).min(MAX_ROW_PITCH)
                && if over.len() == 1 {
                    columns.aligned(seg, over.start)
                } else {
                    seg.x0 >= columns.taken[over.start].0 - EDGE_SLACK
                        && over.end <= last_col
                        && alone()
                }
        };
        let near = pitch * FIRST_COLUMN_PITCH;
        let mut end = range.end;
        while end < self.rows.len()
            && belongs(end, self.pitch(end), &|| {
                (self.rows.get(end + 1)).is_none_or(|next| next.single().is_none())
                    || self.pitch(end + 1) > near
            })
        {
            end += 1;
        }
        let mut start = range.start;
        while start > from
            && belongs(start - 1, self.pitch(start), &|| false)
            // Not the end of a paragraph above the table.
            && !(columns.under(self.rows[start - 1].pieces[0].1).start == 0
                && start - 1 > from
                && self.pitch(start - 1) <= near
                && (self.rows[start - 2].single())
                    .is_some_and(|seg| columns.under(seg).len() > 1))
        {
            start -= 1;
        }
        start..end
    }
}

/// Takes the tables without borders out of the page, which has `existing_tables` already.
pub(super) fn detect_borderless_tables(
    page: &mut RawPage,
    existing_tables: usize,
) -> Result<Vec<TableDoc>, LayoutLimitExceeded> {
    let lines = Lines {
        rows: lines_of_text(&page.segs)
            .into_iter()
            .map(|pieces| Row {
                beside_picture: overlaps_image(&pieces, &page.imgs),
                pieces,
            })
            .collect(),
        page_w: page.width_pt,
    };
    let runs = lines.runs();
    let mut consumed = vec![false; page.segs.len()];
    let mut tables = Vec::new();
    // The lines before this one are in a table, or were looked at.
    let mut from = 0;
    let mut first = 0;
    while first < runs.len() {
        // As many runs as make a table together.
        let mut best: Option<(usize, Columns)> = None;
        for last in first..runs.len() {
            if last > first && !lines.may_go_on(&runs[last - 1], &runs[last]) {
                break;
            }
            let range = runs[first].start..runs[last].end;
            let several: usize = runs[first..=last].iter().map(ExactSizeIterator::len).sum();
            // Without three rows that follow one another, most lines must have several pieces.
            let sure =
                runs[first..=last].iter().any(|run| run.len() >= 3) || several * 2 >= range.len();
            match lines.table(range)? {
                Some((_, columns)) if sure => best = Some((last, columns)),
                _ if best.is_some() => break,
                _ => {}
            }
        }
        let Some((last, columns)) = best else {
            first += 1;
            continue;
        };
        let range = lines.with_lines_around(runs[first].start..runs[last].end, &columns, from);
        if let Some((table, _)) = lines.table(range.clone())? {
            if existing_tables + tables.len() >= MAX_TABLES_PER_PAGE {
                return Err(LayoutLimitExceeded);
            }
            for (at, _) in lines.rows[range.clone()].iter().flat_map(|row| &row.pieces) {
                consumed[*at] = true;
            }
            tables.push(table);
        }
        from = range.end;
        first = last + 1;
    }
    drop(lines);

    let mut consumed = consumed.into_iter();
    page.segs.retain(|_| !consumed.next().unwrap_or(false));
    Ok(tables)
}
