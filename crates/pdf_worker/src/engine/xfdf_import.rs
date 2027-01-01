//! Importing annotations from untrusted XFDF bytes (ISO 19444-1, B5-10, #447, ADR 0033).
//!
//! Parsing runs in the document's sandboxed worker using `quick-xml` (pull-based, non-recursive,
//! no DTD or custom entity expansion). Only the 11 annotation kinds supported by the app are read
//! as pure validated data; coordinates are transformed from PDF user space into page space using
//! the document's current page matrices. Actions, JavaScript, appearance streams, authors, dates,
//! subjects, unique names, and form fields are never read or copied.
//!
//! Applying `PreparedXfdfAnnotation` items rebuilds every annotation from scratch with the app's
//! own creation functions (extending ADR 0019).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use ipc_contract::limits::{
    MAX_ANNOTATION_QUADS, MAX_ANNOTATIONS_PER_PAGE, MAX_DISPLAY_NAME_BYTES, MAX_INK_POINTS,
    MAX_INK_STROKES, MAX_NOTE_TEXT_BYTES, MAX_PAGE_SIDE_PT, MAX_SOURCE_ANNOTATIONS,
    MAX_SOURCE_TEXT_BOXES, MAX_TEXT_BOX_BYTES, MAX_TEXT_BOX_SIZE, MAX_XFDF_BYTES, MAX_XFDF_DEPTH,
    MAX_XFDF_IMPORT_BYTES, MIN_TEXT_BOX_SIZE,
};
use ipc_contract::text::{
    clean_display_text, clean_field_text, clean_note_text, is_valid_xfdf_font_family,
};
use ipc_contract::types::{
    HighlightColor, HighlightMark, InkColor, InkWidth, Point, Quad, Rect, Rgb, Shape, TextAlign,
    TextBoxStyle, TextMarkKind, XfdfRefusalReason, XfdfSkipCounts,
};
use ipc_contract::validate::{
    Validate, check_annotation_rect, check_note_text, check_text_box_text,
};
use ipc_contract::worker::{
    ParsedXfdf, ParsedXfdfAnnotation, ParsedXfdfOutcome, PreparedXfdfAnnotation,
};
use quick_xml::XmlVersion;
use quick_xml::errors::IllFormedError;
use quick_xml::escape::EscapeError;
use quick_xml::events::attributes::AttrError;
use quick_xml::events::{BytesDecl, Event};
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::reader::NsReader;

use super::annotations::parse_stamp_name;
use super::{EngineError, PdfDocument};

const XFDF_NAMESPACE: &str = "http://ns.adobe.com/xfdf/";
const XHTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
/// Cap on buffered text inside `<contents>` or `<contents-richtext>` before cleaning.
const MAX_CAPTURE_TEXT_BYTES: usize = 64 * 1024;
/// Cap on buffered text inside `<defaultstyle>` or `<defaultappearance>`.
const MAX_STYLE_BYTES: usize = 4 * 1024;
/// Cap on buffered text inside one `<gesture>` (20,000 points ~ 400 KiB).
const MAX_GESTURE_BYTES: usize = 1024 * 1024;
/// Tolerance for deciding whether a colour/width matches an app preset without adjustment.
const STYLE_TOLERANCE: f32 = 0.02;

/// Page geometry and current annotation count needed to validate and transform XFDF coordinates.
#[derive(Debug, Clone)]
struct PageGeometry {
    bounds: mupdf::Rect,
    ctm: mupdf::Matrix,
    existing_annots: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipReason {
    UnsupportedKind,
    Reply,
    PageOutOfRange,
    InvalidGeometry,
    ExceedsLimit,
}

impl XfdfSkipCountsExt for XfdfSkipCounts {
    fn record(&mut self, reason: SkipReason) {
        match reason {
            SkipReason::UnsupportedKind => {
                self.unsupported_kind = self.unsupported_kind.saturating_add(1);
            }
            SkipReason::Reply => self.reply = self.reply.saturating_add(1),
            SkipReason::PageOutOfRange => {
                self.page_out_of_range = self.page_out_of_range.saturating_add(1);
            }
            SkipReason::InvalidGeometry => {
                self.invalid_geometry = self.invalid_geometry.saturating_add(1);
            }
            SkipReason::ExceedsLimit => self.exceeds_limit = self.exceeds_limit.saturating_add(1),
        }
    }
}

trait XfdfSkipCountsExt {
    fn record(&mut self, reason: SkipReason);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameRole {
    Root,
    Annots,
    AnnotItem,
    Contents,
    RichText { skip_text: bool },
    DefaultStyle,
    DefaultAppearance,
    InkList,
    Gesture,
    ImageData,
    IgnoredSubtree,
}

struct Frame {
    name: String,
    role: FrameRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureTarget {
    None,
    Contents,
    RichText { skip_text: bool },
    DefaultStyle,
    DefaultAppearance,
    Gesture,
}

struct AnnotBuilder {
    tag: String,
    attrs: BTreeMap<String, String>,
    contents: Option<String>,
    contents_buf: String,
    contents_truncated: bool,
    richtext: Option<String>,
    richtext_buf: String,
    richtext_truncated: bool,
    default_style: Option<String>,
    style_buf: String,
    default_appearance: Option<String>,
    da_buf: String,
    gestures: Vec<String>,
    gesture_buf: String,
    gesture_truncated: bool,
    has_imagedata: bool,
    capture: CaptureTarget,
}

impl AnnotBuilder {
    fn new(tag: String, attrs: BTreeMap<String, String>) -> Self {
        Self {
            tag,
            attrs,
            contents: None,
            contents_buf: String::new(),
            contents_truncated: false,
            richtext: None,
            richtext_buf: String::new(),
            richtext_truncated: false,
            default_style: None,
            style_buf: String::new(),
            default_appearance: None,
            da_buf: String::new(),
            gestures: Vec::new(),
            gesture_buf: String::new(),
            gesture_truncated: false,
            has_imagedata: false,
            capture: CaptureTarget::None,
        }
    }

    fn push_text(&mut self, s: &str) {
        match self.capture {
            CaptureTarget::None | CaptureTarget::RichText { skip_text: true } => {}
            CaptureTarget::Contents => {
                push_capped(
                    &mut self.contents_buf,
                    s,
                    MAX_CAPTURE_TEXT_BYTES,
                    &mut self.contents_truncated,
                );
            }
            CaptureTarget::RichText { skip_text: false } => {
                push_capped(
                    &mut self.richtext_buf,
                    s,
                    MAX_CAPTURE_TEXT_BYTES,
                    &mut self.richtext_truncated,
                );
            }
            CaptureTarget::DefaultStyle => {
                push_capped(&mut self.style_buf, s, MAX_STYLE_BYTES, &mut false);
            }
            CaptureTarget::DefaultAppearance => {
                push_capped(&mut self.da_buf, s, MAX_STYLE_BYTES, &mut false);
            }
            CaptureTarget::Gesture => {
                push_capped(
                    &mut self.gesture_buf,
                    s,
                    MAX_GESTURE_BYTES,
                    &mut self.gesture_truncated,
                );
            }
        }
    }

    fn push_richtext_newline(&mut self) {
        if !self.richtext_buf.is_empty() && !self.richtext_buf.ends_with('\n') {
            push_capped(
                &mut self.richtext_buf,
                "\n",
                MAX_CAPTURE_TEXT_BYTES,
                &mut self.richtext_truncated,
            );
        }
    }
}

fn push_capped(dst: &mut String, s: &str, max_bytes: usize, truncated: &mut bool) {
    if dst.len() >= max_bytes {
        *truncated = true;
        return;
    }
    let avail = max_bytes - dst.len();
    if s.len() <= avail {
        dst.push_str(s);
    } else {
        let mut end = avail;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        dst.push_str(&s[..end]);
        *truncated = true;
    }
}

impl PdfDocument {
    /// Parses untrusted XFDF bytes against this document's current pages without modifying the
    /// document (B5-10, #447, ADR 0033).
    pub fn parse_xfdf(&self, raw: &[u8]) -> Result<ParsedXfdfOutcome, EngineError> {
        if raw.len() > MAX_XFDF_BYTES {
            return Ok(ParsedXfdfOutcome::Refused(XfdfRefusalReason::TooLargeFile));
        }
        let page_count = self.page_count()?;
        let mut pages = Vec::with_capacity(page_count as usize);
        for index in 0..page_count {
            let page = self.pdf_page(index)?;
            let bounds = page.bounds()?;
            let ctm = page.object().page_ctm()?;
            let existing_annots = u32::try_from(page.annotations().count().min(u32::MAX as usize))
                .unwrap_or(u32::MAX);
            pages.push(PageGeometry {
                bounds,
                ctm,
                existing_annots,
            });
        }
        Ok(parse_xfdf_against_pages(raw, &pages))
    }

    /// Rebuilds every prepared annotation from an XFDF import using the app's own creation
    /// functions (B5-10, #447, ADR 0033). Never copies dictionaries, actions, scripts, or foreign
    /// appearance streams.
    pub fn import_annotations(
        &mut self,
        items: &[PreparedXfdfAnnotation],
    ) -> Result<(), EngineError> {
        if items.is_empty() || items.len() > MAX_SOURCE_ANNOTATIONS as usize {
            return Err(EngineError::InvalidEdit(
                "import annotations count out of range",
            ));
        }
        let page_count = self.page_count()?;
        for item in items {
            item.validate()
                .map_err(|_| EngineError::InvalidEdit("invalid imported annotation"))?;
            if item.page() >= page_count {
                return Err(EngineError::PageOutOfRange(item.page()));
            }
        }
        for item in items {
            match item {
                PreparedXfdfAnnotation::Highlight {
                    mark_kind,
                    page,
                    quads,
                    color,
                } => {
                    self.add_text_marks(
                        *mark_kind,
                        &[HighlightMark {
                            page: *page,
                            quads: quads.clone(),
                        }],
                        *color,
                    )?;
                }
                PreparedXfdfAnnotation::Note { page, at, text } => {
                    self.add_note(*page, *at, text)?;
                }
                PreparedXfdfAnnotation::Ink {
                    page,
                    strokes,
                    color,
                    width,
                } => {
                    self.add_ink(*page, strokes, *color, *width)?;
                }
                PreparedXfdfAnnotation::Stamp { page, rect, stamp } => {
                    self.add_stamp(*page, *rect, *stamp)?;
                }
                PreparedXfdfAnnotation::Shape {
                    page,
                    shape,
                    color,
                    width,
                } => {
                    self.add_shape(*page, shape, *color, *width)?;
                }
                PreparedXfdfAnnotation::TextBox {
                    page,
                    rect,
                    model,
                    style,
                } => {
                    self.place_text_box(*page, *rect, model, style, None)?;
                }
            }
        }
        Ok(())
    }
}

/// Core pure-memory XFDF parser (no file I/O, no network, no recursion).
fn parse_xfdf_against_pages(raw: &[u8], pages: &[PageGeometry]) -> ParsedXfdfOutcome {
    match parse_xfdf_inner(raw, pages) {
        Ok(parsed) => ParsedXfdfOutcome::Parsed(parsed),
        Err(reason) => ParsedXfdfOutcome::Refused(reason),
    }
}

fn parse_xfdf_inner(raw: &[u8], pages: &[PageGeometry]) -> Result<ParsedXfdf, XfdfRefusalReason> {
    if raw.len() > MAX_XFDF_BYTES {
        return Err(XfdfRefusalReason::TooLargeFile);
    }

    let utf8_bytes = strip_and_check_bom(raw)?;
    let text =
        std::str::from_utf8(utf8_bytes).map_err(|_| XfdfRefusalReason::UnsupportedEncoding)?;

    let mut reader = NsReader::from_str(text);
    {
        let cfg = reader.config_mut();
        cfg.check_comments = true;
        cfg.check_end_names = true;
        cfg.allow_unmatched_ends = false;
        cfg.allow_dangling_amp = false;
        cfg.trim_text(false);
        cfg.expand_empty_elements = false;
    }

    let mut items: Vec<ParsedXfdfAnnotation> = Vec::new();
    let mut style_adjusted: u32 = 0;
    let mut skipped = XfdfSkipCounts::default();
    let mut source_name: Option<String> = None;
    let mut total_annots_seen: u32 = 0;
    let mut projected_journal_bytes: usize = 0;

    let mut imported_on_page = vec![0u32; pages.len()];
    let mut imported_text_boxes: u32 = 0;

    let mut seen_decl = false;
    let mut seen_root = false;
    let mut stack: Vec<Frame> = Vec::new();
    let mut current_annot: Option<AnnotBuilder> = None;

    loop {
        let (ns, event) = reader.read_resolved_event().map_err(map_xml_err)?;
        match event {
            Event::Decl(decl) => {
                if seen_root || seen_decl {
                    return Err(XfdfRefusalReason::MalformedXml);
                }
                seen_decl = true;
                check_declaration(&decl)?;
            }
            Event::DocType(_) => {
                return Err(XfdfRefusalReason::DocTypeForbidden);
            }
            Event::PI(pi) => {
                validate_xml_chars(pi.as_ref())?;
            }
            Event::Comment(comment) => {
                validate_xml_chars(comment.as_ref())?;
            }
            Event::Text(text_ev) => {
                let raw_str: &str = text_ev.as_ref();
                validate_xml_chars(raw_str)?;
                if stack.is_empty() {
                    if !raw_str
                        .chars()
                        .all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
                    {
                        return Err(XfdfRefusalReason::MalformedXml);
                    }
                } else if let Some(builder) = current_annot.as_mut() {
                    builder.push_text(raw_str);
                }
            }
            Event::CData(cdata) => {
                let raw_str: &str = cdata.as_ref();
                validate_xml_chars(raw_str)?;
                if stack.is_empty() {
                    return Err(XfdfRefusalReason::MalformedXml);
                }
                if let Some(builder) = current_annot.as_mut() {
                    builder.push_text(raw_str);
                }
            }
            Event::GeneralRef(gen_ref) => {
                if stack.is_empty() {
                    return Err(XfdfRefusalReason::MalformedXml);
                }
                let ch = resolve_general_ref(&gen_ref)?;
                if let Some(builder) = current_annot.as_mut() {
                    let mut buf = [0u8; 4];
                    builder.push_text(ch.encode_utf8(&mut buf));
                }
            }
            Event::Start(start) => {
                let depth = stack.len() + 1;
                if depth > MAX_XFDF_DEPTH {
                    return Err(XfdfRefusalReason::DepthExceeded);
                }
                let local = decode_local_name(start.local_name().as_ref())?;
                let attrs = collect_checked_attributes(&start)?;

                if stack.is_empty() {
                    if seen_root {
                        return Err(XfdfRefusalReason::MalformedXml);
                    }
                    seen_root = true;
                    check_xfdf_root(&local, &ns)?;
                    stack.push(Frame {
                        name: local,
                        role: FrameRole::Root,
                    });
                } else {
                    let role = enter_element(
                        &stack,
                        &local,
                        &ns,
                        &attrs,
                        &mut source_name,
                        &mut total_annots_seen,
                        &mut current_annot,
                    )?;
                    stack.push(Frame { name: local, role });
                }
            }
            Event::Empty(empty) => {
                let depth = stack.len() + 1;
                if depth > MAX_XFDF_DEPTH {
                    return Err(XfdfRefusalReason::DepthExceeded);
                }
                let local = decode_local_name(empty.local_name().as_ref())?;
                let attrs = collect_checked_attributes(&empty)?;

                if stack.is_empty() {
                    if seen_root {
                        return Err(XfdfRefusalReason::MalformedXml);
                    }
                    seen_root = true;
                    check_xfdf_root(&local, &ns)?;
                } else {
                    let role = enter_element(
                        &stack,
                        &local,
                        &ns,
                        &attrs,
                        &mut source_name,
                        &mut total_annots_seen,
                        &mut current_annot,
                    )?;
                    exit_element(
                        role,
                        &local,
                        &stack,
                        pages,
                        &mut imported_on_page,
                        &mut imported_text_boxes,
                        &mut projected_journal_bytes,
                        &mut items,
                        &mut style_adjusted,
                        &mut skipped,
                        &mut current_annot,
                    )?;
                }
            }
            Event::End(end) => {
                let local = decode_local_name(end.local_name().as_ref())?;
                let Some(frame) = stack.pop() else {
                    return Err(XfdfRefusalReason::MalformedXml);
                };
                if frame.name != local {
                    return Err(XfdfRefusalReason::MalformedXml);
                }
                exit_element(
                    frame.role,
                    &local,
                    &stack,
                    pages,
                    &mut imported_on_page,
                    &mut imported_text_boxes,
                    &mut projected_journal_bytes,
                    &mut items,
                    &mut style_adjusted,
                    &mut skipped,
                    &mut current_annot,
                )?;
            }
            Event::Eof => {
                if !seen_root || !stack.is_empty() {
                    return Err(XfdfRefusalReason::MalformedXml);
                }
                break;
            }
        }
    }

    Ok(ParsedXfdf {
        items,
        style_adjusted,
        skipped,
        source_name,
    })
}

fn enter_element(
    stack: &[Frame],
    local: &str,
    ns: &ResolveResult<'_>,
    attrs: &BTreeMap<String, String>,
    source_name: &mut Option<String>,
    total_annots_seen: &mut u32,
    current_annot: &mut Option<AnnotBuilder>,
) -> Result<FrameRole, XfdfRefusalReason> {
    let parent = stack.last().expect("non-empty stack");
    match &parent.role {
        FrameRole::Root => {
            if local == "annots" {
                check_xfdf_ns(ns)?;
                Ok(FrameRole::Annots)
            } else {
                if local == "f" {
                    check_xfdf_ns(ns)?;
                    if let Some(href) = attrs.get("href") {
                        *source_name = clean_href_base_name(href);
                    }
                }
                Ok(FrameRole::IgnoredSubtree)
            }
        }
        FrameRole::Annots => {
            check_xfdf_ns(ns)?;
            *total_annots_seen = total_annots_seen.saturating_add(1);
            if *total_annots_seen > MAX_SOURCE_ANNOTATIONS {
                return Err(XfdfRefusalReason::TooManyAnnotations);
            }
            *current_annot = Some(AnnotBuilder::new(local.to_ascii_lowercase(), attrs.clone()));
            Ok(FrameRole::AnnotItem)
        }
        FrameRole::AnnotItem => {
            let Some(builder) = current_annot.as_mut() else {
                return Ok(FrameRole::IgnoredSubtree);
            };
            match local {
                "contents" => {
                    check_xfdf_ns(ns)?;
                    builder.contents_buf.clear();
                    builder.contents_truncated = false;
                    builder.capture = CaptureTarget::Contents;
                    Ok(FrameRole::Contents)
                }
                "contents-richtext" => {
                    check_xfdf_ns(ns)?;
                    builder.richtext_buf.clear();
                    builder.richtext_truncated = false;
                    builder.capture = CaptureTarget::RichText { skip_text: false };
                    Ok(FrameRole::RichText { skip_text: false })
                }
                "defaultstyle" => {
                    check_xfdf_ns(ns)?;
                    builder.style_buf.clear();
                    builder.capture = CaptureTarget::DefaultStyle;
                    Ok(FrameRole::DefaultStyle)
                }
                "defaultappearance" => {
                    check_xfdf_ns(ns)?;
                    builder.da_buf.clear();
                    builder.capture = CaptureTarget::DefaultAppearance;
                    Ok(FrameRole::DefaultAppearance)
                }
                "inklist" => {
                    check_xfdf_ns(ns)?;
                    Ok(FrameRole::InkList)
                }
                "imagedata" => {
                    check_xfdf_ns(ns)?;
                    builder.has_imagedata = true;
                    Ok(FrameRole::ImageData)
                }
                _ => Ok(FrameRole::IgnoredSubtree),
            }
        }
        FrameRole::InkList => {
            if local == "gesture" {
                check_xfdf_ns(ns)?;
                if let Some(builder) = current_annot.as_mut() {
                    builder.gesture_buf.clear();
                    builder.capture = CaptureTarget::Gesture;
                }
                Ok(FrameRole::Gesture)
            } else {
                Ok(FrameRole::IgnoredSubtree)
            }
        }
        FrameRole::RichText { skip_text } => {
            check_richtext_ns(ns)?;
            let skip =
                *skip_text || matches!(local.to_ascii_lowercase().as_str(), "script" | "style");
            if let Some(builder) = current_annot.as_mut() {
                if !skip && local.eq_ignore_ascii_case("br") {
                    builder.push_richtext_newline();
                }
                builder.capture = CaptureTarget::RichText { skip_text: skip };
            }
            Ok(FrameRole::RichText { skip_text: skip })
        }
        FrameRole::Contents
        | FrameRole::DefaultStyle
        | FrameRole::DefaultAppearance
        | FrameRole::Gesture
        | FrameRole::ImageData
        | FrameRole::IgnoredSubtree => Ok(FrameRole::IgnoredSubtree),
    }
}

#[allow(clippy::too_many_arguments)]
fn exit_element(
    role: FrameRole,
    local: &str,
    stack: &[Frame],
    pages: &[PageGeometry],
    imported_on_page: &mut [u32],
    imported_text_boxes: &mut u32,
    projected_journal_bytes: &mut usize,
    items: &mut Vec<ParsedXfdfAnnotation>,
    style_adjusted: &mut u32,
    skipped: &mut XfdfSkipCounts,
    current_annot: &mut Option<AnnotBuilder>,
) -> Result<(), XfdfRefusalReason> {
    match role {
        FrameRole::Contents => {
            if let Some(builder) = current_annot.as_mut() {
                builder.contents = Some(std::mem::take(&mut builder.contents_buf));
                builder.capture = CaptureTarget::None;
            }
        }
        FrameRole::RichText { .. } => {
            if let Some(builder) = current_annot.as_mut() {
                if local == "contents-richtext" {
                    let text = std::mem::take(&mut builder.richtext_buf);
                    builder.richtext = Some(text);
                    builder.capture = CaptureTarget::None;
                } else {
                    if matches!(
                        local.to_ascii_lowercase().as_str(),
                        "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                    ) {
                        builder.push_richtext_newline();
                    }
                    let parent_skip = matches!(
                        stack.last().map(|f| &f.role),
                        Some(FrameRole::RichText { skip_text: true })
                    );
                    builder.capture = CaptureTarget::RichText {
                        skip_text: parent_skip,
                    };
                }
            }
        }
        FrameRole::DefaultStyle => {
            if let Some(builder) = current_annot.as_mut() {
                builder.default_style = Some(std::mem::take(&mut builder.style_buf));
                builder.capture = CaptureTarget::None;
            }
        }
        FrameRole::DefaultAppearance => {
            if let Some(builder) = current_annot.as_mut() {
                builder.default_appearance = Some(std::mem::take(&mut builder.da_buf));
                builder.capture = CaptureTarget::None;
            }
        }
        FrameRole::Gesture => {
            if let Some(builder) = current_annot.as_mut() {
                builder
                    .gestures
                    .push(std::mem::take(&mut builder.gesture_buf));
                builder.capture = CaptureTarget::None;
            }
        }
        FrameRole::AnnotItem => {
            if let Some(builder) = current_annot.take() {
                match convert_annotation(&builder, pages, imported_on_page, *imported_text_boxes) {
                    Ok((item, adjusted)) => {
                        let page = item.page() as usize;
                        imported_on_page[page] = imported_on_page[page].saturating_add(1);
                        if matches!(item, ParsedXfdfAnnotation::TextBox { .. }) {
                            *imported_text_boxes = imported_text_boxes.saturating_add(1);
                        }
                        *projected_journal_bytes = projected_journal_bytes
                            .saturating_add(projected_journal_item_bytes(&item));
                        if *projected_journal_bytes > MAX_XFDF_IMPORT_BYTES {
                            return Err(XfdfRefusalReason::TooMuchData);
                        }
                        if adjusted {
                            *style_adjusted = style_adjusted.saturating_add(1);
                        }
                        items.push(item);
                    }
                    Err(reason) => {
                        skipped.record(reason);
                    }
                }
            }
        }
        FrameRole::Root
        | FrameRole::Annots
        | FrameRole::InkList
        | FrameRole::ImageData
        | FrameRole::IgnoredSubtree => {}
    }
    Ok(())
}

/// Estimates the serialized JSON size of `item` in the crash-recovery journal format
/// (`StoredImport` holding `PreparedXfdfAnnotation` items, before text-box font subsets).
fn projected_journal_item_bytes(item: &ParsedXfdfAnnotation) -> usize {
    match item {
        ParsedXfdfAnnotation::Highlight { quads, .. } => 104 + quads.len().saturating_mul(96),
        ParsedXfdfAnnotation::Note { text, .. } => 72 + json_string_bytes(text),
        ParsedXfdfAnnotation::Ink { strokes, .. } => {
            let pts: usize = strokes.iter().map(Vec::len).sum();
            80 + strokes.len().saturating_mul(4) + pts.saturating_mul(28)
        }
        ParsedXfdfAnnotation::Stamp { .. } => 116,
        ParsedXfdfAnnotation::Shape { .. } => 148,
        ParsedXfdfAnnotation::TextBox { text, .. } => 240 + json_string_bytes(text),
    }
}

/// Upper-bound byte length of `s` when serialized as a JSON string.
pub(super) fn json_string_bytes(s: &str) -> usize {
    let mut len = 2; // quotes
    for ch in s.chars() {
        len += match ch {
            '"' | '\\' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        };
    }
    len
}

/// Cleans `<f href>` down to its last path segment as plain display text (never a path).
fn clean_href_base_name(href: &str) -> Option<String> {
    let last = href.rsplit(['/', '\\']).next().unwrap_or(href);
    let cleaned = clean_display_text(last, MAX_DISPLAY_NAME_BYTES as usize);
    if cleaned.is_empty() || cleaned.contains(['/', '\\']) {
        None
    } else {
        Some(cleaned)
    }
}

#[derive(Debug, Clone, Copy)]
enum AnnotKind {
    TextMark(TextMarkKind),
    Note,
    Ink,
    Stamp,
    FreeText,
    Square,
    Circle,
    Line,
}

fn convert_annotation(
    b: &AnnotBuilder,
    pages: &[PageGeometry],
    imported_on_page: &[u32],
    imported_text_boxes: u32,
) -> Result<(ParsedXfdfAnnotation, bool), SkipReason> {
    if b.attrs
        .get("inreplyto")
        .is_some_and(|v| !v.trim().is_empty())
    {
        return Err(SkipReason::Reply);
    }

    let kind = match b.tag.as_str() {
        "highlight" => AnnotKind::TextMark(TextMarkKind::Highlight),
        "underline" => AnnotKind::TextMark(TextMarkKind::Underline),
        "strikeout" => AnnotKind::TextMark(TextMarkKind::StrikeOut),
        "squiggly" => AnnotKind::TextMark(TextMarkKind::Squiggly),
        "text" => AnnotKind::Note,
        "ink" => AnnotKind::Ink,
        "stamp" => AnnotKind::Stamp,
        "freetext" => AnnotKind::FreeText,
        "square" => AnnotKind::Square,
        "circle" => AnnotKind::Circle,
        "line" => AnnotKind::Line,
        _ => return Err(SkipReason::UnsupportedKind),
    };

    if let Some(flags) = b.attrs.get("flags") {
        for flag in flags.split(',').map(|s| s.trim().to_ascii_lowercase()) {
            if matches!(flag.as_str(), "hidden" | "noview") {
                return Err(SkipReason::UnsupportedKind);
            }
        }
    }

    if matches!(kind, AnnotKind::Stamp) && b.has_imagedata {
        return Err(SkipReason::UnsupportedKind);
    }

    let stamp_name = if matches!(kind, AnnotKind::Stamp) {
        let icon = b.attrs.get("icon").ok_or(SkipReason::InvalidGeometry)?;
        let parsed = parse_stamp_name(icon).ok_or(SkipReason::UnsupportedKind)?;
        Some(parsed)
    } else {
        None
    };

    let page_idx = parse_page_index(b.attrs.get("page"), pages.len())?;
    let page_geom = &pages[page_idx as usize];

    if page_geom
        .existing_annots
        .saturating_add(imported_on_page[page_idx as usize])
        >= MAX_ANNOTATIONS_PER_PAGE
    {
        return Err(SkipReason::ExceedsLimit);
    }

    let item_and_adj = match kind {
        AnnotKind::TextMark(mark_kind) => {
            let coords_raw = b.attrs.get("coords").ok_or(SkipReason::InvalidGeometry)?;
            let quads = parse_and_transform_quads(coords_raw, page_geom)?;
            let (color, adjusted) = map_highlight_color(b.attrs.get("color").map(String::as_str))?;
            let item = ParsedXfdfAnnotation::Highlight {
                mark_kind,
                page: page_idx,
                quads,
                color,
            };
            (item, adjusted)
        }
        AnnotKind::Note => {
            let rect_raw = b.attrs.get("rect").ok_or(SkipReason::InvalidGeometry)?;
            let norm = parse_and_transform_rect(rect_raw, page_geom, false)?;
            let raw_text = extract_text_content(b)?;
            let text = clean_note_text(&raw_text, usize::MAX);
            if text.len() > MAX_NOTE_TEXT_BYTES as usize {
                return Err(SkipReason::ExceedsLimit);
            }
            check_note_text(&text).map_err(|_| SkipReason::InvalidGeometry)?;
            let at = Point {
                x: norm.x0,
                y: norm.y0,
            };
            let item = ParsedXfdfAnnotation::Note {
                page: page_idx,
                at,
                text,
            };
            (item, false)
        }
        AnnotKind::Ink => {
            if b.gesture_truncated {
                return Err(SkipReason::ExceedsLimit);
            }
            if b.gestures.is_empty() {
                return Err(SkipReason::InvalidGeometry);
            }
            if b.gestures.len() > MAX_INK_STROKES as usize {
                return Err(SkipReason::ExceedsLimit);
            }
            let strokes = parse_and_transform_ink(&b.gestures, page_geom)?;
            let (color, width, adjusted) = map_ink_style(
                b.attrs.get("color").map(String::as_str),
                b.attrs.get("width").map(String::as_str),
                false,
            )?;
            let item = ParsedXfdfAnnotation::Ink {
                page: page_idx,
                strokes,
                color,
                width,
            };
            (item, adjusted)
        }
        AnnotKind::Stamp => {
            let stamp = stamp_name.expect("validated above");
            let rect_raw = b.attrs.get("rect").ok_or(SkipReason::InvalidGeometry)?;
            let rect = parse_and_transform_rect(rect_raw, page_geom, true)?;
            check_annotation_rect(&rect).map_err(|_| SkipReason::InvalidGeometry)?;
            let item = ParsedXfdfAnnotation::Stamp {
                page: page_idx,
                rect,
                stamp,
            };
            (item, false)
        }
        AnnotKind::Square => {
            let rect_raw = b.attrs.get("rect").ok_or(SkipReason::InvalidGeometry)?;
            let rect = parse_and_transform_rect(rect_raw, page_geom, true)?;
            let shape = Shape::Rectangle {
                rect,
                cloudy: false,
            };
            shape.validate().map_err(|_| SkipReason::InvalidGeometry)?;
            let extra_adjusted = b.attrs.contains_key("interior-color")
                || b.attrs
                    .get("style")
                    .is_some_and(|s| !s.eq_ignore_ascii_case("solid"))
                || b.attrs.contains_key("intensity");
            let (color, width, adjusted) = map_ink_style(
                b.attrs.get("color").map(String::as_str),
                b.attrs.get("width").map(String::as_str),
                extra_adjusted,
            )?;
            let item = ParsedXfdfAnnotation::Shape {
                page: page_idx,
                shape,
                color,
                width,
            };
            (item, adjusted)
        }
        AnnotKind::Circle => {
            let rect_raw = b.attrs.get("rect").ok_or(SkipReason::InvalidGeometry)?;
            let rect = parse_and_transform_rect(rect_raw, page_geom, true)?;
            let shape = Shape::Ellipse { rect };
            shape.validate().map_err(|_| SkipReason::InvalidGeometry)?;
            let extra_adjusted = b.attrs.contains_key("interior-color")
                || b.attrs
                    .get("style")
                    .is_some_and(|s| !s.eq_ignore_ascii_case("solid"))
                || b.attrs.contains_key("intensity");
            let (color, width, adjusted) = map_ink_style(
                b.attrs.get("color").map(String::as_str),
                b.attrs.get("width").map(String::as_str),
                extra_adjusted,
            )?;
            let item = ParsedXfdfAnnotation::Shape {
                page: page_idx,
                shape,
                color,
                width,
            };
            (item, adjusted)
        }
        AnnotKind::Line => {
            let start_raw = b.attrs.get("start").ok_or(SkipReason::InvalidGeometry)?;
            let end_raw = b.attrs.get("end").ok_or(SkipReason::InvalidGeometry)?;
            let start = parse_and_transform_point(start_raw, page_geom)?;
            let end = parse_and_transform_point(end_raw, page_geom)?;
            if !point_or_segment_intersects_page(&page_geom.bounds, start, end) {
                return Err(SkipReason::InvalidGeometry);
            }
            let head = b.attrs.get("head").map(String::as_str).unwrap_or("None");
            let tail = b.attrs.get("tail").map(String::as_str).unwrap_or("None");
            let (head_arrow, head_adj) = classify_line_ending(head);
            let (tail_arrow, tail_adj) = classify_line_ending(tail);
            // In XFDF, `head` is the ending at `start` and `tail` is the ending at `end`.
            // App arrows always place the arrowhead at `to`, so swap endpoints when only `start`
            // has an arrowhead (ADR 0033).
            let (from, to, arrow, arrow_adj) = match (head_arrow, tail_arrow) {
                (false, false) => (start, end, false, head_adj || tail_adj),
                (false, true) => (start, end, true, head_adj || tail_adj),
                (true, false) => (end, start, true, head_adj || tail_adj),
                (true, true) => (start, end, true, true),
            };
            let shape = Shape::Line { from, to, arrow };
            shape.validate().map_err(|_| SkipReason::InvalidGeometry)?;
            let extra_adjusted = arrow_adj
                || b.attrs
                    .get("style")
                    .is_some_and(|s| !s.eq_ignore_ascii_case("solid"));
            let (color, width, adjusted) = map_ink_style(
                b.attrs.get("color").map(String::as_str),
                b.attrs.get("width").map(String::as_str),
                extra_adjusted,
            )?;
            let item = ParsedXfdfAnnotation::Shape {
                page: page_idx,
                shape,
                color,
                width,
            };
            (item, adjusted)
        }
        AnnotKind::FreeText => {
            if imported_text_boxes >= MAX_SOURCE_TEXT_BOXES {
                return Err(SkipReason::ExceedsLimit);
            }
            let rect_raw = b.attrs.get("rect").ok_or(SkipReason::InvalidGeometry)?;
            let rect = parse_and_transform_rect(rect_raw, page_geom, true)?;
            check_annotation_rect(&rect).map_err(|_| SkipReason::InvalidGeometry)?;
            let raw_text = extract_text_content(b)?;
            let (text, _) = clean_field_text(&raw_text, usize::MAX, true);
            if text.len() > MAX_TEXT_BOX_BYTES {
                return Err(SkipReason::ExceedsLimit);
            }
            check_text_box_text(&text).map_err(|_| SkipReason::InvalidGeometry)?;
            let (font_family, style, adjusted) = parse_freetext_style(b);
            style.validate().map_err(|_| SkipReason::InvalidGeometry)?;
            let item = ParsedXfdfAnnotation::TextBox {
                page: page_idx,
                rect,
                text,
                font_family,
                style,
                style_adjusted: adjusted,
            };
            (item, adjusted)
        }
    };

    item_and_adj
        .0
        .validate()
        .map_err(|_| SkipReason::InvalidGeometry)?;
    Ok(item_and_adj)
}

fn extract_text_content(b: &AnnotBuilder) -> Result<String, SkipReason> {
    if let Some(c) = b.contents.as_deref()
        && !c.trim().is_empty()
    {
        if b.contents_truncated {
            return Err(SkipReason::ExceedsLimit);
        }
        return Ok(c.to_owned());
    }
    if let Some(rt) = b.richtext.as_deref() {
        let trimmed = rt.trim_matches('\n');
        if !trimmed.trim().is_empty() {
            if b.richtext_truncated {
                return Err(SkipReason::ExceedsLimit);
            }
            return Ok(trimmed.to_owned());
        }
    }
    Err(SkipReason::InvalidGeometry)
}

fn parse_page_index(raw: Option<&String>, page_count: usize) -> Result<u32, SkipReason> {
    let s = raw.ok_or(SkipReason::PageOutOfRange)?;
    let page: u32 = s.trim().parse().map_err(|_| SkipReason::PageOutOfRange)?;
    if (page as usize) >= page_count {
        return Err(SkipReason::PageOutOfRange);
    }
    Ok(page)
}

fn parse_finite_coord(s: &str) -> Option<f32> {
    let v: f32 = s.trim().parse().ok()?;
    if v.is_finite() && v.abs() <= MAX_PAGE_SIDE_PT {
        Some(v)
    } else {
        None
    }
}

fn transform_xy(ctm: &mupdf::Matrix, x: f32, y: f32) -> Result<Point, SkipReason> {
    let (px, py) = ctm.transform_xy(x, y);
    if !px.is_finite()
        || !py.is_finite()
        || px.abs() > MAX_PAGE_SIDE_PT
        || py.abs() > MAX_PAGE_SIDE_PT
    {
        return Err(SkipReason::InvalidGeometry);
    }
    Ok(Point { x: px, y: py })
}

fn intersects_page(page_bounds: &mupdf::Rect, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
    let min_px = page_bounds.x0.min(page_bounds.x1);
    let max_px = page_bounds.x0.max(page_bounds.x1);
    let min_py = page_bounds.y0.min(page_bounds.y1);
    let max_py = page_bounds.y0.max(page_bounds.y1);
    x1 > min_px && x0 < max_px && y1 > min_py && y0 < max_py
}

fn point_or_segment_intersects_page(page_bounds: &mupdf::Rect, a: Point, b: Point) -> bool {
    let min_px = page_bounds.x0.min(page_bounds.x1);
    let max_px = page_bounds.x0.max(page_bounds.x1);
    let min_py = page_bounds.y0.min(page_bounds.y1);
    let max_py = page_bounds.y0.max(page_bounds.y1);
    let min_x = a.x.min(b.x);
    let max_x = a.x.max(b.x);
    let min_y = a.y.min(b.y);
    let max_y = a.y.max(b.y);
    max_x >= min_px && min_x <= max_px && max_y >= min_py && min_y <= max_py
}

fn parse_and_transform_rect(
    raw: &str,
    page: &PageGeometry,
    require_non_empty_area: bool,
) -> Result<Rect, SkipReason> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 4 {
        return Err(SkipReason::InvalidGeometry);
    }
    let ux0 = parse_finite_coord(parts[0]).ok_or(SkipReason::InvalidGeometry)?;
    let uy0 = parse_finite_coord(parts[1]).ok_or(SkipReason::InvalidGeometry)?;
    let ux1 = parse_finite_coord(parts[2]).ok_or(SkipReason::InvalidGeometry)?;
    let uy1 = parse_finite_coord(parts[3]).ok_or(SkipReason::InvalidGeometry)?;
    let p0 = transform_xy(&page.ctm, ux0, uy0)?;
    let p1 = transform_xy(&page.ctm, ux1, uy1)?;
    let rect = Rect {
        x0: p0.x.min(p1.x),
        y0: p0.y.min(p1.y),
        x1: p0.x.max(p1.x),
        y1: p0.y.max(p1.y),
    };
    if require_non_empty_area {
        if rect.x1 <= rect.x0 || rect.y1 <= rect.y0 {
            return Err(SkipReason::InvalidGeometry);
        }
        if !intersects_page(&page.bounds, rect.x0, rect.y0, rect.x1, rect.y1) {
            return Err(SkipReason::InvalidGeometry);
        }
    } else if !point_or_segment_intersects_page(
        &page.bounds,
        Point {
            x: rect.x0,
            y: rect.y0,
        },
        Point {
            x: rect.x1,
            y: rect.y1,
        },
    ) {
        return Err(SkipReason::InvalidGeometry);
    }
    Ok(rect)
}

fn parse_and_transform_point(raw: &str, page: &PageGeometry) -> Result<Point, SkipReason> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 2 {
        return Err(SkipReason::InvalidGeometry);
    }
    let ux = parse_finite_coord(parts[0]).ok_or(SkipReason::InvalidGeometry)?;
    let uy = parse_finite_coord(parts[1]).ok_or(SkipReason::InvalidGeometry)?;
    transform_xy(&page.ctm, ux, uy)
}

fn parse_and_transform_quads(raw: &str, page: &PageGeometry) -> Result<Vec<Quad>, SkipReason> {
    let mut vals = Vec::new();
    for tok in raw.split(',') {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            return Err(SkipReason::InvalidGeometry);
        }
        vals.push(parse_finite_coord(trimmed).ok_or(SkipReason::InvalidGeometry)?);
        if vals.len() > (MAX_ANNOTATION_QUADS as usize) * 8 {
            return Err(SkipReason::ExceedsLimit);
        }
    }
    if vals.is_empty() || vals.len() % 8 != 0 {
        return Err(SkipReason::InvalidGeometry);
    }
    let mut quads = Vec::with_capacity(vals.len() / 8);
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let (quad_slices, _) = vals.as_chunks::<8>();
    for chunk in quad_slices {
        let ul = transform_xy(&page.ctm, chunk[0], chunk[1])?;
        let ur = transform_xy(&page.ctm, chunk[2], chunk[3])?;
        let ll = transform_xy(&page.ctm, chunk[4], chunk[5])?;
        let lr = transform_xy(&page.ctm, chunk[6], chunk[7])?;
        for p in [ul, ur, ll, lr] {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        quads.push(Quad { ul, ur, ll, lr });
    }
    if !intersects_page(&page.bounds, min_x, min_y, max_x, max_y) {
        return Err(SkipReason::InvalidGeometry);
    }
    Ok(quads)
}

fn parse_and_transform_ink(
    gestures: &[String],
    page: &PageGeometry,
) -> Result<Vec<Vec<Point>>, SkipReason> {
    let mut strokes = Vec::with_capacity(gestures.len());
    let mut total_points = 0usize;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for g in gestures {
        let trimmed = g.trim();
        if trimmed.is_empty() {
            return Err(SkipReason::InvalidGeometry);
        }
        let pairs: Vec<&str> = if trimmed.contains(';') {
            trimmed
                .split(';')
                .filter(|s| !s.trim().is_empty())
                .collect()
        } else {
            trimmed.split_whitespace().collect()
        };
        if pairs.is_empty() {
            return Err(SkipReason::InvalidGeometry);
        }
        total_points = total_points.saturating_add(pairs.len());
        if total_points > MAX_INK_POINTS as usize {
            return Err(SkipReason::ExceedsLimit);
        }
        let mut pts = Vec::with_capacity(pairs.len());
        for pair in pairs {
            let p = parse_and_transform_point(pair, page)?;
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
            pts.push(p);
        }
        strokes.push(pts);
    }

    if !point_or_segment_intersects_page(
        &page.bounds,
        Point { x: min_x, y: min_y },
        Point { x: max_x, y: max_y },
    ) {
        return Err(SkipReason::InvalidGeometry);
    }

    Ok(strokes)
}

/// Returns `(is_arrow, style_adjusted)` for a line ending name.
fn classify_line_ending(s: &str) -> (bool, bool) {
    match s.trim() {
        "" | "None" => (false, false),
        "OpenArrow" => (true, false),
        "ClosedArrow" | "ROpenArrow" | "RClosedArrow" => (true, true),
        _ => (false, true),
    }
}

fn parse_hex_color(raw: &str) -> Option<[f32; 3]> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    ])
}

fn parse_hex_rgb(raw: &str) -> Option<Rgb> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    Some(Rgb {
        r: u8::from_str_radix(&hex[0..2], 16).ok()?,
        g: u8::from_str_radix(&hex[2..4], 16).ok()?,
        b: u8::from_str_radix(&hex[4..6], 16).ok()?,
    })
}

fn within_tolerance(a: [f32; 3], b: [f32; 3]) -> bool {
    (a[0] - b[0]).abs() <= STYLE_TOLERANCE
        && (a[1] - b[1]).abs() <= STYLE_TOLERANCE
        && (a[2] - b[2]).abs() <= STYLE_TOLERANCE
}

fn sq_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    dr * dr + dg * dg + db * db
}

fn map_highlight_color(raw: Option<&str>) -> Result<(HighlightColor, bool), SkipReason> {
    const PALETTE: [(HighlightColor, [f32; 3]); 4] = [
        (HighlightColor::Yellow, [1.0, 0.92, 0.0]),
        (HighlightColor::Green, [0.55, 0.9, 0.35]),
        (HighlightColor::Blue, [0.45, 0.75, 1.0]),
        (HighlightColor::Pink, [1.0, 0.55, 0.75]),
    ];
    let Some(s) = raw else {
        return Ok((HighlightColor::Yellow, false));
    };
    let rgb = parse_hex_color(s).ok_or(SkipReason::InvalidGeometry)?;
    let mut best = PALETTE[0];
    let mut best_d = f32::INFINITY;
    for entry in PALETTE {
        let d = sq_dist(rgb, entry.1);
        if d < best_d {
            best_d = d;
            best = entry;
        }
    }
    let adjusted = !within_tolerance(rgb, best.1);
    Ok((best.0, adjusted))
}

fn map_ink_style(
    raw_color: Option<&str>,
    raw_width: Option<&str>,
    extra_adjusted: bool,
) -> Result<(InkColor, InkWidth, bool), SkipReason> {
    const PALETTE: [(InkColor, [f32; 3]); 4] = [
        (InkColor::Black, [0.0, 0.0, 0.0]),
        (InkColor::Red, [0.85, 0.1, 0.1]),
        (InkColor::Blue, [0.1, 0.3, 0.85]),
        (InkColor::Green, [0.1, 0.6, 0.2]),
    ];
    let mut adjusted = extra_adjusted;

    let color = if let Some(s) = raw_color {
        let rgb = parse_hex_color(s).ok_or(SkipReason::InvalidGeometry)?;
        let mut best = PALETTE[0];
        let mut best_d = f32::INFINITY;
        for entry in PALETTE {
            let d = sq_dist(rgb, entry.1);
            if d < best_d {
                best_d = d;
                best = entry;
            }
        }
        if !within_tolerance(rgb, best.1) {
            adjusted = true;
        }
        best.0
    } else {
        InkColor::Black
    };

    // ISO 19444-1 / PDF default border width is 1.0 pt (`InkWidth::Thin`), matching what B5-09
    // export omits when width == 1.0.
    let width = if let Some(w_str) = raw_width {
        let w: f32 = w_str
            .trim()
            .parse()
            .map_err(|_| SkipReason::InvalidGeometry)?;
        if !w.is_finite() || w < 0.0 || w > MAX_PAGE_SIDE_PT {
            return Err(SkipReason::InvalidGeometry);
        }
        const WIDTHS: [(InkWidth, f32); 3] = [
            (InkWidth::Thin, 1.0),
            (InkWidth::Medium, 2.5),
            (InkWidth::Thick, 5.0),
        ];
        let mut best = WIDTHS[0];
        let mut best_d = f32::INFINITY;
        for entry in WIDTHS {
            let d = (w - entry.1).abs();
            if d < best_d {
                best_d = d;
                best = entry;
            }
        }
        if best_d > STYLE_TOLERANCE {
            adjusted = true;
        }
        best.0
    } else {
        InkWidth::Thin
    };

    Ok((color, width, adjusted))
}

fn parse_font_family_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    // Strip matching outer CSS quotes if present (e.g. `"Microsoft JhengHei"` or `'Arial'`).
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
        .trim();
    if is_valid_xfdf_font_family(unquoted) {
        Some(unquoted.to_owned())
    } else {
        None
    }
}

fn parse_freetext_style(b: &AnnotBuilder) -> (Option<String>, TextBoxStyle, bool) {
    let mut size: Option<f32> = None;
    let mut color: Option<Rgb> = None;
    let mut align: Option<TextAlign> = None;
    let mut font_family: Option<String> = None;
    let mut adjusted = false;

    // ADR 0033: `<defaultstyle>` recognizes only `font`, `font-family`, `font-size`, and `color`.
    if let Some(ds) = b.default_style.as_deref() {
        for decl in ds.split(';') {
            let Some((k, v)) = decl.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "font" => {
                    let mut after_size = String::new();
                    let mut found_size = false;
                    for tok in val.split_whitespace() {
                        if !found_size {
                            if let Some(pt) = parse_font_size_token(tok) {
                                size = Some(pt);
                                found_size = true;
                                continue;
                            }
                        } else {
                            if !after_size.is_empty() {
                                after_size.push(' ');
                            }
                            after_size.push_str(tok);
                        }
                    }
                    if !after_size.is_empty()
                        && let Some(first_fam) = after_size.split(',').next()
                        && let Some(valid) = parse_font_family_token(first_fam)
                    {
                        font_family = Some(valid);
                    }
                }
                "font-family" => {
                    if let Some(first_fam) = val.split(',').next() {
                        font_family = parse_font_family_token(first_fam);
                    }
                }
                "font-size" => {
                    if let Some(pt) = parse_font_size_token(val) {
                        size = Some(pt);
                    } else {
                        adjusted = true;
                    }
                }
                "color" => {
                    if let Some(c) = parse_css_color(val) {
                        color = Some(c);
                    } else {
                        adjusted = true;
                    }
                }
                _ => {}
            }
        }
    }

    // ADR 0033: `<defaultappearance>` is only a fallback for `Tf` (size) and `rg`/`g` (color).
    if let Some(da) = b.default_appearance.as_deref() {
        let tokens: Vec<&str> = da.split_whitespace().collect();
        for i in 0..tokens.len() {
            match tokens[i] {
                "Tf" if i >= 2 && size.is_none() => {
                    if let Ok(sz) = tokens[i - 1].parse::<f32>() {
                        if sz == 0.0 {
                            size = Some(12.0);
                            adjusted = true;
                        } else if sz.is_finite() {
                            size = Some(sz);
                        }
                    }
                }
                "rg" | "RG" if i >= 3 && color.is_none() => {
                    if let (Ok(r), Ok(g), Ok(bl)) = (
                        tokens[i - 3].parse::<f32>(),
                        tokens[i - 2].parse::<f32>(),
                        tokens[i - 1].parse::<f32>(),
                    ) && r.is_finite()
                        && g.is_finite()
                        && bl.is_finite()
                    {
                        color = Some(Rgb {
                            r: (r.clamp(0.0, 1.0) * 255.0).round() as u8,
                            g: (g.clamp(0.0, 1.0) * 255.0).round() as u8,
                            b: (bl.clamp(0.0, 1.0) * 255.0).round() as u8,
                        });
                    }
                }
                "g" | "G" if i >= 1 && color.is_none() => {
                    if let Ok(gray) = tokens[i - 1].parse::<f32>()
                        && gray.is_finite()
                    {
                        let v = (gray.clamp(0.0, 1.0) * 255.0).round() as u8;
                        color = Some(Rgb { r: v, g: v, b: v });
                    }
                }
                _ => {}
            }
        }
    }

    // ISO 19444-1 § 6.4.15 uses "left" / "centered" / "right"; some writers emit "0" / "1" / "2".
    if let Some(just) = b.attrs.get("justification") {
        match just.trim().to_ascii_lowercase().as_str() {
            "left" | "0" => align = Some(TextAlign::Left),
            "centered" | "center" | "1" => align = Some(TextAlign::Center),
            "right" | "2" => align = Some(TextAlign::Right),
            _ => adjusted = true,
        }
    }

    let raw_size = size.unwrap_or(12.0);
    let clamped_size = if !raw_size.is_finite() || raw_size <= 0.0 {
        adjusted = true;
        12.0
    } else if !(MIN_TEXT_BOX_SIZE..=MAX_TEXT_BOX_SIZE).contains(&raw_size) {
        adjusted = true;
        raw_size.clamp(MIN_TEXT_BOX_SIZE, MAX_TEXT_BOX_SIZE)
    } else {
        raw_size
    };

    let final_color = color.unwrap_or(Rgb { r: 0, g: 0, b: 0 });
    let final_align = align.unwrap_or(TextAlign::Left);

    (
        font_family,
        TextBoxStyle {
            size: clamped_size,
            color: final_color,
            align: final_align,
        },
        adjusted,
    )
}

fn parse_font_size_token(tok: &str) -> Option<f32> {
    let trimmed = tok.trim();
    let num_str = trimmed
        .strip_suffix("pt")
        .or_else(|| trimmed.strip_suffix("PT"))
        .or_else(|| trimmed.strip_suffix("px"))
        .or_else(|| trimmed.strip_suffix("PX"))
        .unwrap_or(trimmed);
    let v: f32 = num_str.trim().parse().ok()?;
    if v.is_finite() { Some(v) } else { None }
}

fn parse_css_color(val: &str) -> Option<Rgb> {
    let trimmed = val.trim();
    if let Some(rgb) = parse_hex_rgb(trimmed) {
        return Some(rgb);
    }
    if let Some(inner) = trimmed
        .strip_prefix("rgb(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            let r: u8 = parts[0].trim().parse().ok()?;
            let g: u8 = parts[1].trim().parse().ok()?;
            let b: u8 = parts[2].trim().parse().ok()?;
            return Some(Rgb { r, g, b });
        }
    }
    None
}

pub(super) fn strip_and_check_bom(raw: &[u8]) -> Result<&[u8], XfdfRefusalReason> {
    if raw.starts_with(&[0x00, 0x00, 0xFE, 0xFF])
        || raw.starts_with(&[0xFF, 0xFE, 0x00, 0x00])
        || raw.starts_with(&[0xFE, 0xFF])
        || raw.starts_with(&[0xFF, 0xFE])
    {
        return Err(XfdfRefusalReason::UnsupportedEncoding);
    }
    if let Some(rest) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Ok(rest);
    }
    Ok(raw)
}

/// Checks an XML declaration: version 1.0, and UTF-8 if it names an encoding.
pub(super) fn check_declaration(decl: &BytesDecl<'_>) -> Result<(), XfdfRefusalReason> {
    validate_xml_chars(decl.as_ref())?;
    let ver = decl.xml_version().map_err(map_xml_err)?;
    if ver != XmlVersion::Explicit1_0 {
        return Err(XfdfRefusalReason::MalformedXml);
    }
    if let Some(enc_res) = decl.encoding() {
        let enc = enc_res.map_err(|e| map_xml_err(e.into()))?;
        validate_xml_chars(&enc)?;
        if !enc.eq_ignore_ascii_case("UTF-8") {
            return Err(XfdfRefusalReason::UnsupportedEncoding);
        }
    }
    Ok(())
}

fn is_xml10_char(c: char) -> bool {
    let cp = c as u32;
    matches!(cp, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
}

pub(super) fn validate_xml_chars(s: &str) -> Result<(), XfdfRefusalReason> {
    for c in s.chars() {
        if !is_xml10_char(c) {
            return Err(XfdfRefusalReason::MalformedXml);
        }
    }
    Ok(())
}

pub(super) fn resolve_general_ref(
    gen_ref: &quick_xml::events::BytesRef<'_>,
) -> Result<char, XfdfRefusalReason> {
    if let Some(ch) = gen_ref.resolve_char_ref().map_err(map_xml_err)? {
        if !is_xml10_char(ch) {
            return Err(XfdfRefusalReason::MalformedXml);
        }
        return Ok(ch);
    }
    match gen_ref.as_ref() {
        "lt" => Ok('<'),
        "gt" => Ok('>'),
        "amp" => Ok('&'),
        "quot" => Ok('"'),
        "apos" => Ok('\''),
        _ => Err(XfdfRefusalReason::EntityForbidden),
    }
}

fn decode_local_name(s: &str) -> Result<String, XfdfRefusalReason> {
    validate_xml_chars(s)?;
    Ok(s.to_owned())
}

fn collect_checked_attributes(
    elem: &quick_xml::events::BytesStart<'_>,
) -> Result<BTreeMap<String, String>, XfdfRefusalReason> {
    let mut map = BTreeMap::new();
    let mut seen_raw: Vec<String> = Vec::new();
    for attr_res in elem.attributes().with_checks(true) {
        let attr = attr_res.map_err(|e: AttrError| map_xml_err(e.into()))?;
        let raw_key = attr.key.as_ref().to_owned();
        if seen_raw.iter().any(|k| k == &raw_key) {
            return Err(XfdfRefusalReason::MalformedXml);
        }
        seen_raw.push(raw_key);

        let key_local = decode_local_name(attr.key.local_name().as_ref())?;
        let normalized = attr
            .normalized_value(XmlVersion::Explicit1_0)
            .map_err(map_xml_err)?;
        validate_xml_chars(&normalized)?;

        map.insert(key_local, normalized.into_owned());
    }
    Ok(map)
}

fn check_xfdf_root(local: &str, ns: &ResolveResult<'_>) -> Result<(), XfdfRefusalReason> {
    check_xfdf_ns(ns)?;
    if local != "xfdf" {
        return Err(XfdfRefusalReason::NotXfdf);
    }
    Ok(())
}

fn check_xfdf_ns(ns: &ResolveResult<'_>) -> Result<(), XfdfRefusalReason> {
    match ns {
        ResolveResult::Unbound => Ok(()),
        ResolveResult::Bound(Namespace(ns_str)) if *ns_str == XFDF_NAMESPACE => Ok(()),
        ResolveResult::Bound(_) | ResolveResult::Unknown(_) => Err(XfdfRefusalReason::NotXfdf),
    }
}

fn check_richtext_ns(ns: &ResolveResult<'_>) -> Result<(), XfdfRefusalReason> {
    match ns {
        ResolveResult::Unbound => Ok(()),
        ResolveResult::Bound(Namespace(ns_str))
            if *ns_str == XFDF_NAMESPACE || *ns_str == XHTML_NAMESPACE =>
        {
            Ok(())
        }
        ResolveResult::Bound(_) | ResolveResult::Unknown(_) => Err(XfdfRefusalReason::NotXfdf),
    }
}

pub(super) fn map_xml_err(err: quick_xml::Error) -> XfdfRefusalReason {
    // By variant, not by message: since 0.43 the message of quick-xml's `Error` leaves out its cause.
    match err {
        quick_xml::Error::Escape(EscapeError::UnrecognizedEntity(..))
        | quick_xml::Error::IllFormed(IllFormedError::UnclosedReference) => {
            XfdfRefusalReason::EntityForbidden
        }
        _ => XfdfRefusalReason::MalformedXml,
    }
}
