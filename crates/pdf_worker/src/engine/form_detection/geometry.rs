//! Which places of a page look like they are meant to be filled in (B9-09, #929): only geometry,
//! no MuPDF, so that every rule can be tested on its own.
//!
//! Three things are suggested: a small empty square (a check box), an empty closed box or table
//! cell, and a line to write on next to a label. When in doubt nothing is: the user can draw a
//! missing field in a moment, but has to find and untick a wrong one.
//!
//! All coordinates are page space: points, y downwards. Every comparison between two lists is
//! counted against [`MAX_DETECTION_STEPS`], so no page can keep the worker busy.

use ipc_contract::limits::{
    MAX_DETECTED_FIELDS, MAX_DETECTION_SHAPES, MAX_DETECTION_STEPS, MAX_DETECTION_TEXT_RUNS,
    MIN_FIELD_SIDE_PT,
};
use ipc_contract::types::Rect;

/// How far apart two ends may be and still meet.
const TOUCH: f32 = 2.0;
/// A check box's sides, and how much they may differ.
const CHECKBOX_SIDE: std::ops::RangeInclusive<f32> = 6.0..=20.0;
const CHECKBOX_SKEW: f32 = 1.5;
/// Smallest empty box or cell a text field is suggested for. Narrower ones are most often the
/// boxes of single characters, which would become a field each.
const MIN_BOX_WIDTH: f32 = 24.0;
const MIN_BOX_HEIGHT: f32 = 10.0;
/// A box that covers more of the page than this is a frame.
const MAX_BOX_SHARE: f32 = 0.5;
/// Shortest line to write on.
const MIN_LINE_LENGTH: f32 = 28.0;
/// Lowest field above a line, and highest.
const MIN_LINE_FIELD_HEIGHT: f32 = 9.0;
const MAX_LINE_FIELD_HEIGHT: f32 = 24.0;
/// How far a label may be from what it names.
const LABEL_GAP: f32 = 36.0;
const LABEL_GAP_ABOVE: f32 = 14.0;
/// Longest label, in characters, that makes a ruled row without a colon a form's.
const MAX_ROW_LABEL_CHARS: usize = 20;
/// Most places where a horizontal and a vertical line meet.
const MAX_CROSSINGS: usize = 40_000;

/// A straight horizontal line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct HLine {
    pub y: f32,
    pub x0: f32,
    pub x1: f32,
}

/// A straight vertical line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct VLine {
    pub x: f32,
    pub y0: f32,
    pub y1: f32,
}

/// Words on one line without a wide gap between them.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Run {
    pub area: Rect,
    pub baseline: f32,
    pub size: f32,
    pub text: String,
    /// Upright, from left to right: others only take up room, they are no labels.
    pub upright: bool,
}

/// What a page is made of, as far as this module looks.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PageShapes {
    pub bounds: Rect,
    pub h: Vec<HLine>,
    pub v: Vec<VLine>,
    /// Pictures, dark areas and curved or slanted shapes: a place with one is not empty.
    pub ink: Vec<Rect>,
    pub runs: Vec<Run>,
    /// The fields the page already has.
    pub taken: Vec<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Text,
    Checkbox,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Candidate {
    pub kind: Kind,
    pub rect: Rect,
    /// The words next to it, as they are on the page.
    pub label: Option<String>,
}

/// The page is more than what is looked at.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TooComplex;

struct Budget(usize);

impl Budget {
    fn spend(&mut self, steps: usize) -> Result<(), TooComplex> {
        self.0 = self.0.checked_sub(steps).ok_or(TooComplex)?;
        Ok(())
    }
}

/// A closed rectangle of four lines, with nothing said of what is in it.
#[derive(Debug, Clone, Copy)]
struct Cell {
    rect: Rect,
    /// Its lines go no further than its corners: it is not part of a table.
    alone: bool,
}

/// The suggestions for the page, from top to bottom and left to right.
pub(super) fn detect(shapes: &PageShapes) -> Result<Vec<Candidate>, TooComplex> {
    detect_within(shapes, MAX_DETECTION_STEPS)
}

fn detect_within(shapes: &PageShapes, steps: usize) -> Result<Vec<Candidate>, TooComplex> {
    if shapes.h.len() + shapes.v.len() + shapes.ink.len() > MAX_DETECTION_SHAPES
        || shapes.runs.len() > MAX_DETECTION_TEXT_RUNS
    {
        return Err(TooComplex);
    }
    let budget = &mut Budget(steps);
    let page = Page {
        shapes,
        h: join_horizontal(&shapes.h),
        v: join_vertical(&shapes.v),
    };
    let mut cells = page.cells(budget)?;
    cells.sort_by(|a, b| {
        a.rect
            .y0
            .total_cmp(&b.rect.y0)
            .then(a.rect.x0.total_cmp(&b.rect.x0))
    });
    let mut found: Vec<Candidate> = Vec::new();
    for cell in &cells {
        if let Some(candidate) = page.in_cell(cell, &cells, &found, budget)? {
            page.keep(candidate, &mut found, budget)?;
        }
    }
    for line in &page.h {
        if page.is_edge(line, &cells, budget)? {
            continue;
        }
        for candidate in page.on_line(line, &cells, budget)? {
            page.keep(candidate, &mut found, budget)?;
        }
    }
    Ok(in_reading_order(found))
}

struct Page<'a> {
    shapes: &'a PageShapes,
    /// The lines with their pieces joined, sorted by y (`h`) and x (`v`).
    h: Vec<HLine>,
    v: Vec<VLine>,
}

impl Page<'_> {
    /// Every smallest closed rectangle: from each corner where a line goes right and one goes
    /// down, the nearest two lines that close it.
    fn cells(&self, budget: &mut Budget) -> Result<Vec<Cell>, TooComplex> {
        let mut on_h: Vec<Vec<usize>> = vec![Vec::new(); self.h.len()];
        let mut on_v: Vec<Vec<usize>> = vec![Vec::new(); self.v.len()];
        let mut crossings = 0;
        for (i, h) in self.h.iter().enumerate() {
            budget.spend(self.v.len())?;
            for (j, v) in self.v.iter().enumerate() {
                if within(v.x, h.x0, h.x1) && within(h.y, v.y0, v.y1) {
                    crossings += 1;
                    if crossings > MAX_CROSSINGS {
                        return Err(TooComplex);
                    }
                    on_h[i].push(j);
                    on_v[j].push(i);
                }
            }
        }
        let min_side = *CHECKBOX_SIDE.start();
        let mut cells = Vec::new();
        for (i, top) in self.h.iter().enumerate() {
            for (at, &j) in on_h[i].iter().enumerate() {
                let left = &self.v[j];
                'corner: for &k in &on_h[i][at + 1..] {
                    budget.spend(1)?;
                    let right = &self.v[k];
                    if right.x - left.x < min_side || right.y1 < top.y + min_side - TOUCH {
                        continue;
                    }
                    for &m in &on_v[j] {
                        budget.spend(1)?;
                        let bottom = &self.h[m];
                        if bottom.y - top.y < min_side {
                            continue;
                        }
                        if bottom.y > right.y1 + TOUCH {
                            break;
                        }
                        if bottom.x1 < right.x - TOUCH {
                            continue;
                        }
                        let rect = Rect {
                            x0: left.x,
                            y0: top.y,
                            x1: right.x,
                            y1: bottom.y,
                        };
                        let (width, height) = (width(&rect), height(&rect));
                        let alone = [top, bottom].iter().all(|h| h.x1 - h.x0 <= width + TOUCH)
                            && [left, right].iter().all(|v| v.y1 - v.y0 <= height + TOUCH);
                        cells.push(Cell { rect, alone });
                        break 'corner;
                    }
                }
            }
        }
        Ok(cells)
    }

    /// The field a closed rectangle is for, if it is empty and of a size to write in.
    fn in_cell(
        &self,
        cell: &Cell,
        cells: &[Cell],
        found: &[Candidate],
        budget: &mut Budget,
    ) -> Result<Option<Candidate>, TooComplex> {
        let rect = cell.rect;
        let (w, h) = (width(&rect), height(&rect));
        let checkbox = cell.alone
            && CHECKBOX_SIDE.contains(&w)
            && CHECKBOX_SIDE.contains(&h)
            && (w - h).abs() <= CHECKBOX_SKEW;
        let page = &self.shapes.bounds;
        let text = w >= MIN_BOX_WIDTH
            && h >= MIN_BOX_HEIGHT
            && w * h <= MAX_BOX_SHARE * width(page) * height(page);
        if !(checkbox || text) || !self.is_empty(&inset(&rect, 1.5), budget)? {
            return Ok(None);
        }
        if checkbox {
            let label = match self.label_right(&rect, budget)? {
                Some(label) => Some(label),
                None => self.label_left(&rect, budget)?,
            };
            return Ok(Some(Candidate {
                kind: Kind::Checkbox,
                rect: at_least(&rect, MIN_FIELD_SIDE_PT),
                label,
            }));
        }
        let mut label = self.label_left(&rect, budget)?;
        if label.is_none() {
            label = self.label_above(&rect, budget)?;
        }
        if label.is_none() {
            // The cells of a column below its heading are all of that heading.
            budget.spend(found.len())?;
            label = found
                .iter()
                .find(|other| {
                    other.kind == Kind::Text
                        && (other.rect.x0 - rect.x0).abs() <= 2.0 * TOUCH
                        && (other.rect.x1 - rect.x1).abs() <= 2.0 * TOUCH
                        && (other.rect.y1 - rect.y0).abs() <= 2.0 * TOUCH
                })
                .and_then(|other| other.label.clone());
        }
        if label.is_none() && !cell.alone && self.is_corner(&rect, cells, budget)? {
            return Ok(None);
        }
        Ok(Some(Candidate {
            kind: Kind::Text,
            // A box of exactly the smallest height can round to just under a field's smallest.
            rect: at_least(&inset(&rect, 1.0), MIN_FIELD_SIDE_PT),
            label,
        }))
    }

    /// Whether the cell is the one between a table's two headings: there are words in the cell
    /// at its right and in the one below it.
    fn is_corner(
        &self,
        rect: &Rect,
        cells: &[Cell],
        budget: &mut Budget,
    ) -> Result<bool, TooComplex> {
        budget.spend(cells.len())?;
        let same = |a: f32, b: f32| (a - b).abs() <= TOUCH;
        let right = cells.iter().find(|other| {
            same(other.rect.x0, rect.x1)
                && same(other.rect.y0, rect.y0)
                && same(other.rect.y1, rect.y1)
        });
        let below = cells.iter().find(|other| {
            same(other.rect.y0, rect.y1)
                && same(other.rect.x0, rect.x0)
                && same(other.rect.x1, rect.x1)
        });
        let (Some(right), Some(below)) = (right, below) else {
            return Ok(false);
        };
        budget.spend(2 * self.shapes.runs.len())?;
        Ok([right, below].iter().all(|cell| {
            let inside = inset(&cell.rect, 1.5);
            (self.shapes.runs.iter()).any(|run| meet(&inside, &body(&run.area)))
        }))
    }

    /// The fields to write on `line`: the whole line after a label at its left, or what is free
    /// of it after each label above it.
    fn on_line(
        &self,
        line: &HLine,
        cells: &[Cell],
        budget: &mut Budget,
    ) -> Result<Vec<Candidate>, TooComplex> {
        if line.x1 - line.x0 < MIN_LINE_LENGTH {
            return Ok(Vec::new());
        }
        let above = self.runs_on(line, budget)?;
        let mut places = Vec::new();
        if above.is_empty() {
            budget.spend(self.shapes.runs.len())?;
            let label = self
                .shapes
                .runs
                .iter()
                .filter(|run| {
                    // On the line, not beside its middle as the numbers of a chart are.
                    run.upright
                        && run.area.x1 <= line.x0 + TOUCH
                        && line.x0 - run.area.x1 <= LABEL_GAP
                        && line.y >= run.baseline - TOUCH
                        && line.y <= run.baseline + 0.6 * run.size
                })
                .max_by(|a, b| a.area.x1.total_cmp(&b.area.x1));
            if let Some(label) = label {
                places.push((line.x0, line.x1, label));
            }
        } else if above
            .iter()
            .any(|run| ends_with_colon(&run.text) && run.upright)
        {
            for (i, run) in above.iter().enumerate() {
                if run.upright && ends_with_colon(&run.text) {
                    let next = above.get(i + 1);
                    // "Subtotal:   10.00" is filled in already.
                    if next.is_some_and(|next| is_answer(&next.text)) {
                        continue;
                    }
                    let end = next.map_or(line.x1, |next| next.area.x0 - 4.0);
                    places.push((run.area.x1 + 4.0, end, *run));
                }
            }
        } else if let Some(label) = self.row_label(line, budget)? {
            // Without a colon, a line under a heading looks the same: only one of several ruled
            // rows with a short label each is a form's, and nothing else is between such rows.
            budget.spend(self.h.len())?;
            let mut rows = false;
            for other in &self.h {
                let apart = (other.y - line.y).abs();
                if (other.x0 - line.x0).abs() <= TOUCH
                    && (other.x1 - line.x1).abs() <= TOUCH
                    && (8.0..=48.0).contains(&apart)
                    && self.runs_between(line, other, budget)? == 1
                    && self.row_label(other, budget)?.is_some()
                {
                    rows = true;
                    break;
                }
            }
            if rows {
                places.push((label.area.x1 + 4.0, line.x1, label));
            }
        }
        let mut found = Vec::new();
        for (x0, x1, label) in places {
            let height = (label.size * 1.6).clamp(12.0, MAX_LINE_FIELD_HEIGHT);
            let place = Rect {
                x0,
                y0: (line.y - height).max(self.shapes.bounds.y0),
                x1,
                y1: line.y - 0.5,
            };
            if let Some(rect) = self.free_above(place, cells, budget)? {
                found.push(Candidate {
                    kind: Kind::Text,
                    rect,
                    label: Some(label.text.clone()),
                });
            }
        }
        Ok(found)
    }

    /// The runs whose words stand on `line`, from left to right.
    fn runs_on(&self, line: &HLine, budget: &mut Budget) -> Result<Vec<&Run>, TooComplex> {
        budget.spend(self.shapes.runs.len())?;
        let mut runs: Vec<&Run> = self
            .shapes
            .runs
            .iter()
            .filter(|run| {
                run.area.x1 > line.x0 + TOUCH
                    && run.area.x0 < line.x1 - TOUCH
                    && run.baseline <= line.y + TOUCH
                    // Less than a line of words further up, which is another line's.
                    && run.baseline >= line.y - 1.2 * run.size
            })
            .collect();
        runs.sort_by(|a, b| a.area.x0.total_cmp(&b.area.x0));
        Ok(runs)
    }

    /// How many runs stand between the two lines, or on the lower one.
    fn runs_between(&self, a: &HLine, b: &HLine, budget: &mut Budget) -> Result<usize, TooComplex> {
        budget.spend(self.shapes.runs.len())?;
        let (upper, lower) = (a.y.min(b.y) + TOUCH, a.y.max(b.y) + TOUCH);
        Ok(self
            .shapes
            .runs
            .iter()
            .filter(|run| {
                run.area.x1 > a.x0 + TOUCH
                    && run.area.x0 < a.x1 - TOUCH
                    && run.baseline > upper
                    && run.baseline <= lower
            })
            .count())
    }

    /// The one short label at the left of the row that `line` closes, with room after it.
    fn row_label(&self, line: &HLine, budget: &mut Budget) -> Result<Option<&Run>, TooComplex> {
        let runs = self.runs_on(line, budget)?;
        let [run] = runs.as_slice() else {
            return Ok(None);
        };
        let length = line.x1 - line.x0;
        let fits = run.upright
            && run.text.chars().count() <= MAX_ROW_LABEL_CHARS
            && run.area.x0 >= line.x0 - TOUCH
            && run.area.x0 <= line.x0 + 0.2 * length
            && run.area.x1 <= line.x0 + 0.5 * length;
        Ok(fits.then_some(*run))
    }

    /// `place`, which stands on a line, made lower until nothing reaches into it from above;
    /// `None` if there is not enough left or something else is in it.
    fn free_above(
        &self,
        mut place: Rect,
        cells: &[Cell],
        budget: &mut Budget,
    ) -> Result<Option<Rect>, TooComplex> {
        let bounds = &self.shapes.bounds;
        place.x0 = place.x0.max(bounds.x0);
        place.x1 = place.x1.min(bounds.x1);
        place.y1 = place.y1.min(bounds.y1);
        if width(&place) < MIN_LINE_LENGTH {
            return Ok(None);
        }
        budget.spend(
            self.h.len()
                + self.v.len()
                + cells.len()
                + self.shapes.ink.len()
                + self.shapes.runs.len(),
        )?;
        let whole = place;
        let in_the_way = (self.shapes.runs.iter().map(|run| body(&run.area)))
            .chain(
                self.shapes
                    .ink
                    .iter()
                    .filter(|ink| !is_behind(ink, &whole))
                    .copied(),
            )
            .chain(self.h.iter().map(|h| Rect {
                x0: h.x0,
                y0: h.y - 0.5,
                x1: h.x1,
                y1: h.y + 0.5,
            }));
        for other in in_the_way {
            if overlap(place.x0, place.x1, other.x0, other.x1) > 1.0
                && other.y1 > place.y0
                && other.y0 < place.y1 - 0.5
            {
                place.y0 = other.y1 + 0.5;
            }
        }
        let crossed = self.v.iter().any(|v| {
            v.x > place.x0 + TOUCH
                && v.x < place.x1 - TOUCH
                && overlap(place.y0, place.y1, v.y0, v.y1) > 1.0
        });
        if crossed || height(&place) < MIN_LINE_FIELD_HEIGHT {
            return Ok(None);
        }
        Ok(Some(place))
    }

    /// Whether `line` is the top or bottom of closed rectangles for at least half its length.
    fn is_edge(
        &self,
        line: &HLine,
        cells: &[Cell],
        budget: &mut Budget,
    ) -> Result<bool, TooComplex> {
        budget.spend(cells.len())?;
        let (mut tops, mut bottoms) = (0.0, 0.0);
        for Cell { rect, .. } in cells {
            let shared = overlap(line.x0, line.x1, rect.x0, rect.x1);
            if (rect.y0 - line.y).abs() <= TOUCH {
                tops += shared;
            } else if (rect.y1 - line.y).abs() <= TOUCH {
                bottoms += shared;
            }
        }
        Ok(tops.max(bottoms) >= 0.5 * (line.x1 - line.x0))
    }

    /// Nothing is drawn or written in `place`.
    fn is_empty(&self, place: &Rect, budget: &mut Budget) -> Result<bool, TooComplex> {
        let shapes = self.shapes;
        budget.spend(self.h.len() + self.v.len() + shapes.ink.len() + shapes.runs.len())?;
        Ok(!shapes.runs.iter().any(|run| meet(place, &body(&run.area)))
            && !shapes
                .ink
                .iter()
                .any(|ink| meet(place, ink) && !is_behind(ink, place))
            && !self.h.iter().any(|h| {
                h.y > place.y0 + 0.5
                    && h.y < place.y1 - 0.5
                    && overlap(place.x0, place.x1, h.x0, h.x1) > 1.0
            })
            && !self.v.iter().any(|v| {
                v.x > place.x0 + 0.5
                    && v.x < place.x1 - 0.5
                    && overlap(place.y0, place.y1, v.y0, v.y1) > 1.0
            }))
    }

    fn label_left(&self, rect: &Rect, budget: &mut Budget) -> Result<Option<String>, TooComplex> {
        self.label(budget, |run| {
            let gap = rect.x0 - run.area.x1;
            (beside(rect, run) && (-TOUCH..=LABEL_GAP).contains(&gap)).then_some(gap)
        })
    }

    fn label_right(&self, rect: &Rect, budget: &mut Budget) -> Result<Option<String>, TooComplex> {
        self.label(budget, |run| {
            let gap = run.area.x0 - rect.x1;
            (beside(rect, run) && (-TOUCH..=LABEL_GAP).contains(&gap)).then_some(gap)
        })
    }

    fn label_above(&self, rect: &Rect, budget: &mut Budget) -> Result<Option<String>, TooComplex> {
        self.label(budget, |run| {
            let gap = rect.y0 - body(&run.area).y1;
            (overlap(rect.x0, rect.x1, run.area.x0, run.area.x1) > 0.5 * width(&run.area)
                && (-TOUCH..=LABEL_GAP_ABOVE).contains(&gap))
            .then_some(gap)
        })
    }

    /// The words of the upright run for which `gap` is smallest.
    fn label(
        &self,
        budget: &mut Budget,
        gap: impl Fn(&Run) -> Option<f32>,
    ) -> Result<Option<String>, TooComplex> {
        budget.spend(self.shapes.runs.len())?;
        Ok(self
            .shapes
            .runs
            .iter()
            .filter(|run| run.upright)
            .filter_map(|run| gap(run).map(|gap| (gap, run)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, run)| run.text.clone()))
    }

    /// Adds `candidate` unless a field or a suggestion is already there.
    fn keep(
        &self,
        candidate: Candidate,
        found: &mut Vec<Candidate>,
        budget: &mut Budget,
    ) -> Result<(), TooComplex> {
        budget.spend(self.shapes.taken.len() + found.len())?;
        let rect = &candidate.rect;
        let inside = rect.x0 >= self.shapes.bounds.x0
            && rect.y0 >= self.shapes.bounds.y0
            && rect.x1 <= self.shapes.bounds.x1
            && rect.y1 <= self.shapes.bounds.y1;
        let covered = (self.shapes.taken.iter())
            .chain(found.iter().map(|other| &other.rect))
            .any(|other| {
                let shared = overlap(rect.x0, rect.x1, other.x0, other.x1)
                    * overlap(rect.y0, rect.y1, other.y0, other.y1);
                shared > 0.1 * area(rect).min(area(other))
            });
        if !inside || covered {
            return Ok(());
        }
        if found.len() == MAX_DETECTED_FIELDS as usize {
            return Err(TooComplex);
        }
        found.push(candidate);
        Ok(())
    }
}

/// Joins the pieces of a line: a table's borders are often drawn cell by cell.
fn join_horizontal(lines: &[HLine]) -> Vec<HLine> {
    join(lines.iter().map(|h| [h.y, h.x0, h.x1]).collect())
        .into_iter()
        .map(|[y, x0, x1]| HLine { y, x0, x1 })
        .collect()
}

fn join_vertical(lines: &[VLine]) -> Vec<VLine> {
    join(lines.iter().map(|v| [v.x, v.y0, v.y1]).collect())
        .into_iter()
        .map(|[x, y0, y1]| VLine { x, y0, y1 })
        .collect()
}

/// `[across, from, to]`: pieces at most a point apart across that touch become one.
fn join(mut lines: Vec<[f32; 3]>) -> Vec<[f32; 3]> {
    lines.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut joined: Vec<[f32; 3]> = Vec::with_capacity(lines.len());
    let mut rest = lines.as_mut_slice();
    while let Some(first) = rest.first() {
        let limit = first[0] + 1.0;
        let level = rest.iter().take_while(|line| line[0] <= limit).count();
        let (same, others) = rest.split_at_mut(level);
        same.sort_by(|a, b| a[1].total_cmp(&b[1]));
        let start = joined.len();
        for line in same {
            match joined[start..].last_mut() {
                Some(last) if line[1] <= last[2] + TOUCH => last[2] = last[2].max(line[2]),
                _ => joined.push(*line),
            }
        }
        rest = others;
    }
    joined.sort_by(|a, b| a[0].total_cmp(&b[0]));
    joined
}

/// From top to bottom, and from left to right in a row: what is at the same height as the row's
/// first is in it. The fields get their Tab order from this.
fn in_reading_order(mut found: Vec<Candidate>) -> Vec<Candidate> {
    let middle = |c: &Candidate| 0.5 * (c.rect.y0 + c.rect.y1);
    found.sort_by(|a, b| middle(a).total_cmp(&middle(b)));
    let mut rest = found.as_mut_slice();
    while let Some(first) = rest.first() {
        let limit = middle(first) + 6.0;
        let row = rest.iter().take_while(|c| middle(c) <= limit).count();
        let (row, others) = rest.split_at_mut(row);
        row.sort_by(|a, b| a.rect.x0.total_cmp(&b.rect.x0));
        rest = others;
    }
    found
}

fn width(rect: &Rect) -> f32 {
    rect.x1 - rect.x0
}

fn height(rect: &Rect) -> f32 {
    rect.y1 - rect.y0
}

fn area(rect: &Rect) -> f32 {
    width(rect) * height(rect)
}

fn within(value: f32, from: f32, to: f32) -> bool {
    value >= from - TOUCH && value <= to + TOUCH
}

/// How much two stretches share.
fn overlap(a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

fn meet(a: &Rect, b: &Rect) -> bool {
    overlap(a.x0, a.x1, b.x0, b.x1) > 0.5 && overlap(a.y0, a.y1, b.y0, b.y1) > 0.5
}

/// `ink` goes well beyond `place` on every side: a background, not something in it.
fn is_behind(ink: &Rect, place: &Rect) -> bool {
    ink.x0 < place.x0 - 4.0
        && ink.y0 < place.y0 - 4.0
        && ink.x1 > place.x1 + 4.0
        && ink.y1 > place.y1 + 4.0
}

/// Where the letters of a run are: its area has the font's room above and below them too.
fn body(area: &Rect) -> Rect {
    let room = 0.15 * height(area);
    Rect {
        y0: area.y0 + room,
        y1: area.y1 - room,
        ..*area
    }
}

fn inset(rect: &Rect, by: f32) -> Rect {
    Rect {
        x0: rect.x0 + by,
        y0: rect.y0 + by,
        x1: rect.x1 - by,
        y1: rect.y1 - by,
    }
}

/// `rect` made larger about its centre so that no side is shorter than `side`.
fn at_least(rect: &Rect, side: f32) -> Rect {
    // A little more: the sum below must not round to just under it.
    let side = side + 0.01;
    let dx = (0.5 * (side - width(rect))).max(0.0);
    let dy = (0.5 * (side - height(rect))).max(0.0);
    Rect {
        x0: rect.x0 - dx,
        y0: rect.y0 - dy,
        x1: rect.x1 + dx,
        y1: rect.y1 + dy,
    }
}

/// On the same line of the page: they share at least half the height of the lower one.
fn beside(rect: &Rect, run: &Run) -> bool {
    let body = body(&run.area);
    overlap(rect.y0, rect.y1, body.y0, body.y1) >= 0.5 * height(rect).min(height(&body))
}

fn ends_with_colon(text: &str) -> bool {
    text.trim_end().ends_with([':', '：', '︰', '﹕'])
}

/// Words after a label are what was filled in if one of them is a number, with or without a sign
/// or a currency mark. What is in parentheses or after a slash is a hint ("(max. 50 words)",
/// "/ 100"), and "m²" is a unit.
fn is_answer(text: &str) -> bool {
    if ends_with_colon(text) {
        return false;
    }
    let mut open = 0_usize;
    let mut after_slash = false;
    for word in text.split_whitespace() {
        // "NT$1,200", but not a "$" alone.
        let number = word
            .rsplit(['$', '＄', '€', '£', '¥', '￥', '₩', '₹'])
            .find(|part| !part.is_empty())
            .unwrap_or_default()
            .trim_start_matches(['+', '-', '−']);
        if open == 0
            && !after_slash
            && number.starts_with(|c: char| matches!(c, '0'..='9' | '０'..='９'))
        {
            return true;
        }
        for c in word.chars() {
            match c {
                '(' | '（' => open += 1,
                ')' | '）' => open = open.saturating_sub(1),
                _ => {}
            }
        }
        after_slash = word.ends_with(['/', '／']);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> PageShapes {
        PageShapes {
            bounds: Rect {
                x0: 0.0,
                y0: 0.0,
                x1: 612.0,
                y1: 792.0,
            },
            h: Vec::new(),
            v: Vec::new(),
            ink: Vec::new(),
            runs: Vec::new(),
            taken: Vec::new(),
        }
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    impl PageShapes {
        fn line(mut self, x0: f32, x1: f32, y: f32) -> Self {
            self.h.push(HLine { y, x0, x1 });
            self
        }

        fn frame(mut self, x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
            self.h
                .extend([HLine { y: y0, x0, x1 }, HLine { y: y1, x0, x1 }]);
            self.v
                .extend([VLine { x: x0, y0, y1 }, VLine { x: x1, y0, y1 }]);
            self
        }

        /// 12-point words six points wide a letter, standing on `baseline`.
        fn words(mut self, x0: f32, baseline: f32, text: &str) -> Self {
            self.runs.push(Run {
                area: rect(
                    x0,
                    baseline - 11.0,
                    x0 + 6.0 * text.chars().count() as f32,
                    baseline + 3.0,
                ),
                baseline,
                size: 12.0,
                text: text.to_owned(),
                upright: true,
            });
            self
        }

        fn grid(mut self, xs: &[f32], ys: &[f32]) -> Self {
            let (x0, x1) = (xs[0], xs[xs.len() - 1]);
            let (y0, y1) = (ys[0], ys[ys.len() - 1]);
            self.h.extend(ys.iter().map(|&y| HLine { y, x0, x1 }));
            self.v.extend(xs.iter().map(|&x| VLine { x, y0, y1 }));
            self
        }

        /// Kind and label of what is found.
        fn found(&self) -> Vec<(Kind, Option<String>)> {
            detect(self)
                .unwrap()
                .into_iter()
                .map(|c| (c.kind, c.label))
                .collect()
        }
    }

    fn text(label: &str) -> (Kind, Option<String>) {
        (Kind::Text, Some(label.to_owned()))
    }

    #[test]
    fn a_line_after_a_label_is_a_text_field_on_the_line() {
        let shapes = page().words(72.0, 100.0, "Name").line(100.0, 300.0, 102.0);
        let found = detect(&shapes).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label.as_deref(), Some("Name"));
        let field = found[0].rect;
        assert_eq!((field.x0, field.x1, field.y1), (100.0, 300.0, 101.5));
        assert!((12.0..=24.0).contains(&height(&field)));
    }

    #[test]
    fn a_line_without_a_label_or_beside_the_middle_of_one_is_nothing() {
        assert!(page().line(100.0, 300.0, 102.0).found().is_empty());
        // The numbers of a chart's grid lines, and a rule that goes on after a heading.
        let chart = page().words(72.0, 100.0, "50").line(90.0, 400.0, 96.0);
        assert!(chart.found().is_empty());
        // Too far away, and too short.
        let far = page().words(72.0, 100.0, "Name").line(140.0, 300.0, 102.0);
        assert!(far.found().is_empty());
        let short = page().words(72.0, 100.0, "Name").line(100.0, 120.0, 102.0);
        assert!(short.found().is_empty());
    }

    #[test]
    fn underlined_words_and_the_rule_under_a_heading_are_nothing() {
        let underlined = page()
            .words(72.0, 100.0, "See")
            .words(100.0, 100.0, "the terms of use")
            .line(100.0, 196.0, 102.0);
        assert!(underlined.found().is_empty());
        let heading = page()
            .words(72.0, 100.0, "Introduction")
            .line(72.0, 540.0, 106.0);
        assert!(heading.found().is_empty());
    }

    #[test]
    fn labels_with_a_colon_share_the_line_below_them() {
        let shapes = page()
            .words(72.0, 100.0, "姓名：")
            .words(300.0, 100.0, "電話：")
            .line(72.0, 540.0, 104.0);
        assert_eq!(shapes.found(), [text("姓名："), text("電話：")]);
        let found = detect(&shapes).unwrap();
        assert!(found[0].rect.x0 > 90.0 && found[0].rect.x1 < 300.0);
        assert!(found[1].rect.x0 > 318.0 && found[1].rect.x1 == 540.0);
    }

    #[test]
    fn ruled_rows_with_a_short_label_each_are_fields() {
        let rows = page()
            .words(72.0, 100.0, "Name")
            .line(72.0, 400.0, 106.0)
            .words(72.0, 124.0, "City")
            .line(72.0, 400.0, 130.0);
        assert_eq!(rows.found(), [text("Name"), text("City")]);
        // A table without vertical lines has words in its other columns.
        let table = page()
            .words(72.0, 100.0, "Name")
            .words(300.0, 100.0, "Ada")
            .line(72.0, 400.0, 106.0)
            .words(72.0, 124.0, "City")
            .words(300.0, 124.0, "London")
            .line(72.0, 400.0, 130.0);
        assert!(table.found().is_empty());
    }

    #[test]
    fn rules_under_headings_with_text_between_them_are_nothing() {
        let headings = page()
            .words(72.0, 100.0, "Scope")
            .line(72.0, 540.0, 106.0)
            .words(72.0, 120.0, "What this is about.")
            .words(72.0, 140.0, "Terms")
            .line(72.0, 540.0, 146.0)
            .words(72.0, 160.0, "What the words mean.")
            .words(72.0, 180.0, "Costs")
            .line(72.0, 540.0, 186.0);
        assert!(headings.found().is_empty());
    }

    #[test]
    fn an_amount_after_a_label_is_an_answer_and_a_unit_is_not() {
        let filled = page()
            .words(72.0, 100.0, "Subtotal:")
            .words(480.0, 100.0, "10.00")
            .line(72.0, 540.0, 104.0);
        assert!(filled.found().is_empty());
        let next_free = page()
            .words(72.0, 100.0, "Phone:")
            .words(150.0, 100.0, "555 0100")
            .words(300.0, 100.0, "Fax:")
            .line(72.0, 540.0, 104.0);
        assert_eq!(next_free.found(), [text("Fax:")]);
        let unit = page()
            .words(72.0, 100.0, "Height:")
            .words(500.0, 100.0, "cm")
            .line(72.0, 540.0, 104.0);
        assert_eq!(unit.found(), [text("Height:")]);
        // A label with a number is a label.
        let numbered = page()
            .words(72.0, 100.0, "Name:")
            .words(300.0, 100.0, "Phone 2:")
            .line(72.0, 540.0, 104.0);
        assert_eq!(numbered.found(), [text("Name:"), text("Phone 2:")]);
    }

    #[test]
    fn numbers_in_units_and_hints_are_no_answers() {
        for hint in [
            "m²",
            "m2",
            "$",
            "NT$",
            "/ 100",
            "/100",
            "／ 100",
            "(e.g. 1990/01/31)",
            "(max. 50 words)",
            "（最多 50 字）",
            "( 1 - 5 ) points",
            "",
        ] {
            let shapes = page()
                .words(72.0, 100.0, "Score:")
                .words(400.0, 100.0, hint)
                .line(72.0, 540.0, 104.0);
            assert!(!is_answer(hint), "{hint}");
            if !hint.is_empty() {
                assert_eq!(shapes.found(), [text("Score:")], "{hint}");
            }
        }
        for answer in [
            "10.00",
            "-10.00",
            "+886 2 555",
            "$10.00",
            "$ 10.00",
            "-$10.00",
            "$-10.00",
            "NT$1,200",
            "€ 5",
            "10.00 €",
            "1990/01/31",
            "May 5, 1990",
            "(net) 10.00",
            "85 / 100",
            "１２",
            "5 m²",
        ] {
            let shapes = page()
                .words(72.0, 100.0, "Score:")
                .words(400.0, 100.0, answer)
                .line(72.0, 540.0, 104.0);
            assert!(shapes.found().is_empty(), "{answer}");
        }
    }

    #[test]
    fn the_corner_between_a_tables_headings_is_nothing() {
        let headings = page()
            .grid(&[72.0, 200.0, 328.0], &[100.0, 124.0, 148.0])
            .words(240.0, 116.0, "Monday")
            .words(80.0, 140.0, "Morning");
        let found = detect(&headings).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].rect.x0 > 200.0 && found[0].rect.y0 > 124.0);
        // The same place with words at its left is a field.
        let named = headings.words(30.0, 116.0, "Shift");
        assert_eq!(named.found().len(), 2);
        // So is an empty cell with words only beside or only below it.
        let beside = page()
            .grid(&[72.0, 200.0, 328.0], &[100.0, 124.0])
            .words(240.0, 116.0, "Monday");
        assert_eq!(beside.found().len(), 1);
    }

    #[test]
    fn a_line_crossed_by_another_is_not_written_on() {
        let mut shapes = page().words(72.0, 100.0, "Name").line(100.0, 300.0, 102.0);
        let crossing = VLine {
            x: 200.0,
            y0: 80.0,
            y1: 101.0,
        };
        shapes.v.push(crossing);
        assert!(shapes.found().is_empty());
        // One at its end is the side of a box.
        shapes.v[0].x = 300.0;
        assert_eq!(shapes.found(), [text("Name")]);
    }

    #[test]
    fn a_small_box_that_is_no_square_is_no_check_box() {
        assert!(page().frame(72.0, 100.0, 82.0, 116.0).found().is_empty());
        assert_eq!(page().frame(72.0, 100.0, 82.0, 111.0).found().len(), 1);
    }

    /// Without the limit the steps alone would end this, far later.
    #[test]
    fn the_places_where_lines_meet_are_limited_too() {
        let cells = |lines: usize| {
            let at: Vec<f32> = (0..lines).map(|n| 5.0 * n as f32).collect();
            let shapes = page().grid(&at, &at);
            let page = Page {
                shapes: &shapes,
                h: join_horizontal(&shapes.h),
                v: join_vertical(&shapes.v),
            };
            page.cells(&mut Budget(usize::MAX)).map(|_| ())
        };
        assert_eq!(cells(200), Ok(()));
        assert_eq!(cells(201), Err(TooComplex));
    }

    #[test]
    fn a_place_made_larger_is_never_a_rounding_short() {
        for n in 0..5_000 {
            let at = 0.1 * n as f32;
            let grown = at_least(&rect(at, at, at + 6.1, at + 6.1), MIN_FIELD_SIDE_PT);
            assert!(width(&grown) >= MIN_FIELD_SIDE_PT, "{at}");
            assert!(height(&grown) >= MIN_FIELD_SIDE_PT, "{at}");
        }
    }

    /// A box just high enough, wherever it is: made smaller by a point on each side, it can round
    /// to just under the height that a field must have.
    #[test]
    fn the_smallest_box_gives_a_field_that_is_high_enough() {
        for n in 0..4_000 {
            let top = 1.0 + 0.0173 * n as f32;
            let shapes = page().frame(120.0, top, 300.0, top + 10.0);
            for field in detect(&shapes).unwrap() {
                assert!(height(&field.rect) >= MIN_FIELD_SIDE_PT, "{top}");
            }
        }
    }

    #[test]
    fn an_empty_box_is_a_text_field_and_a_full_one_is_nothing() {
        let shapes = page()
            .words(72.0, 114.0, "Address")
            .frame(120.0, 100.0, 300.0, 120.0);
        assert_eq!(shapes.found(), [text("Address")]);
        assert_eq!(
            detect(&shapes).unwrap()[0].rect,
            rect(121.0, 101.0, 299.0, 119.0)
        );
        assert!(shapes.words(130.0, 114.0, "x").found().is_empty());
        // A page's frame.
        assert!(page().frame(20.0, 20.0, 590.0, 770.0).found().is_empty());
    }

    #[test]
    fn a_picture_in_a_box_fills_it_and_one_behind_it_does_not() {
        let mut shapes = page().frame(120.0, 100.0, 300.0, 120.0);
        shapes.ink = vec![rect(0.0, 0.0, 612.0, 792.0)];
        assert_eq!(shapes.found().len(), 1);
        shapes.ink = vec![rect(121.0, 101.0, 140.0, 119.0)];
        assert!(shapes.found().is_empty());
    }

    #[test]
    fn the_empty_cells_of_a_table_take_the_words_beside_or_above_them() {
        let shapes = page()
            .grid(&[72.0, 200.0, 400.0], &[100.0, 124.0, 148.0, 172.0])
            .words(170.0, 116.0, "Item")
            .words(204.0, 116.0, "Price");
        // The first column's empty cells, below "Item", and the second's, below "Price".
        assert_eq!(
            shapes.found(),
            [text("Item"), text("Price"), text("Item"), text("Price")]
        );
        let form = page()
            .grid(&[72.0, 120.0, 400.0], &[100.0, 124.0, 148.0])
            .words(90.0, 116.0, "姓名")
            .words(90.0, 140.0, "地址");
        assert_eq!(form.found(), [text("姓名"), text("地址")]);
    }

    #[test]
    fn a_border_drawn_in_pieces_is_one_border() {
        let mut shapes = page().words(72.0, 114.0, "City");
        for x in [100.0, 150.0, 200.0] {
            shapes = shapes.line(x, x + 49.0, 100.0).line(x, x + 49.0, 120.4);
        }
        shapes.v = vec![
            VLine {
                x: 100.0,
                y0: 100.0,
                y1: 110.0,
            },
            VLine {
                x: 100.3,
                y0: 111.0,
                y1: 120.0,
            },
            VLine {
                x: 249.0,
                y0: 100.0,
                y1: 120.0,
            },
        ];
        assert_eq!(shapes.found(), [text("City")]);
    }

    #[test]
    fn a_small_square_is_a_check_box_named_by_what_follows_it() {
        let shapes = page()
            .frame(72.0, 100.0, 82.0, 110.0)
            .words(86.0, 109.0, "Yes")
            .frame(120.0, 100.0, 127.0, 107.0)
            .words(134.0, 109.0, "No");
        assert_eq!(
            shapes.found(),
            [
                (Kind::Checkbox, Some("Yes".to_owned())),
                (Kind::Checkbox, Some("No".to_owned()))
            ]
        );
        // The second is smaller than a field may be, and grows about its centre.
        let second = detect(&shapes).unwrap()[1].rect;
        assert!(width(&second) >= MIN_FIELD_SIDE_PT && height(&second) >= MIN_FIELD_SIDE_PT);
        assert!((second.x0 + second.x1 - 247.0).abs() < 0.01);
    }

    #[test]
    fn the_boxes_of_single_characters_are_not_check_boxes() {
        let xs: Vec<f32> = (0..=10).map(|n| 100.0 + 18.0 * n as f32).collect();
        let shapes = page().words(72.0, 114.0, "ID").grid(&xs, &[100.0, 118.0]);
        assert!(shapes.found().is_empty());
    }

    #[test]
    fn a_square_with_a_mark_in_it_is_nothing() {
        let mut shapes = page().frame(72.0, 100.0, 82.0, 110.0);
        shapes.ink = vec![rect(74.0, 102.0, 80.0, 108.0)];
        assert!(shapes.found().is_empty());
    }

    #[test]
    fn places_that_have_a_field_are_not_suggested_again() {
        let mut shapes = page()
            .words(72.0, 100.0, "Name")
            .line(100.0, 300.0, 102.0)
            .frame(100.0, 200.0, 300.0, 220.0);
        assert_eq!(shapes.found().len(), 2);
        shapes.taken = vec![
            rect(100.0, 84.0, 300.0, 102.0),
            rect(101.0, 201.0, 299.0, 219.0),
        ];
        assert!(shapes.found().is_empty());
    }

    #[test]
    fn turned_words_are_no_label_but_take_up_room() {
        let mut shapes = page().words(72.0, 100.0, "Name").line(100.0, 300.0, 102.0);
        shapes.runs[0].upright = false;
        assert!(shapes.found().is_empty());
        let mut shapes = page()
            .frame(100.0, 200.0, 300.0, 220.0)
            .words(110.0, 214.0, "x");
        shapes.runs[0].upright = false;
        assert!(shapes.found().is_empty());
    }

    #[test]
    fn a_field_on_a_line_stays_below_the_line_of_words_above() {
        let shapes = page()
            .words(72.0, 90.0, "The person who signs this page says so")
            .words(72.0, 104.0, "Name")
            .line(100.0, 300.0, 106.0);
        let found = detect(&shapes).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].rect.y0 >= 90.0);
    }

    #[test]
    fn every_limit_ends_in_too_complex() {
        // More suggestions than are made.
        let ys: Vec<f32> = (0..=60).map(|n| 20.0 + 12.0 * n as f32).collect();
        let shapes = page().grid(&[72.0, 172.0, 272.0, 372.0, 472.0], &ys);
        assert_eq!(detect(&shapes), Err(TooComplex));
        // More places where lines meet.
        let many: Vec<f32> = (0..=300).map(|n| 10.0 + 2.5 * n as f32).collect();
        let shapes = page().grid(&many, &many);
        assert_eq!(detect(&shapes), Err(TooComplex));
        // More lines, and more words.
        let mut shapes = page();
        shapes.h = vec![
            HLine {
                y: 1.0,
                x0: 0.0,
                x1: 50.0
            };
            MAX_DETECTION_SHAPES + 1
        ];
        assert_eq!(detect(&shapes), Err(TooComplex));
        let mut shapes = page().words(72.0, 100.0, "x");
        shapes.runs = vec![shapes.runs[0].clone(); MAX_DETECTION_TEXT_RUNS + 1];
        assert_eq!(detect(&shapes), Err(TooComplex));
        // More comparisons.
        let shapes = page()
            .words(72.0, 114.0, "Address")
            .frame(120.0, 100.0, 300.0, 120.0);
        assert_eq!(detect_within(&shapes, 5), Err(TooComplex));
        assert!(detect_within(&shapes, 1_000).is_ok());
    }

    /// Lines and words anywhere, also outside the page and in no order: whatever is suggested is
    /// on the page, large enough, and clear of the rest.
    #[test]
    fn suggestions_are_on_the_page_and_apart_for_random_pages() {
        let mut seed = 929_u32;
        let mut next = move |max: f32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as f32 / 65_536.0 * max
        };
        let mut total = 0;
        for _ in 0..300 {
            let mut shapes = page();
            for _ in 0..25 {
                let (x, y) = (next(700.0) - 40.0, next(880.0) - 40.0);
                let (w, h) = (next(200.0), 6.0 + next(30.0));
                shapes = match next(3.0) as u32 {
                    0 => shapes.line(x, x + w, y),
                    1 => shapes.frame(x, y, x + w, y + h),
                    _ => shapes.words(x, y, "Label:"),
                };
            }
            let found = detect(&shapes).unwrap();
            total += found.len();
            for (i, a) in found.iter().enumerate() {
                assert!(a.rect.x0 >= 0.0 && a.rect.x1 <= 612.0, "{a:?}");
                assert!(a.rect.y0 >= 0.0 && a.rect.y1 <= 792.0, "{a:?}");
                assert!(width(&a.rect) >= MIN_FIELD_SIDE_PT, "{a:?}");
                assert!(height(&a.rect) >= MIN_FIELD_SIDE_PT, "{a:?}");
                for b in &found[i + 1..] {
                    let shared = overlap(a.rect.x0, a.rect.x1, b.rect.x0, b.rect.x1)
                        * overlap(a.rect.y0, a.rect.y1, b.rect.y0, b.rect.y1);
                    assert!(shared <= 0.1 * area(&a.rect).min(area(&b.rect)) + 0.01);
                }
            }
        }
        assert!(total > 100, "{total}");
    }
}
