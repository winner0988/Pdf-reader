//! Suggesting form fields for one page, and adding the accepted ones as one edit (B9-09, #929,
//! ADR 0030).
//!
//! [`PdfDocument::detect_form_fields`] only reads: it collects the page's straight lines, what
//! else is drawn, its words and the fields it has, and [`geometry`] decides what looks like a
//! place to fill in. Everything collected is bounded; a page with more is
//! [`FieldDetection::TooComplex`], never a partial answer.
//!
//! [`PdfDocument::add_fields`] is `add_field` for each accepted suggestion. All of it is checked
//! before the first change. A failure after that leaves the document half changed in this process
//! and is always [`EngineError::EditNotVerified`], for which the main process drops the document
//! and opens it again with the edits it had before.

mod geometry;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ipc_contract::form_detection::{DetectedField, FieldDetection, NewField, check_new_fields};
use ipc_contract::limits::{
    MAX_DETECTED_NAME_CHARS, MAX_DETECTION_PATH_ITEMS, MAX_DETECTION_SHAPES,
    MAX_DETECTION_TEXT_RUNS, MAX_FIELD_NAME_BYTES, MAX_FIELD_TOOLTIP_BYTES, MAX_FIELDS_PER_PAGE,
};
use ipc_contract::text::{clean_display_text, clean_field_text};
use ipc_contract::types::{NewFieldKind, PageFieldProperties, Rect};
use ipc_contract::validate::check_field_name;
use mupdf::pdf::PdfPage;
use mupdf::text_page::TextBlockType;
use mupdf::{
    ColorParams, Colorspace, Device, Image, Matrix, NativeDevice, Path, PathWalker, Shade,
    StrokeState, TextPageFlags, WriteMode,
};

use super::form_edits::{
    AddingFields, check_page_has_room, check_rect_in_page, collect_existing_full_names,
};
use super::{EngineError, PdfDocument};
use geometry::{Candidate, HLine, Kind, PageShapes, Run, TooComplex, VLine};

/// A filled rectangle no thicker than this is a line, and so is a stroke.
const MAX_LINE_WIDTH: f32 = 3.0;
/// How far a line may be from horizontal or vertical over its length.
const MAX_LINE_SLANT: f32 = 0.5;
/// Paint lighter than this fills no place: the shade behind a form's boxes (areas), and white
/// on white (lines).
const LIGHT_AREA: f32 = 0.75;
const LIGHT_LINE: f32 = 0.95;
/// A gap between two characters, in font sizes, that separates two runs of words, and one that
/// is a space.
const RUN_GAP: f32 = 1.25;
const SPACE_GAP: f32 = 0.18;
/// This many underscores in a row are a line to write on.
const MIN_UNDERSCORES: usize = 4;
/// What is kept of a run's words; a label is far shorter.
const MAX_RUN_CHARS: usize = 300;

impl PdfDocument {
    /// Suggests form fields for the page (B9-09, #929), under the conditions of
    /// `page_field_properties`. Strictly read-only.
    pub fn detect_form_fields(&self, page_index: u32) -> Result<FieldDetection, EngineError> {
        // The same answer as the list of the page's fields gives, whatever the reason.
        if let PageFieldProperties::Unusable { reason } = self.page_field_properties(page_index)? {
            return Ok(FieldDetection::Unusable(reason));
        }
        let page = self.pdf_page(page_index)?;
        let Some(shapes) = page_shapes(&page)? else {
            return Ok(FieldDetection::TooComplex);
        };
        let candidates = match geometry::detect(&shapes) {
            Ok(candidates) => candidates,
            Err(TooComplex) => return Ok(FieldDetection::TooComplex),
        };
        let names = collect_existing_full_names(&self.doc)?.all_names;
        Ok(FieldDetection::Found(named(candidates, names)))
    }

    /// Creates `fields` on the page, all or none (see the module's description).
    pub fn add_fields(&mut self, page_index: u32, fields: &[NewField]) -> Result<(), EngineError> {
        let mut adding = self.check_fields_to_add(page_index, fields)?;
        self.add_each(fields, |document, field| {
            document
                .add_field_among(
                    page_index,
                    field.field_kind,
                    field.rect,
                    &field.properties,
                    Some(&mut adding),
                )
                .map(drop)
        })?;
        self.finish_adding(adding)
            .map_err(|_| EngineError::EditNotVerified("the appearances of the new fields"))?;
        self.check_added(fields)
    }

    /// The form can still be read, and has every new name: a form that was at the limit
    /// of what is walked would otherwise never be editable again.
    fn check_added(&self, fields: &[NewField]) -> Result<(), EngineError> {
        let after = collect_existing_full_names(&self.doc)
            .map_err(|_| EngineError::EditNotVerified("the form after its new fields"))?;
        let all_there = fields
            .iter()
            .filter_map(|field| field.properties.name.as_ref())
            .all(|name| after.all_names.contains(name));
        if !all_there {
            return Err(EngineError::EditNotVerified("the names of the new fields"));
        }
        Ok(())
    }

    /// Everything `add_field` would refuse, for all of `fields` and before any change. Returns
    /// what they have in common, so that it is looked up only once.
    fn check_fields_to_add(
        &self,
        page_index: u32,
        fields: &[NewField],
    ) -> Result<AddingFields, EngineError> {
        self.ensure_form_editable()?;
        check_new_fields(fields).map_err(|_| EngineError::InvalidEdit("invalid new fields"))?;
        if page_index >= self.page_count()? {
            return Err(EngineError::PageOutOfRange(page_index));
        }
        let page = self.pdf_page(page_index)?;
        for field in fields {
            check_rect_in_page(&page, field.rect)?;
        }
        check_page_has_room(&self.doc, page_index, fields.len())?;
        let names = collect_existing_full_names(&self.doc)?.all_names;
        for name in fields.iter().filter_map(|f| f.properties.name.as_deref()) {
            // As `add_field` writes it; the message's check already refuses what this changes.
            if clean_field_text(name, MAX_FIELD_NAME_BYTES as usize, false).0 != name {
                return Err(EngineError::InvalidEdit("invalid field name"));
            }
            if names.contains(name) {
                return Err(EngineError::InvalidEdit("duplicate form field name"));
            }
        }
        Ok(AddingFields {
            page,
            names,
            unfinished: Vec::new(),
        })
    }

    /// Runs `add` for each field. Its first error, whatever it is, says that the document is no
    /// longer what it was.
    fn add_each(
        &mut self,
        fields: &[NewField],
        mut add: impl FnMut(&mut Self, &NewField) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        for field in fields {
            add(self, field)
                .map_err(|_| EngineError::EditNotVerified("a field could not be added"))?;
        }
        Ok(())
    }
}

/// Gives every candidate a name no field has: from its label, or `Text1` and `Check1` as a new
/// field without a name gets (ADR 0030).
fn named(candidates: Vec<Candidate>, mut taken: HashSet<String>) -> Vec<DetectedField> {
    // Where to go on counting for a name, so that many equal labels are not counted from the
    // start each time.
    let mut next: HashMap<String, u32> = HashMap::new();
    candidates
        .into_iter()
        .map(|candidate| {
            let label = candidate
                .label
                .map(|text| clean_display_text(&text, MAX_FIELD_TOOLTIP_BYTES as usize))
                .unwrap_or_default();
            let (kind, default) = match candidate.kind {
                Kind::Text => (NewFieldKind::Text, "Text"),
                Kind::Checkbox => (NewFieldKind::Checkbox, "Check"),
            };
            let base = name_of(&label);
            let mut name = match &base {
                Some(base) => base.clone(),
                None => format!("{default}1"),
            };
            let counter = next.entry(name.clone()).or_insert(2);
            while taken.contains(&name) {
                name = match &base {
                    Some(base) => format!("{base}_{counter}"),
                    None => format!("{default}{counter}"),
                };
                *counter += 1;
            }
            taken.insert(name.clone());
            DetectedField {
                kind,
                rect: candidate.rect,
                name,
                label,
            }
        })
        .collect()
}

/// A field name made of a label: without the marks around it, and without the dot that separates
/// the parts of a full name. `None` if no letter or digit is left.
fn name_of(label: &str) -> Option<String> {
    let mark = |c: char| {
        c.is_whitespace() || (!c.is_alphanumeric() && !matches!(c, ')' | '）' | '(' | '（'))
    };
    let short: String = label
        .trim_matches(mark)
        .chars()
        .map(|c| if c == '.' { ' ' } else { c })
        .take(MAX_DETECTED_NAME_CHARS)
        .collect();
    let name = short.trim_matches(mark).to_owned();
    (name.chars().any(char::is_alphanumeric) && check_field_name(&name).is_ok()).then_some(name)
}

/// What the page is made of; `None` if it is more than is looked at.
fn page_shapes(page: &PdfPage) -> Result<Option<PageShapes>, EngineError> {
    let bounds = page.bounds()?;
    let mut taken = Vec::new();
    for widget in page.widgets() {
        if taken.len() == MAX_FIELDS_PER_PAGE as usize {
            return Ok(None);
        }
        if let Ok(rect) = widget.annotation().rect() {
            taken.extend(area_of([(rect.x0, rect.y0), (rect.x1, rect.y1)]));
        }
    }

    let collector = Rc::new(RefCell::new(Collector::new()?));
    let device = Device::from_native(SharedCollector(Rc::clone(&collector)))?;
    page.run_contents(&device, &Matrix::IDENTITY)?;
    drop(device);
    let mut collector = collector.borrow_mut();
    if collector.overflow {
        return Ok(None);
    }
    let mut shapes = PageShapes {
        bounds: Rect {
            x0: bounds.x0,
            y0: bounds.y0,
            x1: bounds.x1,
            y1: bounds.y1,
        },
        h: std::mem::take(&mut collector.h),
        v: std::mem::take(&mut collector.v),
        ink: std::mem::take(&mut collector.ink),
        runs: Vec::new(),
        taken,
    };
    Ok(collect_words(page, &mut shapes)?.then_some(shapes))
}

/// The page's words as runs, and its rows of underscores as lines; `false` if there are too many.
fn collect_words(page: &PdfPage, shapes: &mut PageShapes) -> Result<bool, EngineError> {
    let text = page.to_text_page(TextPageFlags::empty())?;
    for block in text.blocks() {
        if block.r#type() != TextBlockType::Text {
            continue;
        }
        for line in block.lines() {
            let mut words = Words::default();
            for ch in line.chars() {
                let (quad, origin, size) = (ch.quad(), ch.origin(), ch.size());
                let Some(area) = area_of([
                    (quad.ul.x, quad.ul.y),
                    (quad.ur.x, quad.ur.y),
                    (quad.ll.x, quad.ll.y),
                    (quad.lr.x, quad.lr.y),
                ]) else {
                    continue;
                };
                if !(origin.y.is_finite() && size.is_finite()) {
                    continue;
                }
                let upright = line.wmode() == WriteMode::Horizontal
                    && (quad.ur.y - quad.ul.y).abs() <= 0.05 * size
                    && quad.ur.x >= quad.ul.x
                    && quad.ll.y > quad.ul.y;
                words.push(
                    Glyph {
                        // A character without a Unicode value still takes up room.
                        c: ch.char().unwrap_or('\u{FFFD}'),
                        area,
                        baseline: origin.y,
                        size: size.clamp(1.0, 200.0),
                        upright,
                    },
                    shapes,
                );
                if shapes.runs.len() > MAX_DETECTION_TEXT_RUNS
                    || shapes.h.len() > MAX_DETECTION_SHAPES
                {
                    return Ok(false);
                }
            }
            words.finish(shapes);
        }
    }
    Ok(true)
}

#[derive(Debug, Clone, Copy)]
struct Glyph {
    c: char,
    area: Rect,
    baseline: f32,
    size: f32,
    upright: bool,
}

/// The characters of one line on their way to runs.
#[derive(Default)]
struct Words {
    run: Option<Run>,
    chars: usize,
    /// The underscores just read, not yet known to be a line.
    underscores: Vec<Glyph>,
}

impl Words {
    fn push(&mut self, glyph: Glyph, shapes: &mut PageShapes) {
        if glyph.c.is_whitespace() {
            return;
        }
        if matches!(glyph.c, '_' | '＿') && glyph.upright {
            let apart = self
                .underscores
                .last()
                .is_some_and(|last| (glyph.area.x0 - last.area.x1).abs() > 0.5 * glyph.size);
            if apart {
                self.end_underscores(shapes);
            }
            self.underscores.push(glyph);
            return;
        }
        self.end_underscores(shapes);
        self.add(glyph, shapes);
    }

    fn finish(&mut self, shapes: &mut PageShapes) {
        self.end_underscores(shapes);
        shapes.runs.extend(self.run.take());
    }

    fn end_underscores(&mut self, shapes: &mut PageShapes) {
        let glyphs = std::mem::take(&mut self.underscores);
        if let ([first, .., last], true) = (glyphs.as_slice(), glyphs.len() >= MIN_UNDERSCORES) {
            shapes.runs.extend(self.run.take());
            shapes.h.push(HLine {
                y: first.baseline + 0.1 * first.size,
                x0: first.area.x0,
                x1: last.area.x1,
            });
        } else {
            for glyph in glyphs {
                self.add(glyph, shapes);
            }
        }
    }

    fn add(&mut self, glyph: Glyph, shapes: &mut PageShapes) {
        if let Some(run) = &mut self.run {
            let gap = glyph.area.x0 - run.area.x1;
            let goes_on = run.upright
                && glyph.upright
                && gap <= RUN_GAP * glyph.size
                && gap >= -glyph.size
                && (glyph.baseline - run.baseline).abs() <= 0.5 * glyph.size;
            if goes_on {
                if self.chars < MAX_RUN_CHARS {
                    if gap > SPACE_GAP * glyph.size {
                        run.text.push(' ');
                    }
                    run.text.push(glyph.c);
                    self.chars += 1;
                }
                run.area.x0 = run.area.x0.min(glyph.area.x0);
                run.area.y0 = run.area.y0.min(glyph.area.y0);
                run.area.x1 = run.area.x1.max(glyph.area.x1);
                run.area.y1 = run.area.y1.max(glyph.area.y1);
                run.size = run.size.max(glyph.size);
                return;
            }
        }
        shapes.runs.extend(self.run.take());
        self.chars = 1;
        self.run = Some(Run {
            area: glyph.area,
            baseline: glyph.baseline,
            size: glyph.size,
            text: glyph.c.to_string(),
            upright: glyph.upright,
        });
    }
}

/// The rectangle around `points`; `None` if one is not a number.
fn area_of<const N: usize>(points: [(f32, f32); N]) -> Option<Rect> {
    let mut area = Rect {
        x0: f32::INFINITY,
        y0: f32::INFINITY,
        x1: f32::NEG_INFINITY,
        y1: f32::NEG_INFINITY,
    };
    for (x, y) in points {
        if !(x.is_finite() && y.is_finite()) {
            return None;
        }
        include(&mut area, x, y);
    }
    Some(area)
}

fn include(area: &mut Rect, x: f32, y: f32) {
    area.x0 = area.x0.min(x);
    area.y0 = area.y0.min(y);
    area.x1 = area.x1.max(x);
    area.y1 = area.y1.max(y);
}

/// Receives what the page draws, words excepted, and keeps no more than the limits.
struct Collector {
    rgb: Colorspace,
    h: Vec<HLine>,
    v: Vec<VLine>,
    ink: Vec<Rect>,
    path_items: usize,
    /// Inside a pattern's tile or a mask: drawn elsewhere than where it is, or not at all.
    hidden: usize,
    overflow: bool,
}

impl Collector {
    fn new() -> Result<Self, EngineError> {
        Ok(Self {
            rgb: Colorspace::device_rgb(),
            h: Vec::new(),
            v: Vec::new(),
            ink: Vec::new(),
            path_items: 0,
            hidden: 0,
            overflow: false,
        })
    }

    fn idle(&self) -> bool {
        self.overflow || self.hidden > 0
    }

    fn count_item(&mut self) {
        self.path_items += 1;
        self.overflow |= self.path_items > MAX_DETECTION_PATH_ITEMS;
    }

    fn check_shapes(&mut self) {
        self.overflow |= self.h.len() + self.v.len() + self.ink.len() > MAX_DETECTION_SHAPES;
    }

    /// How light the paint is, from 0 (black) to 1 (white, or as good as transparent).
    fn lightness(&self, space: &Colorspace, color: &[f32], alpha: f32, params: ColorParams) -> f32 {
        if alpha < 0.1 {
            return 1.0;
        }
        let components = usize::try_from(space.n()).unwrap_or(usize::MAX);
        if color.len() < components {
            return 0.0;
        }
        match space
            .convert_color(color, &self.rgb, None, params)
            .as_deref()
        {
            Ok([r, g, b]) => 0.3 * r + 0.59 * g + 0.11 * b,
            _ => 0.0,
        }
    }

    fn add_ink(&mut self, area: Option<Rect>) {
        if !self.idle() {
            self.ink.extend(area);
            self.check_shapes();
        }
    }

    /// The unit square or an area of a tile, as it is on the page.
    fn add_area(&mut self, area: Rect, ctm: &Matrix) {
        self.add_ink(area_of([
            ctm.transform_xy(area.x0, area.y0),
            ctm.transform_xy(area.x1, area.y0),
            ctm.transform_xy(area.x0, area.y1),
            ctm.transform_xy(area.x1, area.y1),
        ]));
    }

    /// A line from `a` to `b` if it is horizontal or vertical.
    fn add_line(&mut self, a: (f32, f32), b: (f32, f32)) -> bool {
        let (dx, dy) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
        if dy <= MAX_LINE_SLANT && dx >= dy {
            self.h.push(HLine {
                y: 0.5 * (a.1 + b.1),
                x0: a.0.min(b.0),
                x1: a.0.max(b.0),
            });
        } else if dx <= MAX_LINE_SLANT {
            self.v.push(VLine {
                x: 0.5 * (a.0 + b.0),
                y0: a.1.min(b.1),
                y1: a.1.max(b.1),
            });
        } else {
            return false;
        }
        self.check_shapes();
        true
    }
}

/// How a path is painted.
#[derive(Clone, Copy, PartialEq)]
enum Paint {
    /// A thin stroke: its straight parts are lines.
    Thin,
    /// A thick one, or a fill darker or lighter than [`LIGHT_AREA`].
    Thick,
    Dark,
    Light,
}

/// Follows one path, part by part.
struct Walker<'a> {
    collector: &'a mut Collector,
    ctm: Matrix,
    paint: Paint,
    start: (f32, f32),
    at: (f32, f32),
    /// Around the part so far, and around what of it is not a horizontal or vertical line.
    area: Option<Rect>,
    crooked: Option<Rect>,
}

impl Walker<'_> {
    fn go(&mut self, to: (f32, f32), straight: bool, through: &[(f32, f32)]) {
        self.collector.count_item();
        let from = self.at;
        self.at = to;
        if self.collector.overflow || (straight && from == to) {
            return;
        }
        let points = through.iter().copied().chain([from, to]);
        if points
            .clone()
            .any(|(x, y)| !(x.is_finite() && y.is_finite()))
        {
            return;
        }
        let level = straight
            && ((from.0 - to.0).abs() <= MAX_LINE_SLANT || (from.1 - to.1).abs() <= MAX_LINE_SLANT);
        for (x, y) in points {
            grow(&mut self.area, x, y);
            if !level {
                grow(&mut self.crooked, x, y);
            }
        }
        if self.paint == Paint::Thin && level {
            self.collector.add_line(from, to);
        }
    }

    /// The part is complete: what of it is no line takes up room.
    fn end_part(&mut self) {
        let (area, crooked) = (self.area.take(), self.crooked.take());
        match self.paint {
            Paint::Thin => self.collector.add_ink(crooked),
            Paint::Thick => self.collector.add_ink(area),
            Paint::Dark | Paint::Light => {
                let Some(area) = area else { return };
                let (width, height) = (area.x1 - area.x0, area.y1 - area.y0);
                if crooked.is_none() && height <= MAX_LINE_WIDTH && width > height {
                    let y = 0.5 * (area.y0 + area.y1);
                    self.collector.add_line((area.x0, y), (area.x1, y));
                } else if crooked.is_none() && width <= MAX_LINE_WIDTH && height > width {
                    let x = 0.5 * (area.x0 + area.x1);
                    self.collector.add_line((x, area.y0), (x, area.y1));
                } else if self.paint == Paint::Dark {
                    self.collector.add_ink(Some(area));
                }
            }
        }
    }
}

fn grow(area: &mut Option<Rect>, x: f32, y: f32) {
    let area = area.get_or_insert(Rect {
        x0: x,
        y0: y,
        x1: x,
        y1: y,
    });
    include(area, x, y);
}

impl PathWalker for &mut Walker<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.collector.count_item();
        self.end_part();
        self.at = self.ctm.transform_xy(x, y);
        self.start = self.at;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = self.ctm.transform_xy(x, y);
        self.go(to, true, &[]);
    }

    fn curve_to(&mut self, cx1: f32, cy1: f32, cx2: f32, cy2: f32, ex: f32, ey: f32) {
        let ctm = self.ctm.clone();
        self.go(
            ctm.transform_xy(ex, ey),
            false,
            &[ctm.transform_xy(cx1, cy1), ctm.transform_xy(cx2, cy2)],
        );
    }

    fn close(&mut self) {
        let start = self.start;
        self.go(start, true, &[]);
    }
}

impl Collector {
    fn walk(&mut self, path: &Path, ctm: Matrix, paint: Paint) {
        let mut walker = Walker {
            collector: self,
            ctm,
            paint,
            start: (0.0, 0.0),
            at: (0.0, 0.0),
            area: None,
            crooked: None,
        };
        if path.walk(&mut walker).is_err() {
            walker.collector.overflow = true;
        }
        walker.end_part();
    }
}

struct SharedCollector(Rc<RefCell<Collector>>);

impl NativeDevice for SharedCollector {
    fn fill_path(
        &mut self,
        path: &Path,
        _even_odd: bool,
        ctm: Matrix,
        space: &Colorspace,
        color: &[f32],
        alpha: f32,
        params: ColorParams,
    ) {
        let mut collector = self.0.borrow_mut();
        if collector.idle() {
            return;
        }
        let lightness = collector.lightness(space, color, alpha, params);
        if lightness < LIGHT_LINE {
            let paint = if lightness < LIGHT_AREA {
                Paint::Dark
            } else {
                Paint::Light
            };
            collector.walk(path, ctm, paint);
        }
    }

    fn stroke_path(
        &mut self,
        path: &Path,
        stroke: &StrokeState,
        ctm: Matrix,
        space: &Colorspace,
        color: &[f32],
        alpha: f32,
        params: ColorParams,
    ) {
        let mut collector = self.0.borrow_mut();
        if collector.idle() || collector.lightness(space, color, alpha, params) >= LIGHT_LINE {
            return;
        }
        let paint = if stroke.line_width() * ctm.expansion() <= MAX_LINE_WIDTH {
            Paint::Thin
        } else {
            Paint::Thick
        };
        collector.walk(path, ctm, paint);
    }

    fn fill_shade(&mut self, _shade: &Shade, _ctm: Matrix, _alpha: f32, _params: ColorParams) {
        // How far it goes is only in its clip; most are the background of a whole block.
    }

    fn fill_image(&mut self, _image: &Image, ctm: Matrix, _alpha: f32, _params: ColorParams) {
        self.0.borrow_mut().add_area(UNIT, &ctm);
    }

    fn fill_image_mask(
        &mut self,
        _image: &Image,
        ctm: Matrix,
        _space: &Colorspace,
        _color: &[f32],
        _alpha: f32,
        _params: ColorParams,
    ) {
        self.0.borrow_mut().add_area(UNIT, &ctm);
    }

    fn begin_mask(
        &mut self,
        _area: mupdf::Rect,
        _luminosity: bool,
        _space: &Colorspace,
        _color: &[f32],
        _params: ColorParams,
    ) {
        self.0.borrow_mut().hidden += 1;
    }

    fn end_mask(&mut self, _function: &mupdf::Function) {
        let mut collector = self.0.borrow_mut();
        collector.hidden = collector.hidden.saturating_sub(1);
    }

    fn begin_tile(
        &mut self,
        area: mupdf::Rect,
        _view: mupdf::Rect,
        _x_step: f32,
        _y_step: f32,
        ctm: Matrix,
        _id: Option<std::num::NonZero<i32>>,
        _doc_id: Option<std::num::NonZero<i32>>,
    ) -> Option<std::num::NonZero<i32>> {
        let mut collector = self.0.borrow_mut();
        collector.add_area(
            Rect {
                x0: area.x0,
                y0: area.y0,
                x1: area.x1,
                y1: area.y1,
            },
            &ctm,
        );
        collector.hidden += 1;
        None
    }

    fn end_tile(&mut self) {
        let mut collector = self.0.borrow_mut();
        collector.hidden = collector.hidden.saturating_sub(1);
    }
}

const UNIT: Rect = Rect {
    x0: 0.0,
    y0: 0.0,
    x1: 1.0,
    y1: 1.0,
};

#[cfg(test)]
mod tests {
    use super::super::form_edits::WALKS;
    use super::*;
    use ipc_contract::types::NewFieldProperties;
    use ipc_contract::validate::Validate;

    fn candidate(kind: Kind, label: Option<&str>) -> Candidate {
        Candidate {
            kind,
            rect: Rect {
                x0: 72.0,
                y0: 100.0,
                x1: 200.0,
                y1: 120.0,
            },
            label: label.map(str::to_owned),
        }
    }

    fn names(labels: &[Option<&str>], taken: &[&str]) -> Vec<String> {
        let candidates = labels
            .iter()
            .map(|label| candidate(Kind::Text, *label))
            .collect();
        let taken = taken.iter().map(|name| (*name).to_owned()).collect();
        let fields = named(candidates, taken);
        FieldDetection::Found(fields.clone()).validate().unwrap();
        fields.into_iter().map(|field| field.name).collect()
    }

    #[test]
    fn names_are_the_labels_without_their_marks() {
        assert_eq!(
            names(
                &[
                    Some("姓名："),
                    Some("* E-mail :"),
                    Some("No. 3.1"),
                    Some("Phone (home):")
                ],
                &[]
            ),
            ["姓名", "E-mail", "No  3 1", "Phone (home)"]
        );
        let long = "長".repeat(100);
        assert_eq!(names(&[Some(&long)], &[])[0].chars().count(), 40);
    }

    #[test]
    fn a_name_is_never_used_twice() {
        assert_eq!(
            names(
                &[Some("Name"), Some("Name"), Some("Name:"), Some("Name_2")],
                &["Name_3"]
            ),
            ["Name", "Name_2", "Name_4", "Name_2_2"]
        );
        assert_eq!(
            names(&[None, Some("—"), Some("Text2"), None], &["Text1"]),
            ["Text2", "Text3", "Text2_2", "Text4"]
        );
        let boxes = named(
            vec![
                candidate(Kind::Checkbox, None),
                candidate(Kind::Checkbox, None),
            ],
            HashSet::new(),
        );
        assert_eq!(boxes[1].name, "Check2");
    }

    #[test]
    fn hostile_labels_give_clean_names_and_tooltips() {
        let fields = named(
            vec![candidate(Kind::Text, Some("a\u{202E}b\u{0}\nc\u{200B}:"))],
            HashSet::new(),
        );
        assert_eq!(fields[0].name, "ab c");
        assert_eq!(fields[0].label, "ab c:");
        let long = "x".repeat(5_000);
        assert_eq!(
            named(vec![candidate(Kind::Text, Some(&long))], HashSet::new())[0]
                .label
                .len(),
            1_024
        );
    }

    /// Any error after the first change, also one that would normally mean that nothing was
    /// changed, is the one for which the main process opens the document again.
    #[test]
    fn a_failure_in_the_middle_says_that_the_document_changed() {
        let bytes = include_bytes!("../../../../tests/corpus/benign/single-page.pdf");
        let mut document = PdfDocument::open(bytes, None).unwrap();
        let fields: Vec<NewField> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, name)| NewField {
                field_kind: NewFieldKind::Text,
                rect: Rect {
                    x0: 72.0,
                    y0: 100.0 + 30.0 * i as f32,
                    x1: 200.0,
                    y1: 120.0 + 30.0 * i as f32,
                },
                properties: NewFieldProperties {
                    name: Some((*name).to_owned()),
                    ..NewFieldProperties::default()
                },
            })
            .collect();
        for error in [
            EngineError::InvalidEdit("late"),
            EngineError::PageOutOfRange(0),
        ] {
            let mut error = Some(error);
            let mut calls = 0;
            let result = document.add_each(&fields, |_, _| {
                calls += 1;
                if calls == 2 {
                    Err(error.take().unwrap())
                } else {
                    Ok(())
                }
            });
            assert!(matches!(result, Err(EngineError::EditNotVerified(_))));
            assert_eq!(calls, 2);
        }
        document.add_fields(0, &fields).unwrap();
    }

    /// One page with `fields` text fields without appearances, one below the other.
    fn page_with(fields: usize) -> PdfDocument {
        let refs =
            |from: usize| -> String { (0..fields).map(|n| format!("{} 0 R ", from + n)).collect() };
        let mut objects = vec![
            format!(
                "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{}] >> >>",
                refs(4)
            ),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{}] >>",
                refs(4)
            ),
        ];
        objects.extend((0..fields).map(|n| {
            format!(
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (old{n}) /Rect [400 {0} 420 {1}] >>",
                n % 700,
                n % 700 + 10
            )
        }));
        let objects: Vec<&str> = objects.iter().map(String::as_str).collect();
        PdfDocument::open(&super::super::tests::build_pdf(&objects), None).unwrap()
    }

    fn fields_to_add(count: usize) -> Vec<NewField> {
        (0..count)
            .map(|n| {
                let (x, y) = (20.0 + 40.0 * (n % 8) as f32, 20.0 + 20.0 * (n / 8) as f32);
                let checkbox = n % 3 == 1;
                NewField {
                    field_kind: if checkbox {
                        NewFieldKind::Checkbox
                    } else {
                        NewFieldKind::Text
                    },
                    rect: Rect {
                        x0: x,
                        y0: y,
                        x1: x + if checkbox { 10.0 } else { 30.0 },
                        y1: y + 10.0,
                    },
                    properties: NewFieldProperties {
                        name: Some(format!("new{n}")),
                        tooltip: Some("姓名 name".to_owned()),
                        ..NewFieldProperties::default()
                    },
                }
            })
            .collect()
    }

    /// Loading the page and walking the form take time for everything that is there already: with
    /// a full page, once for each new field took longer than the worker may take.
    #[test]
    fn many_fields_walk_the_page_and_the_form_no_more_often_than_one() {
        let walks = |count: usize| {
            let mut document = page_with(20);
            let before = WALKS.with(std::cell::Cell::get);
            document.add_fields(0, &fields_to_add(count)).unwrap();
            WALKS.with(std::cell::Cell::get) - before
        };
        let one = walks(1);
        assert!((1..=8).contains(&one), "{one}");
        assert_eq!(walks(3), one);
        assert_eq!(walks(200), one);
    }

    /// Making the appearances in one pass gives those that making the fields one by one gives.
    #[test]
    fn fields_made_together_look_like_those_made_one_by_one() {
        let mut fields = fields_to_add(9);
        fields[4].properties.checked = true;
        fields[6].properties.multiline = true;
        let mut together = page_with(2);
        together.add_fields(0, &fields).unwrap();
        let mut single = page_with(2);
        for field in &fields {
            single
                .add_field(0, field.field_kind, field.rect, &field.properties)
                .unwrap();
        }
        let made = |document: &PdfDocument| -> Vec<_> {
            let page = document.pdf_page(0).unwrap();
            let listed = match document.page_field_properties(0).unwrap() {
                PageFieldProperties::Usable { fields } => fields,
                other => panic!("{other:?}"),
            };
            page.widgets()
                .zip(listed)
                .skip(2)
                .map(|(widget, mut field)| {
                    // The objects are made in another order.
                    field.id = ipc_contract::types::FieldId(1);
                    field.group = field.id;
                    let object = widget.annotation().object();
                    assert!(object.get_dict("Lang").unwrap().is_none());
                    let state = object
                        .get_dict("AS")
                        .unwrap()
                        .map(|state| state.as_name().unwrap().to_vec());
                    let look = object.get_dict("AP").unwrap().unwrap();
                    let look = look.get_dict("N").unwrap().unwrap();
                    let look = if look.is_stream().unwrap() {
                        look
                    } else {
                        look.get_dict("Yes").unwrap().unwrap()
                    };
                    (field, state, look.read_stream().unwrap())
                })
                .collect()
        };
        let (together, single) = (made(&together), made(&single));
        assert_eq!(together.len(), 9);
        assert_eq!(together, single);
    }

    #[test]
    fn a_name_that_is_not_there_afterwards_is_an_error_after_the_change() {
        let mut document = page_with(1);
        let fields = fields_to_add(3);
        assert!(matches!(
            document.check_added(&fields),
            Err(EngineError::EditNotVerified(_))
        ));
        document.add_fields(0, &fields).unwrap();
        document.check_added(&fields).unwrap();
    }

    /// Entries that are no fields count too when the form is walked.
    #[test]
    fn a_form_that_could_not_be_read_afterwards_is_an_error_after_the_change() {
        let form_of = |entries: usize| {
            let fields = "null ".repeat(entries);
            let catalog =
                format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{fields}] >> >>");
            let bytes = super::super::tests::build_pdf(&[
                &catalog,
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            ]);
            PdfDocument::open(&bytes, None).unwrap()
        };
        let limit = super::super::forms::MAX_GROUP_WIDGETS;
        form_of(limit - 2).add_fields(0, &fields_to_add(2)).unwrap();
        assert!(matches!(
            form_of(limit - 1).add_fields(0, &fields_to_add(2)),
            Err(EngineError::EditNotVerified(_))
        ));
    }

    #[test]
    fn a_page_takes_no_more_fields_than_it_may_have() {
        let mut document = page_with(MAX_FIELDS_PER_PAGE as usize - 2);
        assert!(matches!(
            document.add_fields(0, &fields_to_add(3)),
            Err(EngineError::InvalidEdit(_))
        ));
        document.add_fields(0, &fields_to_add(2)).unwrap();
    }

    #[test]
    fn places_that_are_no_numbers_are_dropped() {
        assert_eq!(area_of([(0.0, 0.0), (f32::NAN, 1.0)]), None);
        assert_eq!(area_of([(0.0, f32::INFINITY), (1.0, 1.0)]), None);
        let mut collector = Collector::new().unwrap();
        let mut walker = Walker {
            collector: &mut collector,
            ctm: Matrix::IDENTITY,
            paint: Paint::Thin,
            start: (0.0, 0.0),
            at: (0.0, 5.0),
            area: None,
            crooked: None,
        };
        walker.go((f32::INFINITY, 5.0), true, &[]);
        walker.go((f32::NAN, f32::NAN), true, &[]);
        walker.end_part();
        assert!(collector.h.is_empty() && collector.v.is_empty() && collector.ink.is_empty());
    }
}
