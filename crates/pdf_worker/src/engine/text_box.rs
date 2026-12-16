//! Text boxes (B2-28, ADR 0018, docs/architecture/text-box-engine.md): a FreeText annotation whose
//! words are set in a subset of the font the user chose, and whose appearance is written here.
//!
//! Making one takes two steps. [`prepare_text_box`] reads the font (not trusted: only `skrifa` and
//! `subsetter`, which are memory safe, read it) and cuts it to the glyphs of the words, which
//! gives a model; it needs no document. [`PdfDocument::place_text_box`] sets a model in a box on a
//! page. A model is all that is needed to set the words again, so undo, redo and the crash
//! recovery journal keep the model and never the font, and a box can be moved, resized or given
//! another colour from the file alone.
//!
//! The annotation's dictionary and its appearance are written by hand, and MuPDF is never asked
//! to change a text box afterwards: `set_contents`, `set_rect` and `update()` make MuPDF draw the
//! annotation again from `/DA` (Helvetica, black), and the font and colour are gone.

mod font;
mod layout;
pub(super) mod pdf;

use ipc_contract::limits::{MAX_PAGE_SIDE_PT, MIN_ANNOTATION_SIDE_PT};
use ipc_contract::types::{
    AnnotationId, CalloutLine, FontRefusal, Point, Quad, Rect, Rgb, TextAlign, TextBoxStyle,
};
use ipc_contract::validate::Validate;
use ipc_contract::worker::TextBoxModel;
use mupdf::Buffer;
use mupdf::pdf::{PdfAnnotation, PdfAnnotationType, PdfObject, PdfPage};

pub use font::{inspect_font, prepare_text_box, prepare_text_boxes};
pub(in crate::engine) use layout::needs_layout;

/// The subset of a prepared model cut again from itself, to embed (the model may come from the
/// crash recovery journal; see `font::clean_subset`): edit text (B7-13) sets a line in it.
pub(in crate::engine) fn clean_model_subset(model: &TextBoxModel) -> Result<Vec<u8>, EngineError> {
    model
        .validate()
        .map_err(|_| EngineError::InvalidEdit("the prepared font"))?;
    font::clean_subset(model).ok_or(EngineError::Font(FontRefusal::NotAFont))
}

/// The number in the subset of the glyph of each character of the model's words, in order;
/// `None` if a character has none.
pub(in crate::engine) fn model_glyph_ids(model: &TextBoxModel) -> Option<Vec<u16>> {
    layout::glyphs(model).map(|glyphs| glyphs.iter().map(|glyph| glyph.cid).collect())
}

/// The font of `model` as objects of `doc` (a Type 0 font over the subset, with a `ToUnicode`
/// map): the font, and the stream of its file.
pub(in crate::engine) fn write_model_font(
    doc: &mut mupdf::pdf::PdfDocument,
    model: &TextBoxModel,
    subset: &[u8],
) -> Result<(PdfObject, PdfObject), EngineError> {
    pdf::write_font(doc, model, subset)
}

use super::annotations::{binding_rect, find};
use super::{EngineError, PdfDocument};

/// `text` on one line, `size` points high, in `color`, as a form of its own (a watermark, B3-04):
/// the words are set as a text box's are, in a subset of `font`, so that every reader shows them
/// and search finds them. Gives the form, and how wide and how tall it is, in points.
pub(super) fn line_form(
    doc: &mut mupdf::pdf::PdfDocument,
    font: &TextBoxFont,
    text: &str,
    size: f32,
    color: Rgb,
) -> Result<(PdfObject, f32, f32), EngineError> {
    let font = line_font(doc, font, text)?;
    line_form_in(doc, &font, text, size, color)
}

/// A subset of a font written once into a document, for the lines of [`line_form_in`]: page
/// marks (B3-16) set a number on every page, and one subset serves them all.
pub(super) struct LineFont {
    /// The glyphs of the subset; its bytes are in the document, not here.
    model: TextBoxModel,
    object_number: i32,
}

/// Writes into `doc` a subset of `font` with the glyphs of the characters of `characters`.
pub(super) fn line_font(
    doc: &mut mupdf::pdf::PdfDocument,
    font: &TextBoxFont,
    characters: &str,
) -> Result<LineFont, EngineError> {
    let mut model = prepare_text_box(font, characters)?;
    let subset = font::clean_subset(&model).ok_or(EngineError::Font(FontRefusal::NotAFont))?;
    let (font_object, _) = pdf::write_font(doc, &model, &subset)?;
    model.subset = Vec::new();
    Ok(LineFont {
        model,
        object_number: pdf::object_number(&font_object)?,
    })
}

/// [`line_form`] with a font already in the document, which has the glyphs of `text`.
pub(super) fn line_form_in(
    doc: &mut mupdf::pdf::PdfDocument,
    font: &LineFont,
    text: &str,
    size: f32,
    color: Rgb,
) -> Result<(PdfObject, f32, f32), EngineError> {
    let words = || EngineError::InvalidEdit("the words of a line");
    if text.trim().is_empty() {
        return Err(words());
    }
    let model = TextBoxModel {
        text: text.to_owned(),
        ..font.model.clone()
    };
    let glyphs = layout::glyphs(&model).ok_or_else(words)?;
    let line: f32 = glyphs.iter().map(|glyph| glyph.advance * size).sum();
    // As `layout::lay_out` sets a line: its baseline the ascent below the top, and room for what
    // goes below the baseline under it.
    let ascent = (model.ascent as f32 / 1000.0).max(0.8) * size;
    let descent = (model.descent as f32 / 1000.0).clamp(-1.0, -0.05) * size;
    let width = line + 2.0 * layout::PADDING;
    let height = ascent - descent + 2.0 * layout::PADDING;
    let style = TextBoxStyle {
        size,
        color,
        align: TextAlign::Left,
    };
    // A little wider than the line, so that rounding never breaks it in two.
    let laid = layout::lay_out(&model, &style, (width + 1.0, height)).ok_or_else(words)?;
    let form = pdf::parse(
        doc,
        &format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 {width:.3} {height:.3}] \
             /Resources << /Font << /F0 {} 0 R >> >> >>",
            font.object_number,
        ),
    )?;
    let stream = doc.add_stream(
        &Buffer::from_bytes(laid.content.as_bytes())?,
        Some(&form),
        false,
    )?;
    Ok((stream, width, height))
}

/// What a text box says and how it is set.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBoxSpec<'a> {
    /// Lines are broken at `\n`, and where the box is not wide enough.
    pub text: &'a str,
    /// In points.
    pub size: f32,
    pub color: Rgb,
    pub align: TextAlign,
}

/// A font file, and which font of it is meant (0 unless it is a collection).
#[derive(Debug, Clone, Copy)]
pub struct TextBoxFont<'a> {
    pub bytes: &'a [u8],
    pub face: u32,
    /// What Windows calls it, kept in the text box to find the font again.
    pub name: &'a str,
}

/// What came of a text box that was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextBoxMade {
    /// The font's licence allows a PDF with it to be viewed and printed only (OS/2 `fsType` 4).
    pub view_only: bool,
    /// The text does not fit the height of the box: what is below is cut off.
    pub overflow: bool,
}

/// Whether `annotation` is a text box this app made (a `FreeText` with the app's entry).
pub(super) fn is_text_box(annotation: &PdfAnnotation) -> bool {
    annotation
        .object()
        .get_dict(pdf::KEY)
        .is_ok_and(|entry| entry.is_some())
}

fn finite(rect: Rect) -> bool {
    [rect.x0, rect.y0, rect.x1, rect.y1]
        .iter()
        .all(|edge| edge.is_finite())
}

/// Whether `bounds` is finite, upright, and within page coordinate limits.
fn valid_bounds(bounds: &mupdf::Rect) -> bool {
    bounds.x0.is_finite()
        && bounds.y0.is_finite()
        && bounds.x1.is_finite()
        && bounds.y1.is_finite()
        && bounds.x1 > bounds.x0
        && bounds.y1 > bounds.y0
        && bounds.x0.abs() <= MAX_PAGE_SIDE_PT
        && bounds.y0.abs() <= MAX_PAGE_SIDE_PT
        && bounds.x1.abs() <= MAX_PAGE_SIDE_PT
        && bounds.y1.abs() <= MAX_PAGE_SIDE_PT
}

/// Most text boxes of a page whose words go into its text layer.
const MAX_BOXES_IN_TEXT: usize = 500;

/// Stroke width for a callout leader line, open arrowhead, and box outline, in points (B7-10).
const CALLOUT_STROKE_WIDTH: f32 = 1.5;

/// Whether two sides are the same length, as far as a box on a page can tell.
fn same_length(one: f32, other: f32) -> bool {
    (one - other).abs() < 0.01
}

/// Transforms a point by an affine matrix (`fz_transform_point`).
fn transform_point(point: Point, matrix: &mupdf::Matrix) -> Point {
    Point {
        x: matrix.a * point.x + matrix.c * point.y + matrix.e,
        y: matrix.b * point.x + matrix.d * point.y + matrix.f,
    }
}

/// Transforms a normalized `[x0, y0, x1, y1]` rectangle by `matrix`, normalizing the result.
fn transform_rect(rect: [f32; 4], matrix: &mupdf::Matrix) -> Rect {
    let transformed = mupdf::Rect {
        x0: rect[0],
        y0: rect[1],
        x1: rect[2],
        y1: rect[3],
    }
    .transform(matrix);
    Rect {
        x0: transformed.x0.min(transformed.x1),
        y0: transformed.y0.min(transformed.y1),
        x1: transformed.x0.max(transformed.x1),
        y1: transformed.y0.max(transformed.y1),
    }
}

/// Computes the two wing tips of an open arrowhead at `tip` pointing away from `next`,
/// matching MuPDF's `pdf_write_arrow_appearance` (`8.8 * r` arm length, `±4.5 * r` half-width).
fn arrow_wings(tip: Point, next: Point, width: f32) -> Option<(Point, Point)> {
    let dx = next.x - tip.x;
    let dy = next.y - tip.y;
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= 1e-4 {
        return None;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    let r = width.max(1.0);
    let arm = 8.8 * r;
    let half = 4.5 * r;
    let a = Point {
        x: tip.x + ux * arm + px * half,
        y: tip.y + uy * arm + py * half,
    };
    let b = Point {
        x: tip.x + ux * arm - px * half,
        y: tip.y + uy * arm - py * half,
    };
    if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some((a, b))
}

/// Checks that `callout` is contract-valid and all of its points lie on `page`.
fn check_callout_on_page(page: &PdfPage, callout: &CalloutLine) -> Result<(), EngineError> {
    callout
        .validate()
        .map_err(|_| EngineError::InvalidEdit("the callout line of a text box"))?;
    let bounds = page.bounds()?;
    for p in &callout.points {
        if !p.x.is_finite()
            || !p.y.is_finite()
            || p.x < bounds.x0
            || p.x > bounds.x1
            || p.y < bounds.y0
            || p.y > bounds.y1
        {
            return Err(EngineError::InvalidEdit(
                "callout point outside page bounds",
            ));
        }
    }
    Ok(())
}

/// Translates `callout` by `(dx, dy)`, clamping sub-0.001pt float rounding at page edges
/// while rejecting genuine out-of-page coordinates.
fn check_moved_callout(
    page: &PdfPage,
    callout: &CalloutLine,
    dx: f32,
    dy: f32,
) -> Result<CalloutLine, EngineError> {
    let bounds = page.bounds()?;
    let eps = 1e-3;
    let points: Vec<Point> = callout
        .points
        .iter()
        .map(|p| {
            let x = p.x + dx;
            let y = p.y + dy;
            if !x.is_finite()
                || !y.is_finite()
                || x < bounds.x0 - eps
                || x > bounds.x1 + eps
                || y < bounds.y0 - eps
                || y > bounds.y1 + eps
            {
                return Err(EngineError::InvalidEdit(
                    "callout point outside page bounds",
                ));
            }
            Ok(Point {
                x: x.clamp(bounds.x0, bounds.x1),
                y: y.clamp(bounds.y0, bounds.y1),
            })
        })
        .collect::<Result<_, _>>()?;
    let moved = CalloutLine {
        points,
        arrow: callout.arrow,
    };
    moved
        .validate()
        .map_err(|_| EngineError::InvalidEdit("the callout line of a text box"))?;
    Ok(moved)
}

/// Snaps `point` onto the perimeter of `rect` (clamping outside points to the edge and projecting
/// strictly interior points to the nearest side).
fn snap_point_to_rect_edge(rect: Rect, point: Point) -> Point {
    let cx = point.x.clamp(rect.x0, rect.x1);
    let cy = point.y.clamp(rect.y0, rect.y1);
    if point.x < rect.x0 || point.x > rect.x1 || point.y < rect.y0 || point.y > rect.y1 {
        return Point { x: cx, y: cy };
    }
    let dl = (cx - rect.x0).abs();
    let dr = (rect.x1 - cx).abs();
    let dt = (cy - rect.y0).abs();
    let db = (rect.y1 - cy).abs();
    let min_d = dl.min(dr).min(dt).min(db);
    if min_d == dl {
        Point { x: rect.x0, y: cy }
    } else if min_d == dr {
        Point { x: rect.x1, y: cy }
    } else if min_d == dt {
        Point { x: cx, y: rect.y0 }
    } else {
        Point { x: cx, y: rect.y1 }
    }
}

/// Re-snaps the anchor (last point) of `callout` to the perimeter of `rect` after a resize.
fn snap_callout_to_rect(
    page: &PdfPage,
    rect: Rect,
    callout: &CalloutLine,
) -> Result<CalloutLine, EngineError> {
    let bounds = page.bounds()?;
    let mut points = callout.points.clone();
    if let Some(last) = points.last_mut() {
        let mut snapped = snap_point_to_rect_edge(rect, *last);
        snapped.x = snapped.x.clamp(bounds.x0, bounds.x1);
        snapped.y = snapped.y.clamp(bounds.y0, bounds.y1);
        *last = snapped;
    }
    // Guard against snapping collapsing the anchor onto the previous point.
    if points.len() >= 2 && points[points.len() - 1] == points[points.len() - 2] {
        let prev = points[points.len() - 2];
        let mid_y = ((rect.y0 + rect.y1) / 2.0).clamp(bounds.y0, bounds.y1);
        let alt_x = if (prev.x - rect.x0).abs() > (rect.x1 - prev.x).abs() {
            rect.x0
        } else {
            rect.x1
        }
        .clamp(bounds.x0, bounds.x1);
        let alt = Point { x: alt_x, y: mid_y };
        if alt != prev {
            *points.last_mut().expect("non-empty") = alt;
        }
    }
    let updated = CalloutLine {
        points,
        arrow: callout.arrow,
    };
    check_callout_on_page(page, &updated)?;
    Ok(updated)
}

/// Tolerance (in points) when comparing stored `/PdfReaderTextBox /Callout` geometry against the
/// annotation's `/Rect`, `/RD`, and `/CL` entries (Issue #784).
const CALLOUT_SYNC_TOLERANCE_PT: f32 = 0.5;

fn stored_matches_file(stored: &pdf::StoredCallout, file: &pdf::StoredCallout) -> bool {
    let boxes_match = stored
        .box_pdf
        .iter()
        .zip(file.box_pdf.iter())
        .all(|(a, b)| (a - b).abs() <= CALLOUT_SYNC_TOLERANCE_PT);
    let points_match = stored.points_pdf.len() == file.points_pdf.len()
        && stored
            .points_pdf
            .iter()
            .zip(file.points_pdf.iter())
            .all(|(a, b)| {
                (a[0] - b[0]).abs() <= CALLOUT_SYNC_TOLERANCE_PT
                    && (a[1] - b[1]).abs() <= CALLOUT_SYNC_TOLERANCE_PT
            });
    boxes_match && points_match
}

/// Reads the inner text box rectangle and optional callout geometry of an app text box in MuPDF
/// page space (handling `/Rotate` via `page_ctm`).
pub(super) fn read_annotation_geometry(
    annotation: &PdfAnnotation,
    page: &PdfPage,
) -> Option<(Rect, Option<CalloutLine>)> {
    let object = annotation.object();
    let entry = object.get_dict(pdf::KEY).ok()??;
    match pdf::read_stored_callout(&entry) {
        Ok(Some(stored)) => {
            let file = pdf::read_file_callout(&object, stored.arrow).ok()?;
            let active = if stored_matches_file(&stored, &file) {
                stored
            } else {
                file
            };
            let ctm = page.object().page_ctm().ok()?;
            let inner = transform_rect(active.box_pdf, &ctm);
            let inner_bounds = binding_rect(inner);
            if !valid_bounds(&inner_bounds) {
                return None;
            }
            let points: Vec<Point> = active
                .points_pdf
                .iter()
                .map(|&[x, y]| transform_point(Point { x, y }, &ctm))
                .collect();
            let callout = CalloutLine {
                points,
                arrow: active.arrow,
            };
            callout.validate().ok()?;
            Some((inner, Some(callout)))
        }
        Ok(None) => {
            let bounds = annotation.bounds().ok()?;
            if !valid_bounds(&bounds) {
                return None;
            }
            Some((
                Rect {
                    x0: bounds.x0,
                    y0: bounds.y0,
                    x1: bounds.x1,
                    y1: bounds.y1,
                },
                None,
            ))
        }
        Err(_) => None,
    }
}

impl PdfDocument {
    /// Checks everything about a text box that can be checked, then writes the objects of it (its
    /// font and appearance) in the document and gives the source of its annotation dictionary
    /// and whether the words overflow the box. Nothing is put in the document before every check
    /// has passed. `inverse` takes the page space of MuPDF to the PDF's.
    fn make_text_box(
        &mut self,
        rect: Rect,
        model: &TextBoxModel,
        style: &TextBoxStyle,
        callout: Option<&CalloutLine>,
        author: Option<&str>,
        inverse: mupdf::Matrix,
    ) -> Result<(String, bool), EngineError> {
        super::annotations::check_optional_author(author)?;
        let author_entry = author
            .map(|name| format!(" /T {}", pdf::utf16_hex(name)))
            .unwrap_or_default();
        model
            .validate()
            .map_err(|_| EngineError::InvalidEdit("the words of a text box"))?;
        style
            .validate()
            .map_err(|_| EngineError::InvalidEdit("the style of a text box"))?;
        if let Some(co) = callout {
            co.validate()
                .map_err(|_| EngineError::InvalidEdit("the callout line of a text box"))?;
        }
        if !finite(rect)
            || rect.x1 - rect.x0 < MIN_ANNOTATION_SIDE_PT
            || rect.y1 - rect.y0 < MIN_ANNOTATION_SIDE_PT
        {
            return Err(EngineError::InvalidEdit("the rectangle of a text box"));
        }
        let (width, height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
        let laid = layout::lay_out(model, style, (width, height))
            .ok_or(EngineError::InvalidEdit("the words of a text box"))?;
        let subset = font::clean_subset(model).ok_or(EngineError::Font(FontRefusal::NotAFont))?;

        let (font_object, file) = pdf::write_font(&mut self.doc, model, &subset)?;

        // The page space of MuPDF has its origin at the top left and goes down; the PDF's has it
        // where the page's box says and goes up, and a page may be turned. The form carries the
        // turn only; where it goes is the annotation's `/Rect`.
        let mut turn = mupdf::Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 0.0);
        turn.concat(inverse.clone());

        let Some(co) = callout else {
            let at = binding_rect(rect).transform(&inverse);
            let form = pdf::parse(
                &self.doc,
                &format!(
                    "<< /Type /XObject /Subtype /Form /BBox [0 0 {width:.3} {height:.3}] \
                     /Matrix [{:.5} {:.5} {:.5} {:.5} 0 0] \
                     /Resources << /Font << /F0 {} 0 R >> >> >>",
                    turn.a,
                    turn.b,
                    turn.c,
                    turn.d,
                    pdf::object_number(&font_object)?,
                ),
            )?;
            let stream = self.doc.add_stream(
                &Buffer::from_bytes(laid.content.as_bytes())?,
                Some(&form),
                false,
            )?;
            let entry = pdf::entry_source(model, style, laid.overflow, &file, None)?;
            let source = format!(
                "<< /Type /Annot /Subtype /FreeText /Rect [{:.3} {:.3} {:.3} {:.3}] \
                 /Contents {}{author_entry} /DA ({}) /Q {} /F 4 \
                 /IT /FreeTextTypeWriter /BS << /W 0 >> /AP << /N {} 0 R >> /{} {entry} >>",
                at.x0,
                at.y0,
                at.x1,
                at.y1,
                pdf::utf16_hex(&model.text),
                pdf::default_appearance(style),
                pdf::quadding_of(style),
                pdf::object_number(&stream)?,
                pdf::KEY,
            );
            return Ok((source, laid.overflow));
        };

        // Callout (B7-10, ISO 32000-1 Table 174): `/Rect` encloses both the inner text box and the
        // callout leader + arrowhead; `/RD` gives the inset to the inner text box in PDF space.
        let wings = co
            .arrow
            .then(|| arrow_wings(co.points[0], co.points[1], CALLOUT_STROKE_WIDTH))
            .flatten();
        let pad = CALLOUT_STROKE_WIDTH;
        let mut ox0 = rect.x0;
        let mut oy0 = rect.y0;
        let mut ox1 = rect.x1;
        let mut oy1 = rect.y1;
        for p in &co.points {
            ox0 = ox0.min(p.x - pad);
            oy0 = oy0.min(p.y - pad);
            ox1 = ox1.max(p.x + pad);
            oy1 = oy1.max(p.y + pad);
        }
        if let Some((wa, wb)) = wings {
            for w in [wa, wb] {
                ox0 = ox0.min(w.x - pad);
                oy0 = oy0.min(w.y - pad);
                ox1 = ox1.max(w.x + pad);
                oy1 = oy1.max(w.y + pad);
            }
        }
        let overall = Rect {
            x0: ox0,
            y0: oy0,
            x1: ox1,
            y1: oy1,
        };
        if !finite(overall) {
            return Err(EngineError::InvalidEdit("the callout line of a text box"));
        }
        let (ow, oh) = (overall.x1 - overall.x0, overall.y1 - overall.y0);

        let to_form = |p: Point| (p.x - overall.x0, overall.y1 - p.y);
        let [r, g, b] = [style.color.r, style.color.g, style.color.b].map(|c| f32::from(c) / 255.0);
        let w = CALLOUT_STROKE_WIDTH;
        let half_w = w / 2.0;
        let tx = rect.x0 - overall.x0;
        let ty = overall.y1 - rect.y1;
        let box_x = tx + half_w;
        let box_y = ty + half_w;
        let box_w = (width - w).max(0.0);
        let box_h = (height - w).max(0.0);

        let mut content = format!("q\n{r:.4} {g:.4} {b:.4} RG\n{w:.3} w 1 J 1 j\n");
        let (p0x, p0y) = to_form(co.points[0]);
        content.push_str(&format!("{p0x:.3} {p0y:.3} m "));
        for &p in &co.points[1..] {
            let (px, py) = to_form(p);
            content.push_str(&format!("{px:.3} {py:.3} l "));
        }
        content.push_str("S\n");
        if let Some((wa, wb)) = wings {
            let (ax, ay) = to_form(wa);
            let (bx, by) = to_form(wb);
            content.push_str(&format!(
                "{ax:.3} {ay:.3} m {p0x:.3} {p0y:.3} l {bx:.3} {by:.3} l S\n"
            ));
        }
        content.push_str(&format!(
            "{box_x:.3} {box_y:.3} {box_w:.3} {box_h:.3} re S\nQ\n\
             q\n{tx:.3} {ty:.3} {width:.3} {height:.3} re W n\n\
             1 0 0 1 {tx:.3} {ty:.3} cm\n{}\nQ\n",
            laid.content
        ));

        let form = pdf::parse(
            &self.doc,
            &format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 {ow:.3} {oh:.3}] \
                 /Matrix [{:.5} {:.5} {:.5} {:.5} 0 0] \
                 /Resources << /Font << /F0 {} 0 R >> >> >>",
                turn.a,
                turn.b,
                turn.c,
                turn.d,
                pdf::object_number(&font_object)?,
            ),
        )?;
        let stream =
            self.doc
                .add_stream(&Buffer::from_bytes(content.as_bytes())?, Some(&form), false)?;

        let at_raw = binding_rect(overall).transform(&inverse);
        let at = [
            at_raw.x0.min(at_raw.x1),
            at_raw.y0.min(at_raw.y1),
            at_raw.x0.max(at_raw.x1),
            at_raw.y0.max(at_raw.y1),
        ];
        let box_raw = binding_rect(rect).transform(&inverse);
        let box_pdf = [
            box_raw.x0.min(box_raw.x1),
            box_raw.y0.min(box_raw.y1),
            box_raw.x0.max(box_raw.x1),
            box_raw.y0.max(box_raw.y1),
        ];
        let rd_l = (box_pdf[0] - at[0]).max(0.0);
        let rd_b = (box_pdf[1] - at[1]).max(0.0);
        let rd_r = (at[2] - box_pdf[2]).max(0.0);
        let rd_t = (at[3] - box_pdf[3]).max(0.0);

        let points_pdf: Vec<[f32; 2]> = co
            .points
            .iter()
            .map(|&p| {
                let q = transform_point(p, &inverse);
                [q.x, q.y]
            })
            .collect();
        let cl_str: String = points_pdf
            .iter()
            .map(|p| format!("{:.3} {:.3} ", p[0], p[1]))
            .collect();
        let le = if co.arrow { "/OpenArrow" } else { "/None" };

        let stored = pdf::StoredCallout {
            box_pdf,
            points_pdf,
            arrow: co.arrow,
        };
        let entry = pdf::entry_source(model, style, laid.overflow, &file, Some(&stored))?;
        let source = format!(
            "<< /Type /Annot /Subtype /FreeText /Rect [{:.3} {:.3} {:.3} {:.3}] \
             /RD [{rd_l:.3} {rd_b:.3} {rd_r:.3} {rd_t:.3}] \
             /CL [{cl_str}] /LE {le} \
             /Contents {}{author_entry} /DA ({}) /Q {} /F 4 \
             /IT /FreeTextCallout /BS << /W {w:.3} >> /AP << /N {} 0 R >> /{} {entry} >>",
            at[0],
            at[1],
            at[2],
            at[3],
            pdf::utf16_hex(&model.text),
            pdf::default_appearance(style),
            pdf::quadding_of(style),
            pdf::object_number(&stream)?,
            pdf::KEY,
        );
        Ok((source, laid.overflow))
    }

    /// The matrix that takes page space (MuPDF's, from the top left) to the PDF's, for page
    /// `index`, and the page's object.
    pub(super) fn page_to_pdf(
        &self,
        index: u32,
    ) -> Result<(PdfObject, mupdf::Matrix), EngineError> {
        let page = self.pdf_page(index)?;
        let object = page.object();
        let inverse = object
            .page_ctm()?
            .invert()
            .ok_or(EngineError::InvalidEdit("the page cannot be placed"))?;
        Ok((object, inverse))
    }

    /// Sets `model` in a text box over `rect` (page space) on page `index`: a `FreeText`
    /// annotation that says the words and whose appearance sets them in the subset of the model.
    /// When `callout` is `Some`, creates a callout (`/IT /FreeTextCallout`) with leader line.
    /// Nothing is put in the document before every check has passed: a box that cannot be made
    /// leaves no objects behind.
    pub fn place_text_box(
        &mut self,
        index: u32,
        rect: Rect,
        model: &TextBoxModel,
        style: &TextBoxStyle,
        callout: Option<&CalloutLine>,
    ) -> Result<TextBoxMade, EngineError> {
        self.place_text_box_with_author(index, rect, model, style, callout, None)
    }

    /// As [`place_text_box`](Self::place_text_box), writing `author` into `/T` when given
    /// (B5-08, ADR 0035).
    pub fn place_text_box_with_author(
        &mut self,
        index: u32,
        rect: Rect,
        model: &TextBoxModel,
        style: &TextBoxStyle,
        callout: Option<&CalloutLine>,
        author: Option<&str>,
    ) -> Result<TextBoxMade, EngineError> {
        let page = self.pdf_page(index)?;
        if let Some(co) = callout {
            check_callout_on_page(&page, co)?;
        }
        drop(page);
        let (mut page_object, inverse) = self.page_to_pdf(index)?;
        let (source, overflow) =
            self.make_text_box(rect, model, style, callout, author, inverse)?;
        let annotation = pdf::parse(&self.doc, &source)?;
        let annotation = self.doc.add_object(&annotation)?;
        match page_object.get_dict("Annots")? {
            Some(mut annots) => annots.array_push(annotation)?,
            None => {
                let mut created = self.doc.new_array()?;
                created.array_push(annotation)?;
                page_object.dict_put("Annots", created)?;
            }
        }
        Ok(TextBoxMade {
            view_only: model.view_only,
            overflow,
        })
    }

    /// Sets text box `id` of page `index` again, in `rect` (page space), from `model`, `style`,
    /// and optional `callout`: a new font subset and appearance, and the same annotation (its
    /// number does not change). The dictionary is changed key by key, never through MuPDF's
    /// annotation calls, which would draw the box black again. What it had before is no longer
    /// used, and a full save leaves it out.
    pub fn replace_text_box(
        &mut self,
        index: u32,
        id: AnnotationId,
        rect: Rect,
        model: &TextBoxModel,
        style: &TextBoxStyle,
        callout: Option<&CalloutLine>,
    ) -> Result<TextBoxMade, EngineError> {
        let (page_object, inverse) = self.page_to_pdf(index)?;
        let page = self.pdf_page(index)?;
        let annotation = find(&page, id)?;
        if annotation.r#type()? != PdfAnnotationType::FreeText || !is_text_box(&annotation) {
            return Err(EngineError::InvalidEdit("not a text box"));
        }
        if let Some(co) = callout {
            check_callout_on_page(&page, co)?;
        }
        drop(page_object);
        let (source, overflow) = self.make_text_box(rect, model, style, callout, None, inverse)?;
        let fresh = pdf::parse(&self.doc, &source)?;
        let mut object = annotation.object();
        for key in ["Rect", "Contents", "DA", "Q", "IT", "BS", "AP", pdf::KEY] {
            let value = fresh
                .get_dict(key)?
                .ok_or(EngineError::InvalidEdit("not a text box"))?;
            object.dict_put(key, value)?;
        }
        for key in ["CL", "LE", "RD"] {
            if let Some(value) = fresh.get_dict(key)? {
                object.dict_put(key, value)?;
            } else {
                let _ = object.dict_delete(key);
            }
        }
        Ok(TextBoxMade {
            view_only: model.view_only,
            overflow,
        })
    }

    /// Adds, updates, or removes the callout leader line on text box `id` of page `index` (B7-10).
    pub fn set_text_box_callout(
        &mut self,
        index: u32,
        id: AnnotationId,
        callout: Option<&CalloutLine>,
    ) -> Result<TextBoxMade, EngineError> {
        let (model, style, _) = self.text_box(index, id)?;
        let rect = self.text_box_rect(index, id)?;
        self.replace_text_box(index, id, rect, &model, &style, callout)
    }

    /// Where text box `id` of page `index` is (inner box rect in page space) and its callout.
    fn text_box_geometry(
        &self,
        index: u32,
        id: AnnotationId,
    ) -> Result<(Rect, Option<CalloutLine>), EngineError> {
        let page = self.pdf_page(index)?;
        let annotation = find(&page, id)?;
        read_annotation_geometry(&annotation, &page)
            .ok_or(EngineError::InvalidEdit("the rectangle of a text box"))
    }

    /// Where text box `id` of page `index` is (inner box rect in page space).
    fn text_box_rect(&self, index: u32, id: AnnotationId) -> Result<Rect, EngineError> {
        Ok(self.text_box_geometry(index, id)?.0)
    }

    /// Moves and resizes text box `id` of page `index` to `rect` (page space). For a plain text
    /// box, a move changes `/Rect` and nothing else; a new size sets the words again from the
    /// model the file has. For a callout, a move translates the leader line with the box and a
    /// resize re-snaps the anchor to the new box perimeter.
    pub fn move_text_box(
        &mut self,
        index: u32,
        id: AnnotationId,
        rect: Rect,
    ) -> Result<(), EngineError> {
        let (model, style, _) = self.text_box(index, id)?;
        let (old, old_callout) = self.text_box_geometry(index, id)?;
        let same_size = same_length(old.x1 - old.x0, rect.x1 - rect.x0)
            && same_length(old.y1 - old.y0, rect.y1 - rect.y0);
        if let Some(co) = old_callout {
            let page = self.pdf_page(index)?;
            let next_callout = if same_size {
                check_moved_callout(&page, &co, rect.x0 - old.x0, rect.y0 - old.y0)?
            } else {
                snap_callout_to_rect(&page, rect, &co)?
            };
            drop(page);
            self.replace_text_box(index, id, rect, &model, &style, Some(&next_callout))?;
            return Ok(());
        }
        if !same_size {
            self.replace_text_box(index, id, rect, &model, &style, None)?;
            return Ok(());
        }
        if !finite(rect) {
            return Err(EngineError::InvalidEdit("the rectangle of a text box"));
        }
        let (_, inverse) = self.page_to_pdf(index)?;
        let at = binding_rect(rect).transform(&inverse);
        let page = self.pdf_page(index)?;
        let mut object = find(&page, id)?.object();
        let value = self.doc.new_object_from_str(&format!(
            "[{:.3} {:.3} {:.3} {:.3}]",
            at.x0, at.y0, at.x1, at.y1
        ))?;
        object.dict_put("Rect", value)?;
        Ok(())
    }

    /// Gives text box `id` of page `index` another `style`, and other words if `model` is given
    /// (otherwise those it has), in `rect` if given (otherwise the rectangle it has). Preserves
    /// any attached callout leader line.
    pub fn set_text_box(
        &mut self,
        index: u32,
        id: AnnotationId,
        model: Option<&TextBoxModel>,
        style: &TextBoxStyle,
        rect: Option<Rect>,
    ) -> Result<TextBoxMade, EngineError> {
        let (own, _, _) = self.text_box(index, id)?;
        let (old_rect, old_callout) = self.text_box_geometry(index, id)?;
        let target_rect = rect.unwrap_or(old_rect);
        let next_callout = match old_callout {
            Some(co) if rect.is_some() && target_rect != old_rect => {
                let page = self.pdf_page(index)?;
                let snapped = snap_callout_to_rect(&page, target_rect, &co)?;
                drop(page);
                Some(snapped)
            }
            other => other,
        };
        self.replace_text_box(
            index,
            id,
            target_rect,
            model.unwrap_or(&own),
            style,
            next_callout.as_ref(),
        )
    }

    /// [`prepare_text_box`] and [`place_text_box`](Self::place_text_box) in one: a text box of
    /// `spec` in `font`. A font that cannot be used (see `FontRefusal`), or has no glyph for a
    /// character, makes no text box.
    pub fn add_text_box(
        &mut self,
        index: u32,
        rect: Rect,
        spec: &TextBoxSpec,
        font: &TextBoxFont,
    ) -> Result<TextBoxMade, EngineError> {
        let model = prepare_text_box(font, spec.text)?;
        let style = TextBoxStyle {
            size: spec.size,
            color: spec.color,
            align: spec.align,
        };
        self.place_text_box(index, rect, &model, &style, None)
    }

    /// The words of the text boxes of page `index`, line by line, each character with its quad in
    /// page space (B2-29): MuPDF's text extraction leaves annotations out, so search and selection
    /// would not find them. A box is laid out again, from the glyph widths in its entry, in the
    /// size it has now; the font is not needed. One that cannot be read is left out.
    pub(super) fn text_box_lines(&self, index: u32) -> Vec<Vec<(char, Quad)>> {
        let Ok(page) = self.pdf_page(index) else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let mut boxes = 0;
        for annotation in page.annotations() {
            if boxes == MAX_BOXES_IN_TEXT {
                break;
            }
            if annotation.r#type().ok() != Some(PdfAnnotationType::FreeText)
                || !is_text_box(&annotation)
            {
                continue;
            }
            boxes += 1;
            let Some((bounds, _)) = read_annotation_geometry(&annotation, &page) else {
                continue;
            };
            let Ok(Some(entry)) = annotation.object().get_dict(pdf::KEY) else {
                continue;
            };
            let Ok((model, style)) = pdf::read_for_layout(&entry) else {
                continue;
            };
            let size = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
            let Some(laid) = layout::lay_out(&model, &style, size) else {
                continue;
            };
            let above = (model.ascent as f32 / 1000.0).clamp(0.5, 2.0) * style.size;
            let below = (model.descent as f32 / 1000.0).clamp(-1.0, -0.05) * style.size;
            // The box's own space goes up from its bottom left; the page's goes down.
            let at = |x: f32, y: f32| Point {
                x: bounds.x0 + x,
                y: bounds.y1 - y,
            };
            for (x, baseline, glyphs) in laid.lines {
                let mut left = x;
                let mut line = Vec::with_capacity(glyphs.len());
                for glyph in glyphs {
                    let right = left + glyph.advance * style.size;
                    let quad = Quad {
                        ul: at(left, baseline + above),
                        ur: at(right, baseline + above),
                        ll: at(left, baseline + below),
                        lr: at(right, baseline + below),
                    };
                    if quad.validate().is_err() {
                        continue;
                    }
                    line.push((glyph.ch, quad));
                    left = right;
                }
                if !line.is_empty() {
                    lines.push(line);
                }
            }
        }
        lines
    }

    /// The model and the style of text box `id` of page `index`, read back from the file; and
    /// whether its words overflow its box. For what is not a text box this app made, an error.
    pub fn text_box(
        &self,
        index: u32,
        id: AnnotationId,
    ) -> Result<(TextBoxModel, TextBoxStyle, bool), EngineError> {
        let page = self.pdf_page(index)?;
        let annotation = find(&page, id)?;
        if annotation.r#type()? != PdfAnnotationType::FreeText {
            return Err(EngineError::InvalidEdit("not a text box"));
        }
        let entry = annotation
            .object()
            .get_dict(pdf::KEY)?
            .ok_or(EngineError::InvalidEdit("not a text box"))?;
        pdf::read_entry(&entry)
    }
}
