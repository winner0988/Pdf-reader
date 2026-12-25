//! Annotations (B2-07, B2-08): highlighter marks, notes, pen drawings and stamps the user adds,
//! changing them, and removing any annotation a page has. They are standard PDF annotations
//! (`Highlight`, `Text`, `Ink`, `Stamp`), with an appearance stream, so other readers show them
//! too.
//!
//! Nothing that tells who made them is written: MuPDF puts no author (`/T`), dates or unique
//! name (`/NM`) in a new annotation, and none is added here.

use std::collections::{HashMap, HashSet, VecDeque};

use ipc_contract::limits::{
    MAX_ANNOTATION_QUADS, MAX_ANNOTATION_SUMMARY_ITEMS, MAX_ANNOTATION_SUMMARY_TEXT_BYTES,
    MAX_ANNOTATION_SUMMARY_TOTAL_BYTES, MAX_ANNOTATIONS_PER_PAGE, MAX_INK_POINTS,
    MAX_NOTE_TEXT_BYTES, MAX_PAGE_SIDE_PT, MAX_PAGE_TEXT_CHARS, MAX_REPLY_DEPTH,
    MAX_SHAPE_VERTICES, MAX_TEXT_BYTES,
};
use ipc_contract::text::{clean_display_text, clean_note_text};
use ipc_contract::types::{
    AnnotationId, AnnotationKind, AnnotationReply, AnnotationSummary, AnnotationSummaryItem,
    AnnotationSummaryKind, HighlightColor, HighlightMark, InkColor, InkWidth, LineEnds,
    PageAnnotation, PageText as TextLayer, PdfDate, Point, Quad, Rect, Shape, StampName,
    SymbolKind, TextMarkKind,
};
use ipc_contract::validate::{
    annotation_summary_item_bytes, check_annotation_rect, check_note_text, check_stored_author_name,
};
use mupdf::color::AnnotationColor;
use mupdf::pdf::{
    AnnotationBorderEffect, AnnotationBorderStyle, LineEndingStyle, PdfAnnotation,
    PdfAnnotationType, PdfPage,
};
use mupdf::{Buffer, Error};

use super::{EngineError, PdfDocument};

/// How large a note's icon is on the page, in points (as Acrobat makes it).
const NOTE_SIDE: f32 = 20.0;

/// How far a color may be from one of the highlighter's and still be taken for it.
const COLOR_TOLERANCE: f32 = 0.02;

/// The highlighter's colors as RGB.
fn rgb(color: HighlightColor) -> [f32; 3] {
    match color {
        HighlightColor::Yellow => [1.0, 0.92, 0.0],
        HighlightColor::Green => [0.55, 0.9, 0.35],
        HighlightColor::Blue => [0.45, 0.75, 1.0],
        HighlightColor::Pink => [1.0, 0.55, 0.75],
    }
}

fn annotation_color(color: HighlightColor) -> AnnotationColor {
    annotation_rgb(rgb(color))
}

fn annotation_rgb([red, green, blue]: [f32; 3]) -> AnnotationColor {
    AnnotationColor::Rgb { red, green, blue }
}

/// The pen colors as RGB.
fn ink_rgb(color: InkColor) -> [f32; 3] {
    match color {
        InkColor::Black => [0.0, 0.0, 0.0],
        InkColor::Red => [0.85, 0.1, 0.1],
        InkColor::Blue => [0.1, 0.3, 0.85],
        InkColor::Green => [0.1, 0.6, 0.2],
    }
}

/// How thick the pen draws, in points.
fn ink_line_width(width: InkWidth) -> f32 {
    match width {
        InkWidth::Thin => 1.0,
        InkWidth::Medium => 2.5,
        InkWidth::Thick => 5.0,
    }
}

/// The name PDF gives a standard stamp (readers draw the stamp from it), and the color MuPDF
/// draws it in.
fn stamp_style(stamp: StampName) -> (&'static str, [f32; 3]) {
    const RED: [f32; 3] = [0.8, 0.0, 0.0];
    const GREEN: [f32; 3] = [0.0, 0.5, 0.1];
    const BLUE: [f32; 3] = [0.0, 0.2, 0.7];
    match stamp {
        StampName::Approved => ("Approved", GREEN),
        StampName::NotApproved => ("NotApproved", RED),
        StampName::Draft => ("Draft", RED),
        StampName::Final => ("Final", BLUE),
        StampName::Confidential => ("Confidential", RED),
        StampName::ForComment => ("ForComment", BLUE),
        StampName::AsIs => ("AsIs", BLUE),
        StampName::TopSecret => ("TopSecret", RED),
    }
}

pub(super) fn parse_stamp_name(name: &str) -> Option<StampName> {
    match name {
        "Approved" => Some(StampName::Approved),
        "NotApproved" => Some(StampName::NotApproved),
        "Draft" => Some(StampName::Draft),
        "Final" => Some(StampName::Final),
        "Confidential" => Some(StampName::Confidential),
        "ForComment" => Some(StampName::ForComment),
        "AsIs" => Some(StampName::AsIs),
        "TopSecret" => Some(StampName::TopSecret),
        _ => None,
    }
}

/// The `/Name` written on `/Subtype /Stamp` annotations created for fill-and-sign symbols
/// (B9-01, #901). Prefixed with `PdfReader` so they never collide with standard or third-party
/// stamp names.
pub(super) fn symbol_name(symbol: SymbolKind) -> &'static str {
    match symbol {
        SymbolKind::Check => "PdfReaderSymbolCheck",
        SymbolKind::Cross => "PdfReaderSymbolCross",
        SymbolKind::Dot => "PdfReaderSymbolDot",
    }
}

pub(super) fn parse_symbol_name(name: &str) -> Option<SymbolKind> {
    match name {
        "PdfReaderSymbolCheck" => Some(SymbolKind::Check),
        "PdfReaderSymbolCross" => Some(SymbolKind::Cross),
        "PdfReaderSymbolDot" => Some(SymbolKind::Dot),
        _ => None,
    }
}

fn stamp_symbol_kind(annotation: &PdfAnnotation) -> Option<SymbolKind> {
    let name = annotation
        .icon_name()
        .ok()
        .flatten()
        .map(ToOwned::to_owned)
        .or_else(|| {
            annotation
                .object()
                .get_dict("Name")
                .ok()
                .flatten()
                .and_then(|obj| obj.as_name().ok())
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .map(ToOwned::to_owned)
        })?;
    parse_symbol_name(&name)
}

fn check_symbol_rect_on_page(page: &PdfPage, rect: Rect) -> Result<(), EngineError> {
    check_annotation_rect(&rect)
        .map_err(|_| EngineError::InvalidEdit("invalid symbol rectangle"))?;
    let bounds = page.bounds()?;
    let min_x = bounds.x0.min(bounds.x1);
    let max_x = bounds.x0.max(bounds.x1);
    let min_y = bounds.y0.min(bounds.y1);
    let max_y = bounds.y0.max(bounds.y1);
    if rect.x1 <= min_x || rect.x0 >= max_x || rect.y1 <= min_y || rect.y0 >= max_y {
        return Err(EngineError::InvalidEdit("symbol outside page bounds"));
    }
    Ok(())
}

/// Builds a font-free `/AP` dictionary (`<< /N <form stream> >>`) for a fill-and-sign symbol
/// (B9-01, #901): check and cross use stroked paths with round caps and scaled stroke width; dot
/// uses a filled circle drawn with four cubic Bézier segments. `/Resources` is empty (no `/Font`).
fn build_symbol_appearance(
    doc: &mut mupdf::pdf::PdfDocument,
    page: &PdfPage,
    rect: Rect,
    symbol: SymbolKind,
    color: InkColor,
) -> Result<mupdf::pdf::PdfObject, EngineError> {
    use mupdf::pdf::PdfObject;

    let width = rect.x1 - rect.x0;
    let height = rect.y1 - rect.y0;
    let side = width.min(height);
    let [r, g, b] = ink_rgb(color);

    let content = match symbol {
        SymbolKind::Check => {
            let stroke_w = (side * 0.125).max(0.5);
            format!(
                "q {r:.4} {g:.4} {b:.4} RG {stroke_w:.3} w 1 J 1 j \
                 {:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} l S Q",
                width * 0.20,
                height * 0.48,
                width * 0.42,
                height * 0.24,
                width * 0.80,
                height * 0.76,
            )
        }
        SymbolKind::Cross => {
            let stroke_w = (side * 0.125).max(0.5);
            format!(
                "q {r:.4} {g:.4} {b:.4} RG {stroke_w:.3} w 1 J 1 j \
                 {:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} m {:.3} {:.3} l S Q",
                width * 0.22,
                height * 0.22,
                width * 0.78,
                height * 0.78,
                width * 0.22,
                height * 0.78,
                width * 0.78,
                height * 0.22,
            )
        }
        SymbolKind::Dot => {
            const KAPPA: f32 = 0.552_284_8;
            let cx = width * 0.5;
            let cy = height * 0.5;
            let rad = side * 0.35;
            let k = rad * KAPPA;
            format!(
                "q {r:.4} {g:.4} {b:.4} rg \
                 {:.3} {:.3} m \
                 {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
                 {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
                 {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
                 {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c \
                 h f Q",
                cx + rad,
                cy,
                cx + rad,
                cy + k,
                cx + k,
                cy + rad,
                cx,
                cy + rad,
                cx - k,
                cy + rad,
                cx - rad,
                cy + k,
                cx - rad,
                cy,
                cx - rad,
                cy - k,
                cx - k,
                cy - rad,
                cx,
                cy - rad,
                cx + k,
                cy - rad,
                cx + rad,
                cy - k,
                cx + rad,
                cy,
            )
        }
    };

    let inverse = page
        .object()
        .page_ctm()?
        .invert()
        .ok_or(EngineError::InvalidEdit("degenerate page matrix"))?;
    let mut turn = mupdf::Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 0.0);
    turn.concat(inverse);

    let resources = doc.new_dict()?;
    let mut bounds = doc.new_array()?;
    for val in [0.0, 0.0, width, height] {
        bounds.array_push(PdfObject::new_real(val)?)?;
    }
    let mut form = doc.new_dict()?;
    form.dict_put("Type", PdfObject::new_name("XObject")?)?;
    form.dict_put("Subtype", PdfObject::new_name("Form")?)?;
    form.dict_put("BBox", bounds)?;
    if (turn.a - 1.0).abs() > 1e-4
        || turn.b.abs() > 1e-4
        || turn.c.abs() > 1e-4
        || (turn.d - 1.0).abs() > 1e-4
    {
        let mut matrix = doc.new_array()?;
        for val in [turn.a, turn.b, turn.c, turn.d, 0.0, 0.0] {
            matrix.array_push(PdfObject::new_real(val)?)?;
        }
        form.dict_put("Matrix", matrix)?;
    }
    form.dict_put("Resources", resources)?;

    let stream = doc.add_stream(&Buffer::from_bytes(content.as_bytes())?, Some(&form), false)?;
    let mut appearance = doc.new_dict()?;
    appearance.dict_put("N", stream)?;
    Ok(appearance)
}

/// Which of the highlighter's colors `color` is, if any.
pub(super) fn highlight_color(color: AnnotationColor) -> Option<HighlightColor> {
    let AnnotationColor::Rgb { red, green, blue } = color else {
        return None;
    };
    [
        HighlightColor::Yellow,
        HighlightColor::Green,
        HighlightColor::Blue,
        HighlightColor::Pink,
    ]
    .into_iter()
    .find(|&candidate| {
        rgb(candidate)
            .into_iter()
            .zip([red, green, blue])
            .all(|(want, have)| (want - have).abs() <= COLOR_TOLERANCE)
    })
}

pub(super) fn parse_ink_color(color: AnnotationColor) -> Option<InkColor> {
    let AnnotationColor::Rgb { red, green, blue } = color else {
        return None;
    };
    [
        InkColor::Black,
        InkColor::Red,
        InkColor::Blue,
        InkColor::Green,
    ]
    .into_iter()
    .find(|&candidate| {
        ink_rgb(candidate)
            .into_iter()
            .zip([red, green, blue])
            .all(|(want, have)| (want - have).abs() <= COLOR_TOLERANCE)
    })
}

pub(super) fn parse_ink_width(width: f32) -> Option<InkWidth> {
    const WIDTH_TOLERANCE: f32 = 0.5;
    [InkWidth::Thin, InkWidth::Medium, InkWidth::Thick]
        .into_iter()
        .find(|&candidate| (ink_line_width(candidate) - width).abs() <= WIDTH_TOLERANCE)
}

fn binding_point(point: Point) -> mupdf::Point {
    mupdf::Point {
        x: point.x,
        y: point.y,
    }
}

pub(super) fn binding_rect(rect: Rect) -> mupdf::Rect {
    mupdf::Rect {
        x0: rect.x0,
        y0: rect.y0,
        x1: rect.x1,
        y1: rect.y1,
    }
}

fn binding_quad(quad: &Quad) -> mupdf::Quad {
    mupdf::Quad {
        ul: binding_point(quad.ul),
        ur: binding_point(quad.ur),
        ll: binding_point(quad.ll),
        lr: binding_point(quad.lr),
    }
}

impl PdfDocument {
    /// The annotations of page `index` that the app shows and edits: links, form fields and
    /// pop-up windows are not among them (MuPDF lists links and fields apart). Replies (`Text`
    /// with `/IRT` on the same page and `/RT` absent or `/R`, up to `MAX_REPLY_DEPTH`) are
    /// attached to their root parent in page `/Annots` order instead of being listed as standalone
    /// notes; review states (`/State` or `/StateModel`) are omitted. Top-level annotations and
    /// replies together are capped at `MAX_ANNOTATIONS_PER_PAGE`.
    pub fn page_annotations(&self, index: u32) -> Result<Vec<PageAnnotation>, EngineError> {
        let page = self.pdf_page(index)?;
        let rotation = page.rotation().unwrap_or(0);
        let classified = classify_page_annotations(&page)?;

        let mut annotations = Vec::new();
        let mut index_by_xref: HashMap<i32, usize> = HashMap::new();
        let mut pending_replies: Vec<(i32, AnnotationReply)> = Vec::new();

        for annotation in page.annotations() {
            let Ok(xref) = annotation.xref() else {
                continue;
            };
            if xref <= 0 {
                continue;
            }
            if classified.review_states.contains(&xref) {
                continue;
            }
            if let Some(&root_xref) = classified.reply_root.get(&xref) {
                if let Some(reply) = build_reply(&annotation, xref) {
                    pending_replies.push((root_xref, reply));
                }
                continue;
            }
            if annotations.len() == MAX_ANNOTATIONS_PER_PAGE as usize {
                continue;
            }
            if let Ok(Some(entry)) = entry(&annotation, &page, rotation) {
                index_by_xref.insert(xref, annotations.len());
                annotations.push(entry);
            }
        }

        let mut total = annotations.len();
        for (root_xref, reply) in pending_replies {
            if total >= MAX_ANNOTATIONS_PER_PAGE as usize {
                break;
            }
            if let Some(&idx) = index_by_xref.get(&root_xref) {
                annotations[idx].replies.push(reply);
                total += 1;
            }
        }
        Ok(annotations)
    }

    /// Marks text with a text markup (Highlight, Underline, StrikeOut, Squiggly, B4-04): an
    /// annotation on each page of `marks`, over its quads (page space). Every page is checked
    /// first, so the document is unchanged when one does not fit; MuPDF failing halfway leaves
    /// it to be opened again (see `Edit`).
    pub fn add_text_marks(
        &mut self,
        kind: TextMarkKind,
        marks: &[HighlightMark],
        color: HighlightColor,
    ) -> Result<(), EngineError> {
        self.add_text_marks_with_author(kind, marks, color, None)
    }

    /// As [`add_text_marks`](Self::add_text_marks), writing `author` into `/T` when given
    /// (B5-08, ADR 0035 Option 2A).
    pub fn add_text_marks_with_author(
        &mut self,
        kind: TextMarkKind,
        marks: &[HighlightMark],
        color: HighlightColor,
        author: Option<&str>,
    ) -> Result<(), EngineError> {
        check_optional_author(author)?;
        let count = self.page_count()?;
        if marks.is_empty() || marks.iter().any(|mark| mark.quads.is_empty()) {
            return Err(EngineError::InvalidEdit("a text mark covers nothing"));
        }
        if marks
            .iter()
            .map(|mark| mark.page)
            .collect::<HashSet<_>>()
            .len()
            != marks.len()
        {
            return Err(EngineError::InvalidEdit("a page appears twice"));
        }
        if let Some(mark) = marks.iter().find(|mark| mark.page >= count) {
            return Err(EngineError::PageOutOfRange(mark.page));
        }
        for mark in marks {
            let mut page = self.pdf_page(mark.page)?;
            let quads: Vec<mupdf::Quad> = mark.quads.iter().map(binding_quad).collect();
            let mut annotation = match kind {
                TextMarkKind::Highlight => page.add_highlight_annotation(quads)?,
                TextMarkKind::Underline => page.add_underline_annotation(quads)?,
                TextMarkKind::StrikeOut => page.add_strikeout_annotation(quads)?,
                TextMarkKind::Squiggly => page.add_squiggly_annotation(quads)?,
            };
            annotation.set_color(annotation_color(color))?;
            if let Some(name) = author {
                annotation.set_author(name)?;
            }
            annotation.update()?;
        }
        Ok(())
    }

    /// Marks text with the highlighter: a `Highlight` annotation on each page of `marks`, over
    /// its quads (page space).
    pub fn add_highlights(
        &mut self,
        marks: &[HighlightMark],
        color: HighlightColor,
    ) -> Result<(), EngineError> {
        self.add_text_marks(TextMarkKind::Highlight, marks, color)
    }

    /// Puts a note saying `text` at `at` (page space) on page `index`.
    pub fn add_note(&mut self, index: u32, at: Point, text: &str) -> Result<(), EngineError> {
        self.add_note_with_author(index, at, text, None)
    }

    /// As [`add_note`](Self::add_note), writing `author` into `/T` when given (B5-08, ADR 0035).
    pub fn add_note_with_author(
        &mut self,
        index: u32,
        at: Point,
        text: &str,
        author: Option<&str>,
    ) -> Result<(), EngineError> {
        check_optional_author(author)?;
        let mut page = self.pdf_page(index)?;
        let rect = mupdf::Rect {
            x0: at.x,
            y0: at.y,
            x1: at.x + NOTE_SIDE,
            y1: at.y + NOTE_SIDE,
        };
        let mut annotation = page.add_text_annotation(rect, text)?;
        if let Some(name) = author {
            annotation.set_author(name)?;
        }
        annotation.update()?;
        Ok(())
    }

    /// Adds a reply (`Text` annotation with `/IRT` pointing to `in_reply_to`, without `/RT`,
    /// `/Popup`, `/M`, `/CreationDate`, or `/NM`) at the same rectangle as `in_reply_to` on page
    /// `index`, writing `author` into `/T` when given (B5-08, ADR 0035).
    pub fn add_reply(
        &mut self,
        index: u32,
        in_reply_to: AnnotationId,
        text: &str,
        author: Option<&str>,
    ) -> Result<(), EngineError> {
        check_note_text(text).map_err(|_| EngineError::InvalidEdit("invalid reply text"))?;
        check_optional_author(author)?;
        let mut page = self.pdf_page(index)?;
        let target = find(&page, in_reply_to)?;
        if target.r#type()? == PdfAnnotationType::Redact {
            return Err(EngineError::InvalidEdit("cannot reply to a redaction mark"));
        }
        if has_review_state(&target)? {
            return Err(EngineError::InvalidEdit("cannot reply to a review state"));
        }
        let parent_xref = target.xref()?;
        let parent_bounds = target.bounds()?;
        let parent_pdf_rect = target.object().get_dict("Rect")?;
        drop(target);

        let classified = classify_page_annotations(&page)?;
        if classified
            .reply_depth
            .get(&parent_xref)
            .copied()
            .unwrap_or(0)
            >= MAX_REPLY_DEPTH
        {
            return Err(EngineError::InvalidEdit("reply depth limit reached"));
        }

        let mut reply = page.add_text_annotation(parent_bounds, text)?;
        if let Some(name) = author {
            reply.set_author(name)?;
        }
        reply.update()?;
        // Keep the exact same `/Rect` as the parent annotation (ADR 0035).
        if let Some(rect_obj) = parent_pdf_rect {
            reply.object().dict_put("Rect", rect_obj)?;
        }
        let parent_ref = self.doc.new_indirect(parent_xref, 0)?;
        reply.object().dict_put("IRT", parent_ref)?;

        // Owner decision 2026-12-14: replies carry no `/Popup`; remove MuPDF's auto-created
        // Popup both from the reply dictionary and from the page's `/Annots` array.
        let popup_xref = reply
            .object()
            .get_dict("Popup")?
            .and_then(|obj| obj.as_indirect().ok())
            .filter(|&n| n > 0);
        reply.object().dict_delete("Popup")?;
        reply.set_hidden_for_editing(true)?;
        drop(reply);

        if let Some(popup_xref) = popup_xref
            && let Some(mut annots) = page.object().get_dict("Annots")?
        {
            for idx in (0..annots.len()?).rev() {
                let i = i32::try_from(idx).unwrap_or(i32::MAX);
                if annots.get_array(i)?.and_then(|obj| obj.as_indirect().ok()) == Some(popup_xref) {
                    annots.array_delete(i)?;
                }
            }
        }
        Ok(())
    }

    /// Draws `strokes` (page space) with the pen on page `index`: one `Ink` annotation, in `color`
    /// and `width`. Its line has round ends, so a stroke of one point is a dot.
    pub fn add_ink(
        &mut self,
        index: u32,
        strokes: &[Vec<Point>],
        color: InkColor,
        width: InkWidth,
    ) -> Result<(), EngineError> {
        self.add_ink_with_author(index, strokes, color, width, None)
    }

    /// As [`add_ink`](Self::add_ink), writing `author` into `/T` when given (B5-08, ADR 0035).
    pub fn add_ink_with_author(
        &mut self,
        index: u32,
        strokes: &[Vec<Point>],
        color: InkColor,
        width: InkWidth,
        author: Option<&str>,
    ) -> Result<(), EngineError> {
        check_optional_author(author)?;
        if strokes.is_empty() || strokes.iter().any(Vec::is_empty) {
            return Err(EngineError::InvalidEdit(
                "a drawing needs strokes with points",
            ));
        }
        let mut page = self.pdf_page(index)?;
        let strokes: Vec<Vec<mupdf::Point>> = strokes
            .iter()
            .map(|stroke| stroke.iter().copied().map(binding_point).collect())
            .collect();
        let mut annotation = page.add_ink_annotation(strokes)?;
        annotation.set_color(annotation_rgb(ink_rgb(color)))?;
        annotation.set_border_width(ink_line_width(width))?;
        if let Some(name) = author {
            annotation.set_author(name)?;
        }
        annotation.update()?;
        Ok(())
    }

    /// Puts the standard stamp `stamp` over `rect` (page space) on page `index`. MuPDF draws it in
    /// English, as other readers draw the stamps of these names, keeping its shape: it fills the
    /// rectangle as far as that shape allows.
    pub fn add_stamp(
        &mut self,
        index: u32,
        rect: Rect,
        stamp: StampName,
    ) -> Result<(), EngineError> {
        self.add_stamp_with_author(index, rect, stamp, None)
    }

    /// As [`add_stamp`](Self::add_stamp), writing `author` into `/T` when given (B5-08, ADR 0035).
    pub fn add_stamp_with_author(
        &mut self,
        index: u32,
        rect: Rect,
        stamp: StampName,
        author: Option<&str>,
    ) -> Result<(), EngineError> {
        check_optional_author(author)?;
        let (name, color) = stamp_style(stamp);
        let mut page = self.pdf_page(index)?;
        let mut annotation = page.add_stamp_annotation(binding_rect(rect), name)?;
        annotation.set_color(annotation_rgb(color))?;
        if let Some(author_name) = author {
            annotation.set_author(author_name)?;
        }
        annotation.update()?;
        Ok(())
    }

    /// Puts a fill-and-sign symbol (`Check`, `Cross`, or `Dot`) as a `/Subtype /Stamp`
    /// annotation over `rect` (page space) on page `index`, writing a font-free vector `/AP /N`
    /// appearance stream (B9-01, #901).
    pub fn add_symbol(
        &mut self,
        index: u32,
        rect: Rect,
        symbol: SymbolKind,
        color: InkColor,
    ) -> Result<AnnotationId, EngineError> {
        self.add_symbol_with_author(index, rect, symbol, color, None)
    }

    /// As [`add_symbol`](Self::add_symbol), writing `author` into `/T` when given (B5-08,
    /// ADR 0035).
    pub fn add_symbol_with_author(
        &mut self,
        index: u32,
        rect: Rect,
        symbol: SymbolKind,
        color: InkColor,
        author: Option<&str>,
    ) -> Result<AnnotationId, EngineError> {
        check_optional_author(author)?;
        let mut page = self.pdf_page(index)?;
        check_symbol_rect_on_page(&page, rect)?;
        if page.annotations().count() >= MAX_ANNOTATIONS_PER_PAGE as usize {
            return Err(EngineError::InvalidEdit("too many annotations on page"));
        }
        let appearance = build_symbol_appearance(&mut self.doc, &page, rect, symbol, color)?;
        let mut annotation = page.add_stamp_annotation(binding_rect(rect), symbol_name(symbol))?;
        annotation.object().dict_put("AP", appearance)?;
        annotation.set_rect(binding_rect(rect))?;
        annotation.set_color(annotation_rgb(ink_rgb(color)))?;
        if let Some(author_name) = author {
            annotation.set_author(author_name)?;
        }
        annotation.update()?;
        let id = u32::try_from(annotation.xref()?).map_err(|_| EngineError::TooComplex)?;
        Ok(AnnotationId(id))
    }

    /// Draws `shape` (page space) with the shape tool on page `index`: one `Square`, `Circle`,
    /// `Line`, `Polygon` or `PolyLine` annotation, in `color` and `width` (B4-05, B7-10).
    pub fn add_shape(
        &mut self,
        index: u32,
        shape: &Shape,
        color: InkColor,
        width: InkWidth,
    ) -> Result<(), EngineError> {
        self.add_shape_with_author(index, shape, color, width, None)
    }

    /// As [`add_shape`](Self::add_shape), writing `author` into `/T` when given (B5-08, ADR 0035).
    pub fn add_shape_with_author(
        &mut self,
        index: u32,
        shape: &Shape,
        color: InkColor,
        width: InkWidth,
        author: Option<&str>,
    ) -> Result<(), EngineError> {
        check_optional_author(author)?;
        let mut page = self.pdf_page(index)?;
        let mut annotation = match shape {
            Shape::Rectangle { rect, cloudy } => {
                let mut annot = page.add_rect_annotation(binding_rect(*rect))?;
                if *cloudy {
                    annot.set_border_effect(AnnotationBorderEffect::Cloudy)?;
                    annot.set_border_effect_intensity(1.0)?;
                }
                annot
            }
            Shape::Ellipse { rect } => page.add_circle_annotation(binding_rect(*rect))?,
            Shape::Line { from, to, arrow } => {
                let mut annot =
                    page.add_line_annotation(binding_point(*from), binding_point(*to))?;
                if *arrow {
                    annot.set_line_ending_styles(
                        LineEndingStyle::None,
                        LineEndingStyle::OpenArrow,
                    )?;
                }
                annot
            }
            Shape::Polygon { vertices, cloudy } => {
                check_page_vertices(&page, vertices, 3)?;
                let mut annot =
                    page.add_polygon_annotation(vertices.iter().copied().map(binding_point))?;
                if *cloudy {
                    annot.set_border_effect(AnnotationBorderEffect::Cloudy)?;
                    annot.set_border_effect_intensity(1.0)?;
                }
                annot
            }
            Shape::PolyLine { vertices } => {
                check_page_vertices(&page, vertices, 2)?;
                page.add_polyline_annotation(vertices.iter().copied().map(binding_point))?
            }
        };
        annotation.set_color(annotation_rgb(ink_rgb(color)))?;
        annotation.set_border_width(ink_line_width(width))?;
        if let Some(name) = author {
            annotation.set_author(name)?;
        }
        annotation.update()?;
        Ok(())
    }

    /// Sets the endpoints of line or arrow annotation `id` on page `index` to `line_ends` (page space).
    pub fn set_line_ends(
        &mut self,
        index: u32,
        id: AnnotationId,
        line_ends: LineEnds,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut annotation = find(&page, id)?;
        if annotation.r#type()? != PdfAnnotationType::Line
            || has_unsupported_shape_features(&annotation)?
        {
            return Err(EngineError::InvalidEdit(
                "not a supported line or arrow annotation",
            ));
        }
        annotation.set_line(binding_point(line_ends.from), binding_point(line_ends.to))?;
        annotation.update()?;
        Ok(())
    }

    /// Changes the vertices of polygon or polyline annotation `id` on page `index` (B7-10).
    pub fn set_shape_vertices(
        &mut self,
        index: u32,
        id: AnnotationId,
        vertices: &[Point],
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut annotation = find(&page, id)?;
        let min = match annotation.r#type()? {
            PdfAnnotationType::Polygon => 3,
            PdfAnnotationType::PolyLine => 2,
            _ => {
                return Err(EngineError::InvalidEdit(
                    "not a polygon or polyline annotation",
                ));
            }
        };
        if has_unsupported_shape_features(&annotation)? {
            return Err(EngineError::InvalidEdit("not a supported shape annotation"));
        }
        check_page_vertices(&page, vertices, min)?;
        annotation.set_vertices(vertices.iter().copied().map(binding_point))?;
        annotation.update()?;
        Ok(())
    }

    /// Enables or disables the cloudy border effect (`/BE << /S /C /I 1 >>`) on rectangle or
    /// polygon annotation `id` on page `index` (B7-10).
    pub fn set_shape_cloudy(
        &mut self,
        index: u32,
        id: AnnotationId,
        cloudy: bool,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut annotation = find(&page, id)?;
        let kind = annotation.r#type()?;
        if !matches!(kind, PdfAnnotationType::Square | PdfAnnotationType::Polygon)
            || has_unsupported_shape_features(&annotation)?
        {
            return Err(EngineError::InvalidEdit(
                "cloudy border is only supported on rectangles and polygons",
            ));
        }
        if cloudy {
            annotation.set_border_effect(AnnotationBorderEffect::Cloudy)?;
            annotation.set_border_effect_intensity(1.0)?;
            annotation.update()?;
        } else {
            if kind == PdfAnnotationType::Square {
                let inner = square_inner_rect(&annotation);
                annotation.set_border_effect(AnnotationBorderEffect::None)?;
                let _ = annotation.object().dict_delete("BE");
                if let Some(inner) = inner {
                    let _ = annotation.object().dict_delete("RD");
                    let bw = annotation.border_width().unwrap_or(2.0).max(0.0);
                    let pad = bw / 2.0;
                    annotation.set_rect(binding_rect(Rect {
                        x0: inner.x0 - pad,
                        y0: inner.y0 - pad,
                        x1: inner.x1 + pad,
                        y1: inner.y1 + pad,
                    }))?;
                }
            } else {
                annotation.set_border_effect(AnnotationBorderEffect::None)?;
                let _ = annotation.object().dict_delete("BE");
            }
            annotation.update()?;
        }
        Ok(())
    }

    /// Changes the color and line width of shape annotation `id` on page `index`.
    pub fn set_shape_style(
        &mut self,
        index: u32,
        id: AnnotationId,
        color: InkColor,
        width: InkWidth,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut annotation = find(&page, id)?;
        let kind = annotation.r#type()?;
        if !matches!(
            kind,
            PdfAnnotationType::Square
                | PdfAnnotationType::Circle
                | PdfAnnotationType::Line
                | PdfAnnotationType::Polygon
                | PdfAnnotationType::PolyLine
        ) || has_unsupported_shape_features(&annotation)?
        {
            return Err(EngineError::InvalidEdit("not a supported shape annotation"));
        }
        annotation.set_color(annotation_rgb(ink_rgb(color)))?;
        annotation.set_border_width(ink_line_width(width))?;
        annotation.update()?;
        Ok(())
    }

    /// Moves and resizes the drawing, stamp, text box, rectangle, ellipse or redaction mark `id` of
    /// page `index` to `rect` (page space, as listed), or translates polygon/polyline vertices.
    pub fn set_annotation_rect(
        &mut self,
        index: u32,
        id: AnnotationId,
        rect: Rect,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut annotation = find(&page, id)?;
        match annotation.r#type()? {
            PdfAnnotationType::Stamp => {
                if let Some(symbol) = stamp_symbol_kind(&annotation) {
                    check_symbol_rect_on_page(&page, rect)?;
                    let color = annotation
                        .color()?
                        .and_then(parse_ink_color)
                        .unwrap_or(InkColor::Black);
                    let appearance =
                        build_symbol_appearance(&mut self.doc, &page, rect, symbol, color)?;
                    annotation.object().dict_put("AP", appearance)?;
                    annotation.set_rect(binding_rect(rect))?;
                    annotation.update()?;
                } else if let Some(fitted) = super::stamp_image::fit_turned(&annotation, rect) {
                    annotation.set_rect(binding_rect(fitted))?;
                } else {
                    annotation.set_rect(binding_rect(rect))?;
                    annotation.update()?;
                }
            }
            PdfAnnotationType::Ink => place_ink(&mut annotation, rect)?,
            // A redaction mark (B2-19) is only an area until it is applied.
            PdfAnnotationType::Redact => {
                annotation.set_rect(binding_rect(rect))?;
                annotation.update()?;
            }
            PdfAnnotationType::Square | PdfAnnotationType::Circle => {
                if has_unsupported_shape_features(&annotation)? {
                    return Err(EngineError::InvalidEdit(
                        "cannot move or resize unsupported shape annotation",
                    ));
                }
                annotation.set_rect(binding_rect(rect))?;
                annotation.update()?;
            }
            kind @ (PdfAnnotationType::Polygon | PdfAnnotationType::PolyLine) => {
                if has_unsupported_shape_features(&annotation)? {
                    return Err(EngineError::InvalidEdit(
                        "cannot move unsupported shape annotation",
                    ));
                }
                let old_bounds = annotation.bounds()?;
                let dx = rect.x0 - old_bounds.x0;
                let dy = rect.y0 - old_bounds.y0;
                let moved: Vec<Point> = annotation
                    .vertices()?
                    .into_iter()
                    .map(|p| Point {
                        x: p.x + dx,
                        y: p.y + dy,
                    })
                    .collect();
                let min = if kind == PdfAnnotationType::Polygon {
                    3
                } else {
                    2
                };
                let moved = check_moved_vertices(&page, moved, min)?;
                annotation.set_vertices(moved.into_iter().map(binding_point))?;
                annotation.update()?;
            }
            // Never through MuPDF's setters: they would draw the box black again.
            PdfAnnotationType::FreeText if super::text_box::is_text_box(&annotation) => {
                self.move_text_box(index, id, rect)?;
            }
            _ => {
                return Err(EngineError::InvalidEdit(
                    "only a drawing, a stamp, a text box, a shape or a redaction mark can be moved",
                ));
            }
        }
        Ok(())
    }

    /// Removes annotation `id` of page `index`, together with its entire reply thread (including
    /// nested replies and review states, ADR 0035 Option 3A) and their pop-up windows. Any other
    /// references still pointing to them (cross-page `/IRT`, pop-up `/Parent`, structure tree
    /// `/OBJR`) become `null` so that a rewrite leaves them out of the file ([`crate::unlink`]).
    pub fn delete_annotation(&mut self, index: u32, id: AnnotationId) -> Result<(), EngineError> {
        let mut page = self.pdf_page(index)?;
        let target = find(&page, id)?;
        let root_xref = target.xref()?;
        drop(target);

        let to_delete = collect_reply_descendants(&page, &[root_xref])?;
        let mut gone = HashSet::new();
        for xref in to_delete {
            self.redaction_groups.by_xref.remove(&xref);
            let Some(annotation) = page
                .annotations()
                .find(|a| a.xref().is_ok_and(|n| n == xref))
            else {
                continue;
            };
            gone.insert(xref);
            if let Some(popup) = annotation.object().get_dict("Popup")?
                && let Ok(number) = popup.as_indirect()
                && number > 0
            {
                gone.insert(number);
            }
            page.delete_annotation(annotation)?;
        }
        crate::unlink::unlink(&self.doc, &gone)
    }

    /// Gives the highlighter mark `id` of page `index` another color.
    pub fn set_highlight_color(
        &mut self,
        index: u32,
        id: AnnotationId,
        color: HighlightColor,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut annotation = find(&page, id)?;
        let kind = annotation.r#type()?;
        if kind != PdfAnnotationType::Highlight
            && kind != PdfAnnotationType::Underline
            && kind != PdfAnnotationType::StrikeOut
            && kind != PdfAnnotationType::Squiggly
        {
            return Err(EngineError::InvalidEdit("not a text markup annotation"));
        }
        annotation.set_color(annotation_color(color))?;
        annotation.update()?;
        Ok(())
    }

    /// Replaces what the note or reply `id` of page `index` says.
    pub fn set_note_text(
        &mut self,
        index: u32,
        id: AnnotationId,
        text: &str,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut annotation = find(&page, id)?;
        if annotation.r#type()? != PdfAnnotationType::Text {
            return Err(EngineError::InvalidEdit("not a note"));
        }
        if has_review_state(&annotation)? {
            return Err(EngineError::InvalidEdit("cannot edit a review state"));
        }
        let had_popup = annotation.object().get_dict("Popup")?.is_some();
        annotation.set_contents(text)?;
        annotation.update()?;
        if !had_popup {
            // Preserve absence of `/Popup` (e.g. on replies created per ADR 0035).
            let new_popup = annotation
                .object()
                .get_dict("Popup")?
                .and_then(|obj| obj.as_indirect().ok())
                .filter(|&n| n > 0);
            if let Some(popup_xref) = new_popup {
                annotation.object().dict_delete("Popup")?;
                drop(annotation);
                if let Some(mut annots) = page.object().get_dict("Annots")? {
                    for idx in (0..annots.len()?).rev() {
                        let i = i32::try_from(idx).unwrap_or(i32::MAX);
                        if annots.get_array(i)?.and_then(|obj| obj.as_indirect().ok())
                            == Some(popup_xref)
                        {
                            annots.array_delete(i)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The annotations of every page for a summary (B3-18, docs/architecture/annotation-summary.md):
    /// highlighter marks with the text they cover, notes and text boxes with what they say, pen
    /// drawings and stamps by kind only. In page order, and on a page as it is read: from the top
    /// down, then from the left, each from where it starts. MuPDF's page space is the page as it
    /// is shown (its `/Rotate` already applied), so that is the order on a turned page too.
    ///
    /// Leaves out, and says so, what is beyond `MAX_ANNOTATIONS_PER_PAGE` on a page, and stops at
    /// `MAX_ANNOTATION_SUMMARY_ITEMS` items, `MAX_ANNOTATION_SUMMARY_TOTAL_BYTES` of text, or
    /// when finding the text under the marks has taken `MAX_SUMMARY_WORK` steps (a file made to
    /// keep the worker busy).
    pub fn annotation_summary(&self) -> Result<AnnotationSummary, EngineError> {
        let mut summary = SummaryBuilder::new(
            MAX_ANNOTATION_SUMMARY_ITEMS as usize,
            MAX_ANNOTATION_SUMMARY_TOTAL_BYTES as usize,
        );
        let mut work = MAX_SUMMARY_WORK;
        for page_index in 0..self.page_count()? {
            let page = self.pdf_page(page_index)?;
            let classified = classify_page_annotations(&page)?;
            let mut found: Vec<(PdfAnnotation, SummaryEntry)> = Vec::new();
            let mut pending_replies: Vec<(i32, AnnotationReply)> = Vec::new();
            for annotation in page.annotations() {
                let Ok(xref) = annotation.xref() else {
                    continue;
                };
                if xref <= 0 || classified.review_states.contains(&xref) {
                    continue;
                }
                if let Some(&root_xref) = classified.reply_root.get(&xref) {
                    if let Some(reply) = build_reply(&annotation, xref) {
                        pending_replies.push((root_xref, reply));
                    }
                    continue;
                }
                let Some(entry) = summary_entry(&annotation, &page) else {
                    continue;
                };
                if found.len() == MAX_ANNOTATIONS_PER_PAGE as usize {
                    summary.left_out();
                    break;
                }
                found.push((annotation, entry));
            }
            if found.is_empty() {
                continue;
            }
            let mut replies_by_root: HashMap<u32, Vec<AnnotationReply>> = HashMap::new();
            let found_numbers: HashSet<u32> = found.iter().map(|(_, e)| e.number).collect();
            let mut page_total = found.len();
            for (root_xref, reply) in pending_replies {
                let Ok(root_num) = u32::try_from(root_xref) else {
                    continue;
                };
                if !found_numbers.contains(&root_num) {
                    continue;
                }
                if page_total >= MAX_ANNOTATIONS_PER_PAGE as usize {
                    summary.left_out();
                    break;
                }
                replies_by_root.entry(root_num).or_default().push(reply);
                page_total += 1;
            }
            // Within half a point counts as the same height: marks on one line are read from
            // the left.
            found.sort_by(|(_, a), (_, b)| {
                a.start
                    .y
                    .round()
                    .total_cmp(&b.start.y.round())
                    .then(a.start.x.total_cmp(&b.start.x))
                    .then(a.number.cmp(&b.number))
            });
            // The text the user selects from (B2-10's recognised text on a scanned page), which
            // is where a text mark is made.
            let layer = found
                .iter()
                .any(|(_, entry)| {
                    matches!(
                        entry.kind,
                        AnnotationSummaryKind::Highlight
                            | AnnotationSummaryKind::Underline
                            | AnnotationSummaryKind::StrikeOut
                            | AnnotationSummaryKind::Squiggly
                    )
                })
                .then(|| {
                    self.page_text(page_index, MAX_PAGE_TEXT_CHARS as usize)
                        .ok()
                })
                .flatten();
            for (annotation, entry) in found {
                let text = match entry.kind {
                    AnnotationSummaryKind::Highlight
                    | AnnotationSummaryKind::Underline
                    | AnnotationSummaryKind::StrikeOut
                    | AnnotationSummaryKind::Squiggly => match &layer {
                        Some(layer) => match covered_text(layer, &entry, &mut work) {
                            Some(text) => text,
                            None => {
                                summary.left_out();
                                return Ok(summary.finish());
                            }
                        },
                        None => String::new(),
                    },
                    AnnotationSummaryKind::Note
                    | AnnotationSummaryKind::TextBox
                    | AnnotationSummaryKind::Callout => annotation
                        .contents()
                        .ok()
                        .flatten()
                        .map(|contents| {
                            clean_note_text(contents, MAX_ANNOTATION_SUMMARY_TEXT_BYTES as usize)
                        })
                        .unwrap_or_default(),
                    // Listed by kind only: what they show is not text.
                    AnnotationSummaryKind::Ink
                    | AnnotationSummaryKind::Stamp
                    | AnnotationSummaryKind::Symbol
                    | AnnotationSummaryKind::Rectangle
                    | AnnotationSummaryKind::Ellipse
                    | AnnotationSummaryKind::Line
                    | AnnotationSummaryKind::Arrow
                    | AnnotationSummaryKind::Polygon
                    | AnnotationSummaryKind::PolyLine => String::new(),
                };
                let author = annotation_author(&annotation);
                let date = annotation_date(&annotation);
                let replies = replies_by_root.remove(&entry.number).unwrap_or_default();
                if !summary.push(AnnotationSummaryItem {
                    id: AnnotationId(entry.number),
                    page_index,
                    kind: entry.kind,
                    rect: entry.rect,
                    text,
                    author,
                    date,
                    replies,
                }) {
                    return Ok(summary.finish());
                }
            }
        }
        Ok(summary.finish())
    }

    pub(super) fn pdf_page(&self, index: u32) -> Result<PdfPage, EngineError> {
        if index >= self.page_count()? {
            return Err(EngineError::PageOutOfRange(index));
        }
        Ok(self
            .doc
            .load_pdf_page(i32::try_from(index).unwrap_or(i32::MAX))?)
    }

    /// Keeps page `index` open in `held` while annotations are added to it one after the other,
    /// instead of the page held before. MuPDF hands out a page that is open again, so they share
    /// the page's limit on the detail of their appearances (docs/architecture/mupdf-binding.md);
    /// a page loaded anew for each of them would give every one the whole limit.
    pub(super) fn keep_page_open(
        &self,
        held: &mut Option<(u32, PdfPage)>,
        index: u32,
    ) -> Result<(), EngineError> {
        if held.as_ref().is_none_or(|(page, _)| *page != index) {
            *held = Some((index, self.pdf_page(index)?));
        }
        Ok(())
    }
}

/// Lays the points of the drawing `annotation` out again so that it fills `rect` (page space, a
/// rectangle as listed: the bounds of the drawing, with the margin MuPDF leaves around its line).
///
/// The margin is kept: the points go into `rect` less what the bounds have more than the points.
/// An axis along which the points have no extent (a straight line) keeps none: the line goes to
/// the middle of the rectangle.
fn place_ink(annotation: &mut PdfAnnotation, rect: Rect) -> Result<(), EngineError> {
    let strokes = annotation.ink_list()?;
    if strokes.iter().map(Vec::len).sum::<usize>() > MAX_INK_POINTS as usize {
        return Err(EngineError::InvalidEdit("the drawing has too many points"));
    }
    let mut points = strokes.iter().flatten();
    let Some(first) = points.next() else {
        return Err(EngineError::InvalidEdit("the drawing has no points"));
    };
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for point in points {
        (x0, x1) = (x0.min(point.x), x1.max(point.x));
        (y0, y1) = (y0.min(point.y), y1.max(point.y));
    }
    let bounds = annotation.bounds()?;
    let map_x = axis_map(x0, x1, bounds.x0, bounds.x1, rect.x0, rect.x1);
    let map_y = axis_map(y0, y1, bounds.y0, bounds.y1, rect.y0, rect.y1);
    let placed: Vec<Vec<mupdf::Point>> = strokes
        .iter()
        .map(|stroke| {
            stroke
                .iter()
                .map(|point| mupdf::Point {
                    x: map_x(point.x),
                    y: map_y(point.y),
                })
                .collect()
        })
        .collect();
    if placed
        .iter()
        .flatten()
        .any(|point| !point.x.is_finite() || !point.y.is_finite())
    {
        return Err(EngineError::InvalidEdit("the drawing does not fit there"));
    }
    annotation.set_ink_list(placed)?;
    annotation.update()?;
    Ok(())
}

/// Where the values `from..=to` of one axis of a drawing go: into `new_from..=new_to` less the
/// margin the drawing bounds (`outer_from..=outer_to`) have around them.
fn axis_map(
    from: f32,
    to: f32,
    outer_from: f32,
    outer_to: f32,
    new_from: f32,
    new_to: f32,
) -> impl Fn(f32) -> f32 {
    let (target_from, target_to) = (new_from + (from - outer_from), new_to - (outer_to - to));
    // A rectangle smaller than the margins: the points gather in its middle.
    let (target_from, target_to) = if target_to < target_from {
        let middle = (new_from + new_to) / 2.0;
        (middle, middle)
    } else {
        (target_from, target_to)
    };
    let extent = to - from;
    move |value| {
        if extent > f32::EPSILON {
            target_from + (value - from) * (target_to - target_from) / extent
        } else {
            (target_from + target_to) / 2.0
        }
    }
}

/// Verifies shape vertices lie on `page`, have at least `min` and at most `MAX_SHAPE_VERTICES`,
/// and no two consecutive vertices are equal.
fn check_page_vertices(page: &PdfPage, vertices: &[Point], min: usize) -> Result<(), EngineError> {
    if vertices.len() < min || vertices.len() > MAX_SHAPE_VERTICES as usize {
        return Err(EngineError::InvalidEdit("invalid number of vertices"));
    }
    let bounds = page.bounds()?;
    for p in vertices {
        if !p.x.is_finite()
            || !p.y.is_finite()
            || p.x < bounds.x0
            || p.x > bounds.x1
            || p.y < bounds.y0
            || p.y > bounds.y1
        {
            return Err(EngineError::InvalidEdit("vertex outside page bounds"));
        }
    }
    if vertices.windows(2).any(|w| w[0] == w[1]) {
        return Err(EngineError::InvalidEdit("adjacent vertices are identical"));
    }
    Ok(())
}

/// Translates vertices in `SetAnnotationRect`, snapping sub-0.001pt float rounding at page edges
/// onto `[bounds.x0..bounds.x1]`, while rejecting genuine out-of-page coordinates.
fn check_moved_vertices(
    page: &PdfPage,
    vertices: Vec<Point>,
    min: usize,
) -> Result<Vec<Point>, EngineError> {
    if vertices.len() < min || vertices.len() > MAX_SHAPE_VERTICES as usize {
        return Err(EngineError::InvalidEdit("invalid number of vertices"));
    }
    let bounds = page.bounds()?;
    let eps = 1e-3;
    let clamped: Vec<Point> = vertices
        .into_iter()
        .map(|p| {
            if !p.x.is_finite()
                || !p.y.is_finite()
                || p.x < bounds.x0 - eps
                || p.x > bounds.x1 + eps
                || p.y < bounds.y0 - eps
                || p.y > bounds.y1 + eps
            {
                return Err(EngineError::InvalidEdit("vertex outside page bounds"));
            }
            Ok(Point {
                x: p.x.clamp(bounds.x0, bounds.x1),
                y: p.y.clamp(bounds.y0, bounds.y1),
            })
        })
        .collect::<Result<_, _>>()?;
    if clamped.windows(2).any(|w| w[0] == w[1]) {
        return Err(EngineError::InvalidEdit("adjacent vertices are identical"));
    }
    Ok(clamped)
}

/// Whether `annotation` uses the app's own cloudy border (`/BE << /S /C /I 1 >>` on `Square` or
/// `Polygon`).
pub(super) fn has_app_cloudy_border(annotation: &PdfAnnotation) -> bool {
    let Ok(kind) = annotation.r#type() else {
        return false;
    };
    if !matches!(kind, PdfAnnotationType::Square | PdfAnnotationType::Polygon) {
        return false;
    }
    let obj = annotation.object();
    let Ok(Some(be)) = obj.get_dict("BE") else {
        return false;
    };
    if be.dict_len().unwrap_or(0) > 2 {
        return false;
    }
    let is_cloudy = be
        .get_dict("S")
        .ok()
        .flatten()
        .and_then(|s| s.as_name().ok())
        == Some(b"C".to_vec());
    let intensity_one = be
        .get_dict("I")
        .ok()
        .flatten()
        .and_then(|i| i.as_float().ok())
        .is_some_and(|v| (v - 1.0).abs() < 1e-4);
    is_cloudy && intensity_one
}

/// Recovers the inner rectangle of a `Square` annotation by insetting `/Rect` bounds by `/RD`
/// margins when `/RD` is present and valid.
pub(super) fn square_inner_rect(annotation: &PdfAnnotation) -> Option<Rect> {
    let bounds = annotation.bounds().ok()?;
    let rd = annotation.object().get_dict("RD").ok()??;
    if rd.len().ok()? != 4 {
        return None;
    }
    let left = rd.get_array(0).ok()??.as_float().ok()?;
    let bottom = rd.get_array(1).ok()??.as_float().ok()?;
    let right = rd.get_array(2).ok()??.as_float().ok()?;
    let top = rd.get_array(3).ok()??.as_float().ok()?;
    if ![left, bottom, right, top]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.0)
    {
        return None;
    }
    let inner = Rect {
        x0: bounds.x0 + left,
        y0: bounds.y0 + top,
        x1: bounds.x1 - right,
        y1: bounds.y1 - bottom,
    };
    (inner.x1 > inner.x0 && inner.y1 > inner.y0).then_some(inner)
}

/// Reads and checks `/Vertices` of a `Polygon` (`min = 3`) or `PolyLine` (`min = 2`) annotation.
/// Returns `Ok(Some(pts))` when valid, `Ok(None)` when outside the app's shape model (such as
/// too few/many vertices or duplicate consecutive points), or `Err(())` when coordinates exceed
/// `MAX_PAGE_SIDE_PT` / are non-finite (so `entry` omits the annotation safely).
pub(super) fn read_shape_vertices(
    annotation: &PdfAnnotation,
    min: usize,
) -> Result<Option<Vec<Point>>, ()> {
    let Ok(raw) = annotation.vertices() else {
        return Ok(None);
    };
    if raw.len() < min || raw.len() > MAX_SHAPE_VERTICES as usize {
        return Ok(None);
    }
    let mut pts = Vec::with_capacity(raw.len());
    for p in raw {
        if !p.x.is_finite()
            || !p.y.is_finite()
            || p.x.abs() > MAX_PAGE_SIDE_PT
            || p.y.abs() > MAX_PAGE_SIDE_PT
        {
            return Err(());
        }
        pts.push(Point { x: p.x, y: p.y });
    }
    if pts.windows(2).any(|w| w[0] == w[1]) {
        return Ok(None);
    }
    Ok(Some(pts))
}

/// Annotation `id` of `page`, other than a pop-up window.
pub(super) fn find(page: &PdfPage, id: AnnotationId) -> Result<PdfAnnotation, EngineError> {
    let wanted = i32::try_from(id.0).map_err(|_| EngineError::InvalidEdit("no such annotation"))?;
    page.annotations()
        .find(|annotation| {
            annotation.xref().is_ok_and(|number| number == wanted)
                && annotation
                    .r#type()
                    .is_ok_and(|kind| kind != PdfAnnotationType::Popup)
        })
        .ok_or(EngineError::InvalidEdit("no such annotation on the page"))
}

/// Whether `annotation` has unsupported shape features (/Measure, /IT, unsupported /BE, /IC,
/// dashed border, or non-standard line endings). Such shapes are treated as `Other`.
pub(super) fn has_unsupported_shape_features(annotation: &PdfAnnotation) -> Result<bool, Error> {
    let obj = annotation.object();
    for key in ["Measure", "IT", "IC"] {
        if obj.get_dict(key)?.is_some() {
            return Ok(true);
        }
    }
    if obj.get_dict("BE")?.is_some() && !has_app_cloudy_border(annotation) {
        return Ok(true);
    }
    if annotation.interior_color().ok().flatten().is_some() {
        return Ok(true);
    }
    if annotation
        .border_dash_pattern()
        .is_ok_and(|p| !p.is_empty())
    {
        return Ok(true);
    }
    if annotation
        .border_style()
        .is_ok_and(|s| s == AnnotationBorderStyle::Dashed)
    {
        return Ok(true);
    }
    if annotation
        .r#type()
        .is_ok_and(|t| t == PdfAnnotationType::Line)
        && annotation.line_ending_styles().is_ok_and(|(start, end)| {
            start != LineEndingStyle::None
                || (end != LineEndingStyle::None && end != LineEndingStyle::OpenArrow)
        })
    {
        return Ok(true);
    }
    if annotation
        .r#type()
        .is_ok_and(|t| t == PdfAnnotationType::PolyLine)
        && (obj.get_dict("LE")?.is_some()
            || annotation.line_ending_styles().is_ok_and(|(start, end)| {
                start != LineEndingStyle::None || end != LineEndingStyle::None
            }))
    {
        return Ok(true);
    }
    Ok(false)
}

/// What the app lists of `annotation`, on a page turned `page_rotation` degrees; `None` for a
/// pop-up window, or one without a number.
fn entry(
    annotation: &PdfAnnotation,
    page: &PdfPage,
    page_rotation: i32,
) -> Result<Option<PageAnnotation>, Error> {
    let kind = match annotation.r#type()? {
        PdfAnnotationType::Popup => return Ok(None),
        PdfAnnotationType::Highlight => AnnotationKind::Highlight,
        PdfAnnotationType::Underline => AnnotationKind::Underline,
        PdfAnnotationType::StrikeOut => AnnotationKind::StrikeOut,
        PdfAnnotationType::Squiggly => AnnotationKind::Squiggly,
        PdfAnnotationType::Text => AnnotationKind::Note,
        PdfAnnotationType::Ink => AnnotationKind::Ink,
        PdfAnnotationType::Stamp => {
            if stamp_symbol_kind(annotation).is_some() {
                AnnotationKind::Symbol
            } else {
                AnnotationKind::Stamp
            }
        }
        PdfAnnotationType::FreeText if super::text_box::is_text_box(annotation) => {
            AnnotationKind::TextBox
        }
        PdfAnnotationType::Redact => AnnotationKind::Redaction,
        PdfAnnotationType::Square => {
            if has_unsupported_shape_features(annotation)? {
                AnnotationKind::Other
            } else {
                AnnotationKind::Rectangle
            }
        }
        PdfAnnotationType::Circle => {
            if has_unsupported_shape_features(annotation)? {
                AnnotationKind::Other
            } else {
                AnnotationKind::Ellipse
            }
        }
        PdfAnnotationType::Line => {
            if has_unsupported_shape_features(annotation)? {
                AnnotationKind::Other
            } else {
                let (_, end) = annotation
                    .line_ending_styles()
                    .unwrap_or((LineEndingStyle::None, LineEndingStyle::None));
                if end == LineEndingStyle::OpenArrow {
                    AnnotationKind::Arrow
                } else {
                    AnnotationKind::Line
                }
            }
        }
        PdfAnnotationType::Polygon => {
            if has_unsupported_shape_features(annotation)? {
                AnnotationKind::Other
            } else {
                match read_shape_vertices(annotation, 3) {
                    Ok(Some(_)) => AnnotationKind::Polygon,
                    Ok(None) => AnnotationKind::Other,
                    Err(()) => return Ok(None),
                }
            }
        }
        PdfAnnotationType::PolyLine => {
            if has_unsupported_shape_features(annotation)? {
                AnnotationKind::Other
            } else {
                match read_shape_vertices(annotation, 2) {
                    Ok(Some(_)) => AnnotationKind::PolyLine,
                    Ok(None) => AnnotationKind::Other,
                    Err(()) => return Ok(None),
                }
            }
        }
        _ => AnnotationKind::Other,
    };
    let Ok(number) = u32::try_from(annotation.xref()?) else {
        return Ok(None);
    };
    if number == 0 {
        return Ok(None);
    }
    let (rect, callout) = if kind == AnnotationKind::TextBox {
        let Some((box_rect, callout)) = super::text_box::read_annotation_geometry(annotation, page)
        else {
            return Ok(None);
        };
        (box_rect, callout)
    } else {
        let bounds = annotation.bounds()?;
        (
            Rect {
                x0: bounds.x0,
                y0: bounds.y0,
                x1: bounds.x1,
                y1: bounds.y1,
            },
            None,
        )
    };
    // One the main process would refuse is left out, not the whole page's list.
    if [rect.x0, rect.y0, rect.x1, rect.y1]
        .iter()
        .any(|value| !value.is_finite() || value.abs() > MAX_PAGE_SIDE_PT)
    {
        return Ok(None);
    }
    let color = match kind {
        AnnotationKind::Highlight
        | AnnotationKind::Underline
        | AnnotationKind::StrikeOut
        | AnnotationKind::Squiggly => annotation.color()?.and_then(highlight_color),
        _ => None,
    };
    let text = match kind {
        AnnotationKind::Note | AnnotationKind::TextBox => annotation
            .contents()
            .ok()
            .flatten()
            .map(|contents| clean_note_text(contents, MAX_NOTE_TEXT_BYTES as usize)),
        _ => None,
    };
    let picture = match kind {
        AnnotationKind::Stamp => super::stamp_image::picture_view(annotation, page_rotation),
        _ => None,
    };
    let symbol = match kind {
        AnnotationKind::Symbol => stamp_symbol_kind(annotation),
        _ => None,
    };
    let symbol_color = match kind {
        AnnotationKind::Symbol => annotation.color()?.and_then(parse_ink_color),
        _ => None,
    };
    let line_ends = match kind {
        AnnotationKind::Line | AnnotationKind::Arrow => {
            if let Ok((start, end)) = annotation.line() {
                Some(LineEnds {
                    from: Point {
                        x: start.x,
                        y: start.y,
                    },
                    to: Point { x: end.x, y: end.y },
                })
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(ends) = &line_ends
        && [ends.from.x, ends.from.y, ends.to.x, ends.to.y]
            .iter()
            .any(|value| !value.is_finite() || value.abs() > MAX_PAGE_SIDE_PT)
    {
        return Ok(None);
    }
    let shape_color = match kind {
        AnnotationKind::Rectangle
        | AnnotationKind::Ellipse
        | AnnotationKind::Line
        | AnnotationKind::Arrow
        | AnnotationKind::Polygon
        | AnnotationKind::PolyLine => annotation.color()?.and_then(parse_ink_color),
        _ => None,
    };
    let shape_width = match kind {
        AnnotationKind::Rectangle
        | AnnotationKind::Ellipse
        | AnnotationKind::Line
        | AnnotationKind::Arrow
        | AnnotationKind::Polygon
        | AnnotationKind::PolyLine => annotation.border_width().ok().and_then(parse_ink_width),
        _ => None,
    };
    let vertices = match kind {
        AnnotationKind::Polygon => read_shape_vertices(annotation, 3).ok().flatten(),
        AnnotationKind::PolyLine => read_shape_vertices(annotation, 2).ok().flatten(),
        _ => None,
    };
    let shape_cloudy = match kind {
        AnnotationKind::Rectangle | AnnotationKind::Polygon => has_app_cloudy_border(annotation),
        _ => false,
    };
    let author = annotation_author(annotation);
    let date = annotation_date(annotation);
    Ok(Some(PageAnnotation {
        id: AnnotationId(number),
        kind,
        rect,
        color,
        text,
        picture,
        symbol,
        symbol_color,
        line_ends,
        shape_color,
        shape_width,
        vertices,
        shape_cloudy,
        callout,
        author,
        date,
        replies: Vec::new(),
    }))
}

/// Validates an optional author display name passed to an annotation-creating method.
pub(super) fn check_optional_author(author: Option<&str>) -> Result<(), EngineError> {
    if let Some(name) = author {
        check_stored_author_name(name)
            .map_err(|_| EngineError::InvalidEdit("invalid author name"))?;
    }
    Ok(())
}

/// Cleaned author display name (`/T`), cut to `MAX_TEXT_BYTES`, or `None` when absent/empty.
fn annotation_author(annotation: &PdfAnnotation) -> Option<String> {
    annotation
        .author()
        .ok()
        .flatten()
        .map(|raw| clean_display_text(raw, MAX_TEXT_BYTES as usize))
        .filter(|cleaned| !cleaned.is_empty())
}

/// Parsed modification date (`/M`), falling back to `/CreationDate`, per `PdfDate` (B5-04).
fn annotation_date(annotation: &PdfAnnotation) -> Option<PdfDate> {
    let dict = annotation.object();
    let raw = dict
        .get_dict("M")
        .ok()
        .flatten()
        .and_then(|v| v.as_string().ok())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            dict.get_dict("CreationDate")
                .ok()
                .flatten()
                .and_then(|v| v.as_string().ok())
                .filter(|s| !s.trim().is_empty())
        })?;
    PdfDate::parse(&raw)
}

/// Whether `annotation` carries `/State` or `/StateModel` (a PDF review state, ADR 0035).
fn has_review_state(annotation: &PdfAnnotation) -> Result<bool, Error> {
    let dict = annotation.object();
    Ok(dict.get_dict("State")?.is_some() || dict.get_dict("StateModel")?.is_some())
}

/// Builds an [`AnnotationReply`] from a reply annotation on a page.
fn build_reply(annotation: &PdfAnnotation, xref: i32) -> Option<AnnotationReply> {
    let id = u32::try_from(xref).ok().filter(|&n| n != 0)?;
    let text = annotation
        .contents()
        .ok()
        .flatten()
        .map(|contents| clean_note_text(contents, MAX_NOTE_TEXT_BYTES as usize))
        .unwrap_or_default();
    Some(AnnotationReply {
        id: AnnotationId(id),
        text,
        author: annotation_author(annotation),
        date: annotation_date(annotation),
        // Computed by the main process from the current `Settings::author_name`.
        editable: false,
    })
}

/// Classification of replies and review states on a single page (ADR 0035).
struct PageReplies {
    /// Direct `/IRT` parent on the same page for `Text` annotations with `/RT` absent or `/R`
    /// (including review states). Used for thread resolution and cascade deletion.
    direct_parent: HashMap<i32, i32>,
    /// `reply_xref -> root_parent_xref` for valid visible replies (depth <= `MAX_REPLY_DEPTH`,
    /// acyclic, not a review state).
    reply_root: HashMap<i32, i32>,
    /// `reply_xref -> depth` (1..=`MAX_REPLY_DEPTH`) for valid visible replies.
    reply_depth: HashMap<i32, u32>,
    /// `Text` annotations carrying `/State` or `/StateModel` (with `/RT` absent or `/R`):
    /// hidden on the page, omitted from listings, deleted with their parent.
    review_states: HashSet<i32>,
}

fn classify_page_annotations(page: &PdfPage) -> Result<PageReplies, Error> {
    let annots: Vec<PdfAnnotation> = page.annotations().collect();
    let mut page_xrefs = HashSet::with_capacity(annots.len());
    for annot in &annots {
        if annot.r#type().ok() == Some(PdfAnnotationType::Popup) {
            continue;
        }
        if let Ok(xref) = annot.xref()
            && xref > 0
        {
            page_xrefs.insert(xref);
        }
    }

    let mut direct_parent = HashMap::new();
    let mut review_states = HashSet::new();

    for annot in &annots {
        if annot.r#type().ok() != Some(PdfAnnotationType::Text) {
            continue;
        }
        let Ok(xref) = annot.xref() else {
            continue;
        };
        if xref <= 0 {
            continue;
        }
        let dict = annot.object();
        let rt_is_reply = match dict.get_dict("RT")? {
            None => true,
            Some(rt) => rt.is_name().unwrap_or(false) && rt.as_name().ok().as_deref() == Some(b"R"),
        };
        if !rt_is_reply {
            continue;
        }
        let is_state = dict.get_dict("State")?.is_some() || dict.get_dict("StateModel")?.is_some();
        if let Some(irt) = dict.get_dict("IRT")?
            && let Ok(target) = irt.as_indirect()
            && target > 0
            && target != xref
            && page_xrefs.contains(&target)
        {
            direct_parent.insert(xref, target);
        }
        if is_state {
            review_states.insert(xref);
        }
    }

    let mut reply_root = HashMap::new();
    let mut reply_depth = HashMap::new();
    for &xref in direct_parent.keys() {
        if review_states.contains(&xref) {
            continue;
        }
        let mut visited = HashSet::new();
        visited.insert(xref);
        let mut current = xref;
        let mut depth = 0u32;
        let resolved = loop {
            let Some(&parent) = direct_parent.get(&current) else {
                break Some((current, depth));
            };
            depth += 1;
            if depth > MAX_REPLY_DEPTH {
                break None;
            }
            if !visited.insert(parent) {
                break None;
            }
            current = parent;
        };
        if let Some((root, d)) = resolved
            && !review_states.contains(&root)
        {
            reply_root.insert(xref, root);
            reply_depth.insert(xref, d);
        }
    }

    Ok(PageReplies {
        direct_parent,
        reply_root,
        reply_depth,
        review_states,
    })
}

/// Marks every reply and review state on `page` as hidden in MuPDF memory so that rendering
/// (whole page, thumbnails, print, region zoom, PNG/JPEG export) omits them (ADR 0035 Option 5A).
/// Must be called on the loaded `PdfPage` right before rendering because the flag lives on each
/// loaded `pdf_annot` instance, never in the PDF file.
pub(super) fn hide_replies_on_page(page: &PdfPage) -> Result<(), Error> {
    let classified = classify_page_annotations(page)?;
    if classified.reply_root.is_empty() && classified.review_states.is_empty() {
        return Ok(());
    }
    for mut annot in page.annotations() {
        if let Ok(xref) = annot.xref()
            && (classified.reply_root.contains_key(&xref)
                || classified.review_states.contains(&xref))
        {
            annot.set_hidden_for_editing(true)?;
        }
    }
    Ok(())
}

/// Returns `roots` together with every transitive same-page reply and review state whose `/IRT`
/// chain leads to any annotation in `roots` (ADR 0035 Option 3A).
pub(super) fn collect_reply_descendants(
    page: &PdfPage,
    roots: &[i32],
) -> Result<HashSet<i32>, Error> {
    let classified = classify_page_annotations(page)?;
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for (&child, &parent) in &classified.direct_parent {
        children.entry(parent).or_default().push(child);
    }
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    for &root in roots {
        if visited.insert(root) {
            queue.push_back(root);
        }
    }
    while let Some(curr) = queue.pop_front() {
        if let Some(kids) = children.get(&curr) {
            for &kid in kids {
                if visited.insert(kid) {
                    queue.push_back(kid);
                }
            }
        }
    }
    Ok(visited)
}

/// How many characters a summary may test against the quads of highlighter marks in all (one
/// step each), to find the text they cover: far more than the marks of any real document need
/// (a page has some thousands of characters, a mark a few quads, and only the lines a mark
/// reaches are tested), and about a second's work.
const MAX_SUMMARY_WORK: u64 = 200_000_000;

/// What a summary needs of an annotation besides its text.
struct SummaryEntry {
    kind: AnnotationSummaryKind,
    rect: Rect,
    /// A highlighter mark's quads, at most `MAX_ANNOTATION_QUADS` (none: its rectangle counts).
    quads: Vec<Quad>,
    /// Where it starts: the top left of a mark's first quad (the line it starts on), of the
    /// rectangle of anything else.
    start: Point,
    /// Its object number: the order of two that start at the same place.
    number: u32,
}

/// What a summary lists of `annotation`; `None` for a kind it leaves out (links, fields, pop-ups,
/// shapes), one without a number, or one the main process would refuse.
fn summary_entry(annotation: &PdfAnnotation, page: &PdfPage) -> Option<SummaryEntry> {
    let mut text_box_rect = None;
    let kind = match annotation.r#type().ok()? {
        PdfAnnotationType::Highlight => AnnotationSummaryKind::Highlight,
        PdfAnnotationType::Underline => AnnotationSummaryKind::Underline,
        PdfAnnotationType::StrikeOut => AnnotationSummaryKind::StrikeOut,
        PdfAnnotationType::Squiggly => AnnotationSummaryKind::Squiggly,
        PdfAnnotationType::Text => AnnotationSummaryKind::Note,
        PdfAnnotationType::Ink => AnnotationSummaryKind::Ink,
        PdfAnnotationType::Stamp => {
            if stamp_symbol_kind(annotation).is_some() {
                AnnotationSummaryKind::Symbol
            } else {
                AnnotationSummaryKind::Stamp
            }
        }
        PdfAnnotationType::FreeText if super::text_box::is_text_box(annotation) => {
            let (rect, callout) = super::text_box::read_annotation_geometry(annotation, page)?;
            text_box_rect = Some(rect);
            if callout.is_some() {
                AnnotationSummaryKind::Callout
            } else {
                AnnotationSummaryKind::TextBox
            }
        }
        PdfAnnotationType::Square => {
            if has_unsupported_shape_features(annotation).unwrap_or(true) {
                return None;
            }
            AnnotationSummaryKind::Rectangle
        }
        PdfAnnotationType::Circle => {
            if has_unsupported_shape_features(annotation).unwrap_or(true) {
                return None;
            }
            AnnotationSummaryKind::Ellipse
        }
        PdfAnnotationType::Line => {
            if has_unsupported_shape_features(annotation).unwrap_or(true) {
                return None;
            }
            let (_, end) = annotation
                .line_ending_styles()
                .unwrap_or((LineEndingStyle::None, LineEndingStyle::None));
            if end == LineEndingStyle::OpenArrow {
                AnnotationSummaryKind::Arrow
            } else {
                AnnotationSummaryKind::Line
            }
        }
        PdfAnnotationType::Polygon => {
            if has_unsupported_shape_features(annotation).unwrap_or(true)
                || read_shape_vertices(annotation, 3).ok().flatten().is_none()
            {
                return None;
            }
            AnnotationSummaryKind::Polygon
        }
        PdfAnnotationType::PolyLine => {
            if has_unsupported_shape_features(annotation).unwrap_or(true)
                || read_shape_vertices(annotation, 2).ok().flatten().is_none()
            {
                return None;
            }
            AnnotationSummaryKind::PolyLine
        }
        _ => return None,
    };
    let number = u32::try_from(annotation.xref().ok()?)
        .ok()
        .filter(|number| *number != 0)?;
    let rect = match text_box_rect {
        Some(rect) => rect,
        None => {
            let bounds = annotation.bounds().ok()?;
            Rect {
                x0: bounds.x0,
                y0: bounds.y0,
                x1: bounds.x1,
                y1: bounds.y1,
            }
        }
    };
    if ![rect.x0, rect.y0, rect.x1, rect.y1]
        .iter()
        .all(|value| value.is_finite() && value.abs() <= MAX_PAGE_SIDE_PT)
    {
        return None;
    }
    let is_markup = matches!(
        kind,
        AnnotationSummaryKind::Highlight
            | AnnotationSummaryKind::Underline
            | AnnotationSummaryKind::StrikeOut
            | AnnotationSummaryKind::Squiggly
    );
    let quads: Vec<Quad> = match annotation.quad_count() {
        Ok(count) if is_markup && count <= MAX_ANNOTATION_QUADS => annotation
            .quads()
            .unwrap_or_default()
            .into_iter()
            .map(super::contract_quad)
            .collect(),
        _ => Vec::new(),
    };
    let start = quads
        .first()
        .map(|quad| {
            let (x0, y0, _, _) = quad_bounds(quad);
            Point { x: x0, y: y0 }
        })
        .filter(|start| start.x.is_finite() && start.y.is_finite())
        .unwrap_or(Point {
            x: rect.x0,
            y: rect.y0,
        });
    Some(SummaryEntry {
        kind,
        rect,
        quads,
        start,
        number,
    })
}

/// The items of a summary, up to a number of items and of text bytes in all.
struct SummaryBuilder {
    items: Vec<AnnotationSummaryItem>,
    bytes: usize,
    max_items: usize,
    max_bytes: usize,
    truncated: bool,
}

impl SummaryBuilder {
    fn new(max_items: usize, max_bytes: usize) -> Self {
        Self {
            items: Vec::new(),
            bytes: 0,
            max_items,
            max_bytes,
            truncated: false,
        }
    }

    /// Adds `item`; `false`, leaving it out, when it does not fit (and nothing more will).
    fn push(&mut self, item: AnnotationSummaryItem) -> bool {
        let bytes = self
            .bytes
            .saturating_add(annotation_summary_item_bytes(&item));
        if self.items.len() == self.max_items || bytes > self.max_bytes {
            self.truncated = true;
            return false;
        }
        self.bytes = bytes;
        self.items.push(item);
        true
    }

    /// Some annotation was left out.
    fn left_out(&mut self) {
        self.truncated = true;
    }

    fn finish(self) -> AnnotationSummary {
        AnnotationSummary {
            items: self.items,
            truncated: self.truncated,
        }
    }
}

/// The text the highlighter mark `entry` covers: the characters of the page's text whose middle
/// lies in one of its quads (or, without any, in its rectangle), in the page's order. Where the
/// covered text skips some (the end of a line, a gap), the pieces are joined as the lines of a
/// paragraph are (a space, but none between Chinese letters). Cut to
/// `MAX_ANNOTATION_SUMMARY_TEXT_BYTES`. `None` when testing the characters would take more than
/// the `work` left.
fn covered_text(layer: &TextLayer, entry: &SummaryEntry, work: &mut u64) -> Option<String> {
    let rect = entry.rect;
    let reach = entry
        .quads
        .iter()
        .map(quad_bounds)
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
        .unwrap_or((rect.x0, rect.y0, rect.x1, rect.y1));
    let covered = |point: Point| {
        if entry.quads.is_empty() {
            (rect.x0..=rect.x1).contains(&point.x) && (rect.y0..=rect.y1).contains(&point.y)
        } else {
            entry.quads.iter().any(|quad| quad_contains(quad, point))
        }
    };
    let max = MAX_ANNOTATION_SUMMARY_TEXT_BYTES as usize;
    let mut text = String::new();
    let mut last: Option<char> = None;
    'lines: for line in &layer.lines {
        // Only the lines the mark reaches are tested.
        let (x0, y0, x1, y1) = quad_bounds(&line.quad);
        if x1 < reach.0 || reach.2 < x0 || y1 < reach.1 || reach.3 < y0 {
            continue;
        }
        let chars: Vec<char> = line.text.chars().collect();
        if line.edges.len() != chars.len() + 1 {
            continue;
        }
        let steps = (chars.len() as u64).saturating_mul(entry.quads.len().max(1) as u64);
        *work = work.checked_sub(steps)?;
        let (along, across) = line_axes(&line.quad);
        let mut gap = true;
        for (index, c) in chars.into_iter().enumerate() {
            let middle = (line.edges[index] + line.edges[index + 1]) / 2.0;
            let point = Point {
                x: line.quad.ul.x + along.x * middle + across.x / 2.0,
                y: line.quad.ul.y + along.y * middle + across.y / 2.0,
            };
            if !covered(point) {
                gap = true;
                continue;
            }
            if gap
                && let Some(last) = last
                && super::docx::space_between(last, c)
            {
                text.push(' ');
            }
            text.push(c);
            last = Some(c);
            gap = false;
            if text.len() > max {
                break 'lines;
            }
        }
    }
    Some(clean_display_text(&text, max))
}

/// The smallest and largest x and y of `quad`'s corners: x0, y0, x1, y1.
fn quad_bounds(quad: &Quad) -> (f32, f32, f32, f32) {
    let corners = [quad.ul, quad.ur, quad.ll, quad.lr];
    corners.iter().fold(
        (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ),
        |(x0, y0, x1, y1), corner| {
            (
                x0.min(corner.x),
                y0.min(corner.y),
                x1.max(corner.x),
                y1.max(corner.y),
            )
        },
    )
}

/// The unit vector along `quad`'s top edge (the writing direction; across the page when that
/// edge has no length), and the vector from its top-left to its bottom-left corner.
fn line_axes(quad: &Quad) -> (Point, Point) {
    let (dx, dy) = (quad.ur.x - quad.ul.x, quad.ur.y - quad.ul.y);
    let length = dx.hypot(dy);
    let along = if length > 1e-3 {
        Point {
            x: dx / length,
            y: dy / length,
        }
    } else {
        Point { x: 1.0, y: 0.0 }
    };
    let across = Point {
        x: quad.ll.x - quad.ul.x,
        y: quad.ll.y - quad.ul.y,
    };
    (along, across)
}

/// Whether `point` lies in `quad` (convex, its corners in either turning direction) or within
/// half a point of it. A quad with a side of no length covers nothing.
fn quad_contains(quad: &Quad, point: Point) -> bool {
    const SLACK: f32 = 0.5;
    let corners = [quad.ul, quad.ur, quad.lr, quad.ll];
    let mut sides = [0.0f32; 4];
    for (index, side) in sides.iter_mut().enumerate() {
        let (from, to) = (corners[index], corners[(index + 1) % 4]);
        let (dx, dy) = (to.x - from.x, to.y - from.y);
        let length = dx.hypot(dy);
        if length.is_nan() || length <= 1e-3 {
            return false;
        }
        // How far the point is to one side of this edge.
        *side = (dx * (point.y - from.y) - dy * (point.x - from.x)) / length;
    }
    sides.iter().all(|side| *side >= -SLACK) || sides.iter().all(|side| *side <= SLACK)
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::{
        AnnotationId, AnnotationSummaryItem, AnnotationSummaryKind, HighlightColor, PageText,
        Point, Quad, Rect, TextLine, TextMarkKind,
    };
    use ipc_contract::worker::PreparedXfdfAnnotation;

    use super::super::PdfDocument;
    use super::super::merge_annotations::{ExtractedAnnotation, recreate_annotations};
    use super::{SummaryBuilder, SummaryEntry, covered_text, quad_contains};

    fn quad(x0: f32, y0: f32, x1: f32, y1: f32) -> Quad {
        Quad {
            ul: Point { x: x0, y: y0 },
            ur: Point { x: x1, y: y0 },
            ll: Point { x: x0, y: y1 },
            lr: Point { x: x1, y: y1 },
        }
    }

    /// A line of `text` across the page from (`x`, `y`), each character 10 points wide and the
    /// line 12 high.
    fn line(text: &str, x: f32, y: f32) -> TextLine {
        let count = text.chars().count();
        TextLine {
            text: text.to_owned(),
            quad: quad(x, y, x + 10.0 * count as f32, y + 12.0),
            edges: (0..=count).map(|index| 10.0 * index as f32).collect(),
        }
    }

    fn layer(lines: Vec<TextLine>) -> PageText {
        PageText {
            lines,
            truncated: false,
            recognised: false,
        }
    }

    fn mark(quads: Vec<Quad>, rect: Rect) -> SummaryEntry {
        SummaryEntry {
            kind: AnnotationSummaryKind::Highlight,
            rect,
            quads,
            start: Point {
                x: rect.x0,
                y: rect.y0,
            },
            number: 1,
        }
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    fn covered(layer: &PageText, quads: Vec<Quad>) -> String {
        let mut work = u64::MAX;
        covered_text(layer, &mark(quads, rect(0.0, 0.0, 0.0, 0.0)), &mut work).expect("text")
    }

    #[test]
    fn a_mark_covers_the_characters_whose_middle_is_in_it_joined_as_a_paragraph() {
        let page = layer(vec![
            line("Hello world", 0.0, 0.0),
            line("again here", 0.0, 20.0),
            line("隱私優先", 0.0, 40.0),
            line("閱讀器", 0.0, 60.0),
        ]);
        // The end of one line and the start of the next: a space between them.
        assert_eq!(
            covered(
                &page,
                vec![quad(58.0, -1.0, 112.0, 13.0), quad(-2.0, 19.0, 51.0, 33.0)]
            ),
            "world again"
        );
        // None between Chinese letters.
        assert_eq!(
            covered(
                &page,
                vec![quad(20.0, 40.0, 40.0, 52.0), quad(0.0, 60.0, 20.0, 72.0)]
            ),
            "優先閱讀"
        );
        // Two pieces of one line: what is between them is left out, a space marks the gap.
        assert_eq!(
            covered(
                &page,
                vec![quad(0.0, 0.0, 20.0, 12.0), quad(90.0, 0.0, 110.0, 12.0)]
            ),
            "He ld"
        );
        // A character whose middle (65 for the "w") is beyond half a point of the mark is not
        // covered.
        assert_eq!(covered(&page, vec![quad(65.6, 0.0, 110.0, 12.0)]), "orld");
        assert_eq!(covered(&page, vec![quad(65.4, 0.0, 110.0, 12.0)]), "world");
        // Without quads, the mark's rectangle counts.
        let mut work = u64::MAX;
        let whole = covered_text(
            &page,
            &mark(Vec::new(), rect(0.0, 18.0, 100.0, 34.0)),
            &mut work,
        );
        assert_eq!(whole.as_deref(), Some("again here"));
        // A mark that covers no text has none.
        assert_eq!(covered(&page, vec![quad(300.0, 300.0, 400.0, 400.0)]), "");
    }

    #[test]
    fn finding_the_text_stops_when_the_work_runs_out() {
        let page = layer(vec![
            line("Hello world", 0.0, 0.0),
            line("far below", 0.0, 500.0),
        ]);
        // One quad: a step for each character of the lines it reaches, and none for the
        // others.
        let entry = mark(
            vec![quad(60.0, 0.0, 110.0, 12.0)],
            rect(60.0, 0.0, 110.0, 12.0),
        );
        let mut work = 11;
        assert_eq!(
            covered_text(&page, &entry, &mut work).as_deref(),
            Some("world")
        );
        assert_eq!(work, 0);
        let mut work = 10;
        assert_eq!(covered_text(&page, &entry, &mut work), None);
    }

    #[test]
    fn a_turned_quad_covers_what_is_inside_it_and_a_flat_one_nothing() {
        let point = |x, y| Point { x, y };
        // A square turned 45 degrees, its corners in either turning direction.
        let diamond = Quad {
            ul: point(50.0, 0.0),
            ur: point(100.0, 50.0),
            lr: point(50.0, 100.0),
            ll: point(0.0, 50.0),
        };
        let mirrored = Quad {
            ul: diamond.ur,
            ur: diamond.ul,
            lr: diamond.ll,
            ll: diamond.lr,
        };
        for quad in [&diamond, &mirrored] {
            assert!(quad_contains(quad, point(50.0, 50.0)));
            assert!(quad_contains(quad, point(75.0, 25.0)));
            assert!(!quad_contains(quad, point(10.0, 10.0)));
            assert!(!quad_contains(quad, point(95.0, 95.0)));
        }
        assert!(!quad_contains(
            &quad(0.0, 10.0, 100.0, 10.0),
            point(50.0, 10.0)
        ));
        let broken = Quad {
            ul: point(f32::NAN, 0.0),
            ..diamond
        };
        assert!(!quad_contains(&broken, point(50.0, 50.0)));
    }

    #[test]
    fn a_summary_stops_at_its_limits_and_says_so() {
        let item = |text: &str| AnnotationSummaryItem {
            id: AnnotationId(1),
            page_index: 0,
            kind: AnnotationSummaryKind::Note,
            rect: rect(0.0, 0.0, 20.0, 20.0),
            text: text.to_owned(),
            author: None,
            date: None,
            replies: Vec::new(),
        };
        let mut summary = SummaryBuilder::new(2, 10);
        assert!(summary.push(item("12345")));
        assert!(summary.push(item("67890")));
        assert!(!summary.push(item("")));
        let full = summary.finish();
        assert_eq!(full.items.len(), 2);
        assert!(full.truncated);

        let mut summary = SummaryBuilder::new(5, 10);
        assert!(summary.push(item("12345678")));
        assert!(!summary.push(item("901")));
        let long = summary.finish();
        assert_eq!(long.items.len(), 1);
        assert!(long.truncated);

        let mut summary = SummaryBuilder::new(5, 10);
        assert!(summary.push(item("short")));
        assert!(!summary.finish().truncated);
        let mut summary = SummaryBuilder::new(5, 10);
        summary.left_out();
        assert!(summary.finish().truncated);
    }

    fn ten_pages() -> PdfDocument {
        let bytes = include_bytes!("../../../../tests/corpus/benign/multi-page-10.pdf");
        PdfDocument::from_bytes(bytes).expect("open")
    }

    /// How long the content of the appearance of each annotation of page `index` is.
    fn appearance_lengths(doc: &PdfDocument, index: u32) -> Vec<usize> {
        let page = doc.pdf_page(index).expect("page");
        page.annotations()
            .map(|annotation| {
                let appearance = annotation.object().get_dict("AP").expect("read");
                let normal = appearance.expect("AP").get_dict("N").expect("read");
                normal.expect("N").read_stream().expect("content").len()
            })
            .collect()
    }

    /// An import and a merge make annotations one after the other. MuPDF limits the detail of the
    /// appearances of a page (docs/architecture/mupdf-binding.md), and these count together: the
    /// last of ten squiggly marks of a hundred lines each gets straight lines, the first does not.
    #[test]
    fn annotations_added_one_after_the_other_share_the_limit_of_their_page() {
        const MARKS: usize = 10;
        let quads: Vec<Quad> = (0..100)
            .map(|line| 20.0 + 7.0 * line as f32)
            .map(|y| quad(20.0, y, 580.0, y + 4.0))
            .collect();
        let (kind, color) = (TextMarkKind::Squiggly, HighlightColor::Yellow);

        // The other page takes turns with the first one: neither starts anew.
        let mut imported = ten_pages();
        let items: Vec<PreparedXfdfAnnotation> = (0..2 * MARKS)
            .map(|index| PreparedXfdfAnnotation::Highlight {
                mark_kind: kind,
                page: (index % 2) as u32,
                quads: quads.clone(),
                color,
            })
            .collect();
        imported.import_annotations(&items).expect("import");

        let mut merged = ten_pages();
        let extracted: Vec<ExtractedAnnotation> = (0..MARKS)
            .map(|_| ExtractedAnnotation::Highlight {
                kind,
                page: 0,
                quads: quads.clone(),
                color,
            })
            .collect();
        recreate_annotations(&mut merged, 1, &extracted, &[]).expect("merge");

        for (doc, page) in [(&imported, 0), (&imported, 1), (&merged, 1)] {
            let lengths = appearance_lengths(doc, page);
            assert_eq!(lengths.len(), MARKS);
            assert_eq!(lengths[1], lengths[0], "{lengths:?}");
            assert!(lengths[MARKS - 1] * 10 < lengths[0], "{lengths:?}");
        }
    }
}
