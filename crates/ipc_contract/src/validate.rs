//! Bounds checks for untrusted values.
//!
//! The main process validates every [`WorkerResponse`] before using it, and every command
//! argument coming from the frontend. Page-index checks need the document's page count and are
//! done by the caller with [`check_page_index`].

use std::collections::HashSet;

use thiserror::Error;

use crate::form_detection::check_new_fields;
use crate::limits::*;
use crate::ocr::is_language_name;
use crate::text::{
    classify_uri, is_clean_copy_text, is_clean_display_text, is_clean_page_label,
    is_forbidden_label_char, is_invisible_format, is_note_text, is_valid_xfdf_font_family,
    is_web_address, page_label,
};
use crate::types::{
    AccessibilityCheckItem, AccessibilityReport, AccessibilityStatus, AddSignatureImageArgs,
    AnnotationKind, AnnotationReply, AnnotationSummary, AnnotationSummaryItem,
    AnnotationSummaryKind, AttachmentInfo, AttachmentSource, BatchArgs, BatchOperation,
    CalloutLine, CompareTextArgs, CompareTextResult, CompressArgs, CropMargins, DecryptArgs,
    DocumentFontEntry, DocumentFonts, DocumentInfo, DocumentProperties, Edit, EditArgs,
    EditableFormField, EmptySignatureField, EncryptArgs, ExportArgs, ExportCompareTextArgs,
    ExportFormat, FieldId, FieldMaxLen, FieldMaxLenValue, FieldOption, FieldPropertiesPatch,
    FindPersonalDataQuery, FindingKind, FontImport, FontInfo, FormField, IndexSearchArgs,
    IndexSearchEvent, IndexSnippet, IpcError, LayerEntry, LayerEntryKind, LayersResult, LineEnds,
    LinkTarget, NewFieldKind, NewFieldProperties, NewLinkTarget, OcrLanguages, OcrProgress,
    OpenEvent, OutlineItem, OutlineResult, PageAnnotation, PageFieldProperties, PageLabelStyle,
    PageLink, PageMarkPages, PageMarkPosition, PageMarks, PageMarksCopyArgs, PageNumberFormat,
    PageSize, PageText, Password, PdfDate, PersonalDataMatch, PersonalDataMatches, Point,
    PrepareSignatureStampArgs, PrepareTextBoxArgs, Quad, RasterRegion, RecentFile, Rect,
    RedactionSummary, RemoveFontArgs, RemoveLanguageArgs, RenderPageArgs, Restrictions, Rotation,
    SanitizeArgs, SanitizeOptions, SanitizeReport, SanitizeResult, SaveAttachmentResult,
    SearchArgs, SearchHit, SearchableCopyArgs, SecurityReport, SensitiveArgs, SensitiveFile,
    Settings, Shape, SignArgs, SignatureImageArgs, SignatureInfo, SignaturePlace, SignatureReport,
    SignatureStatus, SigningFileKey, SigningKey, SpeakArgs, StoreCertificate, TextBoxInfo,
    TextBoxStyle, TextDiffItem, TextLine, ToggleLayerArgs, UndoArgs, UnlockArgs, UnlockSourceArgs,
    Watermark, WatermarkContent, WatermarkPages,
};
use crate::worker::{
    ExportedAnnotation, ExportedAnnotationKind, ExportedAnnotations, ExportedFormData,
    ExportedFormField, ExportedTextStyle, InsertedTextBox, InspectedFont, OcrOutcome,
    OpenedDocument, PageBlock, PageBlockSource, ParsedFormData, ParsedFormDataOutcome, ParsedXfdf,
    ParsedXfdfAnnotation, ParsedXfdfOutcome, PreparedFieldValue, PreparedTextBoxModel,
    PreparedXfdfAnnotation, Raster, SourceTextBox, TextBoxModel, WorkerAttachment,
    WorkerDocumentProperties, WorkerError, WorkerErrorCode, WorkerPageMarks,
    WorkerPageNumberFormat, WorkerResponse,
};

/// Maximum length of the worker version string in `Hello`.
const MAX_VERSION_BYTES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValidationError {
    #[error("{what} is not a finite number")]
    NotFinite { what: &'static str },
    #[error("{what} is out of range")]
    OutOfRange { what: &'static str },
    #[error("{what} has {len} items; the limit is {max}")]
    TooMany {
        what: &'static str,
        len: usize,
        max: usize,
    },
    #[error("{what} is {len} bytes; the limit is {max}")]
    TooLong {
        what: &'static str,
        len: usize,
        max: usize,
    },
    #[error("{what}: {reason}")]
    Invalid {
        what: &'static str,
        reason: &'static str,
    },
}

pub trait Validate {
    fn validate(&self) -> Result<(), ValidationError>;
}

/// Checks that `page_index` addresses one of `page_count` pages.
pub fn check_page_index(page_index: u32, page_count: u32) -> Result<(), ValidationError> {
    if page_index >= page_count {
        return Err(ValidationError::OutOfRange { what: "page index" });
    }
    Ok(())
}

fn check_count(what: &'static str, len: usize, max: u32) -> Result<(), ValidationError> {
    if len > max as usize {
        return Err(ValidationError::TooMany {
            what,
            len,
            max: max as usize,
        });
    }
    Ok(())
}

fn check_text(what: &'static str, text: &str, max: u32) -> Result<(), ValidationError> {
    if text.len() > max as usize {
        return Err(ValidationError::TooLong {
            what,
            len: text.len(),
            max: max as usize,
        });
    }
    Ok(())
}

/// Text from a note in the PDF, as `clean_note_text` makes it: lines of display text (or empty
/// ones).
fn check_cleaned_note(what: &'static str, text: &str, max: u32) -> Result<(), ValidationError> {
    check_text(what, text, max)?;
    if !is_note_text(text)
        || text
            .split('\n')
            .any(|line| !line.is_empty() && !is_clean_display_text(line))
    {
        return Err(ValidationError::Invalid {
            what,
            reason: "not cleaned",
        });
    }
    Ok(())
}

/// Text from the PDF must arrive already cleaned (no control, bidi or zero-width characters).
fn check_clean(what: &'static str, text: &str) -> Result<(), ValidationError> {
    if !is_clean_display_text(text) {
        return Err(ValidationError::Invalid {
            what,
            reason: "contains control or invisible formatting characters",
        });
    }
    Ok(())
}

fn check_coordinate(what: &'static str, value: f32) -> Result<(), ValidationError> {
    if !value.is_finite() {
        return Err(ValidationError::NotFinite { what });
    }
    if value.abs() > MAX_PAGE_SIDE_PT {
        return Err(ValidationError::OutOfRange { what });
    }
    Ok(())
}

impl Validate for PageSize {
    fn validate(&self) -> Result<(), ValidationError> {
        for (what, side) in [
            ("page width", self.width_pt),
            ("page height", self.height_pt),
        ] {
            if !side.is_finite() {
                return Err(ValidationError::NotFinite { what });
            }
            if side <= 0.0 || side > MAX_PAGE_SIDE_PT {
                return Err(ValidationError::OutOfRange { what });
            }
        }
        Ok(())
    }
}

impl Validate for Point {
    fn validate(&self) -> Result<(), ValidationError> {
        check_coordinate("x coordinate", self.x)?;
        check_coordinate("y coordinate", self.y)
    }
}

impl Validate for Rect {
    fn validate(&self) -> Result<(), ValidationError> {
        for value in [self.x0, self.y0, self.x1, self.y1] {
            check_coordinate("rectangle coordinate", value)?;
        }
        Ok(())
    }
}

impl Validate for CropMargins {
    fn validate(&self) -> Result<(), ValidationError> {
        for margin in [self.top, self.right, self.bottom, self.left] {
            if !margin.is_finite() {
                return Err(ValidationError::NotFinite {
                    what: "crop margin",
                });
            }
            if !(0.0..=MAX_PAGE_SIDE_PT).contains(&margin) {
                return Err(ValidationError::OutOfRange {
                    what: "crop margin",
                });
            }
        }
        if self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0 {
            return Err(ValidationError::Invalid {
                what: "crop margins",
                reason: "crops nothing",
            });
        }
        Ok(())
    }
}

impl Validate for LineEnds {
    fn validate(&self) -> Result<(), ValidationError> {
        self.from.validate()?;
        self.to.validate()
    }
}

impl Validate for CalloutLine {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.points.len() != 2 && self.points.len() != 3 {
            return Err(ValidationError::Invalid {
                what: "callout line",
                reason: "must have 2 or 3 points",
            });
        }
        for point in &self.points {
            point.validate()?;
        }
        if self.points.windows(2).any(|w| w[0] == w[1]) {
            return Err(ValidationError::Invalid {
                what: "callout line",
                reason: "adjacent callout points must not be identical",
            });
        }
        Ok(())
    }
}

impl Validate for Quad {
    fn validate(&self) -> Result<(), ValidationError> {
        for point in [self.ul, self.ur, self.ll, self.lr] {
            point.validate()?;
        }
        Ok(())
    }
}

fn check_shape_vertices(
    what: &'static str,
    vertices: &[Point],
    min: usize,
) -> Result<(), ValidationError> {
    if vertices.len() < min {
        return Err(ValidationError::Invalid {
            what,
            reason: "too few vertices",
        });
    }
    check_count(what, vertices.len(), MAX_SHAPE_VERTICES)?;
    for p in vertices {
        p.validate()?;
        if p.x < 0.0 || p.y < 0.0 {
            return Err(ValidationError::OutOfRange { what });
        }
    }
    if vertices.windows(2).any(|w| w[0] == w[1]) {
        return Err(ValidationError::Invalid {
            what,
            reason: "adjacent vertices are identical",
        });
    }
    Ok(())
}

impl Validate for Shape {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Shape::Rectangle { rect, .. } | Shape::Ellipse { rect } => {
                rect.validate()?;
                if rect.x1 <= rect.x0 || rect.y1 <= rect.y0 {
                    return Err(ValidationError::Invalid {
                        what: "shape rectangle",
                        reason: "empty or inverted",
                    });
                }
                Ok(())
            }
            Shape::Line { from, to, .. } => {
                from.validate()?;
                to.validate()?;
                if from == to {
                    return Err(ValidationError::Invalid {
                        what: "line",
                        reason: "ends are the same point",
                    });
                }
                Ok(())
            }
            Shape::Polygon { vertices, .. } => {
                check_shape_vertices("polygon vertices", vertices, 3)
            }
            Shape::PolyLine { vertices } => check_shape_vertices("polyline vertices", vertices, 2),
        }
    }
}

impl Validate for SecurityReport {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "security findings",
            self.findings.len(),
            FindingKind::ALL.len() as u32,
        )?;
        let mut seen = HashSet::new();
        for finding in &self.findings {
            if !seen.insert(finding.kind) {
                return Err(ValidationError::Invalid {
                    what: "security findings",
                    reason: "duplicate kind",
                });
            }
        }
        check_count(
            "remote addresses",
            self.remote_addresses.len(),
            MAX_REMOTE_ADDRESSES,
        )?;
        let mut addresses = HashSet::new();
        for address in &self.remote_addresses {
            check_text("remote address", address, MAX_URI_BYTES)?;
            // Only http and https may ever be offered for the browser (ADR 0022).
            if !is_web_address(address) {
                return Err(ValidationError::Invalid {
                    what: "remote address",
                    reason: "not an http or https URI",
                });
            }
            if !addresses.insert(address) {
                return Err(ValidationError::Invalid {
                    what: "remote addresses",
                    reason: "duplicate address",
                });
            }
        }
        Ok(())
    }
}

impl Validate for LinkTarget {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            LinkTarget::Page { x, y, .. } => {
                for value in [x, y].into_iter().flatten() {
                    check_coordinate("link destination", *value)?;
                }
                Ok(())
            }
            LinkTarget::Uri { uri } => {
                if uri.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "link URI",
                        reason: "empty",
                    });
                }
                check_text("link URI", uri, MAX_URI_BYTES)?;
                // Only http, https and mailto may be offered at all.
                if !matches!(classify_uri(uri), LinkTarget::Uri { .. }) {
                    return Err(ValidationError::Invalid {
                        what: "link URI",
                        reason: "not an openable http, https or mailto URI",
                    });
                }
                Ok(())
            }
            LinkTarget::Blocked { target, .. } => match target {
                Some(target) => {
                    check_text("blocked action target", target, MAX_TEXT_BYTES)?;
                    check_clean("blocked action target", target)
                }
                None => Ok(()),
            },
        }
    }
}

impl Validate for PageLink {
    fn validate(&self) -> Result<(), ValidationError> {
        self.rect.validate()?;
        self.target.validate()
    }
}

impl Validate for NewLinkTarget {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            NewLinkTarget::Page { page } => {
                if *page >= MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "link target page",
                    });
                }
                Ok(())
            }
            NewLinkTarget::Uri { uri } => check_new_link_uri(uri),
        }
    }
}

impl Validate for OutlineItem {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text("outline title", &self.title, MAX_TEXT_BYTES)?;
        check_clean("outline title", &self.title)?;
        if self.depth > MAX_OUTLINE_DEPTH {
            return Err(ValidationError::OutOfRange {
                what: "outline depth",
            });
        }
        match &self.target {
            Some(target) => target.validate(),
            None => Ok(()),
        }
    }
}

impl Validate for OutlineResult {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("outline items", self.items.len(), MAX_OUTLINE_ITEMS)?;
        // Pre-order: starts at depth 0 and never descends more than one level at a time.
        let mut previous_depth: Option<u16> = None;
        for item in &self.items {
            item.validate()?;
            let max_depth = previous_depth.map_or(0, |depth| depth + 1);
            if item.depth > max_depth {
                return Err(ValidationError::Invalid {
                    what: "outline",
                    reason: "depth skips a level",
                });
            }
            previous_depth = Some(item.depth);
        }
        Ok(())
    }
}

impl Validate for PageText {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut chars = 0usize;
        for line in &self.lines {
            line.validate()?;
            chars += line.edges.len() - 1;
            check_count("page text characters", chars, MAX_PAGE_TEXT_CHARS)?;
        }
        Ok(())
    }
}

impl Validate for PageBlock {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            PageBlock::Text {
                bounds,
                text,
                lines,
                size,
                size_chars,
                ..
            } => {
                bounds.validate()?;
                if text.is_empty() || text.trim() != text {
                    return Err(ValidationError::Invalid {
                        what: "page block text",
                        reason: "empty or with spaces at an end",
                    });
                }
                if !is_clean_copy_text(text) {
                    return Err(ValidationError::Invalid {
                        what: "page block text",
                        reason: "contains control or invisible formatting characters",
                    });
                }
                // Lines and sizes count only the letters that are not spaces.
                let letters = text.chars().filter(|c| *c != ' ').count();
                if *lines == 0 || *lines as usize > letters {
                    return Err(ValidationError::Invalid {
                        what: "page block lines",
                        reason: "none, or more than its letters",
                    });
                }
                check_text_size("page block size", *size)?;
                if *size_chars == 0 || *size_chars as usize > letters {
                    return Err(ValidationError::Invalid {
                        what: "page block size",
                        reason: "has no letters, or more than the block",
                    });
                }
                Ok(())
            }
            PageBlock::Image { bounds } => bounds.validate(),
        }
    }
}

impl Validate for TextLine {
    fn validate(&self) -> Result<(), ValidationError> {
        self.quad.validate()?;
        if self.text.is_empty() {
            return Err(ValidationError::Invalid {
                what: "text line",
                reason: "empty",
            });
        }
        if !is_clean_copy_text(&self.text) {
            return Err(ValidationError::Invalid {
                what: "text line",
                reason: "contains control or invisible formatting characters",
            });
        }
        if self.edges.len() != self.text.chars().count() + 1 {
            return Err(ValidationError::Invalid {
                what: "text line edges",
                reason: "not one more than the characters",
            });
        }
        let mut previous = 0.0;
        for &edge in &self.edges {
            check_coordinate("text line edge", edge)?;
            if edge < previous {
                return Err(ValidationError::Invalid {
                    what: "text line edges",
                    reason: "negative or decreasing",
                });
            }
            previous = edge;
        }
        Ok(())
    }
}

impl Validate for SearchHit {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.quads.is_empty() {
            return Err(ValidationError::Invalid {
                what: "search hit",
                reason: "no quads",
            });
        }
        check_count("search hit quads", self.quads.len(), MAX_QUADS_PER_HIT)?;
        self.quads.iter().try_for_each(Quad::validate)
    }
}

impl Validate for LayerEntry {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.index >= MAX_LAYERS {
            return Err(ValidationError::OutOfRange {
                what: "layer index",
            });
        }
        if self.name.chars().count() > MAX_LAYER_NAME_CHARS as usize {
            return Err(ValidationError::TooLong {
                what: "layer name",
                len: self.name.chars().count(),
                max: MAX_LAYER_NAME_CHARS as usize,
            });
        }
        if !is_clean_display_text(&self.name) {
            return Err(ValidationError::Invalid {
                what: "layer name",
                reason: "contains forbidden control or formatting characters",
            });
        }
        if self.depth > MAX_LAYER_DEPTH {
            return Err(ValidationError::OutOfRange {
                what: "layer depth",
            });
        }
        if self.kind == LayerEntryKind::Label && (self.visible || !self.locked) {
            return Err(ValidationError::Invalid {
                what: "layer label",
                reason: "label must be locked and not selected",
            });
        }
        Ok(())
    }
}

impl Validate for LayersResult {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("layers", self.entries.len(), MAX_LAYERS)?;
        for (pos, entry) in self.entries.iter().enumerate() {
            entry.validate()?;
            if entry.index as usize != pos {
                return Err(ValidationError::Invalid {
                    what: "layers",
                    reason: "entry index does not match position",
                });
            }
        }
        if self.unlisted_hidden_count > MAX_LAYER_OCG_INSPECT {
            return Err(ValidationError::OutOfRange {
                what: "unlisted hidden layer count",
            });
        }
        Ok(())
    }
}

impl Validate for ToggleLayerArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.index >= MAX_LAYERS {
            return Err(ValidationError::OutOfRange {
                what: "layer index",
            });
        }
        Ok(())
    }
}

impl Validate for OpenedDocument {
    fn validate(&self) -> Result<(), ValidationError> {
        check_pages(&self.pages)?;
        check_page_labels(self.page_labels.as_deref(), self.pages.len())?;
        if self.hidden_layer_count > MAX_LAYER_OCG_INSPECT {
            return Err(ValidationError::OutOfRange {
                what: "hidden layer count",
            });
        }
        self.security.validate()
    }
}

/// A document's pages: at least one, at most `MAX_PAGE_COUNT`, each a sane size.
fn check_pages(pages: &[PageSize]) -> Result<(), ValidationError> {
    if pages.is_empty() {
        return Err(ValidationError::Invalid {
            what: "document",
            reason: "has no pages",
        });
    }
    check_count("pages", pages.len(), MAX_PAGE_COUNT)?;
    pages.iter().try_for_each(PageSize::validate)
}

fn check_page_labels(labels: Option<&[String]>, page_count: usize) -> Result<(), ValidationError> {
    let Some(labels) = labels else {
        return Ok(());
    };
    if labels.len() != page_count {
        return Err(ValidationError::Invalid {
            what: "page_labels",
            reason: "label count does not match page count",
        });
    }
    for label in labels {
        if label.len() > MAX_PAGE_LABEL_BYTES || !is_clean_page_label(label) {
            return Err(ValidationError::Invalid {
                what: "page_labels",
                reason: "contains invalid or oversized label",
            });
        }
    }
    Ok(())
}

/// The labels a user gives pages (#1007): every one of them non-empty, free of the characters
/// that are cleaned out of a file's labels, and no longer than one of those.
fn check_new_page_labels(
    first: u32,
    count: u32,
    style: PageLabelStyle,
    prefix: &str,
    start: u32,
) -> Result<(), ValidationError> {
    if count == 0 || first.saturating_add(count) > MAX_PAGE_COUNT {
        return Err(ValidationError::OutOfRange {
            what: "pages to label",
        });
    }
    if start == 0 || start > MAX_PAGE_LABEL_START {
        return Err(ValidationError::OutOfRange {
            what: "first number of the labels",
        });
    }
    if !is_clean_page_label(prefix) {
        return Err(ValidationError::Invalid {
            what: "prefix of the labels",
            reason: "too long, or has characters a label cannot have",
        });
    }
    if style == PageLabelStyle::None && prefix.trim().is_empty() {
        return Err(ValidationError::Invalid {
            what: "prefix of the labels",
            reason: "a label without a number needs one",
        });
    }
    // Every label: a Roman number can be longer than the ones after it.
    let numbers = u64::from(start)..u64::from(start) + u64::from(count);
    for number in numbers {
        if page_label(style, prefix, number).len() > MAX_PAGE_LABEL_BYTES
            || (matches!(
                style,
                PageLabelStyle::LowerAlpha | PageLabelStyle::UpperAlpha
            ) && number > 26 * MAX_PAGE_LABEL_BYTES as u64)
        {
            return Err(ValidationError::Invalid {
                what: "labels",
                reason: "a label would be too long",
            });
        }
    }
    Ok(())
}

impl Validate for Raster {
    fn validate(&self) -> Result<(), ValidationError> {
        check_raster_size(self.width, self.height)?;
        let expected = self.width as usize * self.height as usize * 4;
        if self.pixels.len() != expected {
            return Err(ValidationError::Invalid {
                what: "raster",
                reason: "pixel buffer does not match width x height x 4",
            });
        }
        Ok(())
    }
}

/// Checks raster dimensions against [`MAX_RASTER_SIDE_PX`] and [`MAX_RASTER_PIXELS`].
pub fn check_raster_size(width: u32, height: u32) -> Result<(), ValidationError> {
    if width == 0 || height == 0 || width > MAX_RASTER_SIDE_PX || height > MAX_RASTER_SIDE_PX {
        return Err(ValidationError::OutOfRange {
            what: "raster size",
        });
    }
    if u64::from(width) * u64::from(height) > u64::from(MAX_RASTER_PIXELS) {
        return Err(ValidationError::OutOfRange {
            what: "raster area",
        });
    }
    Ok(())
}

impl Validate for WorkerError {
    fn validate(&self) -> Result<(), ValidationError> {
        // Only a request for a password has a key to give (ADR 0017).
        if self.password_key.is_some() && self.code != WorkerErrorCode::Encrypted {
            return Err(ValidationError::Invalid {
                what: "password key",
                reason: "only a request for a password has one",
            });
        }
        check_text("error detail", &self.detail, MAX_ERROR_MESSAGE_BYTES)
    }
}

impl Validate for WorkerResponse {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            WorkerResponse::Hello { worker_version, .. } => {
                check_text("worker version", worker_version, MAX_VERSION_BYTES as u32)
            }
            WorkerResponse::Opened { document, .. } => document.validate(),
            WorkerResponse::Rendered { raster, .. } => raster.validate(),
            WorkerResponse::Outline { outline, .. } => outline.validate(),
            WorkerResponse::Layers { layers, .. } => layers.validate(),
            WorkerResponse::PageLinks {
                page_index, links, ..
            } => {
                check_count("page links", links.len(), MAX_LINKS_PER_PAGE)?;
                for link in links {
                    if link.id.page_index != *page_index {
                        return Err(ValidationError::Invalid {
                            what: "page link",
                            reason: "id refers to another page",
                        });
                    }
                    link.validate()?;
                }
                Ok(())
            }
            WorkerResponse::PageAnnotations { annotations, .. } => {
                let mut total = annotations.len();
                let mut ids = HashSet::with_capacity(annotations.len());
                for annotation in annotations {
                    if annotation.id.0 == 0 || !ids.insert(annotation.id) {
                        return Err(ValidationError::Invalid {
                            what: "page annotations",
                            reason: "duplicate or zero annotation id",
                        });
                    }
                    total = total.saturating_add(annotation.replies.len());
                    check_count("page annotations", total, MAX_ANNOTATIONS_PER_PAGE)?;
                    for reply in &annotation.replies {
                        if !ids.insert(reply.id) {
                            return Err(ValidationError::Invalid {
                                what: "page annotations",
                                reason: "duplicate annotation or reply id",
                            });
                        }
                    }
                    annotation.validate()?;
                }
                check_count("page annotations", total, MAX_ANNOTATIONS_PER_PAGE)
            }
            WorkerResponse::PageFields {
                page_index, fields, ..
            } => {
                check_count("page fields", fields.len(), MAX_FIELDS_PER_PAGE)?;
                let mut ids = HashSet::new();
                for field in fields {
                    if !ids.insert(field.id) {
                        return Err(ValidationError::Invalid {
                            what: "page fields",
                            reason: "a field appears twice",
                        });
                    }
                    field.validate()?;
                }
                let _ = page_index;
                Ok(())
            }
            WorkerResponse::PageFieldProperties {
                page_index, result, ..
            } => {
                let _ = page_index;
                result.validate()
            }
            WorkerResponse::FieldDetection { result, .. } => result.validate(),
            WorkerResponse::PageText { text, .. } => text.validate(),
            WorkerResponse::Signatures { report, .. } => report.validate(),
            WorkerResponse::EmptySignatureFields { fields, .. } => {
                check_count(
                    "empty signature fields",
                    fields.len(),
                    MAX_EMPTY_SIGNATURE_FIELDS,
                )?;
                let mut seen = HashSet::with_capacity(fields.len());
                for field in fields {
                    field.validate()?;
                    if !seen.insert(field.field) {
                        return Err(ValidationError::Invalid {
                            what: "empty signature fields",
                            reason: "duplicate field number",
                        });
                    }
                }
                Ok(())
            }
            WorkerResponse::RedactionSummary { summary, .. } => summary.validate(),
            WorkerResponse::AccessibilityReport { report, .. } => report.validate(),
            WorkerResponse::AnnotationSummary { summary, .. } => summary.validate(),
            WorkerResponse::AnnotationExport { annotations, .. } => annotations.validate(),
            WorkerResponse::FormDataExport { data, .. } => data.validate(),
            WorkerResponse::PersonalDataMatches { matches, .. } => matches.validate(),
            WorkerResponse::TextBoxPrepared { model, .. } => model.validate(),
            WorkerResponse::TextBoxesPrepared { models, .. } => {
                if models.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "prepared text box models",
                        reason: "empty",
                    });
                }
                check_count(
                    "prepared text box models",
                    models.len(),
                    MAX_PREPARE_TEXT_BOXES as u32,
                )?;
                check_prepared_text_boxes_deferred(models)?;
                let mut total_response_bytes: usize = 0;
                for outcome in models {
                    if let PreparedTextBoxModel::Prepared(m) = outcome {
                        m.validate()?;
                        total_response_bytes = total_response_bytes.saturating_add(m.subset.len());
                    }
                }
                if total_response_bytes > MAX_PREPARE_TEXT_BOXES_RESPONSE_BYTES {
                    return Err(ValidationError::TooLong {
                        what: "prepared text box models total subset bytes",
                        len: total_response_bytes,
                        max: MAX_PREPARE_TEXT_BOXES_RESPONSE_BYTES,
                    });
                }
                Ok(())
            }
            WorkerResponse::FontInspected { faces, .. } => {
                if faces.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "inspected faces",
                        reason: "no faces in font",
                    });
                }
                check_count("inspected faces", faces.len(), 1000)?;
                faces.iter().try_for_each(InspectedFont::validate)
            }
            WorkerResponse::TextBox { info, .. } => info.validate(),
            WorkerResponse::StampImage {
                png, width, height, ..
            } => {
                if stamp_png_size(png)? != (*width, *height) {
                    return Err(ValidationError::Invalid {
                        what: "stamp picture",
                        reason: "is not the size it says",
                    });
                }
                Ok(())
            }
            WorkerResponse::Png { png, .. } => check_png(png),
            WorkerResponse::Jpeg { jpeg, .. } => check_jpeg(jpeg),
            WorkerResponse::PageSearched { hits, .. } => {
                check_count("search hits", hits.len(), MAX_SEARCH_HITS)?;
                hits.iter().try_for_each(SearchHit::validate)
            }
            WorkerResponse::Edited {
                pages, page_labels, ..
            } => {
                check_pages(pages)?;
                check_page_labels(page_labels.as_deref(), pages.len())
            }
            WorkerResponse::Saved { bytes, .. } => {
                if *bytes == 0 || *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "saved file size",
                    });
                }
                Ok(())
            }
            // The room for the signature is as large as the main process asked, and inside the
            // file, with something before it and after it: the rest of the dictionary.
            WorkerResponse::SignaturePrepared {
                bytes,
                contents_start,
                contents_end,
                ..
            } => {
                let room = 2 * u64::from(SIGNATURE_RESERVE_BYTES) + 2;
                if *bytes == 0
                    || *bytes > MAX_DOCUMENT_BYTES
                    || *contents_start == 0
                    || contents_end.checked_sub(*contents_start) != Some(room)
                    || *contents_end >= *bytes
                {
                    return Err(ValidationError::OutOfRange {
                        what: "room for the signature",
                    });
                }
                Ok(())
            }
            WorkerResponse::Compressed {
                bytes,
                before,
                images,
                changed,
                ..
            } => {
                for size in [bytes, before] {
                    if *size == 0 || *size > MAX_DOCUMENT_BYTES {
                        return Err(ValidationError::OutOfRange {
                            what: "compressed file size",
                        });
                    }
                }
                if *changed > *images || *images > MAX_IMAGES_PER_DOCUMENT {
                    return Err(ValidationError::OutOfRange {
                        what: "compressed picture count",
                    });
                }
                Ok(())
            }
            WorkerResponse::Searchable {
                bytes,
                added_pages,
                skipped,
                ..
            } => {
                if *bytes == 0 || *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "searchable file size",
                    });
                }
                if *added_pages > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "searchable added page count",
                    });
                }
                check_count("searchable skipped pages", skipped.len(), MAX_PAGE_COUNT)?;
                if usize::try_from(*added_pages)
                    .ok()
                    .and_then(|added| added.checked_add(skipped.len()))
                    .is_none_or(|total| total > MAX_PAGE_COUNT as usize)
                {
                    return Err(ValidationError::OutOfRange {
                        what: "searchable total page count",
                    });
                }
                for entry in skipped {
                    if entry.page_index >= MAX_PAGE_COUNT {
                        return Err(ValidationError::OutOfRange {
                            what: "searchable skipped page index",
                        });
                    }
                }
                Ok(())
            }
            WorkerResponse::ExifCleaned {
                bytes,
                pictures,
                cleaned,
                ..
            } => {
                if *bytes == 0 || *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "cleaned copy size",
                    });
                }
                if *cleaned > *pictures || *pictures > MAX_IMAGES_PER_DOCUMENT {
                    return Err(ValidationError::OutOfRange {
                        what: "cleaned picture count",
                    });
                }
                Ok(())
            }
            WorkerResponse::Sanitized { bytes, report, .. } => {
                if *bytes == 0 || *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "sanitized file size",
                    });
                }
                report.validate()
            }
            WorkerResponse::Created { bytes, pages, .. } => {
                if *bytes == 0 || *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "created file size",
                    });
                }
                if *pages == 0 || *pages > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "created page count",
                    });
                }
                Ok(())
            }
            WorkerResponse::Rebased { .. } => Ok(()),
            WorkerResponse::OcrLoaded { .. }
            | WorkerResponse::OcrChecked { .. }
            | WorkerResponse::OcrStopped { .. } => Ok(()),
            WorkerResponse::OcrPolled {
                finished, waiting, ..
            } => {
                check_count("recognised pages", finished.len(), MAX_OCR_RESULTS)?;
                if *waiting > MAX_OCR_QUEUE {
                    return Err(ValidationError::OutOfRange {
                        what: "pages waiting to be recognised",
                    });
                }
                for page in finished {
                    if page.page_index >= MAX_PAGE_COUNT {
                        return Err(ValidationError::OutOfRange { what: "page index" });
                    }
                    if matches!(page.outcome, OcrOutcome::Recognised { chars } if chars > MAX_PAGE_TEXT_CHARS)
                    {
                        return Err(ValidationError::OutOfRange {
                            what: "recognised characters",
                        });
                    }
                }
                Ok(())
            }
            WorkerResponse::Source {
                bytes,
                pages,
                security,
                text_boxes,
                ..
            } => {
                check_count("source file bytes", bytes.len(), MAX_SOURCE_BYTES as u32)?;
                if *pages == 0 || *pages > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "source page count",
                    });
                }
                security.validate()?;
                check_count("source text boxes", text_boxes.len(), MAX_SOURCE_TEXT_BOXES)?;
                for text_box in text_boxes {
                    text_box.validate()?;
                    if text_box.page >= *pages {
                        return Err(ValidationError::OutOfRange {
                            what: "source text box page",
                        });
                    }
                }
                Ok(())
            }
            WorkerResponse::Attachments { attachments, .. } => {
                check_count("attachments", attachments.len(), MAX_ATTACHMENTS)?;
                let mut ids = HashSet::new();
                for attachment in attachments {
                    if !ids.insert(attachment.id) {
                        return Err(ValidationError::Invalid {
                            what: "attachments",
                            reason: "an attachment appears twice",
                        });
                    }
                    attachment.validate()?;
                }
                Ok(())
            }
            WorkerResponse::AttachmentWritten { bytes, .. } => {
                if *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "attachment bytes written",
                    });
                }
                Ok(())
            }
            WorkerResponse::DocumentProperties { properties, .. } => properties.validate(),
            WorkerResponse::DocumentFonts { fonts, .. } => fonts.validate(),
            WorkerResponse::RecognisedWords { result, .. } => result.validate(),
            WorkerResponse::EditableLines { result, .. } => result.validate(),
            WorkerResponse::EditableLineChecked { check, .. } => check.validate(),
            WorkerResponse::OcrPageText { text, .. } => {
                if let Some(text) = text {
                    if !text.recognised {
                        return Err(ValidationError::Invalid {
                            what: "OCR page text",
                            reason: "not marked as recognised",
                        });
                    }
                    text.validate()?;
                    check_ocr_edit_lines(&text.lines)?;
                }
                Ok(())
            }
            WorkerResponse::MergeSourceAdded {
                pages,
                outline_items,
                outline_max_depth,
                text_boxes,
                ..
            } => {
                if *pages == 0 || *pages > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "merge source page count",
                    });
                }
                if *outline_items > MAX_OUTLINE_ITEMS {
                    return Err(ValidationError::OutOfRange {
                        what: "merge source outline items",
                    });
                }
                if *outline_max_depth > MAX_OUTLINE_DEPTH {
                    return Err(ValidationError::OutOfRange {
                        what: "merge source outline depth",
                    });
                }
                check_count(
                    "merge source text boxes",
                    text_boxes.len(),
                    MAX_SOURCE_TEXT_BOXES,
                )?;
                for text_box in text_boxes {
                    text_box.validate()?;
                    if text_box.page >= *pages {
                        return Err(ValidationError::OutOfRange {
                            what: "merge source text box page",
                        });
                    }
                }
                Ok(())
            }
            WorkerResponse::MergeSourceRemoved { .. } => Ok(()),
            WorkerResponse::MergeAppended { pages, .. } => {
                if *pages == 0 || *pages > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "merged page count",
                    });
                }
                Ok(())
            }
            WorkerResponse::MergeWritten { bytes, pages, .. } => {
                if *bytes == 0 || *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "merged file size",
                    });
                }
                if *pages == 0 || *pages > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "merged page count",
                    });
                }
                Ok(())
            }
            WorkerResponse::ScanPageAdded {
                pdf_bytes,
                width_pt,
                height_pt,
                thumbnail_png,
                thumbnail_width,
                thumbnail_height,
                ..
            } => {
                if pdf_bytes.is_empty() || pdf_bytes.len() > MAX_SCAN_PAGE_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned page pdf size",
                    });
                }
                if !pdf_bytes.starts_with(b"%PDF-") {
                    return Err(ValidationError::Invalid {
                        what: "scanned page pdf",
                        reason: "missing PDF header",
                    });
                }
                PageSize {
                    width_pt: *width_pt,
                    height_pt: *height_pt,
                }
                .validate()?;
                if thumbnail_png.is_empty() || thumbnail_png.len() > MAX_SCAN_THUMBNAIL_PNG_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned page thumbnail size",
                    });
                }
                let (png_w, png_h) = stamp_png_size(thumbnail_png)?;
                if png_w == 0
                    || png_h == 0
                    || png_w > MAX_SCAN_THUMBNAIL_SIDE_PX
                    || png_h > MAX_SCAN_THUMBNAIL_SIDE_PX
                    || png_w != *thumbnail_width
                    || png_h != *thumbnail_height
                {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned page thumbnail dimensions",
                    });
                }
                Ok(())
            }
            WorkerResponse::ScanPageAppended { pages, .. } => {
                if *pages == 0 || *pages as usize > MAX_SCAN_PAGES {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned page count",
                    });
                }
                Ok(())
            }
            WorkerResponse::ScanPdfWritten { bytes, pages, .. } => {
                if *bytes == 0 || *bytes > MAX_DOCUMENT_BYTES {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned file size",
                    });
                }
                if *pages == 0 || *pages as usize > MAX_SCAN_PAGES {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned page count",
                    });
                }
                Ok(())
            }
            WorkerResponse::ScanSourceBuilt { bytes, pages, .. } => {
                if bytes.is_empty() || !bytes.starts_with(b"%PDF-") {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned source pdf",
                    });
                }
                check_count("scanned source bytes", bytes.len(), MAX_SOURCE_BYTES as u32)?;
                if *pages == 0 || *pages as usize > MAX_SCAN_PAGES {
                    return Err(ValidationError::OutOfRange {
                        what: "scanned page count",
                    });
                }
                Ok(())
            }
            WorkerResponse::XfdfParsed { outcome, .. } => outcome.validate(),
            WorkerResponse::FormDataParsed { outcome, .. } => outcome.validate(),
            WorkerResponse::PageBlocks {
                source,
                blocks,
                truncated,
                ..
            } => {
                check_count("page blocks", blocks.len(), MAX_PAGE_BLOCKS)?;
                match source {
                    PageBlockSource::Text => {}
                    // What OCR read is text: the page's picture is not one of its blocks.
                    PageBlockSource::Recognised => {
                        if blocks
                            .iter()
                            .any(|block| matches!(block, PageBlock::Image { .. }))
                        {
                            return Err(ValidationError::Invalid {
                                what: "page blocks",
                                reason: "a picture among the text recognised in a scan",
                            });
                        }
                    }
                    PageBlockSource::Scan => {
                        if !blocks.is_empty() || *truncated {
                            return Err(ValidationError::Invalid {
                                what: "page blocks",
                                reason: "blocks for a scan with nothing recognised",
                            });
                        }
                    }
                }
                let mut chars = 0usize;
                for block in blocks {
                    block.validate()?;
                    if let PageBlock::Text { text, .. } = block {
                        chars += text.chars().count();
                        check_count("page block characters", chars, MAX_PAGE_TEXT_CHARS)?;
                    }
                }
                Ok(())
            }
            WorkerResponse::Error { error, .. } => error.validate(),
        }
    }
}

impl Validate for crate::types::MergeUnlockArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if let Some(ref password) = self.password {
            check_password(password)?;
        }
        Ok(())
    }
}

impl Validate for crate::types::MergeRemoveArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for crate::types::ScanStartArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.device_id.is_empty()
            || self.device_id.len() > MAX_SCAN_DEVICE_ID_BYTES
            || self.device_id.contains('\0')
            || self.device_id.chars().any(char::is_control)
        {
            return Err(ValidationError::Invalid {
                what: "scanner device id",
                reason: "must be non-empty and contain no control characters",
            });
        }
        if !(MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&self.dpi) {
            return Err(ValidationError::OutOfRange { what: "scan dpi" });
        }
        Ok(())
    }
}

impl Validate for crate::types::ScanPageRemoveArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for crate::types::ScanPageRotateArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for crate::types::ScanPageMoveArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.to_index as usize >= MAX_SCAN_PAGES {
            return Err(ValidationError::OutOfRange {
                what: "scanned page destination index",
            });
        }
        Ok(())
    }
}

impl Validate for crate::types::MergeRunArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.sources.len() < 2 || self.sources.len() > MAX_MERGE_SOURCES {
            return Err(ValidationError::OutOfRange {
                what: "merge sources",
            });
        }
        let mut seen = HashSet::with_capacity(self.sources.len());
        for item in &self.sources {
            if !seen.insert(item.source) {
                return Err(ValidationError::Invalid {
                    what: "merge sources",
                    reason: "a source appears twice",
                });
            }
            if self.include_source_bookmark {
                check_text("bookmark title", &item.title, MAX_TEXT_BYTES)?;
                check_clean("bookmark title", &item.title)?;
                if item.title.trim().is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "bookmark title",
                        reason: "is blank",
                    });
                }
            } else {
                check_text("bookmark title", &item.title, MAX_TEXT_BYTES)?;
            }
        }
        Ok(())
    }
}

impl Validate for crate::types::RecognisedWord {
    fn validate(&self) -> Result<(), ValidationError> {
        self.rect.validate()?;
        self.quad.validate()?;
        check_recognised_word_text("recognised word", &self.text)
    }
}

impl Validate for crate::types::RecognisedWordsPage {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            crate::types::RecognisedWordsPage::Usable { words } => {
                check_count(
                    "recognised words",
                    words.len(),
                    MAX_RECOGNISED_WORDS_PER_PAGE,
                )?;
                let mut ids = HashSet::new();
                for word in words {
                    if !ids.insert(word.id) {
                        return Err(ValidationError::Invalid {
                            what: "recognised words",
                            reason: "a word id appears twice",
                        });
                    }
                    word.validate()?;
                }
                Ok(())
            }
            crate::types::RecognisedWordsPage::Unusable { .. } => Ok(()),
        }
    }
}

fn check_property_text(what: &'static str, text: &str) -> Result<(), ValidationError> {
    check_text(what, text, MAX_PROPERTY_TEXT_BYTES as u32)?;
    check_clean(what, text)?;
    Ok(())
}

impl Validate for crate::types::EditableLineFont {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text("line font name", &self.name, MAX_FONT_NAME_BYTES as u32)?;
        check_clean("line font name", &self.name)
    }
}

/// A size of text in points: finite, more than nothing, at most a page's side.
fn check_text_size(what: &'static str, size: f32) -> Result<(), ValidationError> {
    if !size.is_finite() {
        return Err(ValidationError::NotFinite { what });
    }
    if size <= 0.0 || size > MAX_PAGE_SIDE_PT {
        return Err(ValidationError::OutOfRange { what });
    }
    Ok(())
}

/// A length along a line in points: finite, not negative, at most a page's side.
fn check_line_length(what: &'static str, length: f32) -> Result<(), ValidationError> {
    if !length.is_finite() {
        return Err(ValidationError::NotFinite { what });
    }
    if !(0.0..=MAX_PAGE_SIDE_PT).contains(&length) {
        return Err(ValidationError::OutOfRange { what });
    }
    Ok(())
}

impl Validate for crate::types::EditableLine {
    fn validate(&self) -> Result<(), ValidationError> {
        self.rect.validate()?;
        self.quad.validate()?;
        check_editable_line_text("editable line", &self.text)?;
        check_text_size("editable line size", self.size)?;
        check_line_length("editable line room", self.room)?;
        self.font.validate()
    }
}

impl Validate for crate::types::EditableLinesPage {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            crate::types::EditableLinesPage::Usable { lines, .. } => {
                check_count("editable lines", lines.len(), MAX_EDITABLE_LINES_PER_PAGE)?;
                let mut ids = HashSet::new();
                for line in lines {
                    if !ids.insert(line.id) {
                        return Err(ValidationError::Invalid {
                            what: "editable lines",
                            reason: "a line id appears twice",
                        });
                    }
                    line.validate()?;
                }
                Ok(())
            }
            crate::types::EditableLinesPage::Unusable { .. } => Ok(()),
        }
    }
}

impl Validate for crate::worker::EditableLineCheck {
    fn validate(&self) -> Result<(), ValidationError> {
        self.font.validate()?;
        check_text_size("editable line size", self.size)?;
        if let Some(width) = self.width {
            check_line_length("new line width", width)?;
        }
        if self.original != self.width.is_some() {
            return Err(ValidationError::Invalid {
                what: "editable line check",
                reason: "a width comes with the line's own font, and only with it",
            });
        }
        Ok(())
    }
}

impl Validate for crate::types::PrepareTextLineArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_annotated_page(self.page)?;
        check_editable_line_text("expected line text", &self.expected)?;
        check_editable_line_text("new line text", &self.text)
    }
}

impl Validate for crate::types::PreparedTextLine {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text(
            "line font name",
            &self.font_name,
            MAX_FONT_NAME_BYTES as u32,
        )?;
        check_clean("line font name", &self.font_name)?;
        check_line_length("new line width", self.width)
    }
}

impl Validate for PdfDate {
    fn validate(&self) -> Result<(), ValidationError> {
        if !(1000..=9999).contains(&self.year) {
            return Err(ValidationError::OutOfRange {
                what: "pdf date year",
            });
        }
        if !(1..=12).contains(&self.month) {
            return Err(ValidationError::OutOfRange {
                what: "pdf date month",
            });
        }
        if !(1..=31).contains(&self.day) {
            return Err(ValidationError::OutOfRange {
                what: "pdf date day",
            });
        }
        if self.hour > 23 {
            return Err(ValidationError::OutOfRange {
                what: "pdf date hour",
            });
        }
        if self.minute > 59 {
            return Err(ValidationError::OutOfRange {
                what: "pdf date minute",
            });
        }
        if self.second > 59 {
            return Err(ValidationError::OutOfRange {
                what: "pdf date second",
            });
        }
        if self
            .tz_offset_minutes
            .is_some_and(|offset| !(-1440..=1440).contains(&offset))
        {
            return Err(ValidationError::OutOfRange {
                what: "pdf date timezone offset",
            });
        }
        Ok(())
    }
}

impl Validate for WorkerDocumentProperties {
    fn validate(&self) -> Result<(), ValidationError> {
        if let Some(format) = &self.format {
            check_property_text("format", format)?;
        }
        if let Some(title) = &self.title {
            check_property_text("title", title)?;
        }
        if let Some(author) = &self.author {
            check_property_text("author", author)?;
        }
        if let Some(subject) = &self.subject {
            check_property_text("subject", subject)?;
        }
        if let Some(keywords) = &self.keywords {
            check_property_text("keywords", keywords)?;
        }
        if let Some(creator) = &self.creator {
            check_property_text("creator", creator)?;
        }
        if let Some(producer) = &self.producer {
            check_property_text("producer", producer)?;
        }
        if let Some(enc) = &self.encryption_method {
            check_property_text("encryption method", enc)?;
        }
        if let Some(date) = &self.creation_date {
            date.validate()?;
        }
        if let Some(date) = &self.mod_date {
            date.validate()?;
        }
        check_count(
            "attachment count",
            self.attachment_count as usize,
            MAX_ATTACHMENTS,
        )?;
        Ok(())
    }
}

impl Validate for DocumentProperties {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text("display name", &self.display_name, MAX_DISPLAY_NAME_BYTES)?;
        check_clean("display name", &self.display_name)?;
        if self.page_count == 0 || self.page_count > MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "document properties page count",
            });
        }
        check_count("page sizes", self.page_sizes.len(), MAX_PAGE_COUNT)?;
        self.page_sizes.iter().try_for_each(PageSize::validate)?;
        if let Some(format) = &self.format {
            check_property_text("format", format)?;
        }
        if let Some(title) = &self.title {
            check_property_text("title", title)?;
        }
        if let Some(author) = &self.author {
            check_property_text("author", author)?;
        }
        if let Some(subject) = &self.subject {
            check_property_text("subject", subject)?;
        }
        if let Some(keywords) = &self.keywords {
            check_property_text("keywords", keywords)?;
        }
        if let Some(creator) = &self.creator {
            check_property_text("creator", creator)?;
        }
        if let Some(producer) = &self.producer {
            check_property_text("producer", producer)?;
        }
        if let Some(enc) = &self.encryption_method {
            check_property_text("encryption method", enc)?;
        }
        if let Some(date) = &self.creation_date {
            date.validate()?;
        }
        if let Some(date) = &self.mod_date {
            date.validate()?;
        }
        self.security.validate()?;
        check_count(
            "attachment count",
            self.attachment_count as usize,
            MAX_ATTACHMENTS,
        )?;
        Ok(())
    }
}

impl Validate for DocumentFontEntry {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.name.is_empty() {
            return Err(ValidationError::Invalid {
                what: "font name",
                reason: "empty",
            });
        }
        check_property_text("font name", &self.name)?;
        check_property_text("font subtype", &self.subtype)?;
        Ok(())
    }
}

impl Validate for DocumentFonts {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("document fonts", self.fonts.len(), MAX_FONT_ENTRIES)?;
        self.fonts.iter().try_for_each(DocumentFontEntry::validate)
    }
}

/// Longest time text of a signature: "2026-09-24 12:00:00 UTC+08:00" is 30 bytes.
const MAX_SIGNATURE_TIME_BYTES: u32 = 40;

impl Validate for SignatureInfo {
    fn validate(&self) -> Result<(), ValidationError> {
        let holds = matches!(
            self.status,
            SignatureStatus::Valid | SignatureStatus::ChangedAfterSigning
        );
        if self.reason.is_some() != (self.status == SignatureStatus::Unverifiable) {
            return Err(ValidationError::Invalid {
                what: "signature",
                reason: "has a reason only when it could not be verified",
            });
        }
        // Who signed and whether to trust them are only known of a signature that holds.
        if !holds && (self.signer.is_some() || self.signer_trusted) {
            return Err(ValidationError::Invalid {
                what: "signature",
                reason: "names a signer though it does not hold",
            });
        }
        for (what, text, max) in [
            (
                "signature field name",
                &self.field_name,
                MAX_SIGNATURE_TEXT_BYTES,
            ),
            ("signer", &self.signer, MAX_SIGNATURE_TEXT_BYTES),
            ("signing time", &self.claimed_time, MAX_SIGNATURE_TIME_BYTES),
        ] {
            if let Some(text) = text {
                check_text(what, text, max)?;
                check_clean(what, text)?;
            }
        }
        Ok(())
    }
}

impl Validate for SignatureReport {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("signatures", self.signatures.len(), MAX_SIGNATURES)?;
        self.signatures.iter().try_for_each(SignatureInfo::validate)
    }
}

impl Validate for EmptySignatureField {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.field == 0 {
            return Err(ValidationError::OutOfRange {
                what: "signature field",
            });
        }
        if self.page_index >= MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "signature field page",
            });
        }
        check_text("signature field name", &self.name, MAX_SIGNATURE_TEXT_BYTES)?;
        check_clean("signature field name", &self.name)?;
        Ok(())
    }
}

impl Validate for RenderPageArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_scale(self.scale)?;
        if self.without_annotations && self.region.is_none() {
            return Err(ValidationError::Invalid {
                what: "render page",
                reason: "withoutAnnotations requires a region",
            });
        }
        self.region.as_ref().map_or(Ok(()), Validate::validate)
    }
}

/// Within the raster limits, and within the largest page raster a region is drawn from. Whether
/// it lies within its page is `raster::check_region`.
impl Validate for RasterRegion {
    fn validate(&self) -> Result<(), ValidationError> {
        check_raster_size(self.width, self.height)?;
        let right = u64::from(self.x) + u64::from(self.width);
        let bottom = u64::from(self.y) + u64::from(self.height);
        if right.max(bottom) > u64::from(MAX_REGION_PAGE_SIDE_PX) {
            return Err(ValidationError::OutOfRange {
                what: "raster region",
            });
        }
        Ok(())
    }
}

/// Checks a render scale against [`MIN_RENDER_SCALE`] and [`MAX_RENDER_SCALE`].
pub fn check_scale(scale: f32) -> Result<(), ValidationError> {
    if !scale.is_finite() {
        return Err(ValidationError::NotFinite {
            what: "render scale",
        });
    }
    if !(MIN_RENDER_SCALE..=MAX_RENDER_SCALE).contains(&scale) {
        return Err(ValidationError::OutOfRange {
            what: "render scale",
        });
    }
    Ok(())
}

impl Validate for SearchArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.query.is_empty() {
            return Err(ValidationError::Invalid {
                what: "search query",
                reason: "empty",
            });
        }
        check_text("search query", &self.query, MAX_QUERY_BYTES)
    }
}

impl Validate for UnlockArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_password(&self.password)
    }
}

/// A password a copy is encrypted with (B2-15): not empty, no NUL, at most 127 bytes.
fn check_new_password(password: &Password) -> Result<(), ValidationError> {
    check_password(password)?;
    check_text("password", password.as_str(), MAX_NEW_PASSWORD_BYTES)
}

impl Validate for EncryptArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_encryption(
            self.open_password.as_ref(),
            self.permissions_password.as_ref(),
            self.restrictions,
        )
    }
}

impl Validate for DecryptArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_password(&self.password)
    }
}

impl Validate for Watermark {
    fn validate(&self) -> Result<(), ValidationError> {
        if !(MIN_WATERMARK_OPACITY..=100).contains(&self.opacity) {
            return Err(ValidationError::OutOfRange {
                what: "watermark opacity",
            });
        }
        match &self.content {
            WatermarkContent::Text { text, size, .. } => {
                check_coordinate("watermark size", *size)?;
                if !(MIN_WATERMARK_SIZE_PT..=MAX_WATERMARK_SIZE_PT).contains(size) {
                    return Err(ValidationError::OutOfRange {
                        what: "watermark size",
                    });
                }
                let chars = text.chars().count();
                if text.trim().is_empty() || chars > MAX_WATERMARK_CHARS {
                    return Err(ValidationError::Invalid {
                        what: "watermark words",
                        reason: "empty or too long",
                    });
                }
                // One line of plain words: no line breaks, controls or invisible formatting.
                if !is_clean_display_text(text) || text.contains(['\n', '\r']) {
                    return Err(ValidationError::Invalid {
                        what: "watermark words",
                        reason: "not one line of plain words",
                    });
                }
            }
            WatermarkContent::Picture { width_pt } => {
                check_coordinate("watermark width", *width_pt)?;
                if !(MIN_WATERMARK_WIDTH_PT..=MAX_WATERMARK_WIDTH_PT).contains(width_pt) {
                    return Err(ValidationError::OutOfRange {
                        what: "watermark width",
                    });
                }
            }
        }
        Ok(())
    }
}

fn check_page_mark_part(
    what: &'static str,
    text: &str,
    max_chars: usize,
) -> Result<(), ValidationError> {
    if text.chars().count() > max_chars {
        return Err(ValidationError::Invalid {
            what,
            reason: "too long",
        });
    }
    if text
        .chars()
        .any(|c| c.is_control() || is_invisible_format(c))
    {
        return Err(ValidationError::Invalid {
            what,
            reason: "not plain text",
        });
    }
    Ok(())
}

fn validate_page_marks_common<F>(
    font_size: f32,
    margin_pt: f32,
    pages: &PageMarkPages,
    bates: Option<&crate::types::BatesMark>,
    header_footer: Option<&crate::types::HeaderFooterMarks>,
    page_number: Option<(PageMarkPosition, F)>,
) -> Result<(), ValidationError>
where
    F: FnOnce() -> Result<(), ValidationError>,
{
    check_coordinate("page marks font size", font_size)?;
    if !(MIN_PAGE_MARK_SIZE_PT..=MAX_PAGE_MARK_SIZE_PT).contains(&font_size) {
        return Err(ValidationError::OutOfRange {
            what: "page marks font size",
        });
    }
    check_coordinate("page marks margin", margin_pt)?;
    if !(MIN_PAGE_MARK_MARGIN_PT..=MAX_PAGE_MARK_MARGIN_PT).contains(&margin_pt) {
        return Err(ValidationError::OutOfRange {
            what: "page marks margin",
        });
    }

    match pages {
        PageMarkPages::All | PageMarkPages::AllButFirst => {}
        PageMarkPages::Custom { pages } => {
            if pages.is_empty() || pages.len() > MAX_PAGE_MARK_PAGES {
                return Err(ValidationError::Invalid {
                    what: "page marks pages",
                    reason: "empty or too many pages",
                });
            }
            if !pages.windows(2).all(|w| w[0] < w[1]) {
                return Err(ValidationError::Invalid {
                    what: "page marks pages",
                    reason: "pages not strictly ascending",
                });
            }
        }
    }

    let mut positions = HashSet::new();
    let mut has_any_mark = false;

    if let Some((pos, check_format)) = page_number {
        has_any_mark = true;
        if !positions.insert(pos) {
            return Err(ValidationError::Invalid {
                what: "page marks position",
                reason: "duplicate mark position",
            });
        }
        check_format()?;
    }

    if let Some(bates) = bates {
        has_any_mark = true;
        if !positions.insert(bates.position) {
            return Err(ValidationError::Invalid {
                what: "page marks position",
                reason: "duplicate mark position",
            });
        }
        if !(MIN_BATES_DIGITS..=MAX_BATES_DIGITS).contains(&bates.digits) {
            return Err(ValidationError::OutOfRange {
                what: "bates digits",
            });
        }
        // Spaces are kept as typed ("ABC 000001"); what is not seen is not.
        check_page_mark_part("bates prefix", &bates.prefix, MAX_BATES_PREFIX_CHARS)?;
        let max_val = 10u64.pow(bates.digits as u32);
        if bates.start >= max_val {
            return Err(ValidationError::OutOfRange {
                what: "bates start number",
            });
        }
        if let PageMarkPages::Custom { pages } = pages {
            let count = pages.len() as u64;
            if count > 0
                && bates
                    .start
                    .checked_add(count - 1)
                    .is_none_or(|end| end >= max_val)
            {
                return Err(ValidationError::OutOfRange {
                    what: "bates number overflow",
                });
            }
        }
    }

    if let Some(hf) = header_footer {
        let slots = [
            (&hf.header_left, PageMarkPosition::TopLeft),
            (&hf.header_center, PageMarkPosition::TopCenter),
            (&hf.header_right, PageMarkPosition::TopRight),
            (&hf.footer_left, PageMarkPosition::BottomLeft),
            (&hf.footer_center, PageMarkPosition::BottomCenter),
            (&hf.footer_right, PageMarkPosition::BottomRight),
        ];
        for (slot, pos) in slots {
            if let Some(text) = slot {
                let chars = text.chars().count();
                if text.trim().is_empty() || chars > MAX_PAGE_MARK_CHARS {
                    return Err(ValidationError::Invalid {
                        what: "header or footer text",
                        reason: "empty or too long",
                    });
                }
                if !is_clean_display_text(text) || text.contains(['\n', '\r']) {
                    return Err(ValidationError::Invalid {
                        what: "header or footer text",
                        reason: "not one line of plain words",
                    });
                }
                has_any_mark = true;
                if !positions.insert(pos) {
                    return Err(ValidationError::Invalid {
                        what: "page marks position",
                        reason: "duplicate mark position",
                    });
                }
            }
        }
    }

    if !has_any_mark {
        return Err(ValidationError::Invalid {
            what: "page marks",
            reason: "no marks specified",
        });
    }

    Ok(())
}

impl Validate for PageMarks {
    fn validate(&self) -> Result<(), ValidationError> {
        let page_number = self.page_number.as_ref().map(|pn| {
            (pn.position, || {
                if let PageNumberFormat::Custom { prefix, suffix } = &pn.format {
                    check_page_mark_part("page number custom format", prefix, MAX_PAGE_MARK_CHARS)?;
                    check_page_mark_part("page number custom format", suffix, MAX_PAGE_MARK_CHARS)?;
                }
                Ok(())
            })
        });
        validate_page_marks_common(
            self.font_size,
            self.margin_pt,
            &self.pages,
            self.bates.as_ref(),
            self.header_footer.as_ref(),
            page_number,
        )
    }
}

impl Validate for WorkerPageMarks {
    fn validate(&self) -> Result<(), ValidationError> {
        let pages: PageMarkPages = self.pages.clone().into();
        let bates = self.bates.clone().map(crate::types::BatesMark::from);
        let page_number = self.page_number.as_ref().map(|pn| {
            (pn.position, || match &pn.format {
                WorkerPageNumberFormat::Number => Ok(()),
                WorkerPageNumberFormat::Page { before, after } => {
                    check_page_mark_part("page number format", before, MAX_PAGE_NUMBER_PART_CHARS)?;
                    check_page_mark_part("page number format", after, MAX_PAGE_NUMBER_PART_CHARS)
                }
                WorkerPageNumberFormat::PageOfTotal {
                    before,
                    middle,
                    after,
                } => {
                    check_page_mark_part("page number format", before, MAX_PAGE_NUMBER_PART_CHARS)?;
                    check_page_mark_part("page number format", middle, MAX_PAGE_NUMBER_PART_CHARS)?;
                    check_page_mark_part("page number format", after, MAX_PAGE_NUMBER_PART_CHARS)
                }
                WorkerPageNumberFormat::Custom { prefix, suffix } => {
                    check_page_mark_part("page number custom format", prefix, MAX_PAGE_MARK_CHARS)?;
                    check_page_mark_part("page number custom format", suffix, MAX_PAGE_MARK_CHARS)
                }
            })
        });
        validate_page_marks_common(
            self.font_size,
            self.margin_pt,
            &pages,
            bates.as_ref(),
            self.header_footer.as_ref(),
            page_number,
        )
    }
}

impl Validate for PageMarksCopyArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        self.marks.validate()
    }
}

impl Validate for BatchArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        match &self.operation {
            BatchOperation::RemoveMetadata | BatchOperation::RemoveExif => Ok(()),
            BatchOperation::Encrypt {
                open_password,
                permissions_password,
                restrictions,
            } => check_encryption(
                open_password.as_ref(),
                permissions_password.as_ref(),
                *restrictions,
            ),
            BatchOperation::Watermark { watermark } => watermark.validate(),
            BatchOperation::CompressImages { max_side, .. } => check_compress_side(*max_side),
            BatchOperation::Sanitize { options } => options.validate(),
            BatchOperation::PageMarks { marks } => marks.validate(),
            BatchOperation::SearchableCopy { language } => {
                if let Some(code) = language
                    && !is_language_name(code)
                {
                    return Err(ValidationError::Invalid {
                        what: "OCR language",
                        reason: "not the code of a language",
                    });
                }
                Ok(())
            }
        }
    }
}

/// The rules of an encrypted copy (B2-15), one file or a batch of them (B3-04).
fn check_encryption(
    open_password: Option<&Password>,
    permissions_password: Option<&Password>,
    restrictions: Restrictions,
) -> Result<(), ValidationError> {
    for password in [open_password, permissions_password].into_iter().flatten() {
        check_new_password(password)?;
    }
    if open_password.is_none() && !restrictions.any() {
        return Err(ValidationError::Invalid {
            what: "encryption",
            reason: "nothing is asked for: no open password and no restriction",
        });
    }
    if restrictions.any() && permissions_password.is_none() {
        return Err(ValidationError::Invalid {
            what: "encryption",
            reason: "a restriction needs a permissions password to lift it",
        });
    }
    // Whoever knows the open password would have the permissions password's rights too.
    if open_password.is_some() && open_password == permissions_password {
        return Err(ValidationError::Invalid {
            what: "encryption",
            reason: "the permissions password is the open password",
        });
    }
    Ok(())
}

impl Validate for CompressArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_compress_side(self.max_side)
    }
}

impl Validate for SearchableCopyArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for SanitizeOptions {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for SanitizeReport {
    fn validate(&self) -> Result<(), ValidationError> {
        for (count, what) in [
            (self.actions, "removed actions"),
            (self.links, "removed links"),
            (self.attachments, "removed attachments"),
            (self.form_scripts, "removed form scripts"),
            (self.xfa, "removed xfa"),
            (self.rich_media, "removed rich media"),
            (self.hidden_data, "removed hidden data"),
            (self.annotations, "removed annotations"),
        ] {
            if count > MAX_SANITIZED_ITEMS {
                return Err(ValidationError::OutOfRange { what });
            }
        }
        Ok(())
    }
}

impl Validate for SanitizeArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        self.options.validate()
    }
}

impl Validate for SanitizeResult {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.bytes == 0 || self.bytes > MAX_DOCUMENT_BYTES {
            return Err(ValidationError::OutOfRange {
                what: "sanitized file size",
            });
        }
        self.report.validate()
    }
}

/// How long a picture's longer side may stay (B3-01), for one document or a batch (B3-19).
fn check_compress_side(max_side: Option<u32>) -> Result<(), ValidationError> {
    if let Some(side) = max_side
        && !(MIN_COMPRESS_SIDE_PX..=MAX_COMPRESS_SIDE_PX).contains(&side)
    {
        return Err(ValidationError::OutOfRange {
            what: "picture side limit",
        });
    }
    Ok(())
}

impl Validate for UnlockSourceArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_password(&self.password)
    }
}

impl Validate for UndoArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        self.password.as_ref().map_or(Ok(()), check_password)
    }
}

/// A password the user typed: some, no NUL (MuPDF takes it as a C string), bounded.
fn check_password(password: &Password) -> Result<(), ValidationError> {
    let password = password.as_str();
    if password.is_empty() {
        return Err(ValidationError::Invalid {
            what: "password",
            reason: "empty",
        });
    }
    // MuPDF takes the password as a C string.
    if password.contains(' ') {
        return Err(ValidationError::Invalid {
            what: "password",
            reason: "contains a NUL character",
        });
    }
    check_text("password", password, MAX_PASSWORD_BYTES)
}

/// The first bytes of every PNG file.
pub const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// An exported page: a PNG file of at most `MAX_PNG_BYTES`.
fn check_png(png: &[u8]) -> Result<(), ValidationError> {
    check_count("PNG bytes", png.len(), MAX_PNG_BYTES as u32)?;
    if !png.starts_with(&PNG_SIGNATURE) {
        return Err(ValidationError::Invalid {
            what: "PNG",
            reason: "does not start with the PNG signature",
        });
    }
    Ok(())
}

/// The picture of a stamp (B2-08): a PNG file of at most `MAX_STAMP_PNG_BYTES`, its first chunk
/// the header, of a size from 1 x 1 up to `MAX_STAMP_SIDE_PX` on each side. Returns that size,
/// as the header says it. Nothing of the picture is decoded.
pub fn stamp_png_size(png: &[u8]) -> Result<(u32, u32), ValidationError> {
    check_count("stamp PNG bytes", png.len(), MAX_STAMP_PNG_BYTES as u32)?;
    // The signature, then the header chunk: 13 bytes of data, named IHDR, the size first.
    let header = png.get(8..24).filter(|_| png.starts_with(&PNG_SIGNATURE));
    let Some(header) =
        header.filter(|header| header[..4] == [0, 0, 0, 13] && &header[4..8] == b"IHDR")
    else {
        return Err(ValidationError::Invalid {
            what: "stamp PNG",
            reason: "does not start with the PNG signature and header",
        });
    };
    let side = |bytes: &[u8]| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let (width, height) = (side(&header[8..12]), side(&header[12..16]));
    for side in [width, height] {
        if side == 0 || side > MAX_STAMP_SIDE_PX {
            return Err(ValidationError::OutOfRange {
                what: "stamp picture size",
            });
        }
    }
    Ok((width, height))
}

/// The first bytes of every JPEG file: the start-of-image marker, then another marker.
pub const JPEG_SIGNATURE: [u8; 3] = [0xFF, 0xD8, 0xFF];

/// An exported page (#111): a JPEG file of at most `MAX_JPEG_BYTES`.
fn check_jpeg(jpeg: &[u8]) -> Result<(), ValidationError> {
    check_count("JPEG bytes", jpeg.len(), MAX_JPEG_BYTES as u32)?;
    if !jpeg.starts_with(&JPEG_SIGNATURE) {
        return Err(ValidationError::Invalid {
            what: "JPEG",
            reason: "does not start with the JPEG markers",
        });
    }
    Ok(())
}

impl Validate for ExportArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.pages.is_empty() {
            return Err(ValidationError::Invalid {
                what: "export pages",
                reason: "empty",
            });
        }
        // A PDF takes its pages by reference, not one by one through the page text or a render:
        // as many as a document has.
        let pdf = matches!(
            self.format,
            ExportFormat::Pdf | ExportFormat::PdfEvery { .. }
        );
        check_count(
            "export pages",
            self.pages.len(),
            if pdf {
                MAX_PAGE_COUNT
            } else {
                MAX_EXPORT_PAGES
            },
        )?;
        let unique: HashSet<u32> = self.pages.iter().copied().collect();
        if unique.len() != self.pages.len() {
            return Err(ValidationError::Invalid {
                what: "export pages",
                reason: "a page appears twice",
            });
        }
        if let ExportFormat::Png { dpi } | ExportFormat::Jpg { dpi } = self.format
            && !matches!(dpi, 72 | 150 | 300)
        {
            return Err(ValidationError::OutOfRange { what: "export dpi" });
        }
        if let ExportFormat::PdfEvery { count } = self.format {
            if count == 0 {
                return Err(ValidationError::OutOfRange {
                    what: "pages per file",
                });
            }
            let files = self.pages.len().div_ceil(count as usize);
            check_count("split files", files, MAX_SPLIT_FILES)?;
        }
        Ok(())
    }
}

/// Bytes counted for one item (text, author, and replies) toward
/// `MAX_ANNOTATION_SUMMARY_TOTAL_BYTES` (B3-18, B5-08).
pub fn annotation_summary_item_bytes(item: &AnnotationSummaryItem) -> usize {
    let mut bytes = item
        .text
        .len()
        .saturating_add(item.author.as_deref().map_or(0, str::len));
    for reply in &item.replies {
        bytes = bytes
            .saturating_add(reply.text.len())
            .saturating_add(reply.author.as_deref().map_or(0, str::len));
    }
    bytes
}

impl Validate for AnnotationSummary {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "annotation summary items",
            self.items.len(),
            MAX_ANNOTATION_SUMMARY_ITEMS,
        )?;
        let mut bytes = 0usize;
        for item in &self.items {
            item.validate()?;
            bytes = bytes.saturating_add(annotation_summary_item_bytes(item));
        }
        check_count(
            "annotation summary text bytes",
            bytes,
            MAX_ANNOTATION_SUMMARY_TOTAL_BYTES,
        )
    }
}

impl Validate for AnnotationSummaryItem {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.page_index >= MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "annotation summary page",
            });
        }
        if self.id.0 == 0 {
            return Err(ValidationError::Invalid {
                what: "annotation summary item",
                reason: "zero id",
            });
        }
        self.rect.validate()?;
        if let Some(author) = &self.author {
            check_read_author("annotation author", author)?;
        }
        if let Some(date) = &self.date {
            date.validate()?;
        }
        check_count(
            "annotation replies",
            self.replies.len(),
            MAX_ANNOTATIONS_PER_PAGE,
        )?;
        for reply in &self.replies {
            reply.validate()?;
        }
        let max = MAX_ANNOTATION_SUMMARY_TEXT_BYTES;
        match self.kind {
            AnnotationSummaryKind::Highlight
            | AnnotationSummaryKind::Underline
            | AnnotationSummaryKind::StrikeOut
            | AnnotationSummaryKind::Squiggly => {
                check_text("highlighted text", &self.text, max)?;
                check_clean("highlighted text", &self.text)
            }
            AnnotationSummaryKind::Note
            | AnnotationSummaryKind::TextBox
            | AnnotationSummaryKind::Callout => {
                check_cleaned_note("annotation summary note", &self.text, max)
            }
            AnnotationSummaryKind::Ink
            | AnnotationSummaryKind::Stamp
            | AnnotationSummaryKind::Symbol
            | AnnotationSummaryKind::Rectangle
            | AnnotationSummaryKind::Ellipse
            | AnnotationSummaryKind::Line
            | AnnotationSummaryKind::Arrow
            | AnnotationSummaryKind::Polygon
            | AnnotationSummaryKind::PolyLine
                if self.text.is_empty() =>
            {
                Ok(())
            }
            AnnotationSummaryKind::Ink
            | AnnotationSummaryKind::Stamp
            | AnnotationSummaryKind::Symbol
            | AnnotationSummaryKind::Rectangle
            | AnnotationSummaryKind::Ellipse
            | AnnotationSummaryKind::Line
            | AnnotationSummaryKind::Arrow
            | AnnotationSummaryKind::Polygon
            | AnnotationSummaryKind::PolyLine => Err(ValidationError::Invalid {
                what: "drawing, stamp or shape in a summary",
                reason: "has text",
            }),
        }
    }
}

fn is_valid_xfdf_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == ':' || c == '-')
}

fn is_valid_xfdf_icon(icon: &str) -> bool {
    (1..=32).contains(&icon.len()) && icon.chars().all(|c| c.is_ascii_alphanumeric())
}

impl Validate for ExportedTextStyle {
    fn validate(&self) -> Result<(), ValidationError> {
        check_coordinate("exported text style size", self.size)?;
        if self.size <= 0.0 {
            return Err(ValidationError::OutOfRange {
                what: "exported text style size",
            });
        }
        if self.justification > 2 {
            return Err(ValidationError::OutOfRange {
                what: "exported text style justification",
            });
        }
        if let Some(ref family) = self.font_family
            && family.len() > MAX_FONT_NAME_BYTES
        {
            return Err(ValidationError::TooLong {
                what: "exported text style font family",
                len: family.len(),
                max: MAX_FONT_NAME_BYTES,
            });
        }
        Ok(())
    }
}

impl Validate for ParsedXfdfAnnotation {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            ParsedXfdfAnnotation::Highlight { page, quads, .. } => {
                check_annotated_page(*page)?;
                if quads.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "imported highlight quads",
                        reason: "empty",
                    });
                }
                check_count(
                    "imported highlight quads",
                    quads.len(),
                    MAX_ANNOTATION_QUADS,
                )?;
                quads.iter().try_for_each(Quad::validate)
            }
            ParsedXfdfAnnotation::Note { page, at, text } => {
                check_annotated_page(*page)?;
                at.validate()?;
                check_note_text(text)
            }
            ParsedXfdfAnnotation::Ink { page, strokes, .. } => {
                check_annotated_page(*page)?;
                if strokes.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "imported ink strokes",
                        reason: "empty",
                    });
                }
                check_count("imported ink strokes", strokes.len(), MAX_INK_STROKES)?;
                let mut total_points: usize = 0;
                for stroke in strokes {
                    if stroke.is_empty() {
                        return Err(ValidationError::Invalid {
                            what: "imported ink stroke",
                            reason: "empty",
                        });
                    }
                    total_points = total_points.saturating_add(stroke.len());
                    if total_points > MAX_INK_POINTS as usize {
                        return Err(ValidationError::TooLong {
                            what: "imported ink points",
                            len: total_points,
                            max: MAX_INK_POINTS as usize,
                        });
                    }
                    stroke.iter().try_for_each(Point::validate)?;
                }
                Ok(())
            }
            ParsedXfdfAnnotation::Stamp { page, rect, .. } => {
                check_annotated_page(*page)?;
                check_annotation_rect(rect)
            }
            ParsedXfdfAnnotation::Shape { page, shape, .. } => {
                check_annotated_page(*page)?;
                if !matches!(
                    shape,
                    Shape::Rectangle { cloudy: false, .. }
                        | Shape::Ellipse { .. }
                        | Shape::Line { .. }
                ) {
                    return Err(ValidationError::Invalid {
                        what: "imported shape",
                        reason: "unsupported shape variant for XFDF import",
                    });
                }
                shape.validate()
            }
            ParsedXfdfAnnotation::TextBox {
                page,
                rect,
                text,
                font_family,
                style,
                ..
            } => {
                check_annotated_page(*page)?;
                check_annotation_rect(rect)?;
                check_text_box_text(text)?;
                if let Some(family) = font_family
                    && !is_valid_xfdf_font_family(family)
                {
                    return Err(ValidationError::Invalid {
                        what: "imported text box font family",
                        reason: "invalid font family name",
                    });
                }
                style.validate()
            }
        }
    }
}

impl Validate for ParsedXfdf {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "parsed XFDF annotations",
            self.items.len(),
            MAX_SOURCE_ANNOTATIONS,
        )?;
        if usize::try_from(self.style_adjusted).is_ok_and(|n| n > self.items.len()) {
            return Err(ValidationError::OutOfRange {
                what: "style adjusted count",
            });
        }
        let total_skipped = u64::from(self.skipped.unsupported_kind)
            + u64::from(self.skipped.reply)
            + u64::from(self.skipped.page_out_of_range)
            + u64::from(self.skipped.invalid_geometry)
            + u64::from(self.skipped.exceeds_limit)
            + u64::from(self.skipped.font_unavailable);
        if total_skipped + self.items.len() as u64 > u64::from(MAX_SOURCE_ANNOTATIONS) {
            return Err(ValidationError::OutOfRange {
                what: "parsed XFDF total annotation count",
            });
        }
        if let Some(ref name) = self.source_name {
            if name.is_empty() {
                return Err(ValidationError::Invalid {
                    what: "XFDF source name",
                    reason: "empty",
                });
            }
            check_text("XFDF source name", name, MAX_DISPLAY_NAME_BYTES)?;
            if !is_clean_display_text(name) || name.contains(['/', '\\']) {
                return Err(ValidationError::Invalid {
                    what: "XFDF source name",
                    reason: "not a clean base file name",
                });
            }
        }
        let mut text_boxes = 0u32;
        for item in &self.items {
            item.validate()?;
            if matches!(item, ParsedXfdfAnnotation::TextBox { .. }) {
                text_boxes = text_boxes.saturating_add(1);
                if text_boxes > MAX_SOURCE_TEXT_BOXES {
                    return Err(ValidationError::OutOfRange {
                        what: "parsed XFDF text boxes",
                    });
                }
            }
        }
        Ok(())
    }
}

impl Validate for ParsedXfdfOutcome {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            ParsedXfdfOutcome::Parsed(parsed) => parsed.validate(),
            ParsedXfdfOutcome::Refused(_) => Ok(()),
        }
    }
}

impl Validate for PreparedXfdfAnnotation {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            PreparedXfdfAnnotation::Highlight { page, quads, .. } => {
                check_annotated_page(*page)?;
                if quads.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "prepared highlight quads",
                        reason: "empty",
                    });
                }
                check_count(
                    "prepared highlight quads",
                    quads.len(),
                    MAX_ANNOTATION_QUADS,
                )?;
                quads.iter().try_for_each(Quad::validate)
            }
            PreparedXfdfAnnotation::Note { page, at, text } => {
                check_annotated_page(*page)?;
                at.validate()?;
                check_note_text(text)
            }
            PreparedXfdfAnnotation::Ink { page, strokes, .. } => {
                check_annotated_page(*page)?;
                if strokes.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "prepared ink strokes",
                        reason: "empty",
                    });
                }
                check_count("prepared ink strokes", strokes.len(), MAX_INK_STROKES)?;
                let mut total_points: usize = 0;
                for stroke in strokes {
                    if stroke.is_empty() {
                        return Err(ValidationError::Invalid {
                            what: "prepared ink stroke",
                            reason: "empty",
                        });
                    }
                    total_points = total_points.saturating_add(stroke.len());
                    if total_points > MAX_INK_POINTS as usize {
                        return Err(ValidationError::TooLong {
                            what: "prepared ink points",
                            len: total_points,
                            max: MAX_INK_POINTS as usize,
                        });
                    }
                    stroke.iter().try_for_each(Point::validate)?;
                }
                Ok(())
            }
            PreparedXfdfAnnotation::Stamp { page, rect, .. } => {
                check_annotated_page(*page)?;
                check_annotation_rect(rect)
            }
            PreparedXfdfAnnotation::Shape { page, shape, .. } => {
                check_annotated_page(*page)?;
                if !matches!(
                    shape,
                    Shape::Rectangle { cloudy: false, .. }
                        | Shape::Ellipse { .. }
                        | Shape::Line { .. }
                ) {
                    return Err(ValidationError::Invalid {
                        what: "prepared shape",
                        reason: "unsupported shape variant for XFDF import",
                    });
                }
                shape.validate()
            }
            PreparedXfdfAnnotation::TextBox {
                page,
                rect,
                model,
                style,
            } => {
                check_annotated_page(*page)?;
                check_annotation_rect(rect)?;
                model.validate()?;
                style.validate()
            }
        }
    }
}

impl Validate for ExportedAnnotation {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.page >= MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "exported annotation page",
            });
        }
        for coord in self.rect {
            check_coordinate("exported annotation rect coordinate", coord)?;
        }
        if !is_valid_xfdf_name(&self.name) {
            return Err(ValidationError::Invalid {
                what: "exported annotation name",
                reason: "invalid format or length",
            });
        }
        if self
            .in_reply_to
            .as_deref()
            .is_some_and(|irt| !is_valid_xfdf_name(irt))
        {
            return Err(ValidationError::Invalid {
                what: "exported annotation in_reply_to",
                reason: "invalid format or length",
            });
        }
        if let Some(opacity) = self.opacity {
            if !opacity.is_finite() {
                return Err(ValidationError::NotFinite {
                    what: "exported annotation opacity",
                });
            }
            if !(0.0..=1.0).contains(&opacity) {
                return Err(ValidationError::OutOfRange {
                    what: "exported annotation opacity",
                });
            }
        }
        if let Some(width) = self.width {
            if !width.is_finite() {
                return Err(ValidationError::NotFinite {
                    what: "exported annotation width",
                });
            }
            if !(0.0..=100.0).contains(&width) {
                return Err(ValidationError::OutOfRange {
                    what: "exported annotation width",
                });
            }
        }
        if self
            .icon
            .as_deref()
            .is_some_and(|icon| !is_valid_xfdf_icon(icon))
        {
            return Err(ValidationError::Invalid {
                what: "exported annotation icon",
                reason: "invalid format or length",
            });
        }
        if let Some(ref contents) = self.contents {
            check_cleaned_note(
                "exported annotation contents",
                contents,
                MAX_ANNOTATION_SUMMARY_TEXT_BYTES,
            )?;
        }
        check_count(
            "exported annotation quads",
            self.quads.len(),
            MAX_ANNOTATION_QUADS,
        )?;
        for quad in &self.quads {
            for coord in quad {
                check_coordinate("exported annotation quad coordinate", *coord)?;
            }
        }
        check_count(
            "exported annotation ink strokes",
            self.ink.len(),
            MAX_INK_STROKES,
        )?;
        let mut total_points = 0usize;
        for stroke in &self.ink {
            total_points += stroke.len();
            for point in stroke {
                check_coordinate("exported annotation ink x", point[0])?;
                check_coordinate("exported annotation ink y", point[1])?;
            }
        }
        check_count(
            "exported annotation ink points",
            total_points,
            MAX_INK_POINTS,
        )?;
        if let Some(line) = self.line {
            for coord in line {
                check_coordinate("exported annotation line coordinate", coord)?;
            }
        }
        check_count(
            "exported annotation vertices",
            self.vertices.len(),
            MAX_SHAPE_VERTICES,
        )?;
        if !self.vertices.is_empty()
            && !matches!(
                self.kind,
                ExportedAnnotationKind::Polygon | ExportedAnnotationKind::PolyLine
            )
        {
            return Err(ValidationError::Invalid {
                what: "exported annotation vertices",
                reason: "only polygons and polylines have vertices",
            });
        }
        for vertex in &self.vertices {
            check_coordinate("exported annotation vertex x", vertex[0])?;
            check_coordinate("exported annotation vertex y", vertex[1])?;
        }
        if self.cloudy
            && !matches!(
                self.kind,
                ExportedAnnotationKind::Rectangle | ExportedAnnotationKind::Polygon
            )
        {
            return Err(ValidationError::Invalid {
                what: "exported annotation cloudy",
                reason: "only rectangles and polygons can be cloudy",
            });
        }
        if let Some(ref style) = self.text_style {
            style.validate()?;
        }
        if let Some(ref callout) = self.callout {
            if self.kind != ExportedAnnotationKind::TextBox {
                return Err(ValidationError::Invalid {
                    what: "exported annotation callout",
                    reason: "only text boxes can have a callout line",
                });
            }
            if callout.len() != 2 && callout.len() != 3 {
                return Err(ValidationError::Invalid {
                    what: "exported annotation callout",
                    reason: "must have 2 or 3 points",
                });
            }
            for pt in callout {
                check_coordinate("exported annotation callout x", pt[0])?;
                check_coordinate("exported annotation callout y", pt[1])?;
            }
            if callout.windows(2).any(|w| w[0] == w[1]) {
                return Err(ValidationError::Invalid {
                    what: "exported annotation callout",
                    reason: "adjacent callout points must not be identical",
                });
            }
        }
        if let Some(fringe) = self.fringe {
            if self.kind != ExportedAnnotationKind::TextBox {
                return Err(ValidationError::Invalid {
                    what: "exported annotation fringe",
                    reason: "only text boxes carry fringe insets",
                });
            }
            for inset in fringe {
                if !inset.is_finite() || inset < 0.0 || inset > MAX_PAGE_SIDE_PT {
                    return Err(ValidationError::OutOfRange {
                        what: "exported annotation fringe",
                    });
                }
            }
        }
        Ok(())
    }
}

impl Validate for ExportedAnnotations {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "exported annotation items",
            self.items.len(),
            MAX_ANNOTATION_SUMMARY_ITEMS,
        )?;
        let mut bytes = 0usize;
        for item in &self.items {
            item.validate()?;
            if let Some(ref contents) = item.contents {
                bytes += contents.len();
            }
        }
        check_count(
            "exported annotation text bytes",
            bytes,
            MAX_ANNOTATION_SUMMARY_TOTAL_BYTES,
        )
    }
}

impl Validate for ExportedFormField {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.name.is_empty() {
            return Err(ValidationError::Invalid {
                what: "exported form field name",
                reason: "empty",
            });
        }
        check_text("exported form field name", &self.name, MAX_TEXT_BYTES)?;
        check_field_text_line("exported form field name", &self.name)?;
        if self.name.split('.').any(str::is_empty) {
            return Err(ValidationError::Invalid {
                what: "exported form field name",
                reason: "contains an empty hierarchy segment",
            });
        }
        check_field_value(&self.value)?;
        if matches!(
            self.kind,
            crate::types::FieldKind::Checkbox | crate::types::FieldKind::Radio
        ) {
            if self.value.is_empty() {
                return Err(ValidationError::Invalid {
                    what: "exported form button value",
                    reason: "empty",
                });
            }
            check_field_text_line("exported form button value", &self.value)?;
        }
        Ok(())
    }
}

impl Validate for ExportedFormData {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "exported form fields",
            self.fields.len(),
            MAX_FORM_DATA_FIELDS,
        )?;
        check_count(
            "exported form fields left out",
            self.several_choices as usize,
            MAX_FORM_DATA_FIELDS,
        )?;
        let mut names = HashSet::with_capacity(self.fields.len());
        let mut total_bytes = 0usize;
        for field in &self.fields {
            field.validate()?;
            if !names.insert(field.name.as_str()) {
                return Err(ValidationError::Invalid {
                    what: "exported form field name",
                    reason: "duplicate field name",
                });
            }
            total_bytes = total_bytes
                .saturating_add(field.name.len())
                .saturating_add(field.value.len());
            check_count(
                "exported form data bytes",
                total_bytes,
                MAX_FORM_DATA_TOTAL_BYTES as u32,
            )?;
        }
        Ok(())
    }
}

impl Validate for PreparedFieldValue {
    fn validate(&self) -> Result<(), ValidationError> {
        check_field_value(&self.value)?;
        if self.widgets.is_empty() {
            return Err(ValidationError::Invalid {
                what: "imported form field",
                reason: "no widget",
            });
        }
        check_count(
            "widgets of an imported form field",
            self.widgets.len(),
            MAX_FORM_IMPORT_WIDGETS,
        )?;
        for widget in &self.widgets {
            check_annotated_page(widget.page)?;
            check_field_id(widget.field)?;
        }
        Ok(())
    }
}

/// The values of one form data import (B9-05, #905, ADR 0042): each good by itself, all together
/// within the limits, and no widget filled in twice.
pub fn check_prepared_form_data(fields: &[PreparedFieldValue]) -> Result<(), ValidationError> {
    check_count("imported form fields", fields.len(), MAX_FORM_DATA_FIELDS)?;
    let mut widgets = HashSet::new();
    let mut bytes = 0usize;
    for field in fields {
        field.validate()?;
        bytes = bytes.saturating_add(field.value.len());
        for widget in &field.widgets {
            if !widgets.insert(*widget) {
                return Err(ValidationError::Invalid {
                    what: "imported form field",
                    reason: "a widget is filled in twice",
                });
            }
        }
        check_count(
            "widgets of a form data import",
            widgets.len(),
            MAX_FORM_IMPORT_WIDGETS,
        )?;
    }
    if bytes > MAX_FORM_DATA_TOTAL_BYTES {
        return Err(ValidationError::TooLong {
            what: "imported form values",
            len: bytes,
            max: MAX_FORM_DATA_TOTAL_BYTES,
        });
    }
    Ok(())
}

impl Validate for ParsedFormData {
    fn validate(&self) -> Result<(), ValidationError> {
        check_prepared_form_data(&self.fields)?;
        let skipped = &self.skipped;
        let total = [
            skipped.unknown_field,
            skipped.hidden,
            skipped.read_only,
            skipped.button,
            skipped.signature,
            skipped.password,
            skipped.invalid_value,
        ]
        .into_iter()
        .map(u64::from)
        .sum::<u64>()
            + self.fields.len() as u64;
        if total > u64::from(MAX_FORM_DATA_FIELDS) {
            return Err(ValidationError::OutOfRange {
                what: "form data field count",
            });
        }
        if let Some(name) = &self.source_name {
            check_text("form data source name", name, MAX_DISPLAY_NAME_BYTES)?;
            if name.is_empty() || !is_clean_display_text(name) || name.contains(['/', '\\']) {
                return Err(ValidationError::Invalid {
                    what: "form data source name",
                    reason: "not a clean base file name",
                });
            }
        }
        Ok(())
    }
}

impl Validate for ParsedFormDataOutcome {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            ParsedFormDataOutcome::Parsed(parsed) => parsed.validate(),
            ParsedFormDataOutcome::Refused(_) => Ok(()),
        }
    }
}

impl Validate for EditArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        self.edit.validate()
    }
}

/// An edit's own bounds; its pages are checked against the document by the caller
/// ([`check_page_index`]).
impl Validate for Edit {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Edit::RotatePages { pages, by } => {
                check_page_list("pages to rotate", pages)?;
                if *by == Rotation::None {
                    return Err(ValidationError::Invalid {
                        what: "rotation",
                        reason: "turns nothing",
                    });
                }
                Ok(())
            }
            Edit::DeletePages { pages } => check_page_list("pages to delete", pages),
            Edit::MovePages { pages, before } => {
                check_page_list("pages to move", pages)?;
                if *before > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "page to move before",
                    });
                }
                Ok(())
            }
            Edit::InsertBlankPage { at, like } => {
                if *at > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "where to insert",
                    });
                }
                if *like >= MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "page to take the size of",
                    });
                }
                Ok(())
            }
            Edit::InsertPages { at, .. } => {
                if *at > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "where to insert",
                    });
                }
                Ok(())
            }
            Edit::AddHighlight { marks, author, .. } => {
                if let Some(author) = author {
                    check_stored_author_name(author)?;
                }
                if marks.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "highlight",
                        reason: "on no page",
                    });
                }
                check_count("highlighted pages", marks.len(), MAX_HIGHLIGHT_PAGES)?;
                let pages: HashSet<u32> = marks.iter().map(|mark| mark.page).collect();
                if pages.len() != marks.len() {
                    return Err(ValidationError::Invalid {
                        what: "highlighted pages",
                        reason: "a page appears twice",
                    });
                }
                let quads: usize = marks.iter().map(|mark| mark.quads.len()).sum();
                check_count("highlight quads", quads, MAX_ANNOTATION_QUADS)?;
                for mark in marks {
                    check_annotated_page(mark.page)?;
                    if mark.quads.is_empty() {
                        return Err(ValidationError::Invalid {
                            what: "highlight",
                            reason: "covers nothing on a page",
                        });
                    }
                    mark.quads.iter().try_for_each(Quad::validate)?;
                }
                Ok(())
            }
            Edit::AddNote {
                page,
                at,
                text,
                author,
            } => {
                check_annotated_page(*page)?;
                at.validate()?;
                if let Some(author) = author {
                    check_stored_author_name(author)?;
                }
                check_note_text(text)
            }
            Edit::AddReply {
                page,
                in_reply_to,
                text,
                author,
            } => {
                check_annotated_page(*page)?;
                if in_reply_to.0 == 0 {
                    return Err(ValidationError::Invalid {
                        what: "reply target",
                        reason: "zero annotation id",
                    });
                }
                if let Some(author) = author {
                    check_stored_author_name(author)?;
                }
                check_note_text(text)
            }
            Edit::DeleteAnnotation { page, .. } | Edit::SetHighlightColor { page, .. } => {
                check_annotated_page(*page)
            }
            Edit::SetNoteText { page, text, .. } => {
                check_annotated_page(*page)?;
                check_note_text(text)
            }
            Edit::SetFieldValue { page, value, .. } => {
                check_annotated_page(*page)?;
                check_field_value(value)
            }
            Edit::FlattenForm | Edit::ResetForm => Ok(()),
            Edit::AddInk {
                page,
                strokes,
                author,
                ..
            } => {
                check_annotated_page(*page)?;
                if let Some(author) = author {
                    check_stored_author_name(author)?;
                }
                if strokes.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "ink",
                        reason: "has no stroke",
                    });
                }
                check_count("ink strokes", strokes.len(), MAX_INK_STROKES)?;
                let points: usize = strokes.iter().map(Vec::len).sum();
                check_count("ink points", points, MAX_INK_POINTS)?;
                for stroke in strokes {
                    if stroke.is_empty() {
                        return Err(ValidationError::Invalid {
                            what: "ink",
                            reason: "has a stroke without points",
                        });
                    }
                    stroke.iter().try_for_each(Point::validate)?;
                }
                Ok(())
            }
            Edit::AddTextBox {
                page,
                rect,
                style,
                callout,
                author,
                ..
            } => {
                check_annotated_page(*page)?;
                check_annotation_rect(rect)?;
                if let Some(callout) = callout {
                    callout.validate()?;
                }
                if let Some(author) = author {
                    check_stored_author_name(author)?;
                }
                style.validate()
            }
            Edit::SetTextBox {
                page, style, rect, ..
            } => {
                check_annotated_page(*page)?;
                if let Some(rect) = rect {
                    check_annotation_rect(rect)?;
                }
                style.validate()
            }
            Edit::SetTextBoxCallout { page, callout, .. } => {
                check_annotated_page(*page)?;
                if let Some(callout) = callout {
                    callout.validate()?;
                }
                Ok(())
            }
            Edit::AddStamp {
                page, rect, author, ..
            }
            | Edit::AddSymbol {
                page, rect, author, ..
            }
            | Edit::AddImageStamp {
                page, rect, author, ..
            } => {
                check_annotated_page(*page)?;
                if let Some(author) = author {
                    check_stored_author_name(author)?;
                }
                check_annotation_rect(rect)
            }
            Edit::SetAnnotationRect { page, rect, .. } => {
                check_annotated_page(*page)?;
                check_annotation_rect(rect)
            }
            Edit::SetPictureAngle { page, degrees, .. } => {
                check_annotated_page(*page)?;
                check_angle(*degrees)
            }
            Edit::AddRedaction { page, rect } => {
                check_annotated_page(*page)?;
                check_annotation_rect(rect)
            }
            Edit::AddShape {
                page,
                shape,
                author,
                ..
            } => {
                check_annotated_page(*page)?;
                if let Some(author) = author {
                    check_stored_author_name(author)?;
                }
                shape.validate()
            }
            Edit::SetLineEnds { page, from, to, .. } => {
                check_annotated_page(*page)?;
                from.validate()?;
                to.validate()?;
                if from == to {
                    return Err(ValidationError::Invalid {
                        what: "line",
                        reason: "ends are the same point",
                    });
                }
                Ok(())
            }
            Edit::SetShapeStyle { page, .. } => check_annotated_page(*page),
            Edit::SetShapeVertices { page, vertices, .. } => {
                check_annotated_page(*page)?;
                check_shape_vertices("shape vertices", vertices, 2)
            }
            Edit::SetShapeCloudy { page, .. } => check_annotated_page(*page),
            Edit::AddRedactionGroup { page, rects } => {
                check_annotated_page(*page)?;
                if rects.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "redaction group",
                        reason: "no rectangles",
                    });
                }
                if rects.len() > MAX_REDACTION_GROUP_RECTS {
                    return Err(ValidationError::OutOfRange {
                        what: "redaction group rectangles",
                    });
                }
                for rect in rects {
                    check_annotation_rect(rect)?;
                }
                Ok(())
            }
            Edit::ApplyRedactions => Ok(()),
            Edit::AddBookmark {
                parent: _,
                index,
                title,
                page,
            } => {
                if *index > MAX_OUTLINE_ITEMS {
                    return Err(ValidationError::OutOfRange {
                        what: "bookmark index",
                    });
                }
                if *page >= MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "bookmark page",
                    });
                }
                check_text("bookmark title", title, MAX_TEXT_BYTES)?;
                check_clean("bookmark title", title)?;
                if title.trim().is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "bookmark title",
                        reason: "is blank",
                    });
                }
                Ok(())
            }
            Edit::RenameBookmark { id: _, title } => {
                check_text("bookmark title", title, MAX_TEXT_BYTES)?;
                check_clean("bookmark title", title)?;
                if title.trim().is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "bookmark title",
                        reason: "is blank",
                    });
                }
                Ok(())
            }
            Edit::DeleteBookmark { id: _ } => Ok(()),
            Edit::MoveBookmark { id, parent, index } => {
                if *index > MAX_OUTLINE_ITEMS {
                    return Err(ValidationError::OutOfRange {
                        what: "bookmark index",
                    });
                }
                if *parent == Some(*id) {
                    return Err(ValidationError::Invalid {
                        what: "bookmark move",
                        reason: "cannot be parent of itself",
                    });
                }
                Ok(())
            }
            Edit::CropPages { pages, margins } => {
                check_page_list("pages to crop", pages)?;
                margins.validate()
            }
            Edit::SetPageLabels {
                first,
                count,
                style,
                prefix,
                start,
            } => check_new_page_labels(*first, *count, *style, prefix, *start),
            Edit::RemovePageLabels => Ok(()),
            Edit::AddWatermark {
                pages,
                watermark,
                image,
            } => {
                check_page_list("pages to watermark", pages)?;
                watermark.validate()?;
                if watermark.pages != WatermarkPages::All {
                    return Err(ValidationError::Invalid {
                        what: "watermark pages",
                        reason: "watermark.pages must be all",
                    });
                }
                match (&watermark.content, image) {
                    (WatermarkContent::Text { .. }, None)
                    | (WatermarkContent::Picture { .. }, Some(_)) => Ok(()),
                    _ => Err(ValidationError::Invalid {
                        what: "watermark image",
                        reason: "a picture watermark needs its picture, and words none",
                    }),
                }
            }
            Edit::ReplacePages {
                first,
                count,
                source: _,
                from,
                to,
            } => {
                if *count == 0 || *count > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "how many pages to replace",
                    });
                }
                if *first > MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange {
                        what: "first page to replace",
                    });
                }
                if *from > MAX_PAGE_COUNT || *to > MAX_PAGE_COUNT || *from > *to {
                    return Err(ValidationError::OutOfRange {
                        what: "source pages to take",
                    });
                }
                Ok(())
            }
            Edit::AddLink { page, rect, target } => {
                check_annotated_page(*page)?;
                check_link_rect(rect)?;
                target.validate()
            }
            Edit::SetLinkTarget { link: _, target } => target.validate(),
            Edit::DeleteLink { link: _ } => Ok(()),
            Edit::CorrectRecognisedText {
                page,
                word: _,
                expected,
                text,
            } => {
                check_annotated_page(*page)?;
                check_recognised_word_text("expected recognised text", expected)?;
                check_recognised_word_text("corrected recognised text", text)
            }
            Edit::EditTextLine {
                page,
                line: _,
                expected,
                text,
                model: _,
                ocr_lines,
            } => {
                check_annotated_page(*page)?;
                check_editable_line_text("expected line text", expected)?;
                check_editable_line_text("new line text", text)?;
                if let Some(lines) = ocr_lines {
                    check_ocr_edit_lines(lines)?;
                }
                Ok(())
            }
            Edit::ImportAnnotations { import: _ } | Edit::ImportFormData { import: _ } => Ok(()),
            Edit::AddField {
                page,
                field_kind,
                rect,
                properties,
            } => {
                check_annotated_page(*page)?;
                check_field_rect(rect)?;
                check_new_field_properties(*field_kind, properties)
            }
            Edit::UpdateField { field, properties } => {
                check_field_id(*field)?;
                check_field_properties_patch(properties)
            }
            Edit::MoveField { field, rect } => {
                check_field_id(*field)?;
                check_field_rect(rect)
            }
            Edit::DeleteField { field } => check_field_id(*field),
            Edit::AddFields { page, fields } => {
                check_annotated_page(*page)?;
                check_new_fields(fields)
            }
            Edit::SetTabOrder { page, fields } => {
                check_annotated_page(*page)?;
                if fields.is_empty() {
                    return Err(ValidationError::Invalid {
                        what: "tab order fields",
                        reason: "empty",
                    });
                }
                check_count("tab order fields", fields.len(), MAX_FIELDS_PER_PAGE)?;
                let mut seen = HashSet::with_capacity(fields.len());
                for &field in fields {
                    check_field_id(field)?;
                    if !seen.insert(field) {
                        return Err(ValidationError::Invalid {
                            what: "tab order fields",
                            reason: "a field appears twice",
                        });
                    }
                }
                Ok(())
            }
        }
    }
}

/// What applying the redaction marks would do (B2-19): no more marks than a document's pages can
/// list, nor more pages than a document has, nor more of the others than the marks' pages list.
impl Validate for RedactionSummary {
    fn validate(&self) -> Result<(), ValidationError> {
        let per_page = u64::from(MAX_ANNOTATIONS_PER_PAGE) * u64::from(MAX_PAGE_COUNT);
        if self.pages > MAX_PAGE_COUNT
            || self.pages > self.marks
            || u64::from(self.marks) > per_page
            || u64::from(self.annotations) > per_page
            || u64::from(self.fields) > u64::from(MAX_FIELDS_PER_PAGE) * u64::from(MAX_PAGE_COUNT)
        {
            return Err(ValidationError::OutOfRange {
                what: "redaction summary",
            });
        }
        Ok(())
    }
}

/// Validates one read-only accessibility check result (B8-04, Issue #834).
impl Validate for AccessibilityCheckItem {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "accessibility check pages",
            self.pages.len(),
            MAX_ACCESSIBILITY_PAGES,
        )?;
        for &page in &self.pages {
            if page >= MAX_PAGE_COUNT {
                return Err(ValidationError::OutOfRange {
                    what: "accessibility check page",
                });
            }
        }
        if self.pages.windows(2).any(|w| w[0] >= w[1]) {
            return Err(ValidationError::Invalid {
                what: "accessibility check pages",
                reason: "pages must be strictly ascending without duplicates",
            });
        }
        match self.status {
            AccessibilityStatus::Fail => {
                if self.count == 0 {
                    return Err(ValidationError::Invalid {
                        what: "accessibility check count",
                        reason: "failing check must report a positive count",
                    });
                }
                if self.pages.len() > self.count as usize {
                    return Err(ValidationError::OutOfRange {
                        what: "accessibility check pages",
                    });
                }
                if self.pages_truncated && self.pages.len() != MAX_ACCESSIBILITY_PAGES as usize {
                    return Err(ValidationError::Invalid {
                        what: "accessibility check pages_truncated",
                        reason: "pages_truncated requires full page list",
                    });
                }
            }
            AccessibilityStatus::Pass
            | AccessibilityStatus::NotApplicable
            | AccessibilityStatus::Unchecked => {
                if self.count != 0 || !self.pages.is_empty() || self.pages_truncated {
                    return Err(ValidationError::Invalid {
                        what: "accessibility check item",
                        reason: "non-failing check must have zero count and no pages",
                    });
                }
            }
        }
        Ok(())
    }
}

/// Validates a full ten-item accessibility report from the worker (B8-04, Issue #834).
impl Validate for AccessibilityReport {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.items.len() != ACCESSIBILITY_CHECK_COUNT as usize {
            return Err(ValidationError::Invalid {
                what: "accessibility report",
                reason: "report must contain exactly ten checks",
            });
        }
        let mut seen = HashSet::with_capacity(self.items.len());
        for item in &self.items {
            if !seen.insert(item.id) {
                return Err(ValidationError::Invalid {
                    what: "accessibility report",
                    reason: "duplicate check id",
                });
            }
            item.validate()?;
        }
        Ok(())
    }
}
impl Validate for FindPersonalDataQuery {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("personal data categories", self.categories.len(), 10)?;
        // The keyword is looked for only under its own category: one without the other would
        // quietly find nothing.
        let wants_keyword = self
            .categories
            .contains(&crate::types::PersonalDataCategory::Keyword);
        if wants_keyword != self.keyword.is_some() {
            return Err(ValidationError::Invalid {
                what: "personal data keyword",
                reason: "keyword and its category must come together",
            });
        }
        if let Some(ref keyword) = self.keyword {
            if keyword.trim().is_empty() {
                return Err(ValidationError::Invalid {
                    what: "personal data keyword",
                    reason: "empty",
                });
            }
            check_text(
                "personal data keyword",
                keyword,
                MAX_PERSONAL_DATA_KEYWORD_BYTES as u32,
            )?;
        }
        Ok(())
    }
}

impl Validate for PersonalDataMatch {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.page >= MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "personal data match page",
            });
        }
        if self.rects.is_empty() {
            return Err(ValidationError::Invalid {
                what: "personal data match",
                reason: "no rects",
            });
        }
        check_count(
            "personal data match rects",
            self.rects.len(),
            MAX_QUADS_PER_HIT,
        )?;
        self.rects.iter().try_for_each(Rect::validate)?;
        check_text(
            "personal data match preview",
            &self.preview,
            MAX_PERSONAL_DATA_PREVIEW_BYTES as u32,
        )?;
        Ok(())
    }
}

impl Validate for PersonalDataMatches {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "personal data matches",
            self.matches.len(),
            MAX_PERSONAL_DATA_MATCHES,
        )?;
        self.matches
            .iter()
            .try_for_each(PersonalDataMatch::validate)
    }
}

/// An angle a picture is turned to (B3-01), in degrees: a number, within a full turn each way.
pub fn check_angle(degrees: f32) -> Result<(), ValidationError> {
    if !degrees.is_finite() || degrees.abs() > MAX_PICTURE_ANGLE_DEGREES {
        return Err(ValidationError::OutOfRange {
            what: "picture angle",
        });
    }
    Ok(())
}

/// A rectangle an annotation is put in or moved to (B2-08): finite, upright, and large enough to
/// be seen and grabbed.
pub fn check_annotation_rect(rect: &Rect) -> Result<(), ValidationError> {
    rect.validate()?;
    if rect.x1 - rect.x0 < MIN_ANNOTATION_SIDE_PT || rect.y1 - rect.y0 < MIN_ANNOTATION_SIDE_PT {
        return Err(ValidationError::Invalid {
            what: "annotation rectangle",
            reason: "too small, or upside down",
        });
    }
    Ok(())
}

/// A rectangle a link is put in (B6-03, Issue #588): finite, upright, and large enough to
/// be clicked or hovered.
pub fn check_link_rect(rect: &Rect) -> Result<(), ValidationError> {
    rect.validate()?;
    if rect.x1 - rect.x0 < MIN_LINK_SIDE_PT || rect.y1 - rect.y0 < MIN_LINK_SIDE_PT {
        return Err(ValidationError::Invalid {
            what: "link rectangle",
            reason: "too small, or upside down",
        });
    }
    Ok(())
}

/// What a new or retargeted link points to as a web address or email (B6-03, Issue #588).
///
/// Must be an openable URI (`http`, `https` or `mailto`), within length limits, containing no
/// whitespace, control, or invisible formatting characters. Web addresses must include an
/// authority prefix (`//`) and a non-empty host before any path, query, or fragment. Mailto
/// addresses must specify a non-empty recipient.
pub fn check_new_link_uri(uri: &str) -> Result<(), ValidationError> {
    if uri.is_empty() {
        return Err(ValidationError::Invalid {
            what: "link URI",
            reason: "empty",
        });
    }
    check_text("link URI", uri, MAX_URI_BYTES)?;
    if uri.chars().any(|c| c.is_whitespace()) {
        return Err(ValidationError::Invalid {
            what: "link URI",
            reason: "contains whitespace",
        });
    }
    if uri
        .chars()
        .any(|c| c.is_control() || is_invisible_format(c) || is_forbidden_label_char(c))
    {
        return Err(ValidationError::Invalid {
            what: "link URI",
            reason: "contains control or invisible formatting characters",
        });
    }
    let (scheme, rest) = uri.split_once(':').ok_or(ValidationError::Invalid {
        what: "link URI",
        reason: "missing scheme",
    })?;
    let scheme_lower = scheme.to_ascii_lowercase();
    match scheme_lower.as_str() {
        "http" | "https" => {
            if !rest.starts_with("//") {
                return Err(ValidationError::Invalid {
                    what: "link URI",
                    reason: "missing authority (//)",
                });
            }
            let after_slashes = &rest[2..];
            let host = after_slashes
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            if host.is_empty() {
                return Err(ValidationError::Invalid {
                    what: "link URI",
                    reason: "empty host",
                });
            }
        }
        "mailto" => {
            if rest.is_empty() {
                return Err(ValidationError::Invalid {
                    what: "link URI",
                    reason: "empty mailto recipient",
                });
            }
        }
        _ => {
            return Err(ValidationError::Invalid {
                what: "link URI",
                reason: "scheme must be http, https or mailto",
            });
        }
    }
    if !matches!(classify_uri(uri), LinkTarget::Uri { .. }) {
        return Err(ValidationError::Invalid {
            what: "link URI",
            reason: "not an openable http, https or mailto URI",
        });
    }
    Ok(())
}

/// The page an annotation edit is on: one a document can have; whether this document has it is
/// checked by the caller ([`check_page_index`]).
pub fn check_annotated_page(page: u32) -> Result<(), ValidationError> {
    if page >= MAX_PAGE_COUNT {
        return Err(ValidationError::OutOfRange {
            what: "annotated page",
        });
    }
    Ok(())
}

/// What a note says (B2-07): something, within the length limit, and only text.
pub fn check_note_text(text: &str) -> Result<(), ValidationError> {
    if text.trim().is_empty() {
        return Err(ValidationError::Invalid {
            what: "note text",
            reason: "empty",
        });
    }
    check_text("note text", text, MAX_NOTE_TEXT_BYTES)?;
    if !is_note_text(text) {
        return Err(ValidationError::Invalid {
            what: "note text",
            reason: "contains control or invisible formatting characters",
        });
    }
    Ok(())
}

/// What a text box says (B2-28): something to see, within the limit, and only text (lines are
/// broken at `\n`). Whether the font has a glyph for each character is for the worker to say.
pub fn check_text_box_text(text: &str) -> Result<(), ValidationError> {
    if text.trim().is_empty() {
        return Err(ValidationError::Invalid {
            what: "text box text",
            reason: "empty",
        });
    }
    if text.len() > MAX_TEXT_BOX_BYTES {
        return Err(ValidationError::TooLong {
            what: "text box text",
            len: text.len(),
            max: MAX_TEXT_BOX_BYTES,
        });
    }
    if !is_note_text(text) {
        return Err(ValidationError::Invalid {
            what: "text box text",
            reason: "contains control or invisible formatting characters",
        });
    }
    Ok(())
}

/// Validates existing or corrected `3 Tr` word text (B7-12, #749): non-blank, bounded, and free of
/// control or invisible formatting characters.
pub fn check_recognised_word_text(what: &'static str, text: &str) -> Result<(), ValidationError> {
    if text.trim().is_empty() {
        return Err(ValidationError::Invalid {
            what,
            reason: "empty",
        });
    }
    check_text(what, text, MAX_RECOGNISED_WORD_BYTES)?;
    check_clean(what, text)
}

/// Validates the text of a line of page text, as listed or as written in its place (B7-13, #750):
/// not blank, bounded, one line, and free of control or invisible formatting characters.
pub fn check_editable_line_text(what: &'static str, text: &str) -> Result<(), ValidationError> {
    if text.trim().is_empty() {
        return Err(ValidationError::Invalid {
            what,
            reason: "empty",
        });
    }
    check_text(what, text, MAX_EDITABLE_LINE_BYTES)?;
    check_clean(what, text)
}

/// Validates OCR text lines carried by a memory-OCR `EditTextLine` edit or `OcrPageText` response
/// (ADR 0037, #751): non-empty, bounded by [`MAX_OCR_EDIT_LINES`], each line valid as in
/// [`PageText`], and total characters bounded by [`MAX_PAGE_TEXT_CHARS`].
pub fn check_ocr_edit_lines(lines: &[TextLine]) -> Result<(), ValidationError> {
    if lines.is_empty() {
        return Err(ValidationError::Invalid {
            what: "OCR edit lines",
            reason: "empty",
        });
    }
    check_count("OCR edit lines", lines.len(), MAX_OCR_EDIT_LINES)?;
    let mut chars = 0usize;
    for line in lines {
        line.validate()?;
        chars += line.edges.len() - 1;
        check_count("page text characters", chars, MAX_PAGE_TEXT_CHARS)?;
    }
    Ok(())
}

/// Validates texts to be prepared in a `PrepareTextBoxes` batch request (Issue #381).
pub fn check_prepare_text_boxes_request(texts: &[String]) -> Result<(), ValidationError> {
    if texts.is_empty() {
        return Err(ValidationError::Invalid {
            what: "texts to prepare",
            reason: "empty",
        });
    }
    check_count(
        "texts to prepare",
        texts.len(),
        MAX_PREPARE_TEXT_BOXES as u32,
    )?;
    let mut total_bytes: usize = 0;
    for text in texts {
        check_text_box_text(text)?;
        total_bytes = total_bytes.saturating_add(text.len());
    }
    if total_bytes > MAX_PREPARE_TEXT_BOXES_TEXT_BYTES {
        return Err(ValidationError::TooLong {
            what: "texts to prepare total bytes",
            len: total_bytes,
            max: MAX_PREPARE_TEXT_BOXES_TEXT_BYTES,
        });
    }
    Ok(())
}

/// Checks that the sequence of prepared text box models follows the deferred rules (Issue #391):
/// - When `Deferred` appears, at least one `Prepared` must precede it.
/// - Once the first `Deferred` appears, all subsequent models must also be `Deferred`.
pub fn check_prepared_text_boxes_deferred(
    models: &[PreparedTextBoxModel],
) -> Result<(), ValidationError> {
    let mut saw_prepared = false;
    let mut saw_deferred = false;
    for model in models {
        match model {
            PreparedTextBoxModel::Prepared(_) => {
                if saw_deferred {
                    return Err(ValidationError::Invalid {
                        what: "prepared text box models",
                        reason: "non-deferred text box appears after deferred",
                    });
                }
                saw_prepared = true;
            }
            PreparedTextBoxModel::Refused => {
                if saw_deferred {
                    return Err(ValidationError::Invalid {
                        what: "prepared text box models",
                        reason: "non-deferred text box appears after deferred",
                    });
                }
            }
            PreparedTextBoxModel::Deferred => {
                if !saw_prepared {
                    return Err(ValidationError::Invalid {
                        what: "prepared text box models",
                        reason: "deferred text box appears before any prepared text box",
                    });
                }
                saw_deferred = true;
            }
        }
    }
    Ok(())
}

/// Checks that a `TextBoxesPrepared` response matches the number of requested texts (Issue #381)
/// and that any deferred text boxes follow progress and order rules (Issue #391).
pub fn check_prepared_text_boxes_count(
    models: &[PreparedTextBoxModel],
    expected: usize,
) -> Result<(), ValidationError> {
    if models.len() != expected {
        return Err(ValidationError::Invalid {
            what: "prepared text box models",
            reason: "count does not match requested texts",
        });
    }
    check_prepared_text_boxes_deferred(models)?;
    Ok(())
}

impl Validate for TextBoxInfo {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text_box_text(&self.text)?;
        check_text(
            "text box font name",
            &self.font,
            MAX_MODEL_FONT_NAME_BYTES as u32,
        )?;
        check_clean("text box font name", &self.font)?;
        if !(1_000..=2_000).contains(&self.line_step) {
            return Err(ValidationError::OutOfRange {
                what: "text box line step",
            });
        }
        self.style.validate()
    }
}

impl Validate for PrepareTextBoxArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text_box_text(&self.text)
    }
}

impl Validate for RemoveFontArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for SignatureImageArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for AddSignatureImageArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        stamp_png_size(&self.png)?;
        Ok(())
    }
}

impl Validate for PrepareSignatureStampArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }
}

impl Validate for FontInfo {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.name.is_empty() || self.name.len() >= MAX_FONT_NAME_BYTES {
            return Err(ValidationError::Invalid {
                what: "font name",
                reason: "is empty or too long",
            });
        }
        if self.family.is_empty() || self.family.len() >= MAX_FONT_NAME_BYTES {
            return Err(ValidationError::Invalid {
                what: "font family",
                reason: "is empty or too long",
            });
        }
        Ok(())
    }
}

impl Validate for FontImport {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            FontImport::Imported { fonts } => {
                check_count("imported fonts", fonts.len(), MAX_FONTS as u32)?;
                fonts.iter().try_for_each(FontInfo::validate)
            }
            FontImport::Cancelled | FontImport::Refused { .. } => Ok(()),
        }
    }
}

impl Validate for InspectedFont {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.name.is_empty() || self.name.len() >= MAX_FONT_NAME_BYTES {
            return Err(ValidationError::Invalid {
                what: "font name",
                reason: "is empty or too long",
            });
        }
        if self.family.is_empty() || self.family.len() >= MAX_FONT_NAME_BYTES {
            return Err(ValidationError::Invalid {
                what: "font family",
                reason: "is empty or too long",
            });
        }
        if self.face > 1000 {
            return Err(ValidationError::OutOfRange {
                what: "font face index",
            });
        }
        Ok(())
    }
}

impl Validate for TextBoxStyle {
    fn validate(&self) -> Result<(), ValidationError> {
        if !self.size.is_finite() {
            return Err(ValidationError::NotFinite { what: "text size" });
        }
        if !(MIN_TEXT_BOX_SIZE..=MAX_TEXT_BOX_SIZE).contains(&self.size) {
            return Err(ValidationError::OutOfRange { what: "text size" });
        }
        Ok(())
    }
}

/// Longest name of the font of a text box, as the font list's names are (B2-27).
const MAX_MODEL_FONT_NAME_BYTES: usize = 128;

/// The name of a subset font in a file: six capital letters, a plus and the font's name.
fn is_subset_name(base: &str) -> bool {
    let bytes = base.as_bytes();
    (8..=47).contains(&bytes.len())
        && bytes[..6].iter().all(u8::is_ascii_uppercase)
        && bytes[6] == b'+'
        && bytes[7..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

/// A text box model from the worker, from the journal, or from the page's own request (B2-28):
/// everything that is a number or a length is bounded, and every character of the words has a
/// glyph. The font file inside is not looked into here: the worker cuts it again before it uses it.
impl Validate for TextBoxModel {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text_box_text(&self.text)?;
        check_text(
            "text box font name",
            &self.font,
            MAX_MODEL_FONT_NAME_BYTES as u32,
        )?;
        check_clean("text box font name", &self.font)?;
        if !is_subset_name(&self.base) {
            return Err(ValidationError::Invalid {
                what: "text box font",
                reason: "is not named as a subset",
            });
        }
        for value in [
            self.ascent,
            self.descent,
            self.cap_height,
            self.bbox[0],
            self.bbox[1],
            self.bbox[2],
            self.bbox[3],
        ] {
            if value.abs() > 20_000 {
                return Err(ValidationError::OutOfRange {
                    what: "text box font metrics",
                });
            }
        }
        if !(1_000..=2_000).contains(&self.step) {
            return Err(ValidationError::OutOfRange {
                what: "text box line step",
            });
        }
        check_count(
            "text box glyphs",
            self.glyphs.len(),
            MAX_TEXT_BOX_GLYPHS as u32,
        )?;
        let mut chars = HashSet::new();
        let mut advances = std::collections::HashMap::new();
        for glyph in &self.glyphs {
            if glyph.cid == 0 || glyph.advance > 5_000 {
                return Err(ValidationError::OutOfRange {
                    what: "text box glyph",
                });
            }
            if glyph.ch == '\n' || !is_note_text(&glyph.ch.to_string()) || !chars.insert(glyph.ch) {
                return Err(ValidationError::Invalid {
                    what: "text box glyph",
                    reason: "is a control character, or is there twice",
                });
            }
            // One glyph, one width.
            if *advances.entry(glyph.cid).or_insert(glyph.advance) != glyph.advance {
                return Err(ValidationError::Invalid {
                    what: "text box glyph",
                    reason: "has two widths",
                });
            }
        }
        if !self.text.chars().all(|c| c == '\n' || chars.contains(&c)) {
            return Err(ValidationError::Invalid {
                what: "text box glyphs",
                reason: "miss a character of the text",
            });
        }
        if self.subset.len() < 12 || self.subset.len() > MAX_TEXT_BOX_SUBSET_BYTES {
            return Err(ValidationError::OutOfRange {
                what: "text box font subset",
            });
        }
        if self.subset[..4] != [0, 1, 0, 0] {
            return Err(ValidationError::Invalid {
                what: "text box font subset",
                reason: "is not TrueType",
            });
        }
        Ok(())
    }
}

impl Validate for SourceTextBox {
    fn validate(&self) -> Result<(), ValidationError> {
        self.rect.validate()?;
        check_text_box_text(&self.text)?;
        if self.font_family.is_empty() || self.font_family.len() >= MAX_FONT_NAME_BYTES {
            return Err(ValidationError::Invalid {
                what: "font family",
                reason: "is empty or too long",
            });
        }
        check_clean("font family", &self.font_family)?;
        if let Some(callout) = &self.callout {
            callout.validate()?;
        }
        self.style.validate()
    }
}

impl Validate for InsertedTextBox {
    fn validate(&self) -> Result<(), ValidationError> {
        self.rect.validate()?;
        self.model.validate()?;
        if let Some(callout) = &self.callout {
            callout.validate()?;
        }
        self.style.validate()
    }
}

/// A form field's value (B2-09): within the limit, and only text (it may be empty, and may have
/// several lines).
pub fn check_field_value(value: &str) -> Result<(), ValidationError> {
    check_text("field value", value, MAX_FIELD_VALUE_BYTES)?;
    if !is_note_text(value) {
        return Err(ValidationError::Invalid {
            what: "field value",
            reason: "contains control or invisible formatting characters",
        });
    }
    Ok(())
}

/// Checks that a form field identifier is non-zero (B7-05, #687, ADR 0030).
pub fn check_field_id(field: FieldId) -> Result<(), ValidationError> {
    if field.0 == 0 {
        return Err(ValidationError::Invalid {
            what: "form field",
            reason: "zero field id",
        });
    }
    Ok(())
}

/// Checks a form field widget rectangle (B7-05, #687, ADR 0030): finite, upright, within page
/// coordinate bounds, and at least `MIN_FIELD_SIDE_PT` on each side.
pub fn check_field_rect(rect: &Rect) -> Result<(), ValidationError> {
    rect.validate()?;
    if rect.x1 - rect.x0 < MIN_FIELD_SIDE_PT || rect.y1 - rect.y0 < MIN_FIELD_SIDE_PT {
        return Err(ValidationError::Invalid {
            what: "form field rectangle",
            reason: "too small, or upside down",
        });
    }
    Ok(())
}

/// Checks a partial form field name (`/T`, B7-05, #687, ADR 0030): non-blank, within
/// `MAX_FIELD_NAME_BYTES`, without `.`, control characters, or invisible formatting characters.
pub fn check_field_name(name: &str) -> Result<(), ValidationError> {
    if name.trim().is_empty() {
        return Err(ValidationError::Invalid {
            what: "field name",
            reason: "is blank",
        });
    }
    check_text("field name", name, MAX_FIELD_NAME_BYTES)?;
    if name.contains('.') {
        return Err(ValidationError::Invalid {
            what: "field name",
            reason: "contains '.'",
        });
    }
    check_field_text_line("field name", name)
}

/// Checks a checkbox or radio button export value / on-state name (B7-05, #687, ADR 0030).
pub fn check_field_export_value(value: &str) -> Result<(), ValidationError> {
    if value.trim().is_empty() {
        return Err(ValidationError::Invalid {
            what: "field export value",
            reason: "is blank",
        });
    }
    if value == "Off" {
        return Err(ValidationError::Invalid {
            what: "field export value",
            reason: "cannot be Off",
        });
    }
    check_text("field export value", value, MAX_FIELD_NAME_BYTES)?;
    check_field_text_line("field export value", value)
}

/// Checks a form field tooltip (`/TU`, B7-05, #687, ADR 0030). Empty string is allowed (removes
/// `/TU` on update).
pub fn check_field_tooltip(tooltip: &str) -> Result<(), ValidationError> {
    check_text("field tooltip", tooltip, MAX_FIELD_TOOLTIP_BYTES)?;
    check_field_text_line("field tooltip", tooltip)
}

/// Checks a form field border width (`/BS /W`, B7-05, #687, ADR 0030).
pub fn check_field_border_width(width: f32) -> Result<(), ValidationError> {
    if !width.is_finite() {
        return Err(ValidationError::NotFinite {
            what: "field border width",
        });
    }
    if !(MIN_FIELD_BORDER_WIDTH_PT..=MAX_FIELD_BORDER_WIDTH_PT).contains(&width) {
        return Err(ValidationError::OutOfRange {
            what: "field border width",
        });
    }
    Ok(())
}

/// Checks a form field font size in `/DA` (`0.0` = auto, or
/// `MIN_FIELD_FONT_SIZE_PT..=MAX_FIELD_FONT_SIZE_PT`, B7-05, #687, ADR 0030).
pub fn check_field_font_size(size: f32) -> Result<(), ValidationError> {
    if !size.is_finite() {
        return Err(ValidationError::NotFinite {
            what: "field font size",
        });
    }
    if !(size == 0.0 || (MIN_FIELD_FONT_SIZE_PT..=MAX_FIELD_FONT_SIZE_PT).contains(&size)) {
        return Err(ValidationError::OutOfRange {
            what: "field font size",
        });
    }
    Ok(())
}

/// Checks a text field's `/MaxLen` value (`1..=MAX_FIELD_MAX_LEN`, B7-05, #687, ADR 0030).
pub fn check_field_max_len(max_len: u32) -> Result<(), ValidationError> {
    if max_len == 0 || max_len > MAX_FIELD_MAX_LEN {
        return Err(ValidationError::OutOfRange {
            what: "field length limit",
        });
    }
    Ok(())
}

/// Checks a combo box or list box option list (`/Opt`, B7-05, #687, ADR 0030).
pub fn check_field_options(options: &[FieldOption]) -> Result<(), ValidationError> {
    check_count("field options", options.len(), MAX_FIELD_OPTIONS)?;
    for option in options {
        check_text("field option", &option.value, MAX_TEXT_BYTES)?;
        check_field_text_line("field option", &option.value)?;
        check_text("field option label", &option.label, MAX_TEXT_BYTES)?;
        check_field_text_line("field option label", &option.label)?;
    }
    Ok(())
}

/// Checks [`NewFieldProperties`] for [`Edit::AddField`] (B7-05, #687, ADR 0030).
pub fn check_new_field_properties(
    kind: NewFieldKind,
    properties: &NewFieldProperties,
) -> Result<(), ValidationError> {
    if let Some(name) = &properties.name {
        check_field_name(name)?;
    }
    if let Some(tooltip) = &properties.tooltip {
        check_field_tooltip(tooltip)?;
    }
    check_field_border_width(properties.border_width)?;
    check_field_font_size(properties.font_size)?;

    if let Some(group) = properties.radio_group {
        if kind != NewFieldKind::Radio {
            return Err(ValidationError::Invalid {
                what: "radio group",
                reason: "only valid for radio fields",
            });
        }
        check_field_id(group)?;
        if properties.name.is_some() {
            return Err(ValidationError::Invalid {
                what: "field name",
                reason: "cannot rename when joining an existing radio group",
            });
        }
    }

    if kind != NewFieldKind::Text {
        if properties.multiline
            || properties.max_len.is_some()
            || properties.comb
            || properties.do_not_scroll
            || properties.do_not_spell_check
        {
            return Err(ValidationError::Invalid {
                what: "text field property",
                reason: "only valid for text fields",
            });
        }
    } else {
        if let Some(max_len) = properties.max_len {
            check_field_max_len(max_len)?;
        }
        if properties.comb && (properties.max_len.is_none() || properties.multiline) {
            return Err(ValidationError::Invalid {
                what: "comb text field",
                reason: "requires maxLen and single-line mode",
            });
        }
    }

    if !matches!(kind, NewFieldKind::Checkbox | NewFieldKind::Radio) {
        if properties.export_value.is_some() || properties.checked {
            return Err(ValidationError::Invalid {
                what: "button property",
                reason: "only valid for checkbox or radio fields",
            });
        }
    } else if let Some(export_value) = &properties.export_value {
        check_field_export_value(export_value)?;
    }

    if !matches!(kind, NewFieldKind::Combo | NewFieldKind::List) {
        if !properties.options.is_empty() {
            return Err(ValidationError::Invalid {
                what: "field options",
                reason: "only valid for combo or list fields",
            });
        }
    } else {
        check_field_options(&properties.options)?;
    }
    if kind != NewFieldKind::Combo && properties.editable {
        return Err(ValidationError::Invalid {
            what: "editable",
            reason: "only valid for combo fields",
        });
    }

    if let Some(default_value) = &properties.default_value {
        check_field_value(default_value)?;
        match kind {
            NewFieldKind::Text => {
                if !properties.multiline && default_value.contains('\n') {
                    return Err(ValidationError::Invalid {
                        what: "field default value",
                        reason: "single-line field cannot contain line breaks",
                    });
                }
                if let Some(max_len) = properties.max_len
                    && default_value.chars().count() > max_len as usize
                {
                    return Err(ValidationError::Invalid {
                        what: "field default value",
                        reason: "exceeds maxLen",
                    });
                }
            }
            NewFieldKind::Combo | NewFieldKind::List => {
                if default_value.contains('\n') {
                    return Err(ValidationError::Invalid {
                        what: "field default value",
                        reason: "choice field value cannot contain line breaks",
                    });
                }
                if !default_value.is_empty()
                    && !properties.editable
                    && !properties
                        .options
                        .iter()
                        .any(|opt| opt.value == *default_value)
                {
                    return Err(ValidationError::Invalid {
                        what: "field default value",
                        reason: "not one of the field's options",
                    });
                }
            }
            NewFieldKind::Checkbox | NewFieldKind::Radio | NewFieldKind::Signature => {
                return Err(ValidationError::Invalid {
                    what: "field default value",
                    reason: "not valid for this field kind",
                });
            }
        }
    }
    Ok(())
}

/// Checks [`FieldPropertiesPatch`] for [`Edit::UpdateField`] (B7-05, #687, ADR 0030).
pub fn check_field_properties_patch(
    properties: &FieldPropertiesPatch,
) -> Result<(), ValidationError> {
    if properties.is_empty() {
        return Err(ValidationError::Invalid {
            what: "field properties",
            reason: "changes nothing",
        });
    }
    if let Some(name) = &properties.name {
        check_field_name(name)?;
    }
    if let Some(tooltip) = &properties.tooltip {
        check_field_tooltip(tooltip)?;
    }
    if let Some(border_width) = properties.border_width {
        check_field_border_width(border_width)?;
    }
    if let Some(font_size) = properties.font_size {
        check_field_font_size(font_size)?;
    }
    if let Some(default_value) = &properties.default_value {
        check_field_value(default_value)?;
    }
    if let Some(FieldMaxLen::Limit(max_len)) = properties.max_len {
        check_field_max_len(max_len)?;
    }
    if properties.comb == Some(true) {
        if properties.max_len == Some(FieldMaxLen::Unlimited) {
            return Err(ValidationError::Invalid {
                what: "comb text field",
                reason: "requires maxLen",
            });
        }
        if properties.multiline == Some(true) {
            return Err(ValidationError::Invalid {
                what: "comb text field",
                reason: "cannot be multiline",
            });
        }
    }
    if let Some(export_value) = &properties.export_value {
        check_field_export_value(export_value)?;
    }
    if let Some(options) = &properties.options {
        check_field_options(options)?;
    }
    Ok(())
}

impl Validate for FormField {
    fn validate(&self) -> Result<(), ValidationError> {
        self.rect.validate()?;
        if let Some(label) = &self.label {
            check_text("field label", label, MAX_TEXT_BYTES)?;
            check_clean("field label", label)?;
        }
        check_field_value(&self.value)?;
        if let Some(on_value) = &self.on_value {
            check_text("field on value", on_value, MAX_TEXT_BYTES)?;
            check_field_text_line("field on value", on_value)?;
        }
        check_count("field options", self.options.len(), MAX_FIELD_OPTIONS)?;
        for option in &self.options {
            check_text("field option", &option.value, MAX_TEXT_BYTES)?;
            check_field_text_line("field option", &option.value)?;
            check_text("field option label", &option.label, MAX_TEXT_BYTES)?;
            check_field_text_line("field option label", &option.label)?;
        }
        if let Some(max_len) = self.max_len
            && max_len == 0
        {
            return Err(ValidationError::OutOfRange {
                what: "field length limit",
            });
        }
        Ok(())
    }
}

impl Validate for EditableFormField {
    fn validate(&self) -> Result<(), ValidationError> {
        check_field_id(self.id)?;
        check_field_id(self.group)?;
        if self.widget_count == 0 || self.widget_count > MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "field widget count",
            });
        }
        self.rect.validate()?;
        check_text("field name", &self.name, MAX_FIELD_NAME_BYTES)?;
        check_field_text_line("field name", &self.name)?;
        check_text(
            "field ancestor prefix",
            &self.ancestor_prefix,
            MAX_TEXT_BYTES,
        )?;
        check_field_text_line("field ancestor prefix", &self.ancestor_prefix)?;
        check_text("field tooltip", &self.tooltip, MAX_FIELD_TOOLTIP_BYTES)?;
        check_clean("field tooltip", &self.tooltip)?;
        if let Some(width) = self.border_width {
            check_field_border_width(width)?;
        }
        if let Some(size) = self.font_size {
            check_field_font_size(size)?;
        }
        check_field_value(&self.default_value)?;
        if self.password && !self.default_value.is_empty() {
            return Err(ValidationError::Invalid {
                what: "password field default value",
                reason: "must be empty",
            });
        }
        if !self.multiline && self.default_value.contains('\n') {
            return Err(ValidationError::Invalid {
                what: "field default value",
                reason: "single-line field cannot contain line breaks",
            });
        }
        if let FieldMaxLenValue::Limit(max_len) = self.max_len {
            check_field_max_len(max_len)?;
        }
        if let Some(export_value) = &self.export_value {
            check_text("field export value", export_value, MAX_FIELD_NAME_BYTES)?;
            check_field_text_line("field export value", export_value)?;
        }
        check_field_options(&self.options)?;
        Ok(())
    }
}

impl Validate for PageFieldProperties {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            PageFieldProperties::Usable { fields } => {
                check_count("page field properties", fields.len(), MAX_FIELDS_PER_PAGE)?;
                let mut ids = HashSet::new();
                for field in fields {
                    if !ids.insert(field.id) {
                        return Err(ValidationError::Invalid {
                            what: "page field properties",
                            reason: "a field appears twice",
                        });
                    }
                    field.validate()?;
                }
                Ok(())
            }
            PageFieldProperties::Unusable { .. } => Ok(()),
        }
    }
}

/// One line of text of a field that is not the field's own text: no line breaks either.
fn check_field_text_line(what: &'static str, text: &str) -> Result<(), ValidationError> {
    if !is_note_text(text) || text.contains('\n') {
        return Err(ValidationError::Invalid {
            what,
            reason: "contains control or invisible formatting characters",
        });
    }
    Ok(())
}

impl Validate for PageAnnotation {
    fn validate(&self) -> Result<(), ValidationError> {
        self.rect.validate()?;
        if let Some(picture) = &self.picture {
            check_angle(picture.angle)?;
            for side in [picture.width, picture.height] {
                if !side.is_finite() || side <= 0.0 || side > MAX_PAGE_SIDE_PT {
                    return Err(ValidationError::OutOfRange {
                        what: "picture size",
                    });
                }
            }
        }
        if self.kind == AnnotationKind::Symbol && self.symbol.is_none() {
            return Err(ValidationError::Invalid {
                what: "symbol annotation",
                reason: "missing symbol kind",
            });
        }
        if (self.symbol.is_some() || self.symbol_color.is_some())
            && self.kind != AnnotationKind::Symbol
        {
            return Err(ValidationError::Invalid {
                what: "symbol annotation",
                reason: "only symbol annotations can have symbol kind or color",
            });
        }
        if let Some(text) = &self.text {
            check_cleaned_note("note text", text, MAX_NOTE_TEXT_BYTES)?;
        }
        if let Some(line_ends) = &self.line_ends {
            if !matches!(self.kind, AnnotationKind::Line | AnnotationKind::Arrow) {
                return Err(ValidationError::Invalid {
                    what: "annotation line ends",
                    reason: "only lines and arrows can have line ends",
                });
            }
            line_ends.validate()?;
        }
        if (self.shape_color.is_some() || self.shape_width.is_some())
            && !matches!(
                self.kind,
                AnnotationKind::Rectangle
                    | AnnotationKind::Ellipse
                    | AnnotationKind::Line
                    | AnnotationKind::Arrow
                    | AnnotationKind::Polygon
                    | AnnotationKind::PolyLine
            )
        {
            return Err(ValidationError::Invalid {
                what: "shape style",
                reason: "only shapes can have shape color or width",
            });
        }
        if let Some(vertices) = &self.vertices {
            let min = match self.kind {
                AnnotationKind::Polygon => 3,
                AnnotationKind::PolyLine => 2,
                _ => {
                    return Err(ValidationError::Invalid {
                        what: "annotation vertices",
                        reason: "only polygons and polylines can have vertices",
                    });
                }
            };
            if vertices.len() < min {
                return Err(ValidationError::Invalid {
                    what: "annotation vertices",
                    reason: "too few vertices",
                });
            }
            check_count("annotation vertices", vertices.len(), MAX_SHAPE_VERTICES)?;
            for point in vertices {
                point.validate()?;
            }
        }
        if self.shape_cloudy
            && !matches!(
                self.kind,
                AnnotationKind::Rectangle | AnnotationKind::Polygon
            )
        {
            return Err(ValidationError::Invalid {
                what: "shape cloudy",
                reason: "only rectangles and polygons can be cloudy",
            });
        }
        if let Some(callout) = &self.callout {
            if self.kind != AnnotationKind::TextBox {
                return Err(ValidationError::Invalid {
                    what: "annotation callout",
                    reason: "only text boxes can have a callout line",
                });
            }
            callout.validate()?;
        }
        if let Some(author) = &self.author {
            check_read_author("annotation author", author)?;
        }
        if let Some(date) = &self.date {
            date.validate()?;
        }
        check_count(
            "annotation replies",
            self.replies.len(),
            MAX_ANNOTATIONS_PER_PAGE,
        )?;
        for reply in &self.replies {
            reply.validate()?;
        }
        Ok(())
    }
}

impl Validate for AnnotationReply {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.id.0 == 0 {
            return Err(ValidationError::Invalid {
                what: "annotation reply",
                reason: "zero id",
            });
        }
        check_cleaned_note("reply text", &self.text, MAX_NOTE_TEXT_BYTES)?;
        if let Some(author) = &self.author {
            check_read_author("reply author", author)?;
        }
        if let Some(date) = &self.date {
            date.validate()?;
        }
        Ok(())
    }
}

/// Checks an author name read from an untrusted PDF annotation (`/T`).
fn check_read_author(what: &'static str, author: &str) -> Result<(), ValidationError> {
    if author.is_empty() {
        return Err(ValidationError::Invalid {
            what,
            reason: "empty author",
        });
    }
    check_text(what, author, MAX_TEXT_BYTES)?;
    check_clean(what, author)
}

/// Checks a user-entered display name for `Settings::author_name` (B5-08, ADR 0035): single line,
/// at most `MAX_AUTHOR_NAME_CHARS` Unicode scalar values, no control characters or invisible
/// formatting characters. Empty or whitespace-only is allowed and treated as unset.
pub fn check_author_name(name: &str) -> Result<(), ValidationError> {
    let chars = name.chars().count();
    if chars > MAX_AUTHOR_NAME_CHARS {
        return Err(ValidationError::TooLong {
            what: "author display name",
            len: chars,
            max: MAX_AUTHOR_NAME_CHARS,
        });
    }
    if name
        .chars()
        .any(|c| c.is_control() || is_invisible_format(c))
    {
        return Err(ValidationError::Invalid {
            what: "author display name",
            reason: "contains control or invisible formatting characters",
        });
    }
    Ok(())
}

/// Checks a main-process-filled `author` name stored in an `Edit` or recovery journal: must be
/// non-empty, already trimmed, and valid per [`check_author_name`].
pub fn check_stored_author_name(name: &str) -> Result<(), ValidationError> {
    check_author_name(name)?;
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name {
        return Err(ValidationError::Invalid {
            what: "annotation author",
            reason: "must be non-empty and trimmed",
        });
    }
    Ok(())
}

/// Normalizes `Settings::author_name`: trims surrounding whitespace and treats whitespace-only as
/// unset (`None`).
pub fn normalize_author_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Whether the current user may edit a reply with `reply_author` under ADR 0035 Option 4A:
/// allowed when the reply has no author, or when its author equals the user's current non-empty
/// display name (after collapsing whitespace identically to how `/T` is read).
pub fn can_edit_reply(reply_author: Option<&str>, current_author: &str) -> bool {
    match reply_author {
        None => true,
        Some(author) => {
            let current = crate::text::clean_display_text(current_author, MAX_TEXT_BYTES as usize);
            !current.is_empty() && author == current
        }
    }
}

/// Pages an edit names: some, at most `MAX_PAGE_COUNT`, none twice.
fn check_page_list(what: &'static str, pages: &[u32]) -> Result<(), ValidationError> {
    if pages.is_empty() {
        return Err(ValidationError::Invalid {
            what,
            reason: "empty",
        });
    }
    check_count(what, pages.len(), MAX_PAGE_COUNT)?;
    let unique: HashSet<u32> = pages.iter().copied().collect();
    if unique.len() != pages.len() {
        return Err(ValidationError::Invalid {
            what,
            reason: "a page appears twice",
        });
    }
    Ok(())
}

/// A display name is a bare file name; anything that looks like a path is a bug.
fn check_display_name(name: &str) -> Result<(), ValidationError> {
    check_text("display name", name, MAX_DISPLAY_NAME_BYTES)?;
    if name.contains(['/', '\\', ':']) {
        return Err(ValidationError::Invalid {
            what: "display name",
            reason: "contains path separators",
        });
    }
    Ok(())
}

impl Validate for RecentFile {
    fn validate(&self) -> Result<(), ValidationError> {
        check_display_name(&self.display_name)
    }
}

/// The recent files list the frontend gets (#73).
impl Validate for [RecentFile] {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("recent files", self.len(), MAX_RECENT_FILES)?;
        self.iter().try_for_each(RecentFile::validate)
    }
}

impl Validate for SensitiveFile {
    fn validate(&self) -> Result<(), ValidationError> {
        check_display_name(&self.display_name)
    }
}

/// The list of files marked as sensitive on this computer that the frontend gets (B3-05).
impl Validate for [SensitiveFile] {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("sensitive files", self.len(), MAX_SENSITIVE_FILES)?;
        self.iter().try_for_each(SensitiveFile::validate)
    }
}

impl Validate for SensitiveArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        self.password.as_ref().map_or(Ok(()), check_password)
    }
}

/// The farthest a time zone is from UTC, in minutes (UTC+14:00; the farthest west is -12:00).
const MAX_UTC_OFFSET_MINUTES: i16 = 14 * 60;

impl Validate for StoreCertificate {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text(
            "certificate subject",
            &self.subject,
            MAX_SIGNATURE_TEXT_BYTES,
        )?;
        check_clean("certificate subject", &self.subject)?;
        check_text("certificate issuer", &self.issuer, MAX_SIGNATURE_TEXT_BYTES)?;
        check_clean("certificate issuer", &self.issuer)?;
        Ok(())
    }
}

/// The store certificates listed for the signing dialog (B3-06, B9-04): bounded in count, and
/// at most one is marked as used last.
impl Validate for [StoreCertificate] {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count(
            "store certificates",
            self.len(),
            MAX_STORE_CERTIFICATES as u32,
        )?;
        if self.iter().filter(|cert| cert.last_used).count() > 1 {
            return Err(ValidationError::Invalid {
                what: "store certificates",
                reason: "more than one certificate is marked as last used",
            });
        }
        self.iter().try_for_each(StoreCertificate::validate)
    }
}

impl Validate for SignArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if let SigningKey::File(SigningFileKey { password, .. }) = &self.key {
            check_password(password)?;
        }
        if let Some(SignaturePlace::Field { field: 0, .. }) = self.place {
            return Err(ValidationError::OutOfRange {
                what: "signature field",
            });
        }
        if let Some(reason) = &self.reason {
            check_signing_text("signing reason", reason, MAX_SIGNING_REASON_BYTES)?;
        }
        if !(-MAX_UTC_OFFSET_MINUTES..=MAX_UTC_OFFSET_MINUTES).contains(&self.utc_offset_minutes) {
            return Err(ValidationError::OutOfRange { what: "time zone" });
        }
        Ok(())
    }
}

/// Words a signature gives (B3-06): its reason, or its signer as the certificate names them. One
/// line of plain words: some, bounded, without line breaks, controls or invisible formatting.
pub fn check_signing_text(what: &'static str, text: &str, max: u32) -> Result<(), ValidationError> {
    check_text(what, text, max)?;
    if text.trim().is_empty() || !is_clean_display_text(text) || text.contains(['\n', '\r']) {
        return Err(ValidationError::Invalid {
            what,
            reason: "not one line of plain words",
        });
    }
    Ok(())
}

/// Text the page copies from a sensitive document (B3-05), which the main process puts on the
/// clipboard: some, bounded, and without NUL, where the clipboard's text would end.
pub fn check_clipboard_text(text: &str) -> Result<(), ValidationError> {
    if text.is_empty() {
        return Err(ValidationError::Invalid {
            what: "clipboard text",
            reason: "empty",
        });
    }
    check_text("clipboard text", text, MAX_CLIPBOARD_TEXT_BYTES)?;
    if text.contains('\u{0}') {
        return Err(ValidationError::Invalid {
            what: "clipboard text",
            reason: "contains a NUL character",
        });
    }
    Ok(())
}

impl Validate for DocumentInfo {
    fn validate(&self) -> Result<(), ValidationError> {
        check_display_name(&self.display_name)?;
        check_count("pages", self.pages.len(), MAX_PAGE_COUNT)?;
        self.pages.iter().try_for_each(PageSize::validate)?;
        check_page_labels(self.page_labels.as_deref(), self.pages.len())?;
        if self.hidden_layer_count > MAX_LAYER_OCG_INSPECT {
            return Err(ValidationError::OutOfRange {
                what: "hidden layer count",
            });
        }
        self.security.validate()
    }
}

impl Validate for IpcError {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text("error message", &self.message, MAX_ERROR_MESSAGE_BYTES)
    }
}

/// Checks an optional opaque speech voice id (B6-14, #599).
pub fn check_speech_voice_id(id: &str) -> Result<(), ValidationError> {
    if id.is_empty() {
        return Err(ValidationError::Invalid {
            what: "speech voice id",
            reason: "empty",
        });
    }
    check_text("speech voice id", id, MAX_SPEECH_VOICE_ID_BYTES)?;
    if id.contains('\u{0}') {
        return Err(ValidationError::Invalid {
            what: "speech voice id",
            reason: "contains a NUL character",
        });
    }
    Ok(())
}

/// Checks a speaking rate (B6-14, #599).
pub fn check_speech_rate(rate: f64) -> Result<(), ValidationError> {
    if !rate.is_finite() {
        return Err(ValidationError::NotFinite {
            what: "speech rate",
        });
    }
    if !(MIN_SPEECH_RATE..=MAX_SPEECH_RATE).contains(&rate) {
        return Err(ValidationError::OutOfRange {
            what: "speech rate",
        });
    }
    Ok(())
}

impl Validate for SpeakArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.text.trim().is_empty() {
            return Err(ValidationError::Invalid {
                what: "speech text",
                reason: "empty",
            });
        }
        check_text("speech text", &self.text, MAX_SPEECH_TEXT_BYTES)?;
        if self.text.contains('\u{0}') {
            return Err(ValidationError::Invalid {
                what: "speech text",
                reason: "contains a NUL character",
            });
        }
        if let Some(voice_id) = &self.voice_id {
            check_speech_voice_id(voice_id)?;
        }
        check_speech_rate(self.rate)
    }
}

impl Validate for Settings {
    fn validate(&self) -> Result<(), ValidationError> {
        if let Some(code) = &self.ocr_language
            && !is_language_name(code)
        {
            return Err(ValidationError::Invalid {
                what: "OCR language",
                reason: "not the code of a language",
            });
        }
        if let Some(voice_id) = &self.speech_voice_id {
            check_speech_voice_id(voice_id)?;
        }
        check_speech_rate(self.speech_rate)?;
        check_author_name(&self.author_name)
    }
}

impl Validate for RemoveLanguageArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if !is_language_name(&self.code) {
            return Err(ValidationError::Invalid {
                what: "OCR language",
                reason: "not the code of a language",
            });
        }
        Ok(())
    }
}

impl Validate for OcrLanguages {
    fn validate(&self) -> Result<(), ValidationError> {
        // Those that came with the app are few; the user's are bounded.
        check_count(
            "OCR languages",
            self.languages.len(),
            MAX_IMPORTED_LANGUAGES + 16,
        )?;
        let mut seen = HashSet::new();
        for language in &self.languages {
            if !is_language_name(&language.code) || !seen.insert(language.code.as_str()) {
                return Err(ValidationError::Invalid {
                    what: "OCR languages",
                    reason: "a code that is not one, or that appears twice",
                });
            }
            if language.bytes > MAX_LANGUAGE_DATA_BYTES as u64 {
                return Err(ValidationError::OutOfRange {
                    what: "language data size",
                });
            }
        }
        if let Some(automatic) = &self.automatic
            && !seen.contains(automatic.as_str())
        {
            return Err(ValidationError::Invalid {
                what: "OCR languages",
                reason: "the automatic language is not installed",
            });
        }
        Ok(())
    }
}

impl Validate for OcrProgress {
    fn validate(&self) -> Result<(), ValidationError> {
        let consistent = self.pages <= MAX_PAGE_COUNT
            && self.checked <= self.pages
            && self.scans <= self.checked
            && u64::from(self.recognised) + u64::from(self.failed) <= u64::from(self.scans);
        if !consistent {
            return Err(ValidationError::Invalid {
                what: "OCR progress",
                reason: "the counts do not add up",
            });
        }
        Ok(())
    }
}

impl Validate for OpenEvent {
    fn validate(&self) -> Result<(), ValidationError> {
        match self {
            OpenEvent::DragHover { .. }
            | OpenEvent::TabLimit { .. }
            | OpenEvent::CaptureProtection { .. } => Ok(()),
            OpenEvent::ExplorerCreate { status } => match status {
                crate::types::ExplorerCreateStatus::Done { pages, .. }
                    if *pages == 0 || *pages > MAX_PAGE_COUNT =>
                {
                    Err(ValidationError::OutOfRange { what: "page count" })
                }
                _ => Ok(()),
            },
            OpenEvent::Ocr { progress, .. } => progress.validate(),
            OpenEvent::OcrPage { page_index, .. } => {
                if *page_index >= MAX_PAGE_COUNT {
                    return Err(ValidationError::OutOfRange { what: "page index" });
                }
                Ok(())
            }
            OpenEvent::CloseRequested { tabs } => check_count("unsaved tabs", tabs.len(), MAX_TABS),
            OpenEvent::Opening { display_name, .. }
            | OpenEvent::PasswordNeeded { display_name, .. } => check_display_name(display_name),
            OpenEvent::Opened { info, .. } => info.validate(),
            OpenEvent::Failed {
                display_name,
                error,
                ..
            } => {
                check_display_name(display_name)?;
                error.validate()
            }
        }
    }
}

impl Validate for WorkerAttachment {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text("attachment name", &self.name, MAX_ATTACHMENT_NAME_BYTES)?;
        if let Some(desc) = &self.description {
            check_text("attachment description", desc, MAX_ATTACHMENT_DESC_BYTES)?;
        }
        if let AttachmentSource::Page { page } = self.source
            && page >= MAX_PAGE_COUNT
        {
            return Err(ValidationError::OutOfRange { what: "page index" });
        }
        Ok(())
    }
}

impl Validate for AttachmentInfo {
    fn validate(&self) -> Result<(), ValidationError> {
        check_text("attachment name", &self.name, MAX_ATTACHMENT_NAME_BYTES)?;
        check_text(
            "attachment extension",
            &self.extension,
            MAX_ATTACHMENT_NAME_BYTES,
        )?;
        if let Some(desc) = &self.description {
            check_text("attachment description", desc, MAX_ATTACHMENT_DESC_BYTES)?;
        }
        if let AttachmentSource::Page { page } = self.source
            && page >= MAX_PAGE_COUNT
        {
            return Err(ValidationError::OutOfRange { what: "page index" });
        }
        Ok(())
    }
}

impl Validate for SaveAttachmentResult {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.bytes > MAX_DOCUMENT_BYTES {
            return Err(ValidationError::OutOfRange {
                what: "attachment bytes",
            });
        }
        Ok(())
    }
}

/// A search of the text index (B3-21) takes the same queries as a search of one document.
impl Validate for IndexSearchArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.query.is_empty() {
            return Err(ValidationError::Invalid {
                what: "search query",
                reason: "empty",
            });
        }
        check_text("search query", &self.query, MAX_QUERY_BYTES)
    }
}

/// A piece of a snippet: text as it is copied, its spaces collapsed, of at most `max` characters.
fn check_snippet_text(what: &'static str, text: &str, max: u32) -> Result<(), ValidationError> {
    let len = text.chars().count();
    if len > max as usize {
        return Err(ValidationError::TooLong {
            what,
            len,
            max: max as usize,
        });
    }
    if !is_clean_copy_text(text) || text.contains("  ") {
        return Err(ValidationError::Invalid {
            what,
            reason: "not plain text",
        });
    }
    Ok(())
}

impl Validate for IndexSnippet {
    fn validate(&self) -> Result<(), ValidationError> {
        check_snippet_text("text before a hit", &self.before, MAX_INDEX_SNIPPET_CHARS)?;
        check_snippet_text("text after a hit", &self.after, MAX_INDEX_SNIPPET_CHARS)?;
        // As many characters as the query, at most, which has no more characters than bytes.
        check_snippet_text("words found", &self.matched, MAX_QUERY_BYTES)?;
        if self.matched.is_empty() {
            return Err(ValidationError::Invalid {
                what: "words found",
                reason: "empty",
            });
        }
        Ok(())
    }
}

/// What a search of the text index sends the frontend (B3-21): a file name and no path, a bounded
/// list of pages in order, and snippets of plain text.
impl Validate for IndexSearchEvent {
    fn validate(&self) -> Result<(), ValidationError> {
        let IndexSearchEvent::Found {
            display_name,
            total_hits,
            pages,
            pages_with_hits,
            ..
        } = self
        else {
            return Ok(());
        };
        check_display_name(display_name)?;
        check_count("pages with hits", pages.len(), MAX_INDEX_PAGES_PER_DOCUMENT)?;
        if *total_hits > MAX_SEARCH_HITS {
            return Err(ValidationError::OutOfRange { what: "hits" });
        }
        if pages.is_empty() || (*pages_with_hits as usize) < pages.len() {
            return Err(ValidationError::Invalid {
                what: "pages with hits",
                reason: "not as many as listed",
            });
        }
        if !pages
            .windows(2)
            .all(|pair| pair[0].page_index < pair[1].page_index)
        {
            return Err(ValidationError::Invalid {
                what: "pages with hits",
                reason: "not in page order",
            });
        }
        let mut listed: u64 = 0;
        for page in pages {
            if page.hits == 0 {
                return Err(ValidationError::Invalid {
                    what: "page with hits",
                    reason: "has none",
                });
            }
            check_page_index(page.page_index, MAX_PAGE_COUNT)?;
            page.snippet.validate()?;
            listed += u64::from(page.hits);
        }
        if listed > u64::from(*total_hits) {
            return Err(ValidationError::Invalid {
                what: "hits",
                reason: "more on the pages than in the document",
            });
        }
        Ok(())
    }
}

impl Validate for CompareTextArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.doc_a == self.doc_b {
            return Err(ValidationError::Invalid {
                what: "compare text arguments",
                reason: "cannot compare a document with itself",
            });
        }
        Ok(())
    }
}

impl Validate for ExportCompareTextArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.doc_a == self.doc_b {
            return Err(ValidationError::Invalid {
                what: "export compare text arguments",
                reason: "cannot compare a document with itself",
            });
        }
        Ok(())
    }
}

impl Validate for TextDiffItem {
    fn validate(&self) -> Result<(), ValidationError> {
        if self.page_a >= MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "diff item page_a",
            });
        }
        if self.page_b >= MAX_PAGE_COUNT {
            return Err(ValidationError::OutOfRange {
                what: "diff item page_b",
            });
        }
        check_text("diff deleted text", &self.deleted, MAX_COMPARE_TEXT_BYTES)?;
        check_text("diff inserted text", &self.inserted, MAX_COMPARE_TEXT_BYTES)?;
        Ok(())
    }
}

impl Validate for CompareTextResult {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("diff items", self.items.len(), MAX_COMPARE_DIFF_ITEMS)?;
        for item in &self.items {
            item.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        AnnotationId, AnnotationKind, BatesMark, BlockedAction, BookmarkId, CompareExportFormat,
        CropMargins, DocumentId, DocumentPermissions, ErrorCode, FieldId, FieldKind, FieldOption,
        FontId, HeaderFooterMarks, HighlightColor, HighlightMark, ImageQuality, IndexEntryId,
        IndexPageHits, InkColor, InkWidth, LinkId, NewLinkTarget, PageNumberMark, PictureView,
        RecentId, Recovery, RequestId, Restrictions, Rgb, Rotation, SecurityFinding, SourceId,
        StampImageId, StampName, SymbolKind, TabId, TextAlign, TextBoxInfo, TextBoxModelId,
        TextMarkKind, UnverifiableReason, WatermarkPages, WatermarkPlace,
    };
    use crate::worker::{ModelGlyph, WorkerErrorCode};

    fn page(width_pt: f32, height_pt: f32) -> PageSize {
        PageSize {
            width_pt,
            height_pt,
        }
    }

    fn quad() -> Quad {
        let point = |x, y| Point { x, y };
        Quad {
            ul: point(0.0, 0.0),
            ur: point(10.0, 0.0),
            ll: point(0.0, 5.0),
            lr: point(10.0, 5.0),
        }
    }

    fn outline_item(depth: u16) -> OutlineItem {
        OutlineItem {
            id: BookmarkId(1),
            title: "Chapter".to_owned(),
            depth,
            target: Some(LinkTarget::Page {
                page_index: 0,
                x: None,
                y: None,
            }),
        }
    }

    #[test]
    fn page_sizes_must_be_positive_finite_and_bounded() {
        assert!(page(612.0, 792.0).validate().is_ok());
        assert!(page(0.0, 792.0).validate().is_err());
        assert!(page(-1.0, 792.0).validate().is_err());
        assert!(page(f32::NAN, 792.0).validate().is_err());
        assert!(page(612.0, f32::INFINITY).validate().is_err());
        assert!(page(MAX_PAGE_SIDE_PT * 2.0, 792.0).validate().is_err());
    }

    #[test]
    fn documents_need_at_least_one_and_at_most_the_limit_of_pages() {
        let doc = |pages: Vec<PageSize>| OpenedDocument {
            pages,
            has_outline: false,
            has_form: false,
            security: SecurityReport::default(),
            permissions: DocumentPermissions::ALL,
            encrypted: false,
            signed: false,
            identifier: None,
            page_labels: None,
            hidden_layer_count: 0,
            hidden_layers_truncated: false,
        };
        assert!(doc(vec![page(612.0, 792.0)]).validate().is_ok());
        assert!(doc(vec![]).validate().is_err());
        let too_many = vec![page(612.0, 792.0); MAX_PAGE_COUNT as usize + 1];
        assert!(matches!(
            doc(too_many).validate(),
            Err(ValidationError::TooMany { what: "pages", .. })
        ));
    }

    #[test]
    fn duplicate_security_findings_are_rejected() {
        let finding = SecurityFinding {
            kind: FindingKind::JavaScript,
            count: 1,
        };
        let report = SecurityReport {
            findings: vec![finding, finding],
            scan_complete: true,
            remote_addresses: Vec::new(),
        };
        assert!(report.validate().is_err());
    }

    #[test]
    fn remote_addresses_are_http_or_https_each_once_and_not_too_many() {
        let report = |addresses: &[&str]| SecurityReport {
            findings: vec![SecurityFinding {
                kind: FindingKind::RemoteFileSpec,
                count: 1,
            }],
            scan_complete: true,
            remote_addresses: addresses
                .iter()
                .map(|address| (*address).to_owned())
                .collect(),
        };
        assert!(
            report(&["https://img.example.invalid/a.png", "http://example.com/"])
                .validate()
                .is_ok()
        );
        for bad in [
            "mailto:someone@example.com",
            "file://server/share/x.png",
            "\\\\server\\share\\x.png",
            "",
        ] {
            assert!(report(&[bad]).validate().is_err(), "{bad}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URI_BYTES as usize));
        assert!(report(&[&long]).validate().is_err());
        assert!(
            report(&["https://example.com/", "https://example.com/"])
                .validate()
                .is_err()
        );
        let many: Vec<String> = (0..=MAX_REMOTE_ADDRESSES)
            .map(|index| format!("https://example.com/{index}"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(
            report(&many[..MAX_REMOTE_ADDRESSES as usize])
                .validate()
                .is_ok()
        );
        assert!(report(&many).validate().is_err());
    }

    #[test]
    fn raster_must_match_its_dimensions_and_limits() {
        let raster = |width: u32, height: u32, len: usize| Raster {
            width,
            height,
            pixels: vec![255; len],
        };
        assert!(raster(2, 3, 24).validate().is_ok());
        assert!(raster(2, 3, 23).validate().is_err());
        assert!(raster(0, 3, 0).validate().is_err());
        assert!(check_raster_size(MAX_RASTER_SIDE_PX + 1, 1).is_err());
        assert!(check_raster_size(MAX_RASTER_SIDE_PX, MAX_RASTER_SIDE_PX).is_err());
        assert!(check_raster_size(4096, 4096).is_ok());
    }

    #[test]
    fn outline_limits_and_structure_are_enforced() {
        let ok = OutlineResult {
            items: vec![
                outline_item(0),
                outline_item(1),
                outline_item(1),
                outline_item(0),
            ],
            truncated: false,
        };
        assert!(ok.validate().is_ok());

        let skips_level = OutlineResult {
            items: vec![outline_item(0), outline_item(2)],
            truncated: false,
        };
        assert!(skips_level.validate().is_err());

        let starts_deep = OutlineResult {
            items: vec![outline_item(1)],
            truncated: false,
        };
        assert!(starts_deep.validate().is_err());

        let too_many = OutlineResult {
            items: vec![outline_item(0); MAX_OUTLINE_ITEMS as usize + 1],
            truncated: true,
        };
        assert!(too_many.validate().is_err());

        let long_title = OutlineItem {
            title: "x".repeat(MAX_TEXT_BYTES as usize + 1),
            ..outline_item(0)
        };
        assert!(long_title.validate().is_err());
    }

    #[test]
    fn link_targets_are_bounded() {
        let uri = |uri: String| LinkTarget::Uri { uri };
        assert!(
            uri("https://example.invalid/".to_owned())
                .validate()
                .is_ok()
        );
        assert!(uri(String::new()).validate().is_err());
        // MVP-12 must be able to show a 10,000-character URL.
        let long = |len: usize| format!("https://example.invalid/{}", "a".repeat(len - 24));
        assert!(uri(long(10_000)).validate().is_ok());
        assert!(uri(long(MAX_URI_BYTES as usize + 1)).validate().is_err());
        // Only http, https and mailto.
        assert!(uri("file:///C:/x.exe".to_owned()).validate().is_err());
        assert!(uri("javascript:alert(1)".to_owned()).validate().is_err());
        // Hidden characters stay, so that the confirmation can show them (MVP-12).
        assert!(
            uri("https://a.invalid/\u{202E}exe.pdf".to_owned())
                .validate()
                .is_ok()
        );

        let blocked = LinkTarget::Blocked {
            action: BlockedAction::Launch,
            target: Some("x".repeat(MAX_TEXT_BYTES as usize + 1)),
        };
        assert!(blocked.validate().is_err());
        let hidden = LinkTarget::Blocked {
            action: BlockedAction::Launch,
            target: Some("calc\u{202E}fdp.exe".to_owned()),
        };
        assert!(hidden.validate().is_err());

        let nan_destination = LinkTarget::Page {
            page_index: 0,
            x: Some(f32::NAN),
            y: None,
        };
        assert!(nan_destination.validate().is_err());
    }

    fn text_line(text: &str, edges: Vec<f32>) -> TextLine {
        TextLine {
            text: text.to_owned(),
            quad: quad(),
            edges,
        }
    }

    #[test]
    fn text_lines_have_clean_text_and_an_edge_per_character() {
        assert_eq!(
            text_line("中文 ok", vec![0.0, 2.0, 4.0, 5.0, 7.0, 9.0]).validate(),
            Ok(())
        );
        // A right-to-left override could reorder what is pasted; a tab is not a space.
        for text in ["a\u{202E}b", "a\tb", "a\nb"] {
            let edges = vec![0.0; text.chars().count() + 1];
            assert!(text_line(text, edges).validate().is_err(), "{text:?}");
        }
        assert!(text_line("", vec![0.0]).validate().is_err());
        assert!(text_line("ab", vec![0.0, 1.0]).validate().is_err());
        assert!(text_line("ab", vec![0.0, 2.0, 1.0]).validate().is_err());
        assert!(text_line("ab", vec![-1.0, 0.0, 1.0]).validate().is_err());
        assert!(
            text_line("ab", vec![0.0, f32::NAN, 1.0])
                .validate()
                .is_err()
        );
    }

    #[test]
    fn page_text_is_bounded() {
        let line = text_line("abcd", vec![0.0, 1.0, 2.0, 3.0, 4.0]);
        let lines = |count: usize| PageText {
            lines: vec![line.clone(); count],
            truncated: true,
            recognised: false,
        };
        let most = MAX_PAGE_TEXT_CHARS as usize / 4;
        assert_eq!(lines(most).validate(), Ok(()));
        assert!(matches!(
            lines(most + 1).validate(),
            Err(ValidationError::TooMany { .. })
        ));
        let response = WorkerResponse::PageText {
            request: RequestId(1),
            page_index: 0,
            text: PageText {
                lines: vec![text_line("a", vec![0.0])],
                truncated: false,
                recognised: false,
            },
        };
        assert!(response.validate().is_err());
    }

    #[test]
    fn page_blocks_are_checked_one_by_one_and_together() {
        use crate::worker::{PageBlock, PageBlockSource};
        let area = Rect {
            x0: 72.0,
            y0: 72.0,
            x1: 300.0,
            y1: 96.0,
        };
        let block = |text: &str, lines: u32, size: f32, size_chars: u32| PageBlock::Text {
            bounds: area,
            text: text.to_owned(),
            lines,
            size,
            size_chars,
            bold: false,
        };
        let answer = |source: PageBlockSource, blocks: Vec<PageBlock>, truncated: bool| {
            WorkerResponse::PageBlocks {
                request: RequestId(1),
                page_index: 0,
                source,
                blocks,
                truncated,
            }
        };
        let response = |blocks: Vec<PageBlock>| answer(PageBlockSource::Text, blocks, false);
        // Four letters on two lines, three of them 12 points.
        assert_eq!(block("ab cd", 2, 12.0, 3).validate(), Ok(()));
        assert_eq!(block("隱私", 1, 12.0, 2).validate(), Ok(()));
        assert_eq!(PageBlock::Image { bounds: area }.validate(), Ok(()));
        for bad in [
            block("", 1, 12.0, 1),
            block(" ab", 1, 12.0, 1),
            block("ab ", 1, 12.0, 1),
            block("a\tb", 1, 12.0, 1),
            block("a\u{200B}b", 1, 12.0, 1),
            block("a\u{202E}b", 1, 12.0, 1),
            block("a\nb", 1, 12.0, 1),
            block("ab", 0, 12.0, 1),
            block("ab", 3, 12.0, 1),
            block("ab", 1, 0.0, 1),
            block("ab", 1, f32::NAN, 1),
            block("ab", 1, MAX_PAGE_SIDE_PT + 1.0, 1),
            block("ab", 1, 12.0, 0),
            block("a b", 1, 12.0, 3),
            PageBlock::Text {
                bounds: Rect {
                    x0: f32::INFINITY,
                    ..area
                },
                text: "ab".to_owned(),
                lines: 1,
                size: 12.0,
                size_chars: 2,
                bold: false,
            },
            PageBlock::Image {
                bounds: Rect {
                    x1: MAX_PAGE_SIDE_PT * 2.0,
                    ..area
                },
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
            assert!(response(vec![bad]).validate().is_err());
        }
        let most = MAX_PAGE_BLOCKS as usize;
        let pictures = |count: usize| vec![PageBlock::Image { bounds: area }; count];
        assert_eq!(response(pictures(most)).validate(), Ok(()));
        assert!(response(pictures(most + 1)).validate().is_err());
        // The text of all the blocks together is bounded as a page's text is.
        let words = "x".repeat(MAX_PAGE_TEXT_CHARS as usize / 2);
        let half = || block(&words, 1, 12.0, 1);
        assert_eq!(response(vec![half(), half()]).validate(), Ok(()));
        assert!(
            response(vec![half(), half(), block("x", 1, 12.0, 1)])
                .validate()
                .is_err()
        );
        // A scan's recognised text is text only; a scan with nothing recognised has no blocks.
        let text = || block("ab cd", 2, 12.0, 3);
        let picture = || PageBlock::Image { bounds: area };
        assert_eq!(
            answer(PageBlockSource::Recognised, vec![text(), text()], true).validate(),
            Ok(())
        );
        assert_eq!(
            answer(PageBlockSource::Text, vec![text(), picture()], false).validate(),
            Ok(())
        );
        assert!(
            answer(PageBlockSource::Recognised, vec![text(), picture()], false)
                .validate()
                .is_err()
        );
        assert_eq!(
            answer(PageBlockSource::Scan, vec![], false).validate(),
            Ok(())
        );
        for bad in [
            answer(PageBlockSource::Scan, vec![text()], false),
            answer(PageBlockSource::Scan, vec![picture()], false),
            answer(PageBlockSource::Scan, vec![], true),
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ocr_settings_languages_and_progress_are_checked() {
        use crate::types::{DocumentId, OcrLanguage, OcrRun};
        let settings = |language: Option<&str>| Settings {
            ocr_language: language.map(str::to_owned),
            ..Settings::default()
        };
        assert_eq!(settings(None).validate(), Ok(()));
        assert_eq!(settings(Some("chi_tra")).validate(), Ok(()));
        for bad in ["", "../eng", "eng.traineddata", "1x", "a b"] {
            assert!(settings(Some(bad)).validate().is_err(), "{bad:?}");
        }
        assert!(RemoveLanguageArgs { code: "eng".into() }.validate().is_ok());
        assert!(
            RemoveLanguageArgs { code: "x/y".into() }
                .validate()
                .is_err()
        );

        let language = |code: &str, bytes: u64| OcrLanguage {
            code: code.into(),
            bundled: false,
            bytes,
        };
        let languages = |list: Vec<OcrLanguage>, automatic: Option<&str>| OcrLanguages {
            languages: list,
            automatic: automatic.map(str::to_owned),
        };
        assert_eq!(languages(vec![], None).validate(), Ok(()));
        assert_eq!(
            languages(vec![language("eng", 10), language("deu", 20)], Some("deu")).validate(),
            Ok(())
        );
        assert!(
            languages(vec![language("eng", 1), language("eng", 2)], None)
                .validate()
                .is_err()
        );
        assert!(
            languages(vec![language("e/ng", 1)], None)
                .validate()
                .is_err()
        );
        assert!(
            languages(vec![language("eng", u64::MAX)], None)
                .validate()
                .is_err()
        );
        assert!(
            languages(vec![language("eng", 1)], Some("deu"))
                .validate()
                .is_err()
        );

        let progress = |pages, checked, scans, recognised, failed| OcrProgress {
            doc: DocumentId(1),
            run: OcrRun::Running,
            pages,
            checked,
            scans,
            recognised,
            failed,
        };
        assert_eq!(progress(10, 7, 5, 3, 2).validate(), Ok(()));
        assert_eq!(progress(MAX_PAGE_COUNT, 0, 0, 0, 0).validate(), Ok(()));
        for bad in [
            progress(10, 11, 0, 0, 0),
            progress(10, 5, 6, 0, 0),
            progress(10, 5, 5, 4, 2),
            progress(MAX_PAGE_COUNT + 1, 0, 0, 0, 0),
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        let event = |page_index| OpenEvent::OcrPage {
            tab: TabId(1),
            doc: DocumentId(1),
            page_index,
        };
        assert_eq!(event(MAX_PAGE_COUNT - 1).validate(), Ok(()));
        assert!(event(MAX_PAGE_COUNT).validate().is_err());
    }

    #[test]
    fn recognised_pages_are_bounded() {
        use crate::types::DocumentId;
        use crate::worker::{OcrFinished, OcrOutcome};
        let page = |page_index: u32, outcome: OcrOutcome| OcrFinished {
            doc: DocumentId(1),
            page_index,
            outcome,
        };
        let polled = |finished: Vec<OcrFinished>, waiting: u32| WorkerResponse::OcrPolled {
            request: RequestId(1),
            finished,
            waiting,
        };
        let done = OcrOutcome::Recognised { chars: 10 };
        assert_eq!(polled(vec![], 0).validate(), Ok(()));
        assert_eq!(
            polled(
                vec![page(0, done), page(99_999, OcrOutcome::TimedOut)],
                MAX_OCR_QUEUE
            )
            .validate(),
            Ok(())
        );
        let many = vec![page(0, done); MAX_OCR_RESULTS as usize];
        assert_eq!(polled(many.clone(), 0).validate(), Ok(()));
        let mut too_many = many;
        too_many.push(page(0, done));
        assert!(matches!(
            polled(too_many, 0).validate(),
            Err(ValidationError::TooMany { .. })
        ));
        assert!(polled(vec![], MAX_OCR_QUEUE + 1).validate().is_err());
        assert!(
            polled(vec![page(MAX_PAGE_COUNT, done)], 0)
                .validate()
                .is_err()
        );
        let chars = |chars: u32| polled(vec![page(0, OcrOutcome::Recognised { chars })], 0);
        assert_eq!(chars(MAX_PAGE_TEXT_CHARS).validate(), Ok(()));
        assert!(chars(MAX_PAGE_TEXT_CHARS + 1).validate().is_err());
    }

    #[test]
    fn a_picture_is_turned_to_an_angle_within_a_full_turn_and_a_stamp_says_what_it_measures() {
        let turn = |page: u32, degrees: f32| Edit::SetPictureAngle {
            page,
            annotation: AnnotationId(3),
            degrees,
        };
        for angle in [0.0, 90.0, -45.5, 360.0, -360.0] {
            assert_eq!(turn(0, angle).validate(), Ok(()), "{angle}");
        }
        for angle in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 360.5, -361.0] {
            assert!(turn(0, angle).validate().is_err(), "{angle}");
        }
        assert!(turn(MAX_PAGE_COUNT, 10.0).validate().is_err());

        // What the page is told of a picture: an angle, and a size that is a size.
        let stamp = |picture: Option<PictureView>| PageAnnotation {
            id: AnnotationId(3),
            kind: AnnotationKind::Stamp,
            rect: Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 90.0,
                y1: 90.0,
            },
            color: None,
            text: None,
            picture,
            symbol: None,
            symbol_color: None,
            line_ends: None,
            shape_color: None,
            shape_width: None,
            vertices: None,
            shape_cloudy: false,
            callout: None,
            author: None,
            date: None,
            replies: Vec::new(),
        };
        let view = |angle: f32, width: f32, height: f32| {
            Some(PictureView {
                angle,
                width,
                height,
            })
        };
        assert_eq!(stamp(None).validate(), Ok(()));
        assert_eq!(stamp(view(15.0, 128.0, 64.0)).validate(), Ok(()));
        for wrong in [
            view(f32::NAN, 128.0, 64.0),
            view(400.0, 128.0, 64.0),
            view(0.0, 0.0, 64.0),
            view(0.0, 128.0, -1.0),
            view(0.0, f32::INFINITY, 64.0),
            view(0.0, MAX_PAGE_SIDE_PT * 2.0, 64.0),
        ] {
            assert!(stamp(wrong).validate().is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn shape_annotations_and_line_ends_are_validated() {
        use crate::types::{AnnotationId, Edit, InkColor, InkWidth, Point, Rect, Shape};

        let rect_shape = Edit::AddShape {
            page: 0,
            shape: Shape::Rectangle {
                rect: Rect {
                    x0: 10.0,
                    y0: 10.0,
                    x1: 100.0,
                    y1: 100.0,
                },
                cloudy: false,
            },
            color: InkColor::Red,
            width: InkWidth::Thin,
            author: None,
        };
        assert!(rect_shape.validate().is_ok());

        // Inverted or empty rectangle
        let empty_rect = Edit::AddShape {
            page: 0,
            shape: Shape::Rectangle {
                rect: Rect {
                    x0: 100.0,
                    y0: 10.0,
                    x1: 10.0,
                    y1: 100.0,
                },
                cloudy: false,
            },
            color: InkColor::Red,
            width: InkWidth::Thin,
            author: None,
        };
        assert!(empty_rect.validate().is_err());

        // Zero-sized rectangle
        let zero_rect = Edit::AddShape {
            page: 0,
            shape: Shape::Ellipse {
                rect: Rect {
                    x0: 50.0,
                    y0: 50.0,
                    x1: 50.0,
                    y1: 50.0,
                },
            },
            color: InkColor::Green,
            width: InkWidth::Medium,
            author: None,
        };
        assert!(zero_rect.validate().is_err());

        // Valid line and arrow
        let line = Edit::AddShape {
            page: 0,
            shape: Shape::Line {
                from: Point { x: 10.0, y: 10.0 },
                to: Point { x: 100.0, y: 100.0 },
                arrow: false,
            },
            color: InkColor::Black,
            width: InkWidth::Thick,
            author: None,
        };
        assert!(line.validate().is_ok());

        let arrow = Edit::AddShape {
            page: 0,
            shape: Shape::Line {
                from: Point { x: 10.0, y: 10.0 },
                to: Point { x: 100.0, y: 100.0 },
                arrow: true,
            },
            color: InkColor::Blue,
            width: InkWidth::Medium,
            author: None,
        };
        assert!(arrow.validate().is_ok());

        // Line ends are the same point
        let same_ends = Edit::AddShape {
            page: 0,
            shape: Shape::Line {
                from: Point { x: 10.0, y: 10.0 },
                to: Point { x: 10.0, y: 10.0 },
                arrow: false,
            },
            color: InkColor::Black,
            width: InkWidth::Thin,
            author: None,
        };
        assert!(same_ends.validate().is_err());

        // Non-finite coordinate
        let nan_line = Edit::AddShape {
            page: 0,
            shape: Shape::Line {
                from: Point {
                    x: f32::NAN,
                    y: 10.0,
                },
                to: Point { x: 100.0, y: 100.0 },
                arrow: false,
            },
            color: InkColor::Black,
            width: InkWidth::Thin,
            author: None,
        };
        assert!(nan_line.validate().is_err());

        // SetLineEnds
        let set_ends = Edit::SetLineEnds {
            page: 0,
            annotation: AnnotationId(7),
            from: Point { x: 20.0, y: 20.0 },
            to: Point { x: 200.0, y: 80.0 },
        };
        assert!(set_ends.validate().is_ok());

        let set_same = Edit::SetLineEnds {
            page: 0,
            annotation: AnnotationId(7),
            from: Point { x: 20.0, y: 20.0 },
            to: Point { x: 20.0, y: 20.0 },
        };
        assert!(set_same.validate().is_err());

        // SetShapeStyle
        let set_style = Edit::SetShapeStyle {
            page: 0,
            annotation: AnnotationId(7),
            color: InkColor::Green,
            width: InkWidth::Thick,
        };
        assert!(set_style.validate().is_ok());

        let out_of_page = Edit::SetShapeStyle {
            page: MAX_PAGE_COUNT,
            annotation: AnnotationId(7),
            color: InkColor::Green,
            width: InkWidth::Thick,
        };
        assert!(out_of_page.validate().is_err());

        // JSON roundtrip
        let json = serde_json::to_string(&rect_shape).unwrap();
        assert!(json.contains(r#""kind":"addShape""#));
        assert!(json.contains(r#""shape":{"kind":"rectangle""#));
        let deserialized: Edit = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, rect_shape);

        // Pre-1.2.0 crash recovery journal AddShape without `cloudy` field still deserializes cleanly.
        let legacy_json = r#"{"kind":"addShape","page":0,"shape":{"kind":"rectangle","rect":{"x0":10.0,"y0":10.0,"x1":100.0,"y1":100.0}},"color":"red","width":"thin"}"#;
        let legacy_edit: Edit = serde_json::from_str(legacy_json).expect("legacy AddShape JSON");
        assert_eq!(legacy_edit, rect_shape);

        // Polygon and PolyLine validation + limits
        let valid_poly = Edit::AddShape {
            page: 0,
            shape: Shape::Polygon {
                vertices: vec![
                    Point { x: 10.0, y: 10.0 },
                    Point { x: 100.0, y: 10.0 },
                    Point { x: 50.0, y: 80.0 },
                ],
                cloudy: true,
            },
            color: InkColor::Blue,
            width: InkWidth::Medium,
            author: None,
        };
        assert!(valid_poly.validate().is_ok());

        let valid_polyline = Edit::AddShape {
            page: 0,
            shape: Shape::PolyLine {
                vertices: vec![Point { x: 10.0, y: 20.0 }, Point { x: 80.0, y: 20.0 }],
            },
            color: InkColor::Black,
            width: InkWidth::Thin,
            author: None,
        };
        assert!(valid_polyline.validate().is_ok());

        // Polygon with < 3 vertices, PolyLine with < 2 vertices, or adjacent duplicates fail.
        for bad in [
            Shape::Polygon {
                vertices: vec![Point { x: 10.0, y: 10.0 }, Point { x: 20.0, y: 20.0 }],
                cloudy: false,
            },
            Shape::PolyLine {
                vertices: vec![Point { x: 10.0, y: 10.0 }],
            },
            Shape::Polygon {
                vertices: vec![
                    Point { x: 10.0, y: 10.0 },
                    Point { x: 10.0, y: 10.0 },
                    Point { x: 50.0, y: 80.0 },
                ],
                cloudy: false,
            },
            Shape::PolyLine {
                vertices: vec![
                    Point {
                        x: f32::NAN,
                        y: 10.0,
                    },
                    Point { x: 20.0, y: 20.0 },
                ],
            },
            Shape::PolyLine {
                vertices: vec![Point { x: -1.0, y: 10.0 }, Point { x: 20.0, y: 20.0 }],
            },
            Shape::PolyLine {
                vertices: vec![
                    Point {
                        x: f32::INFINITY,
                        y: 10.0,
                    },
                    Point { x: 20.0, y: 20.0 },
                ],
            },
            Shape::PolyLine {
                vertices: vec![
                    Point {
                        x: MAX_PAGE_SIDE_PT + 1.0,
                        y: 10.0,
                    },
                    Point { x: 20.0, y: 20.0 },
                ],
            },
            Shape::PolyLine {
                vertices: (0..=MAX_SHAPE_VERTICES)
                    .map(|i| Point {
                        x: i as f32,
                        y: (i % 2) as f32 * 10.0,
                    })
                    .collect(),
            },
        ] {
            let edit = Edit::AddShape {
                page: 0,
                shape: bad.clone(),
                color: InkColor::Black,
                width: InkWidth::Thin,
                author: None,
            };
            assert!(edit.validate().is_err(), "expected err for {bad:?}");
        }

        // SetShapeVertices & SetShapeCloudy
        assert!(
            Edit::SetShapeVertices {
                page: 0,
                annotation: AnnotationId(7),
                vertices: vec![Point { x: 10.0, y: 20.0 }, Point { x: 30.0, y: 40.0 }],
            }
            .validate()
            .is_ok()
        );
        assert!(
            Edit::SetShapeVertices {
                page: 0,
                annotation: AnnotationId(7),
                vertices: vec![Point { x: 10.0, y: 20.0 }, Point { x: 10.0, y: 20.0 }],
            }
            .validate()
            .is_err()
        );
        assert!(
            Edit::SetShapeCloudy {
                page: 0,
                annotation: AnnotationId(7),
                cloudy: true,
            }
            .validate()
            .is_ok()
        );
        assert!(
            Edit::SetShapeCloudy {
                page: MAX_PAGE_COUNT,
                annotation: AnnotationId(7),
                cloudy: false,
            }
            .validate()
            .is_err()
        );
    }

    fn unlock(password: &str) -> UnlockArgs {
        UnlockArgs {
            tab: TabId(1),
            password: crate::types::Password::new(password.to_owned()),
            remember: false,
        }
    }

    #[test]
    fn a_password_is_never_shown_and_travels_as_a_plain_string() {
        let args = unlock("s3cret");
        assert!(!format!("{args:?}").contains("s3cret"));
        let json = serde_json::to_string(&args).unwrap();
        assert_eq!(json, r#"{"tab":1,"password":"s3cret","remember":false}"#);
        assert_eq!(serde_json::from_str::<UnlockArgs>(&json).unwrap(), args);
        // Nothing but the tab, the password and whether to remember it.
        assert!(
            serde_json::from_str::<UnlockArgs>(
                r#"{"tab":1,"password":"x","remember":false,"path":"C:\\x.pdf"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn unlock_passwords_are_bounded() {
        assert_eq!(unlock("中文密碼 and spaces").validate(), Ok(()));
        assert!(unlock("").validate().is_err());
        assert!(unlock("a\0b").validate().is_err());
        assert!(
            unlock(&"x".repeat(MAX_PASSWORD_BYTES as usize))
                .validate()
                .is_ok()
        );
        assert!(
            unlock(&"x".repeat(MAX_PASSWORD_BYTES as usize + 1))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn a_tab_asking_for_a_password_has_a_plain_file_name() {
        let asking = |display_name: &str| OpenEvent::PasswordNeeded {
            tab: TabId(1),
            display_name: display_name.to_owned(),
            wrong: true,
            can_remember: true,
            remembered_failed: false,
        };
        assert_eq!(asking("機密.pdf").validate(), Ok(()));
        assert!(asking(r"C:\secret\機密.pdf").validate().is_err());
    }

    #[test]
    fn page_links_must_belong_to_the_reported_page() {
        let link = |page_index| PageLink {
            id: LinkId {
                page_index,
                index: 0,
            },
            rect: Rect {
                x0: 0.0,
                y0: 0.0,
                x1: 10.0,
                y1: 10.0,
            },
            target: LinkTarget::Page {
                page_index: 1,
                x: None,
                y: None,
            },
        };
        let response = |links| WorkerResponse::PageLinks {
            request: RequestId(1),
            page_index: 4,
            links,
        };
        assert!(response(vec![link(4)]).validate().is_ok());
        assert!(response(vec![link(5)]).validate().is_err());
        assert!(
            response(vec![link(4); MAX_LINKS_PER_PAGE as usize + 1])
                .validate()
                .is_err()
        );
    }

    #[test]
    fn search_hits_are_bounded() {
        let hits = |count: usize| WorkerResponse::PageSearched {
            request: RequestId(1),
            page_index: 0,
            hits: vec![
                SearchHit {
                    quads: vec![quad()]
                };
                count
            ],
            has_text: true,
        };
        assert!(hits(3).validate().is_ok());
        assert!(hits(MAX_SEARCH_HITS as usize + 1).validate().is_err());
        assert!(SearchHit { quads: vec![] }.validate().is_err());
        assert!(
            SearchHit {
                quads: vec![quad(); MAX_QUADS_PER_HIT as usize + 1]
            }
            .validate()
            .is_err()
        );
    }

    fn password(text: &str) -> Option<Password> {
        Some(Password::new(text.to_owned()))
    }

    fn encrypt(
        open: Option<Password>,
        permissions: Option<Password>,
        restrictions: [bool; 3],
    ) -> EncryptArgs {
        let [print, copy, modify] = restrictions;
        EncryptArgs {
            doc: DocumentId(1),
            open_password: open,
            permissions_password: permissions,
            restrictions: Restrictions {
                print,
                copy,
                modify,
            },
        }
    }

    fn signature(status: SignatureStatus) -> SignatureInfo {
        SignatureInfo {
            status,
            signer_trusted: false,
            reason: None,
            field_name: Some("Signature1".to_owned()),
            signer: None,
            claimed_time: Some("2026-09-24 12:00:00 UTC+08:00".to_owned()),
            certification: None,
        }
    }

    #[test]
    fn a_watermark_is_one_line_of_words_or_a_picture_that_can_be_seen() {
        use crate::types::{Watermark, WatermarkContent, WatermarkPages, WatermarkPlace};
        let words = |text: &str, size: f32, opacity: u8| Watermark {
            content: WatermarkContent::Text {
                text: text.to_owned(),
                size,
                color: Rgb { r: 0, g: 0, b: 0 },
            },
            opacity,
            diagonal: true,
            place: WatermarkPlace::Center,
            pages: WatermarkPages::All,
        };
        assert!(words("機密 CONFIDENTIAL", 48.0, 30).validate().is_ok());
        assert!(
            words("x", MIN_WATERMARK_SIZE_PT, MIN_WATERMARK_OPACITY)
                .validate()
                .is_ok()
        );
        assert!(
            words(&"a".repeat(MAX_WATERMARK_CHARS), MAX_WATERMARK_SIZE_PT, 100)
                .validate()
                .is_ok()
        );
        for wrong in [
            words("", 48.0, 30),
            words("   ", 48.0, 30),
            words(&"a".repeat(MAX_WATERMARK_CHARS + 1), 48.0, 30),
            words("two\nlines", 48.0, 30),
            words("a\u{202e}b", 48.0, 30),
            words("x", MIN_WATERMARK_SIZE_PT - 1.0, 30),
            words("x", MAX_WATERMARK_SIZE_PT + 1.0, 30),
            words("x", f32::NAN, 30),
            words("x", 48.0, MIN_WATERMARK_OPACITY - 1),
            words("x", 48.0, 101),
        ] {
            assert!(wrong.validate().is_err(), "{wrong:?}");
        }
        let picture = |width_pt: f32| Watermark {
            content: WatermarkContent::Picture { width_pt },
            ..words("x", 48.0, 50)
        };
        assert!(picture(120.0).validate().is_ok());
        for width in [
            MIN_WATERMARK_WIDTH_PT - 1.0,
            MAX_WATERMARK_WIDTH_PT + 1.0,
            f32::INFINITY,
        ] {
            assert!(picture(width).validate().is_err(), "{width}");
        }
        // What the page sends, and nothing else.
        let json = r#"{"content":{"kind":"picture","widthPt":100},"opacity":40,"diagonal":false,"place":"bottom","pages":"allButFirst"}"#;
        let parsed: Watermark = serde_json::from_str(json).expect("a watermark");
        assert!(parsed.validate().is_ok());
        let more = r#"{"content":{"kind":"text","text":"x","size":20,"color":{"r":0,"g":0,"b":0}},"opacity":40,"diagonal":false,"place":"top","pages":"all","font":"C:/x.ttf"}"#;
        assert!(serde_json::from_str::<Watermark>(more).is_err());
    }

    #[test]
    fn a_batch_is_checked_as_its_operation_is() {
        let batch = |operation| BatchArgs {
            request: RequestId(7),
            operation,
        };
        assert!(batch(BatchOperation::RemoveMetadata).validate().is_ok());
        assert!(batch(BatchOperation::RemoveExif).validate().is_ok());
        // The rules of one encrypted copy, for each file of a batch.
        for (open, permissions, restrictions, ok) in [
            (password("open"), None, [false; 3], true),
            (None, password("owner"), [true, false, false], true),
            (None, None, [false; 3], false),
            (password("open"), None, [false, true, false], false),
            (
                password("same"),
                password("same"),
                [true, false, false],
                false,
            ),
            (password(""), None, [false; 3], false),
        ] {
            let args = encrypt(open, permissions, restrictions);
            let operation = BatchOperation::Encrypt {
                open_password: args.open_password.clone(),
                permissions_password: args.permissions_password.clone(),
                restrictions: args.restrictions,
            };
            assert_eq!(batch(operation).validate().is_ok(), ok);
            assert_eq!(args.validate().is_ok(), ok);
        }
        // Watermark operation: words or picture.
        let watermark = Watermark {
            content: WatermarkContent::Text {
                text: "CONFIDENTIAL".to_owned(),
                size: 40.0,
                color: Rgb { r: 200, g: 0, b: 0 },
            },
            opacity: 50,
            diagonal: true,
            place: WatermarkPlace::Center,
            pages: WatermarkPages::All,
        };
        assert!(
            batch(BatchOperation::Watermark {
                watermark: watermark.clone()
            })
            .validate()
            .is_ok()
        );

        let mut invalid_watermark = watermark.clone();
        invalid_watermark.opacity = 2; // below 5
        assert!(
            batch(BatchOperation::Watermark {
                watermark: invalid_watermark
            })
            .validate()
            .is_err()
        );

        // What the page sends, and nothing else.
        let json = r#"{"request":3,"operation":{"kind":"encrypt","openPassword":"pw","permissionsPassword":null,"restrictions":{"print":false,"copy":false,"modify":false}}}"#;
        let args: BatchArgs = serde_json::from_str(json).expect("batch args");
        assert!(args.validate().is_ok());
        let watermark_json = r#"{"request":4,"operation":{"kind":"watermark","watermark":{"content":{"kind":"text","text":"DRAFT","size":20.0,"color":{"r":0,"g":0,"b":0}},"opacity":50,"diagonal":false,"place":"center","pages":"all"}}}"#;
        let watermark_args: BatchArgs =
            serde_json::from_str(watermark_json).expect("batch watermark args");
        assert!(watermark_args.validate().is_ok());
        let more = r#"{"request":3,"operation":{"kind":"removeMetadata"},"files":["C:/x.pdf"]}"#;
        assert!(serde_json::from_str::<BatchArgs>(more).is_err());

        // Compressing the pictures (B3-19): the rules of one document's compressed copy.
        for (max_side, ok) in [
            (None, true),
            (Some(MIN_COMPRESS_SIDE_PX), true),
            (Some(2_000), true),
            (Some(MAX_COMPRESS_SIDE_PX), true),
            (Some(MIN_COMPRESS_SIDE_PX - 1), false),
            (Some(MAX_COMPRESS_SIDE_PX + 1), false),
        ] {
            let operation = BatchOperation::CompressImages {
                quality: ImageQuality::Medium,
                max_side,
            };
            assert_eq!(batch(operation).validate().is_ok(), ok, "{max_side:?}");
        }
        let compress =
            r#"{"request":5,"operation":{"kind":"compressImages","quality":"low","maxSide":null}}"#;
        let args: BatchArgs = serde_json::from_str(compress).expect("batch compress args");
        assert_eq!(
            args.operation,
            BatchOperation::CompressImages {
                quality: ImageQuality::Low,
                max_side: None
            }
        );
        assert!(args.validate().is_ok());
        // Nothing but what the page sends: no file, no folder, no quality of its own.
        for more in [
            r#"{"request":5,"operation":{"kind":"compressImages","quality":"low","maxSide":null,"folder":"C:/x"}}"#,
            r#"{"request":5,"operation":{"kind":"encrypt","openPassword":"pw","permissionsPassword":null,"restrictions":{"print":false,"copy":false,"modify":false},"file":"C:/x.pdf"}}"#,
            r#"{"request":5,"operation":{"kind":"compressImages","quality":"lossless","maxSide":null}}"#,
        ] {
            assert!(serde_json::from_str::<BatchArgs>(more).is_err(), "{more}");
        }

        // Page marks (B3-19): page numbers, Bates numbers, headers and footers.
        let page_marks = r#"{"request":7,"operation":{"kind":"pageMarks","marks":{"fontSize":12.0,"color":{"r":0,"g":0,"b":0},"marginPt":36.0,"pages":{"kind":"all"},"pageNumber":{"format":{"kind":"number"},"start":1,"position":"bottomCenter"}}}}"#;
        let args: BatchArgs = serde_json::from_str(page_marks).expect("batch page marks args");
        assert_eq!(
            args.operation,
            BatchOperation::PageMarks {
                marks: Box::new(PageMarks {
                    page_number: Some(PageNumberMark {
                        format: PageNumberFormat::Number,
                        start: 1,
                        position: PageMarkPosition::BottomCenter,
                    }),
                    bates: None,
                    header_footer: None,
                    font_size: 12.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    margin_pt: 36.0,
                    pages: PageMarkPages::All,
                })
            }
        );
        assert!(args.validate().is_ok());

        // Invalid page marks rejected.
        let invalid_marks = PageMarks {
            page_number: None,
            bates: None,
            header_footer: None,
            font_size: 5.0,
            color: Rgb { r: 0, g: 0, b: 0 },
            margin_pt: 36.0,
            pages: PageMarkPages::All,
        };
        assert!(
            batch(BatchOperation::PageMarks {
                marks: Box::new(invalid_marks)
            })
            .validate()
            .is_err()
        );

        // Unknown fields rejected in JSON.
        for more in [
            r#"{"request":7,"operation":{"kind":"pageMarks","marks":{"fontSize":12.0,"color":{"r":0,"g":0,"b":0},"marginPt":36.0,"pages":{"kind":"all"}},"folder":"C:/x"}}"#,
            r#"{"request":7,"operation":{"kind":"pageMarks","marks":{"fontSize":12.0,"color":{"r":0,"g":0,"b":0},"marginPt":36.0,"pages":{"kind":"all"},"extra":true}}}"#,
            r#"{"request":7,"operation":{"kind":"pageMarks"}}"#,
        ] {
            assert!(serde_json::from_str::<BatchArgs>(more).is_err(), "{more}");
        }

        // Sanitizing (B3-19): the options of one document's sanitized copy, as the page sends them.
        let sanitize = r#"{"request":6,"operation":{"kind":"sanitize","options":{"actions":true,"attachments":false,"formScripts":true,"xfa":true,"richMedia":true,"hiddenData":false,"keepWebLinks":false,"annotations":"flatten"}}}"#;
        let args: BatchArgs = serde_json::from_str(sanitize).expect("batch sanitize args");
        assert_eq!(
            args.operation,
            BatchOperation::Sanitize {
                options: SanitizeOptions {
                    attachments: false,
                    hidden_data: false,
                    keep_web_links: false,
                    annotations: crate::types::SanitizeAnnotations::Flatten,
                    ..SanitizeOptions::default()
                }
            }
        );
        assert!(args.validate().is_ok());
        assert!(
            batch(BatchOperation::Sanitize {
                options: SanitizeOptions::default()
            })
            .validate()
            .is_ok()
        );
        // Nothing but what the page sends: no file or folder, no option one document lacks, every
        // option given.
        for more in [
            r#"{"request":6,"operation":{"kind":"sanitize","options":{"actions":true,"attachments":true,"formScripts":true,"xfa":true,"richMedia":true,"hiddenData":true,"keepWebLinks":true,"annotations":"keep"},"folder":"C:/x"}}"#,
            r#"{"request":6,"operation":{"kind":"sanitize","options":{"actions":true,"attachments":true,"formScripts":true,"xfa":true,"richMedia":true,"hiddenData":true,"keepWebLinks":true,"annotations":"keep","signatures":true}}}"#,
            r#"{"request":6,"operation":{"kind":"sanitize","options":{"actions":true,"attachments":true,"formScripts":true,"xfa":true,"richMedia":true,"hiddenData":true,"annotations":"keep"}}}"#,
            r#"{"request":6,"operation":{"kind":"sanitize","options":{"actions":true,"attachments":true,"formScripts":true,"xfa":true,"richMedia":true,"hiddenData":true,"keepWebLinks":true,"annotations":"redact"}}}"#,
            r#"{"request":6,"operation":{"kind":"sanitize"}}"#,
        ] {
            assert!(serde_json::from_str::<BatchArgs>(more).is_err(), "{more}");
        }

        // Batch searchable copy (B8-03, Issue #833, ADR 0024 rule 6): only an optional language
        // code; invalid names and extra fields (such as paths) are rejected.
        let searchable_auto: BatchArgs = serde_json::from_str(
            r#"{"request":7,"operation":{"kind":"searchableCopy","language":null}}"#,
        )
        .expect("batch searchable auto");
        assert_eq!(
            searchable_auto.operation,
            BatchOperation::SearchableCopy { language: None }
        );
        assert!(searchable_auto.validate().is_ok());
        let searchable_eng: BatchArgs = serde_json::from_str(
            r#"{"request":7,"operation":{"kind":"searchableCopy","language":"eng"}}"#,
        )
        .expect("batch searchable eng");
        assert_eq!(
            searchable_eng.operation,
            BatchOperation::SearchableCopy {
                language: Some("eng".to_owned())
            }
        );
        assert!(searchable_eng.validate().is_ok());
        for bad_lang in ["", "../eng", "eng.traineddata", "1bad", "a b", "C:/eng"] {
            assert!(
                batch(BatchOperation::SearchableCopy {
                    language: Some(bad_lang.to_owned())
                })
                .validate()
                .is_err(),
                "{bad_lang}"
            );
        }
        let searchable_omitted: BatchArgs =
            serde_json::from_str(r#"{"request":7,"operation":{"kind":"searchableCopy"}}"#)
                .expect("batch searchable omitted language");
        assert_eq!(
            searchable_omitted.operation,
            BatchOperation::SearchableCopy { language: None }
        );
        assert!(searchable_omitted.validate().is_ok());
        for more in [
            r#"{"request":7,"operation":{"kind":"searchableCopy","language":"eng","path":"C:/x.pdf"}}"#,
            r#"{"request":7,"operation":{"kind":"searchableCopy","language":"eng","folder":"C:/out"}}"#,
            r#"{"request":7,"operation":{"kind":"searchableCopy","language":"eng","extra":true}}"#,
        ] {
            assert!(serde_json::from_str::<BatchArgs>(more).is_err(), "{more}");
        }
        assert_eq!(
            serde_json::to_string(&crate::types::ErrorCode::NoRecognisedText).unwrap(),
            "\"noRecognisedText\""
        );
    }

    #[test]
    fn what_a_copy_is_encrypted_with_is_checked() {
        let none = [false; 3];
        // An open password alone; restrictions with their password; both.
        assert!(encrypt(password("open"), None, none).validate().is_ok());
        assert!(
            encrypt(None, password("owner"), [true, false, false])
                .validate()
                .is_ok()
        );
        assert!(
            encrypt(password("open"), password("owner"), [true, true, true])
                .validate()
                .is_ok()
        );
        // A permissions password without a restriction is allowed when something else is asked.
        assert!(
            encrypt(password("open"), password("owner"), none)
                .validate()
                .is_ok()
        );

        // Nothing is asked for; a restriction nobody could lift; a permissions password that is
        // the open one, which would let those who open it lift the restrictions.
        assert!(encrypt(None, None, none).validate().is_err());
        assert!(encrypt(None, password("owner"), none).validate().is_err());
        assert!(
            encrypt(password("open"), None, [false, true, false])
                .validate()
                .is_err()
        );
        assert!(
            encrypt(None, None, [true, false, false])
                .validate()
                .is_err()
        );
        assert!(
            encrypt(password("same"), password("same"), [true, false, false])
                .validate()
                .is_err()
        );

        // Passwords: not empty, no NUL, at most 127 bytes (the standard's, MuPDF's buffer).
        let longest = "p".repeat(MAX_NEW_PASSWORD_BYTES as usize);
        assert!(encrypt(password(&longest), None, none).validate().is_ok());
        assert!(
            encrypt(password(&format!("{longest}p")), None, none)
                .validate()
                .is_err()
        );
        assert!(encrypt(password(""), None, none).validate().is_err());
        assert!(encrypt(password("a\0b"), None, none).validate().is_err());
        assert!(
            encrypt(
                password("open"),
                password(&format!("{longest}p")),
                [true, false, false]
            )
            .validate()
            .is_err()
        );
        // Bytes, not characters: 43 of these are 129 bytes.
        assert!(
            encrypt(password(&"密".repeat(43)), None, none)
                .validate()
                .is_err()
        );
        assert!(
            encrypt(password(&"密".repeat(42)), None, none)
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn what_a_decrypted_copy_needs_is_checked() {
        let valid = DecryptArgs {
            doc: DocumentId(1),
            password: Password::new("owner".to_owned()),
        };
        assert!(valid.validate().is_ok());

        // Passwords: not empty, no NUL, at most MAX_PASSWORD_BYTES (1024).
        let longest = "p".repeat(MAX_PASSWORD_BYTES as usize);
        assert!(
            DecryptArgs {
                doc: DocumentId(1),
                password: Password::new(longest.clone()),
            }
            .validate()
            .is_ok()
        );

        assert!(
            DecryptArgs {
                doc: DocumentId(1),
                password: Password::new(format!("{longest}p")),
            }
            .validate()
            .is_err()
        );

        assert!(
            DecryptArgs {
                doc: DocumentId(1),
                password: Password::new(String::new()),
            }
            .validate()
            .is_err()
        );

        assert!(
            DecryptArgs {
                doc: DocumentId(1),
                password: Password::new("a\0b".to_owned()),
            }
            .validate()
            .is_err()
        );

        // Extra fields rejected by deny_unknown_fields
        let json = r#"{"doc": 1, "password": "owner", "extra": 42}"#;
        assert!(serde_json::from_str::<DecryptArgs>(json).is_err());
    }

    #[test]
    fn a_signature_report_is_bounded_and_consistent() {
        let report = |signatures| SignatureReport {
            signatures,
            truncated: false,
            has_doc_mdp: false,
        };
        let holds = SignatureInfo {
            signer: Some("Jane Public".to_owned()),
            signer_trusted: true,
            ..signature(SignatureStatus::Valid)
        };
        assert!(
            report(vec![holds.clone(), signature(SignatureStatus::Invalid)])
                .validate()
                .is_ok()
        );
        let many = vec![signature(SignatureStatus::Invalid); MAX_SIGNATURES as usize];
        assert!(report(many.clone()).validate().is_ok());
        let mut too_many = many;
        too_many.push(signature(SignatureStatus::Invalid));
        assert!(report(too_many).validate().is_err());

        // A reason is for a signature that could not be verified, and only for that.
        let unverifiable = SignatureInfo {
            reason: Some(UnverifiableReason::UnsupportedFormat),
            ..signature(SignatureStatus::Unverifiable)
        };
        assert!(unverifiable.validate().is_ok());
        assert!(signature(SignatureStatus::Unverifiable).validate().is_err());
        assert!(
            SignatureInfo {
                reason: Some(UnverifiableReason::TooLarge),
                ..holds.clone()
            }
            .validate()
            .is_err()
        );
        // Nobody signed a signature that does not hold, and nobody is trusted by it.
        for status in [SignatureStatus::Invalid, SignatureStatus::Unverifiable] {
            let named = SignatureInfo {
                signer: Some("Jane Public".to_owned()),
                reason: (status == SignatureStatus::Unverifiable)
                    .then_some(UnverifiableReason::TooLarge),
                ..signature(status)
            };
            assert!(named.validate().is_err(), "{status:?}");
            let trusted = SignatureInfo {
                signer_trusted: true,
                reason: named.reason,
                ..signature(status)
            };
            assert!(trusted.validate().is_err(), "{status:?}");
        }
        // Text is bounded and clean.
        let text = |signer: String| SignatureInfo {
            signer: Some(signer),
            ..holds.clone()
        };
        assert!(
            text("x".repeat(MAX_SIGNATURE_TEXT_BYTES as usize))
                .validate()
                .is_ok()
        );
        assert!(
            text("x".repeat(MAX_SIGNATURE_TEXT_BYTES as usize + 1))
                .validate()
                .is_err()
        );
        assert!(text("Jane\u{202e}Public".to_owned()).validate().is_err());
        assert!(text("Jane\nPublic".to_owned()).validate().is_err());
        let time = |time: &str| SignatureInfo {
            claimed_time: Some(time.to_owned()),
            ..holds.clone()
        };
        assert!(
            time(&"9".repeat(MAX_SIGNATURE_TIME_BYTES as usize))
                .validate()
                .is_ok()
        );
        assert!(
            time(&"9".repeat(MAX_SIGNATURE_TIME_BYTES as usize + 1))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn only_a_request_for_a_password_carries_a_key() {
        use crate::worker::PasswordKey;
        let error = |code, password_key| WorkerResponse::Error {
            request: None,
            error: WorkerError {
                code,
                detail: "x".to_owned(),
                password_key,
            },
        };
        let key = Some(PasswordKey([1; 32]));
        assert!(error(WorkerErrorCode::Encrypted, key).validate().is_ok());
        assert!(error(WorkerErrorCode::Encrypted, None).validate().is_ok());
        for code in [
            WorkerErrorCode::WrongPassword,
            WorkerErrorCode::Corrupted,
            WorkerErrorCode::Internal,
        ] {
            assert!(error(code, key).validate().is_err(), "{code:?}");
            assert!(error(code, None).validate().is_ok(), "{code:?}");
        }
    }

    #[test]
    fn worker_error_detail_is_bounded() {
        let error = |detail: String| WorkerResponse::Error {
            request: None,
            error: WorkerError {
                code: WorkerErrorCode::Corrupted,
                detail,
                password_key: None,
            },
        };
        assert!(error("bad xref".to_owned()).validate().is_ok());
        assert!(
            error("x".repeat(MAX_ERROR_MESSAGE_BYTES as usize + 1))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn render_scale_is_bounded() {
        let args = |scale| RenderPageArgs {
            request: RequestId(1),
            doc: DocumentId(1),
            page_index: 0,
            scale,
            rotation: Rotation::None,
            region: None,
            without_annotations: false,
        };
        assert!(args(1.0).validate().is_ok());
        assert!(args(0.0).validate().is_err());
        assert!(args(f32::NAN).validate().is_err());
        assert!(args(MAX_RENDER_SCALE * 2.0).validate().is_err());

        // `withoutAnnotations` is only allowed together with `region` (B7-08).
        let mut whole_without_annots = args(1.0);
        whole_without_annots.without_annotations = true;
        assert!(whole_without_annots.validate().is_err());

        // JSON without `withoutAnnotations` deserializes with it false.
        let parsed: RenderPageArgs = serde_json::from_value(serde_json::json!({
            "request": 1, "doc": 1, "pageIndex": 0, "scale": 1.0, "rotation": "none"
        }))
        .unwrap();
        assert!(!parsed.without_annotations);
        assert_eq!(parsed.region, None);

        // A region (B3-09): not empty, within the raster limits and the largest page raster.
        let region = |x, y, width, height| RenderPageArgs {
            region: Some(RasterRegion {
                x,
                y,
                width,
                height,
            }),
            ..args(8.0)
        };
        assert!(region(5000, 9000, 2400, 1600).validate().is_ok());
        let mut region_no_annots = region(5000, 9000, 2400, 1600);
        region_no_annots.without_annotations = true;
        assert!(region_no_annots.validate().is_ok());
        assert!(region(0, 0, 0, 1600).validate().is_err());
        assert!(region(0, 0, MAX_RASTER_SIDE_PX + 1, 1).validate().is_err());
        assert!(region(0, 0, 4097, 4096).validate().is_err());
        assert!(
            region(MAX_REGION_PAGE_SIDE_PX - 10, 0, 10, 10)
                .validate()
                .is_ok()
        );
        assert!(
            region(MAX_REGION_PAGE_SIDE_PX - 10, 0, 11, 10)
                .validate()
                .is_err()
        );
        assert!(region(0, u32::MAX, 10, 10).validate().is_err());
    }

    #[test]
    fn search_query_must_be_non_empty_and_bounded() {
        let args = |query: String| SearchArgs {
            request: RequestId(1),
            doc: DocumentId(1),
            query,
            case_sensitive: false,
        };
        assert!(args("隱私".to_owned()).validate().is_ok());
        assert!(args(String::new()).validate().is_err());
        assert!(
            args("x".repeat(MAX_QUERY_BYTES as usize + 1))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn exports_name_known_pages_formats_and_resolutions() {
        let args = |pages: Vec<u32>, format: ExportFormat| ExportArgs {
            request: RequestId(1),
            doc: DocumentId(1),
            pages,
            format,
        };
        assert!(args(vec![0, 2, 1], ExportFormat::Text).validate().is_ok());
        assert!(
            args(vec![0], ExportFormat::Png { dpi: 150 })
                .validate()
                .is_ok()
        );
        assert!(args(vec![], ExportFormat::Text).validate().is_err());
        assert!(args(vec![1, 1], ExportFormat::Text).validate().is_err());
        assert!(
            args(vec![0], ExportFormat::Png { dpi: 96 })
                .validate()
                .is_err()
        );
        for dpi in [72, 150, 300] {
            assert!(args(vec![0], ExportFormat::Jpg { dpi }).validate().is_ok());
        }
        assert!(
            args(vec![0], ExportFormat::Jpg { dpi: 600 })
                .validate()
                .is_err()
        );
        let too_many = (0..=MAX_EXPORT_PAGES).collect();
        assert!(matches!(
            args(too_many, ExportFormat::Text).validate(),
            Err(ValidationError::TooMany { .. })
        ));
    }

    #[test]
    fn a_split_takes_as_many_pages_as_a_document_has_but_not_too_many_files() {
        let args = |pages: Vec<u32>, format: ExportFormat| ExportArgs {
            request: RequestId(1),
            doc: DocumentId(1),
            pages,
            format,
        };
        // Pages go to a PDF by reference: more than a text or an image export takes.
        let many: Vec<u32> = (0..=MAX_EXPORT_PAGES).collect();
        assert!(args(many.clone(), ExportFormat::Pdf).validate().is_ok());
        assert!(args(many, ExportFormat::Text).validate().is_err());
        let all: Vec<u32> = (0..MAX_PAGE_COUNT).collect();
        assert!(args(all.clone(), ExportFormat::Pdf).validate().is_ok());
        assert!(
            args((0..=MAX_PAGE_COUNT).collect(), ExportFormat::Pdf)
                .validate()
                .is_err()
        );
        assert!(args(vec![], ExportFormat::Pdf).validate().is_err());
        assert!(args(vec![3, 3], ExportFormat::Pdf).validate().is_err());

        // Pieces: at least a page each, and no more than MAX_SPLIT_FILES of them.
        let every = |count: u32| ExportFormat::PdfEvery { count };
        assert!(args(vec![0, 1, 2], every(1)).validate().is_ok());
        assert!(args(vec![0, 1, 2], every(500)).validate().is_ok());
        assert!(args(vec![0, 1, 2], every(0)).validate().is_err());
        let thousand: Vec<u32> = (0..MAX_SPLIT_FILES).collect();
        assert!(args(thousand, every(1)).validate().is_ok());
        let more: Vec<u32> = (0..=MAX_SPLIT_FILES).collect();
        assert!(args(more.clone(), every(1)).validate().is_err());
        assert!(args(more, every(2)).validate().is_ok());
        assert!(args(all, every(100)).validate().is_ok());
    }

    #[test]
    fn exported_pages_are_png_files_of_bounded_size() {
        let png = |png: Vec<u8>| WorkerResponse::Png {
            request: RequestId(1),
            png,
        };
        let mut file = PNG_SIGNATURE.to_vec();
        file.extend_from_slice(b"rest of the file");
        assert!(png(file).validate().is_ok());
        assert!(png(b"GIF89a".to_vec()).validate().is_err());
        let mut huge = PNG_SIGNATURE.to_vec();
        huge.resize(MAX_PNG_BYTES + 1, 0);
        assert!(png(huge).validate().is_err());
    }

    #[test]
    fn stamp_pictures_from_the_worker_are_png_headers_of_a_bounded_size() {
        let png = |width: u32, height: u32| {
            let mut file = PNG_SIGNATURE.to_vec();
            file.extend_from_slice(&13u32.to_be_bytes());
            file.extend_from_slice(b"IHDR");
            file.extend_from_slice(&width.to_be_bytes());
            file.extend_from_slice(&height.to_be_bytes());
            file.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
            file
        };
        assert_eq!(stamp_png_size(&png(64, 32)), Ok((64, 32)));
        assert_eq!(
            stamp_png_size(&png(MAX_STAMP_SIDE_PX, 1)),
            Ok((MAX_STAMP_SIDE_PX, 1))
        );
        for wrong in [png(0, 32), png(64, 0), png(MAX_STAMP_SIDE_PX + 1, 32)] {
            assert!(stamp_png_size(&wrong).is_err());
        }
        // Not a PNG, not a header first, cut short, or too large.
        assert!(stamp_png_size(&[]).is_err());
        assert!(stamp_png_size(b"GIF89a, and then some more bytes").is_err());
        let mut other_chunk = png(64, 32);
        other_chunk[12..16].copy_from_slice(b"IDAT");
        assert!(stamp_png_size(&other_chunk).is_err());
        assert!(stamp_png_size(&png(64, 32)[..20]).is_err());
        let mut huge = png(64, 32);
        huge.resize(MAX_STAMP_PNG_BYTES + 1, 0);
        assert!(stamp_png_size(&huge).is_err());

        // The size the response says is the size the file has.
        let response = |png: Vec<u8>, width: u32, height: u32| WorkerResponse::StampImage {
            request: RequestId(1),
            png,
            width,
            height,
        };
        assert!(response(png(64, 32), 64, 32).validate().is_ok());
        assert!(response(png(64, 32), 65, 32).validate().is_err());
        assert!(response(png(64, 32), 32, 64).validate().is_err());
    }

    #[test]
    fn exported_pages_are_jpeg_files_of_bounded_size() {
        let jpeg = |jpeg: Vec<u8>| WorkerResponse::Jpeg {
            request: RequestId(1),
            jpeg,
        };
        let mut file = JPEG_SIGNATURE.to_vec();
        file.extend_from_slice(b"\xE0rest of the file");
        assert!(jpeg(file).validate().is_ok());
        assert!(jpeg(PNG_SIGNATURE.to_vec()).validate().is_err());
        assert!(jpeg(vec![0xFF, 0xD8]).validate().is_err());
        let mut huge = JPEG_SIGNATURE.to_vec();
        huge.resize(MAX_JPEG_BYTES + 1, 0);
        assert!(jpeg(huge).validate().is_err());
    }

    #[test]
    fn recent_files_show_names_only_and_are_bounded() {
        let file = |id: u32, display_name: &str| RecentFile {
            id: RecentId(id),
            display_name: display_name.to_owned(),
        };
        assert!([file(1, "報告.pdf")].validate().is_ok());
        assert!([file(1, r"C:\Users\someone\報告.pdf")].validate().is_err());
        let many: Vec<RecentFile> = (0..=MAX_RECENT_FILES).map(|id| file(id, "a.pdf")).collect();
        assert!(matches!(
            many.validate(),
            Err(ValidationError::TooMany {
                what: "recent files",
                ..
            })
        ));
        assert!(many[..MAX_RECENT_FILES as usize].validate().is_ok());
    }

    fn sample_model() -> TextBoxModel {
        TextBoxModel {
            text: "Hello\n你好".to_owned(),
            font: "Droid Sans Fallback".to_owned(),
            face: 0,
            view_only: false,
            base: "ABCDEF+DroidSansFallback".to_owned(),
            ascent: 880,
            descent: -120,
            cap_height: 700,
            step: 1_300,
            bbox: [-100, -250, 1_100, 950],
            glyphs: "Helo你好"
                .chars()
                .zip(1u16..)
                .map(|(ch, cid)| ModelGlyph {
                    ch,
                    cid,
                    advance: 600,
                })
                .collect(),
            subset: [&[0u8, 1, 0, 0][..], &[0u8; 60][..]].concat(),
        }
    }

    #[test]
    fn a_text_box_model_has_words_that_all_have_glyphs_a_subset_and_sane_measures() {
        assert!(sample_model().validate().is_ok());
        let broken = |change: &dyn Fn(&mut TextBoxModel)| {
            let mut model = sample_model();
            change(&mut model);
            model.validate().is_err()
        };
        // The words.
        assert!(broken(&|m| m.text = "  \n".to_owned()));
        assert!(broken(&|m| m.text = "x".repeat(MAX_TEXT_BOX_BYTES + 1)));
        assert!(broken(&|m| m.text = "Hello\u{202e}".to_owned()));
        assert!(
            broken(&|m| m.text = "Hello!".to_owned()),
            "a character without a glyph"
        );
        // The glyphs.
        assert!(broken(&|m| m.glyphs[0].cid = 0));
        assert!(broken(&|m| m.glyphs[0].advance = 5_001));
        assert!(broken(&|m| m.glyphs[1].ch = 'H'), "a character twice");
        assert!(broken(&|m| m.glyphs[0].ch = '\n'));
        assert!(
            broken(&|m| {
                m.glyphs[1].cid = m.glyphs[0].cid;
                m.glyphs[1].advance = 601;
            }),
            "one glyph, two widths"
        );
        assert!(sample_model().glyphs.len() < MAX_TEXT_BOX_GLYPHS);
        // The font.
        assert!(broken(&|m| m.base = "Arial".to_owned()));
        assert!(broken(&|m| m.base = "ABCDE+Arial".to_owned()));
        assert!(broken(&|m| m.base = "ABCDEF+Ar ial".to_owned()));
        assert!(broken(&|m| m.font = "x".repeat(129)));
        assert!(broken(&|m| m.font = "Arial\u{0}".to_owned()));
        assert!(broken(&|m| m.step = 500));
        assert!(broken(&|m| m.step = 2_001));
        assert!(broken(&|m| m.ascent = 30_000));
        assert!(broken(&|m| m.bbox[2] = -30_000));
        assert!(
            broken(&|m| m.subset = vec![0, 1, 0, 0]),
            "too short for a font"
        );
        assert!(broken(&|m| m.subset[0] = 1), "not TrueType");
        assert!(broken(
            &|m| m.subset = vec![0; MAX_TEXT_BOX_SUBSET_BYTES + 1]
        ));
    }

    #[test]
    fn a_text_box_model_crosses_the_worker_boundary_and_the_journal_unchanged() {
        let model = sample_model();
        let bytes = postcard::to_allocvec(&model).unwrap();
        assert_eq!(postcard::from_bytes::<TextBoxModel>(&bytes).unwrap(), model);
        let json = serde_json::to_string(&model).unwrap();
        assert_eq!(serde_json::from_str::<TextBoxModel>(&json).unwrap(), model);
    }

    #[test]
    fn the_style_of_a_text_box_is_a_size_a_colour_and_an_alignment() {
        let style = |size: f32| TextBoxStyle {
            size,
            color: Rgb { r: 1, g: 2, b: 3 },
            align: TextAlign::Center,
        };
        assert!(style(MIN_TEXT_BOX_SIZE).validate().is_ok());
        assert!(style(MAX_TEXT_BOX_SIZE).validate().is_ok());
        for bad in [
            0.0,
            -1.0,
            MIN_TEXT_BOX_SIZE - 0.1,
            MAX_TEXT_BOX_SIZE + 0.1,
            f32::NAN,
            f32::INFINITY,
        ] {
            assert!(style(bad).validate().is_err(), "{bad}");
        }
        let json = serde_json::json!({"size": 14.0, "color": {"r": 26, "g": 51, "b": 153}, "align": "right"});
        let parsed: TextBoxStyle = serde_json::from_value(json).unwrap();
        assert_eq!((parsed.size, parsed.align), (14.0, TextAlign::Right));
        for bad in [
            serde_json::json!({"size": 14.0, "color": {"r": 256, "g": 0, "b": 0}, "align": "left"}),
            serde_json::json!({"size": 14.0, "color": {"r": 0, "g": 0, "b": 0}, "align": "justify"}),
        ] {
            assert!(serde_json::from_value::<TextBoxStyle>(bad).is_err());
        }
    }

    #[test]
    fn text_boxes_have_a_place_a_style_and_prepared_words() {
        let rect = Rect {
            x0: 72.0,
            y0: 72.0,
            x1: 372.0,
            y1: 132.0,
        };
        let style = |size: f32| TextBoxStyle {
            size,
            color: Rgb { r: 0, g: 0, b: 0 },
            align: TextAlign::Left,
        };
        let text_box = |size: f32, rect: Rect| Edit::AddTextBox {
            page: 0,
            rect,
            model: TextBoxModelId(3),
            style: style(size),
            callout: None,
            author: None,
        };
        assert!(text_box(12.0, rect).validate().is_ok());
        assert!(
            text_box(MIN_TEXT_BOX_SIZE, rect).validate().is_ok()
                && text_box(MAX_TEXT_BOX_SIZE, rect).validate().is_ok()
        );
        for bad in [
            0.0,
            MIN_TEXT_BOX_SIZE - 0.5,
            MAX_TEXT_BOX_SIZE + 0.5,
            f32::NAN,
            f32::INFINITY,
            -12.0,
        ] {
            assert!(text_box(bad, rect).validate().is_err(), "{bad}");
        }
        // The place is checked as any annotation's is.
        assert!(
            text_box(12.0, Rect { x1: 75.0, ..rect })
                .validate()
                .is_err()
        );
        assert!(
            text_box(
                12.0,
                Rect {
                    y1: f32::NAN,
                    ..rect
                }
            )
            .validate()
            .is_err()
        );
        assert!(
            Edit::AddTextBox {
                page: MAX_PAGE_COUNT,
                rect,
                model: TextBoxModelId(3),
                style: style(12.0),
                callout: None,
                author: None,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn the_words_to_prepare_are_something_to_see_within_the_limit_and_only_text() {
        let args = |text: &str| PrepareTextBoxArgs {
            doc: DocumentId(1),
            text: text.to_owned(),
            font: FontId(7),
        };
        assert!(args("Hello").validate().is_ok());
        assert!(args("中文\nsecond line").validate().is_ok());
        assert!(args(&"x".repeat(MAX_TEXT_BOX_BYTES)).validate().is_ok());
        assert!(
            args(&"x".repeat(MAX_TEXT_BOX_BYTES + 1))
                .validate()
                .is_err()
        );
        for bad in [
            "",
            " \n  ",
            "a\u{0}b",
            "a\u{7}b",
            "a\tb",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\rb",
        ] {
            assert!(args(bad).validate().is_err(), "{bad:?}");
        }
        let parsed: PrepareTextBoxArgs =
            serde_json::from_value(serde_json::json!({"doc": 4, "text": "你好", "font": 7}))
                .unwrap();
        assert_eq!((parsed.doc, parsed.font), (DocumentId(4), FontId(7)));
        // Nothing but the document, the words and the font: no path, no bytes.
        assert!(
            serde_json::from_value::<PrepareTextBoxArgs>(
                serde_json::json!({"doc": 4, "text": "x", "font": 7, "path": "C:/x.ttf"})
            )
            .is_err()
        );
    }

    #[test]
    fn a_text_box_edit_has_the_form_the_page_sends() {
        let edit: Edit = serde_json::from_value(serde_json::json!({
            "kind": "addTextBox", "page": 2,
            "rect": {"x0": 72.0, "y0": 72.0, "x1": 372.0, "y1": 132.0},
            "model": 5,
            "style": {"size": 14.0, "color": {"r": 26, "g": 51, "b": 153}, "align": "center"}
        }))
        .unwrap();
        assert_eq!(
            edit,
            Edit::AddTextBox {
                page: 2,
                rect: Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 372.0,
                    y1: 132.0
                },
                model: TextBoxModelId(5),
                style: TextBoxStyle {
                    size: 14.0,
                    color: Rgb {
                        r: 26,
                        g: 51,
                        b: 153
                    },
                    align: TextAlign::Center,
                },
                callout: None,
                author: None,
            }
        );
        assert!(edit.validate().is_ok());
        // The words are not in the edit, nor the font: only the number they were prepared under.
        let json = serde_json::to_value(&edit).unwrap();
        assert!(
            json.get("text").is_none()
                && json.get("font").is_none()
                && json.get("callout").is_none()
        );

        // With callout line (B7-10) and SetTextBoxCallout round-trip.
        let callout = CalloutLine {
            points: vec![
                Point { x: 10.0, y: 20.0 },
                Point { x: 50.0, y: 80.0 },
                Point { x: 72.0, y: 80.0 },
            ],
            arrow: true,
        };
        assert!(callout.validate().is_ok());
        let with_callout = Edit::AddTextBox {
            page: 0,
            rect: Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 372.0,
                y1: 132.0,
            },
            model: TextBoxModelId(5),
            style: TextBoxStyle {
                size: 14.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                align: TextAlign::Left,
            },
            callout: Some(callout.clone()),
            author: None,
        };
        assert!(with_callout.validate().is_ok());
        let set_callout = Edit::SetTextBoxCallout {
            page: 0,
            annotation: AnnotationId(4),
            callout: Some(callout),
        };
        assert!(set_callout.validate().is_ok());
        let clear_callout = Edit::SetTextBoxCallout {
            page: 0,
            annotation: AnnotationId(4),
            callout: None,
        };
        assert!(clear_callout.validate().is_ok());
        for bad in [
            CalloutLine {
                points: vec![Point { x: 10.0, y: 20.0 }],
                arrow: true,
            },
            CalloutLine {
                points: vec![
                    Point { x: 10.0, y: 20.0 },
                    Point { x: 20.0, y: 30.0 },
                    Point { x: 30.0, y: 40.0 },
                    Point { x: 40.0, y: 50.0 },
                ],
                arrow: false,
            },
            CalloutLine {
                points: vec![
                    Point {
                        x: f32::NAN,
                        y: 20.0,
                    },
                    Point { x: 30.0, y: 40.0 },
                ],
                arrow: true,
            },
            CalloutLine {
                points: vec![
                    Point {
                        x: 1e39_f64 as f32,
                        y: 20.0,
                    },
                    Point { x: 30.0, y: 40.0 },
                ],
                arrow: true,
            },
            CalloutLine {
                points: vec![Point { x: 1e38, y: 20.0 }, Point { x: 30.0, y: 40.0 }],
                arrow: true,
            },
            CalloutLine {
                points: vec![Point { x: 20.0, y: 20.0 }, Point { x: 20.0, y: 20.0 }],
                arrow: true,
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        assert_eq!(json["model"], 5);
    }

    #[test]
    fn a_text_box_can_get_another_style_and_other_words() {
        let style = |size: f32| TextBoxStyle {
            size,
            color: Rgb { r: 9, g: 9, b: 9 },
            align: TextAlign::Center,
        };
        let set = |model: Option<u32>, size: f32, page: u32| Edit::SetTextBox {
            page,
            annotation: AnnotationId(5),
            model: model.map(TextBoxModelId),
            style: style(size),
            rect: None,
        };
        assert!(set(None, 12.0, 0).validate().is_ok());
        assert!(set(Some(3), 12.0, 0).validate().is_ok());
        // With an optional rect (B7-08): valid rect passes, non-finite or too small is rejected.
        let with_rect = |rect: Rect| Edit::SetTextBox {
            page: 0,
            annotation: AnnotationId(5),
            model: Some(TextBoxModelId(3)),
            style: style(12.0),
            rect: Some(rect),
        };
        assert!(
            with_rect(Rect {
                x0: 10.0,
                y0: 20.0,
                x1: 200.0,
                y1: 80.0
            })
            .validate()
            .is_ok()
        );
        for bad_rect in [
            Rect {
                x0: f32::NAN,
                y0: 20.0,
                x1: 200.0,
                y1: 80.0,
            },
            Rect {
                x0: 10.0,
                y0: 20.0,
                x1: f32::INFINITY,
                y1: 80.0,
            },
            Rect {
                x0: 10.0,
                y0: 20.0,
                x1: 12.0,
                y1: 80.0,
            },
            Rect {
                x0: 10.0,
                y0: 20.0,
                x1: 200.0,
                y1: 22.0,
            },
        ] {
            assert!(with_rect(bad_rect).validate().is_err(), "{bad_rect:?}");
        }
        for bad in [
            0.0,
            MIN_TEXT_BOX_SIZE - 0.5,
            MAX_TEXT_BOX_SIZE + 0.5,
            f32::NAN,
        ] {
            assert!(set(None, bad, 0).validate().is_err(), "{bad}");
        }
        assert!(set(None, 12.0, MAX_PAGE_COUNT).validate().is_err());
        // The form the page sends: the words and rect are optional (old journals omit `rect`).
        let with: Edit = serde_json::from_value(serde_json::json!({
            "kind": "setTextBox", "page": 1, "annotation": 5, "model": 3,
            "style": {"size": 12.0, "color": {"r": 9, "g": 9, "b": 9}, "align": "center"}
        }))
        .unwrap();
        assert_eq!(with, set(Some(3), 12.0, 1));
        let without: Edit = serde_json::from_value(serde_json::json!({
            "kind": "setTextBox", "page": 1, "annotation": 5, "model": null,
            "style": {"size": 12.0, "color": {"r": 9, "g": 9, "b": 9}, "align": "center"}
        }))
        .unwrap();
        assert_eq!(without, set(None, 12.0, 1));
    }

    #[test]
    fn what_a_text_box_says_of_itself_is_checked_like_everything_from_the_worker() {
        let info = || TextBoxInfo {
            text: "Hello\n你好".to_owned(),
            font: "Arial".to_owned(),
            style: TextBoxStyle {
                size: 12.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                align: TextAlign::Left,
            },
            view_only: false,
            overflow: true,
            line_step: 1_150,
        };
        assert!(info().validate().is_ok());
        let broken = |change: &dyn Fn(&mut TextBoxInfo)| {
            let mut info = info();
            change(&mut info);
            info.validate().is_err()
        };
        assert!(broken(&|i| i.text = " ".to_owned()));
        assert!(broken(&|i| i.text = "a\u{202e}b".to_owned()));
        assert!(broken(&|i| i.text = "x".repeat(MAX_TEXT_BOX_BYTES + 1)));
        assert!(broken(&|i| i.font = "x".repeat(129)));
        assert!(broken(&|i| i.font = "Arial\u{0}".to_owned()));
        assert!(broken(&|i| i.style.size = f32::INFINITY));
        assert!(broken(&|i| i.line_step = 999));
        assert!(broken(&|i| i.line_step = 2_001));
        let response = WorkerResponse::TextBox {
            request: RequestId(1),
            info: info(),
        };
        assert!(response.validate().is_ok());
        let json = serde_json::to_value(info()).unwrap();
        assert_eq!(json["viewOnly"], false);
        assert_eq!(json["lineStep"], 1_150);
        assert_eq!(json["style"]["align"], "left");
    }

    #[test]
    fn edits_name_existing_pages_once_and_turn_them() {
        let rotate = |pages: Vec<u32>, by: Rotation| EditArgs {
            doc: DocumentId(1),
            edit: Edit::RotatePages { pages, by },
        };
        assert!(rotate(vec![0, 2], Rotation::Cw90).validate().is_ok());
        assert!(rotate(vec![], Rotation::Cw90).validate().is_err());
        assert!(rotate(vec![1, 1], Rotation::Cw180).validate().is_err());
        assert!(rotate(vec![1], Rotation::None).validate().is_err());
        // The frontend's form: tagged by kind, as everything else it sends.
        assert_eq!(
            serde_json::from_value::<EditArgs>(serde_json::json!({
                "doc": 1,
                "edit": { "kind": "rotatePages", "pages": [0], "by": "cw270" }
            }))
            .unwrap(),
            rotate(vec![0], Rotation::Cw270)
        );
    }

    #[test]
    fn watermark_edits_are_validated() {
        let text_watermark = Watermark {
            content: WatermarkContent::Text {
                text: "CONFIDENTIAL".to_owned(),
                size: 48.0,
                color: Rgb {
                    r: 10,
                    g: 20,
                    b: 30,
                },
            },
            opacity: 50,
            diagonal: true,
            place: WatermarkPlace::Center,
            pages: WatermarkPages::All,
        };
        let picture_watermark = Watermark {
            content: WatermarkContent::Picture { width_pt: 100.0 },
            opacity: 50,
            diagonal: false,
            place: WatermarkPlace::Top,
            pages: WatermarkPages::All,
        };

        // Valid text watermark
        let edit = Edit::AddWatermark {
            pages: vec![0, 1],
            watermark: text_watermark.clone(),
            image: None,
        };
        assert!(edit.validate().is_ok());

        // Valid picture watermark
        let pic_edit = Edit::AddWatermark {
            pages: vec![0],
            watermark: picture_watermark.clone(),
            image: Some(StampImageId(1)),
        };
        assert!(pic_edit.validate().is_ok());

        // watermark.pages is not All
        let mut not_all = text_watermark.clone();
        not_all.pages = WatermarkPages::First;
        let err = Edit::AddWatermark {
            pages: vec![0],
            watermark: not_all,
            image: None,
        }
        .validate();
        assert!(matches!(err, Err(ValidationError::Invalid { .. })));

        // Words with picture
        let err = Edit::AddWatermark {
            pages: vec![0],
            watermark: text_watermark.clone(),
            image: Some(StampImageId(1)),
        }
        .validate();
        assert!(matches!(err, Err(ValidationError::Invalid { .. })));

        // Picture without picture
        let err = Edit::AddWatermark {
            pages: vec![0],
            watermark: picture_watermark.clone(),
            image: None,
        }
        .validate();
        assert!(matches!(err, Err(ValidationError::Invalid { .. })));

        // Empty pages
        let err = Edit::AddWatermark {
            pages: vec![],
            watermark: text_watermark.clone(),
            image: None,
        }
        .validate();
        assert!(err.is_err());

        // Duplicate pages
        let err = Edit::AddWatermark {
            pages: vec![1, 1],
            watermark: text_watermark.clone(),
            image: None,
        }
        .validate();
        assert!(err.is_err());

        // Invalid watermark itself (e.g. opacity too low)
        let mut bad_wm = text_watermark;
        bad_wm.opacity = 2;
        let err = Edit::AddWatermark {
            pages: vec![0],
            watermark: bad_wm,
            image: None,
        }
        .validate();
        assert!(err.is_err());
    }

    #[test]
    fn page_labels_are_checked_before_they_are_written() {
        let labels = |first, count, style, prefix: &str, start| {
            Edit::SetPageLabels {
                first,
                count,
                style,
                prefix: prefix.to_owned(),
                start,
            }
            .validate()
            .is_ok()
        };
        use PageLabelStyle::{Decimal, LowerAlpha, LowerRoman, None as NoNumber};
        assert!(labels(0, 4, LowerRoman, "", 1));
        assert!(labels(2, 1, NoNumber, "封面", 1));
        assert!(labels(0, MAX_PAGE_COUNT, Decimal, "A-", 1));
        assert!(Edit::RemovePageLabels.validate().is_ok());
        // No pages, or more than a document has.
        assert!(!labels(0, 0, Decimal, "", 1));
        assert!(!labels(1, MAX_PAGE_COUNT, Decimal, "", 1));
        assert!(!labels(u32::MAX, u32::MAX, Decimal, "", 1));
        // Numbers start at 1.
        assert!(!labels(0, 1, Decimal, "", 0));
        assert!(labels(0, 1, Decimal, "", MAX_PAGE_LABEL_START));
        assert!(!labels(0, 1, Decimal, "", MAX_PAGE_LABEL_START + 1));
        // A label says something, and only what can be seen.
        assert!(!labels(0, 1, NoNumber, "", 1));
        assert!(!labels(0, 1, NoNumber, "  ", 1));
        assert!(!labels(0, 1, Decimal, "a\n", 1));
        assert!(!labels(0, 1, Decimal, "a\u{202E}", 1));
        // The longest label counts, wherever it is: 64 bytes are the most.
        assert!(labels(0, 9, Decimal, &"x".repeat(63), 1));
        assert!(!labels(0, 10, Decimal, &"x".repeat(63), 1));
        assert!(labels(0, 7, LowerRoman, &"x".repeat(61), 1));
        assert!(!labels(0, 10, LowerRoman, &"x".repeat(61), 1)); // viii, then ix and x
        assert!(labels(0, 1, LowerAlpha, "", 26 * 64));
        assert!(!labels(0, 2, LowerAlpha, "", 26 * 64));

        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "setPageLabels", "first": 0, "count": 4, "style": "lowerRoman",
                "prefix": "", "start": 1
            }))
            .unwrap(),
            Edit::SetPageLabels {
                first: 0,
                count: 4,
                style: LowerRoman,
                prefix: String::new(),
                start: 1
            }
        );
    }

    #[test]
    fn crop_pages_checks_pages_and_margins() {
        let crop = |pages: Vec<u32>, margins: CropMargins| EditArgs {
            doc: DocumentId(1),
            edit: Edit::CropPages { pages, margins },
        };
        let valid_margins = CropMargins {
            top: 10.0,
            right: 20.0,
            bottom: 30.0,
            left: 40.0,
        };
        assert!(crop(vec![0], valid_margins).validate().is_ok());
        assert!(crop(vec![0, 2], valid_margins).validate().is_ok());
        // Empty pages or duplicate page rejected
        assert!(crop(vec![], valid_margins).validate().is_err());
        assert!(crop(vec![1, 1], valid_margins).validate().is_err());
        // Margins that crop nothing rejected
        let zero_margins = CropMargins {
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        };
        assert!(crop(vec![0], zero_margins).validate().is_err());
        // Negative, NaN, infinite, or exceeding MAX_PAGE_SIDE_PT rejected
        for bad in [
            CropMargins {
                top: -1.0,
                ..valid_margins
            },
            CropMargins {
                right: f32::NAN,
                ..valid_margins
            },
            CropMargins {
                bottom: f32::INFINITY,
                ..valid_margins
            },
            CropMargins {
                left: MAX_PAGE_SIDE_PT + 1.0,
                ..valid_margins
            },
        ] {
            assert!(crop(vec![0], bad).validate().is_err());
        }
        // JSON shape check
        assert_eq!(
            serde_json::from_value::<EditArgs>(serde_json::json!({
                "doc": 1,
                "edit": {
                    "kind": "cropPages",
                    "pages": [0],
                    "margins": { "top": 10.0, "right": 20.0, "bottom": 30.0, "left": 40.0 }
                }
            }))
            .unwrap(),
            crop(vec![0], valid_margins)
        );
    }

    #[test]
    fn annotation_edits_are_bounded_and_notes_are_only_text() {
        let quad = |x: f32| Quad {
            ul: Point { x, y: 10.0 },
            ur: Point {
                x: x + 50.0,
                y: 10.0,
            },
            ll: Point { x, y: 22.0 },
            lr: Point {
                x: x + 50.0,
                y: 22.0,
            },
        };
        let mark = |page: u32, quads: Vec<Quad>| HighlightMark { page, quads };
        let highlight = |marks: Vec<HighlightMark>| Edit::AddHighlight {
            mark_kind: TextMarkKind::Highlight,
            marks,
            color: HighlightColor::Yellow,
            author: None,
        };
        assert!(
            highlight(vec![mark(0, vec![quad(72.0)])])
                .validate()
                .is_ok()
        );
        // Across pages: one edit.
        assert!(
            highlight(vec![mark(0, vec![quad(72.0)]), mark(1, vec![quad(72.0)])])
                .validate()
                .is_ok()
        );
        assert!(highlight(vec![]).validate().is_err());
        assert!(highlight(vec![mark(0, vec![])]).validate().is_err());
        assert!(
            highlight(vec![mark(0, vec![quad(72.0)]), mark(0, vec![quad(72.0)])])
                .validate()
                .is_err()
        );
        assert!(
            highlight(vec![mark(MAX_PAGE_COUNT, vec![quad(72.0)])])
                .validate()
                .is_err()
        );
        assert!(
            highlight(vec![mark(0, vec![quad(f32::NAN)])])
                .validate()
                .is_err()
        );
        assert!(
            highlight(vec![mark(0, vec![quad(2.0 * MAX_PAGE_SIDE_PT)])])
                .validate()
                .is_err()
        );
        // The quads of all its pages count.
        let half = MAX_ANNOTATION_QUADS as usize / 2 + 1;
        assert!(
            highlight(vec![
                mark(0, vec![quad(72.0); half]),
                mark(1, vec![quad(72.0); half])
            ])
            .validate()
            .is_err()
        );
        assert!(
            highlight(
                (0..=MAX_HIGHLIGHT_PAGES)
                    .map(|page| mark(page, vec![quad(72.0)]))
                    .collect()
            )
            .validate()
            .is_err()
        );

        let note = |text: &str| Edit::AddNote {
            page: 0,
            at: Point { x: 72.0, y: 72.0 },
            text: text.to_owned(),
            author: None,
        };
        assert!(
            note("第一行\n  second line, with  its spaces")
                .validate()
                .is_ok()
        );
        assert!(note("").validate().is_err());
        assert!(note(" \n ").validate().is_err());
        assert!(note("a\tb").validate().is_err());
        assert!(note("a\u{202E}b").validate().is_err());
        assert!(
            note(&"字".repeat(MAX_NOTE_TEXT_BYTES as usize))
                .validate()
                .is_err()
        );
        let set_text = |text: &str| Edit::SetNoteText {
            page: 0,
            annotation: AnnotationId(5),
            text: text.to_owned(),
        };
        assert!(set_text("changed").validate().is_ok());
        assert!(set_text("a\u{0}b").validate().is_err());
        let delete = |page: u32| Edit::DeleteAnnotation {
            page,
            annotation: AnnotationId(5),
        };
        assert!(delete(3).validate().is_ok());
        assert!(delete(MAX_PAGE_COUNT).validate().is_err());

        // The frontend's form.
        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "setHighlightColor", "page": 1, "annotation": 9, "color": "pink"
            }))
            .unwrap(),
            Edit::SetHighlightColor {
                page: 1,
                annotation: AnnotationId(9),
                color: HighlightColor::Pink,
            }
        );

        // AddHighlight backward compatibility (no markKind defaults to Highlight, B4-04).
        let legacy_json = serde_json::json!({
            "kind": "addHighlight",
            "marks": [{ "page": 0, "quads": [{ "ul": { "x": 1.0, "y": 10.0 }, "ur": { "x": 51.0, "y": 10.0 }, "ll": { "x": 1.0, "y": 22.0 }, "lr": { "x": 51.0, "y": 22.0 } }] }],
            "color": "yellow"
        });
        let legacy_edit: Edit = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(
            legacy_edit,
            Edit::AddHighlight {
                mark_kind: TextMarkKind::Highlight,
                marks: vec![mark(0, vec![quad(1.0)])],
                color: HighlightColor::Yellow,
                author: None,
            }
        );
        assert!(legacy_edit.validate().is_ok());

        // Underline, StrikeOut, Squiggly kinds.
        for (str_kind, enum_kind) in [
            ("underline", TextMarkKind::Underline),
            ("strikeOut", TextMarkKind::StrikeOut),
            ("squiggly", TextMarkKind::Squiggly),
            ("highlight", TextMarkKind::Highlight),
        ] {
            let json = serde_json::json!({
                "kind": "addHighlight",
                "markKind": str_kind,
                "marks": [{ "page": 0, "quads": [{ "ul": { "x": 1.0, "y": 10.0 }, "ur": { "x": 51.0, "y": 10.0 }, "ll": { "x": 1.0, "y": 22.0 }, "lr": { "x": 51.0, "y": 22.0 } }] }],
                "color": "pink"
            });
            let edit: Edit = serde_json::from_value(json).unwrap();
            assert_eq!(
                edit,
                Edit::AddHighlight {
                    mark_kind: enum_kind,
                    marks: vec![mark(0, vec![quad(1.0)])],
                    color: HighlightColor::Pink,
                    author: None,
                }
            );
            assert!(edit.validate().is_ok());
        }

        // Invalid markKind is rejected.
        let invalid_json = serde_json::json!({
            "kind": "addHighlight",
            "markKind": "unknown",
            "marks": [{ "page": 0, "quads": [{ "ul": { "x": 1.0, "y": 10.0 }, "ur": { "x": 51.0, "y": 10.0 }, "ll": { "x": 1.0, "y": 22.0 }, "lr": { "x": 51.0, "y": 22.0 } }] }],
            "color": "green"
        });
        assert!(serde_json::from_value::<Edit>(invalid_json).is_err());
    }

    #[test]
    fn drawings_and_stamps_are_bounded_and_their_rectangles_are_upright_and_visible() {
        let ink = |strokes: Vec<Vec<Point>>| Edit::AddInk {
            page: 0,
            strokes,
            color: InkColor::Red,
            width: InkWidth::Thin,
            author: None,
        };
        let at = |x: f32| Point { x, y: 72.0 };
        assert!(
            ink(vec![vec![at(1.0), at(2.0)], vec![at(3.0)]])
                .validate()
                .is_ok()
        );
        assert!(ink(vec![]).validate().is_err());
        assert!(ink(vec![vec![]]).validate().is_err());
        assert!(ink(vec![vec![at(1.0)], vec![]]).validate().is_err());
        assert!(ink(vec![vec![at(f32::NAN)]]).validate().is_err());
        assert!(
            ink(vec![vec![at(2.0 * MAX_PAGE_SIDE_PT)]])
                .validate()
                .is_err()
        );
        // The strokes and the points of all of them count.
        let many = MAX_INK_STROKES as usize;
        assert!(ink(vec![vec![at(1.0)]; many]).validate().is_ok());
        assert!(ink(vec![vec![at(1.0)]; many + 1]).validate().is_err());
        let half = MAX_INK_POINTS as usize / 2 + 1;
        assert!(
            ink(vec![vec![at(1.0); half], vec![at(1.0); half]])
                .validate()
                .is_err()
        );
        assert!(
            ink(vec![vec![at(1.0); MAX_INK_POINTS as usize]])
                .validate()
                .is_ok()
        );
        let on_page = |page: u32| Edit::AddInk {
            page,
            strokes: vec![vec![at(1.0)]],
            color: InkColor::Black,
            width: InkWidth::Thick,
            author: None,
        };
        assert!(on_page(MAX_PAGE_COUNT).validate().is_err());

        // A redaction mark (B2-19) is an area like a stamp's; applying takes nothing.
        let mark = |rect: Rect| Edit::AddRedaction { page: 0, rect };
        let area = |x0: f32, y0: f32, x1: f32, y1: f32| Rect { x0, y0, x1, y1 };
        assert!(mark(area(60.0, 120.0, 330.0, 150.0)).validate().is_ok());
        for wrong in [
            area(60.0, 150.0, 330.0, 120.0),
            area(60.0, 120.0, 60.0 + MIN_ANNOTATION_SIDE_PT / 2.0, 150.0),
            area(f32::NAN, 120.0, 330.0, 150.0),
            area(60.0, 120.0, f32::INFINITY, 150.0),
        ] {
            assert!(mark(wrong).validate().is_err(), "{wrong:?}");
        }
        assert!(
            Edit::AddRedaction {
                page: MAX_PAGE_COUNT,
                rect: area(60.0, 120.0, 330.0, 150.0),
            }
            .validate()
            .is_err()
        );
        assert!(Edit::ApplyRedactions.validate().is_ok());
        assert_eq!(
            serde_json::from_str::<Edit>(r#"{"kind":"applyRedactions"}"#).unwrap(),
            Edit::ApplyRedactions
        );
        assert!(
            serde_json::from_str::<Edit>(
                r#"{"kind":"addRedaction","page":0,"rect":{"x0":1,"y0":2,"x1":30,"y1":40}}"#
            )
            .is_ok()
        );
        let invalid_area = area(60.0, 150.0, 330.0, 120.0);
        let valid_area = area(60.0, 120.0, 330.0, 150.0);
        let group = |rects: Vec<Rect>| Edit::AddRedactionGroup { page: 0, rects };
        assert!(group(vec![valid_area]).validate().is_ok());
        assert!(
            group(vec![valid_area, area(60.0, 160.0, 330.0, 190.0)])
                .validate()
                .is_ok()
        );
        assert!(group(vec![]).validate().is_err());
        assert!(
            group(vec![valid_area; MAX_REDACTION_GROUP_RECTS + 1])
                .validate()
                .is_err()
        );
        assert!(group(vec![invalid_area]).validate().is_err());
        assert!(
            Edit::AddRedactionGroup {
                page: MAX_PAGE_COUNT,
                rects: vec![valid_area],
            }
            .validate()
            .is_err()
        );
        assert!(
            serde_json::from_str::<Edit>(
                r#"{"kind":"addRedactionGroup","page":0,"rects":[{"x0":1,"y0":2,"x1":30,"y1":40}]}"#
            )
            .is_ok()
        );
        let add_bm = |title: &str, page: u32, index: u32| Edit::AddBookmark {
            parent: None,
            index,
            title: title.to_owned(),
            page,
        };
        assert!(add_bm("Chapter 1", 0, 0).validate().is_ok());
        assert!(add_bm("", 0, 0).validate().is_err());
        assert!(add_bm("   ", 0, 0).validate().is_err());
        assert!(
            add_bm(&"x".repeat(MAX_TEXT_BYTES as usize + 1), 0, 0)
                .validate()
                .is_err()
        );
        assert!(add_bm("bad\u{0}title", 0, 0).validate().is_err());
        assert!(add_bm("ok", MAX_PAGE_COUNT, 0).validate().is_err());
        assert!(add_bm("ok", 0, MAX_OUTLINE_ITEMS + 1).validate().is_err());
        let rename_bm = |title: &str| Edit::RenameBookmark {
            id: BookmarkId(5),
            title: title.to_owned(),
        };
        assert!(rename_bm("New Title").validate().is_ok());
        assert!(rename_bm("").validate().is_err());
        assert!(rename_bm(" \t ").validate().is_err());
        assert!(
            rename_bm(&"x".repeat(MAX_TEXT_BYTES as usize + 1))
                .validate()
                .is_err()
        );
        assert!(
            Edit::DeleteBookmark { id: BookmarkId(5) }
                .validate()
                .is_ok()
        );
        let move_bm = |parent: Option<BookmarkId>, index: u32| Edit::MoveBookmark {
            id: BookmarkId(5),
            parent,
            index,
        };
        assert!(move_bm(None, 0).validate().is_ok());
        assert!(move_bm(Some(BookmarkId(2)), 1).validate().is_ok());
        assert!(move_bm(Some(BookmarkId(5)), 0).validate().is_err());
        assert!(move_bm(None, MAX_OUTLINE_ITEMS + 1).validate().is_err());
        assert_eq!(
            serde_json::from_str::<Edit>(
                r#"{"kind":"addBookmark","parent":null,"index":0,"title":"Ch1","page":2}"#
            )
            .unwrap(),
            Edit::AddBookmark {
                parent: None,
                index: 0,
                title: "Ch1".to_owned(),
                page: 2,
            }
        );

        let side = MIN_ANNOTATION_SIDE_PT;
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| Rect { x0, y0, x1, y1 };
        let stamp = |rect: Rect| Edit::AddStamp {
            page: 0,
            rect,
            stamp: StampName::Approved,
            author: None,
        };
        let moved = |rect: Rect| Edit::SetAnnotationRect {
            page: 0,
            annotation: AnnotationId(5),
            rect,
        };
        let picture = |rect: Rect| Edit::AddImageStamp {
            page: 0,
            rect,
            image: StampImageId(1),
            author: None,
        };
        let symbol = |rect: Rect| Edit::AddSymbol {
            page: 0,
            rect,
            symbol: SymbolKind::Check,
            color: InkColor::Blue,
            author: None,
        };
        for make in [stamp, moved, picture, symbol] {
            assert!(
                make(rect(10.0, 10.0, 10.0 + side, 10.0 + side))
                    .validate()
                    .is_ok()
            );
            assert!(make(rect(10.0, 10.0, 200.0, 60.0)).validate().is_ok());
            // Too small to see, upside down, or not a number.
            assert!(
                make(rect(10.0, 10.0, 10.0 + side - 1.0, 60.0))
                    .validate()
                    .is_err()
            );
            assert!(
                make(rect(10.0, 10.0, 200.0, 10.0 + side - 1.0))
                    .validate()
                    .is_err()
            );
            assert!(make(rect(200.0, 10.0, 10.0, 60.0)).validate().is_err());
            assert!(make(rect(10.0, 60.0, 200.0, 10.0)).validate().is_err());
            assert!(
                make(rect(10.0, 10.0, f32::INFINITY, 60.0))
                    .validate()
                    .is_err()
            );
            assert!(
                make(rect(10.0, 10.0, 2.0 * MAX_PAGE_SIDE_PT, 60.0))
                    .validate()
                    .is_err()
            );
        }

        // The page of a picture stamp is checked as any annotation's is.
        assert!(
            Edit::AddImageStamp {
                page: MAX_PAGE_COUNT,
                rect: rect(10.0, 10.0, 100.0, 60.0),
                image: StampImageId(1),
                author: None,
            }
            .validate()
            .is_err()
        );
        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "addImageStamp", "page": 1, "image": 4,
                "rect": {"x0": 1.0, "y0": 2.0, "x1": 91.0, "y1": 52.0}
            }))
            .unwrap(),
            Edit::AddImageStamp {
                page: 1,
                rect: rect(1.0, 2.0, 91.0, 52.0),
                image: StampImageId(4),
                author: None,
            }
        );

        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "addSymbol", "page": 1, "symbol": "cross", "color": "red",
                "rect": {"x0": 10.0, "y0": 20.0, "x1": 26.0, "y1": 36.0}
            }))
            .unwrap(),
            Edit::AddSymbol {
                page: 1,
                rect: rect(10.0, 20.0, 26.0, 36.0),
                symbol: SymbolKind::Cross,
                color: InkColor::Red,
                author: None,
            }
        );

        // The frontend form.
        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "addInk", "page": 2, "color": "blue", "width": "medium",
                "strokes": [[{"x": 1.0, "y": 2.0}, {"x": 3.0, "y": 4.0}]]
            }))
            .unwrap(),
            Edit::AddInk {
                page: 2,
                strokes: vec![vec![Point { x: 1.0, y: 2.0 }, Point { x: 3.0, y: 4.0 }]],
                color: InkColor::Blue,
                width: InkWidth::Medium,
                author: None,
            }
        );
        assert!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "addStamp", "page": 0, "stamp": "notApproved",
                "rect": {"x0": 1.0, "y0": 2.0, "x1": 91.0, "y1": 52.0}
            }))
            .is_ok()
        );
        assert!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "addStamp", "page": 0, "stamp": "Paid",
                "rect": {"x0": 1.0, "y0": 2.0, "x1": 91.0, "y1": 52.0}
            }))
            .is_err()
        );
    }

    #[test]
    fn annotations_from_the_worker_are_checked() {
        let annotation = |text: Option<&str>| PageAnnotation {
            id: AnnotationId(4),
            kind: AnnotationKind::Note,
            rect: Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 30.0,
                y1: 30.0,
            },
            color: None,
            text: text.map(str::to_owned),
            picture: None,
            symbol: None,
            symbol_color: None,
            line_ends: None,
            shape_color: None,
            shape_width: None,
            vertices: None,
            shape_cloudy: false,
            callout: None,
            author: None,
            date: None,
            replies: Vec::new(),
        };
        let response = |annotations: Vec<PageAnnotation>| WorkerResponse::PageAnnotations {
            request: RequestId(1),
            page_index: 0,
            annotations,
        };
        assert!(
            response(vec![annotation(Some("one\n\ntwo"))])
                .validate()
                .is_ok()
        );
        assert!(response(vec![annotation(None)]).validate().is_ok());
        // Not cleaned: a line with a double space, a tab, a bidi override.
        for text in ["a  b", "a\tb", "a\u{202E}b"] {
            assert!(
                response(vec![annotation(Some(text))]).validate().is_err(),
                "{text:?}"
            );
        }
        let mut far = annotation(None);
        far.rect.x1 = f32::INFINITY;
        assert!(response(vec![far]).validate().is_err());
        assert!(
            response(vec![
                annotation(None);
                MAX_ANNOTATIONS_PER_PAGE as usize + 1
            ])
            .validate()
            .is_err()
        );
    }

    #[test]
    fn page_annotation_line_ends_and_shape_styles_are_validated() {
        let base_shape = |kind: AnnotationKind| PageAnnotation {
            id: AnnotationId(1),
            kind,
            rect: Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 50.0,
                y1: 50.0,
            },
            color: None,
            text: None,
            picture: None,
            symbol: None,
            symbol_color: None,
            line_ends: None,
            shape_color: None,
            shape_width: None,
            vertices: None,
            shape_cloudy: false,
            callout: None,
            author: None,
            date: None,
            replies: Vec::new(),
        };

        // Normal lines and arrows with valid line_ends and shape style pass.
        for kind in [AnnotationKind::Line, AnnotationKind::Arrow] {
            let mut line = base_shape(kind);
            line.line_ends = Some(LineEnds {
                from: Point { x: 10.0, y: 10.0 },
                to: Point { x: 50.0, y: 50.0 },
            });
            line.shape_color = Some(InkColor::Blue);
            line.shape_width = Some(InkWidth::Medium);
            assert!(line.validate().is_ok(), "{kind:?}");
        }

        // Normal rectangle and ellipse with shape style pass.
        for kind in [AnnotationKind::Rectangle, AnnotationKind::Ellipse] {
            let mut shape = base_shape(kind);
            shape.shape_color = Some(InkColor::Red);
            shape.shape_width = Some(InkWidth::Thin);
            assert!(shape.validate().is_ok(), "{kind:?}");
        }

        // Rectangle and Polygon allow shape_cloudy = true; Ellipse, Line, Arrow, PolyLine do not.
        for kind in [AnnotationKind::Rectangle, AnnotationKind::Polygon] {
            let mut cloudy = base_shape(kind);
            cloudy.shape_cloudy = true;
            if kind == AnnotationKind::Polygon {
                cloudy.vertices = Some(vec![
                    Point { x: 10.0, y: 10.0 },
                    Point { x: 50.0, y: 10.0 },
                    Point { x: 30.0, y: 50.0 },
                ]);
            }
            assert!(cloudy.validate().is_ok(), "cloudy on {kind:?}");
        }
        for kind in [
            AnnotationKind::Ellipse,
            AnnotationKind::Line,
            AnnotationKind::Arrow,
            AnnotationKind::PolyLine,
            AnnotationKind::Note,
        ] {
            let mut bad_cloudy = base_shape(kind);
            bad_cloudy.shape_cloudy = true;
            assert!(
                bad_cloudy.validate().is_err(),
                "cloudy forbidden on {kind:?}"
            );
        }

        // Rectangle with line_ends must be rejected.
        let mut rect_with_ends = base_shape(AnnotationKind::Rectangle);
        rect_with_ends.line_ends = Some(LineEnds {
            from: Point { x: 10.0, y: 10.0 },
            to: Point { x: 50.0, y: 50.0 },
        });
        assert!(rect_with_ends.validate().is_err());

        // Note, Stamp, Highlight with line_ends or shape style must be rejected.
        for kind in [
            AnnotationKind::Note,
            AnnotationKind::Stamp,
            AnnotationKind::Highlight,
        ] {
            let mut annot_with_ends = base_shape(kind);
            annot_with_ends.line_ends = Some(LineEnds {
                from: Point { x: 10.0, y: 10.0 },
                to: Point { x: 50.0, y: 50.0 },
            });
            assert!(annot_with_ends.validate().is_err(), "line_ends on {kind:?}");

            let mut annot_with_style = base_shape(kind);
            annot_with_style.shape_color = Some(InkColor::Green);
            assert!(
                annot_with_style.validate().is_err(),
                "shape_color on {kind:?}"
            );

            let mut annot_with_width = base_shape(kind);
            annot_with_width.shape_width = Some(InkWidth::Thick);
            assert!(
                annot_with_width.validate().is_err(),
                "shape_width on {kind:?}"
            );
        }

        // Non-finite endpoint must be rejected.
        for bad_coord in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut line = base_shape(AnnotationKind::Line);
            line.line_ends = Some(LineEnds {
                from: Point {
                    x: bad_coord,
                    y: 10.0,
                },
                to: Point { x: 50.0, y: 50.0 },
            });
            assert!(line.validate().is_err(), "non-finite from: {bad_coord}");

            let mut line2 = base_shape(AnnotationKind::Line);
            line2.line_ends = Some(LineEnds {
                from: Point { x: 10.0, y: 10.0 },
                to: Point {
                    x: 50.0,
                    y: bad_coord,
                },
            });
            assert!(line2.validate().is_err(), "non-finite to: {bad_coord}");
        }

        // Out-of-range endpoint must be rejected.
        for out_of_range in [MAX_PAGE_SIDE_PT + 1.0, -MAX_PAGE_SIDE_PT - 1.0] {
            let mut line = base_shape(AnnotationKind::Line);
            line.line_ends = Some(LineEnds {
                from: Point {
                    x: out_of_range,
                    y: 10.0,
                },
                to: Point { x: 50.0, y: 50.0 },
            });
            assert!(
                line.validate().is_err(),
                "out of range from: {out_of_range}"
            );

            let mut arrow = base_shape(AnnotationKind::Arrow);
            arrow.line_ends = Some(LineEnds {
                from: Point { x: 10.0, y: 10.0 },
                to: Point {
                    x: 50.0,
                    y: out_of_range,
                },
            });
            assert!(arrow.validate().is_err(), "out of range to: {out_of_range}");
        }
    }

    #[test]
    fn page_annotation_symbols_are_validated() {
        let mut valid = PageAnnotation {
            id: AnnotationId(7),
            kind: AnnotationKind::Symbol,
            rect: Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 26.0,
                y1: 26.0,
            },
            color: None,
            text: None,
            picture: None,
            symbol: Some(SymbolKind::Check),
            symbol_color: Some(InkColor::Green),
            line_ends: None,
            shape_color: None,
            shape_width: None,
            vertices: None,
            shape_cloudy: false,
            callout: None,
            author: None,
            date: None,
            replies: Vec::new(),
        };
        assert!(valid.validate().is_ok());

        let mut without_color = valid.clone();
        without_color.symbol_color = None;
        assert!(without_color.validate().is_ok());

        let mut missing_symbol = valid.clone();
        missing_symbol.symbol = None;
        assert!(missing_symbol.validate().is_err());

        valid.kind = AnnotationKind::Stamp;
        assert!(valid.validate().is_err());
    }

    #[test]
    fn form_edits_are_bounded_and_values_are_only_text() {
        let set = |value: &str| Edit::SetFieldValue {
            page: 0,
            field: FieldId(6),
            value: value.to_owned(),
        };
        // A field may be cleared, and may have several lines and its own spacing.
        for good in ["", "Jane  Q.\nPublic", "隱私 first"] {
            assert!(set(good).validate().is_ok(), "{good:?}");
        }
        for bad in ["a\tb", "a\u{0}b", "a\u{202E}b"] {
            assert!(set(bad).validate().is_err(), "{bad:?}");
        }
        assert!(
            set(&"a".repeat(MAX_FIELD_VALUE_BYTES as usize))
                .validate()
                .is_ok()
        );
        assert!(
            set(&"a".repeat(MAX_FIELD_VALUE_BYTES as usize + 1))
                .validate()
                .is_err()
        );
        assert!(
            Edit::SetFieldValue {
                page: MAX_PAGE_COUNT,
                field: FieldId(6),
                value: String::new(),
            }
            .validate()
            .is_err()
        );
        assert!(Edit::FlattenForm.validate().is_ok());
        assert!(Edit::ResetForm.validate().is_ok());

        // The frontend's form.
        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({
                "kind": "setFieldValue", "page": 2, "field": 6, "value": "x"
            }))
            .unwrap(),
            Edit::SetFieldValue {
                page: 2,
                field: FieldId(6),
                value: "x".to_owned()
            }
        );
        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({ "kind": "flattenForm" })).unwrap(),
            Edit::FlattenForm
        );
        assert_eq!(
            serde_json::from_value::<Edit>(serde_json::json!({ "kind": "resetForm" })).unwrap(),
            Edit::ResetForm
        );
    }

    #[test]
    fn form_fields_from_the_worker_are_checked() {
        let field = |id: u32| FormField {
            id: FieldId(id),
            group: FieldId(id),
            kind: FieldKind::Combo,
            rect: Rect {
                x0: 72.0,
                y0: 100.0,
                x1: 300.0,
                y1: 124.0,
            },
            label: Some("Country".to_owned()),
            value: "TW".to_owned(),
            on_value: None,
            options: vec![FieldOption {
                value: "TW".to_owned(),
                label: "Taiwan".to_owned(),
            }],
            read_only: false,
            required: false,
            multiline: false,
            password: false,
            editable: false,
            multi_select: false,
            max_len: None,
            has_script: false,
        };
        let response = |fields: Vec<FormField>| WorkerResponse::PageFields {
            request: RequestId(1),
            page_index: 0,
            fields,
        };
        assert!(response(vec![field(1), field(2)]).validate().is_ok());
        assert!(response(vec![field(1), field(1)]).validate().is_err());
        assert!(
            response((0..=MAX_FIELDS_PER_PAGE).map(field).collect())
                .validate()
                .is_err()
        );
        let broken = |change: &dyn Fn(&mut FormField)| {
            let mut broken = field(1);
            change(&mut broken);
            response(vec![broken]).validate().is_err()
        };
        // Not cleaned: a label with a bidirectional override, a value with a control character,
        // an option with a line break; or out of bounds.
        assert!(broken(&|f| f.label = Some("a\u{202E}b".to_owned())));
        assert!(broken(&|f| f.value = "a\u{7}b".to_owned()));
        assert!(broken(&|f| f.options[0].label = "a\nb".to_owned()));
        assert!(broken(&|f| f.on_value = Some("a\tb".to_owned())));
        assert!(broken(&|f| f.rect.x1 = f32::NAN));
        assert!(broken(&|f| f.max_len = Some(0)));
        assert!(broken(&|f| {
            f.options = vec![f.options[0].clone(); MAX_FIELD_OPTIONS as usize + 1];
        }));
        assert!(broken(&|f| {
            f.value = "a".repeat(MAX_FIELD_VALUE_BYTES as usize + 1);
        }));
        // A multi-line value is a field's own.
        let mut text = field(1);
        text.kind = FieldKind::Text;
        text.value = "one\n  two".to_owned();
        text.options.clear();
        assert!(response(vec![text]).validate().is_ok());
    }

    #[test]
    fn an_undo_password_is_checked_as_an_unlock_one_is() {
        let undo = |password: Option<&str>| UndoArgs {
            doc: DocumentId(1),
            password: password.map(|password| Password::new(password.to_owned())),
        };
        assert!(undo(None).validate().is_ok());
        assert!(undo(Some("user")).validate().is_ok());
        assert!(undo(Some("")).validate().is_err());
        assert!(undo(Some("a\u{0}b")).validate().is_err());
        // The frontend's form: no password (null or left out), or the one typed.
        for value in [
            serde_json::json!({ "doc": 1, "password": null }),
            serde_json::json!({ "doc": 1 }),
        ] {
            assert_eq!(
                serde_json::from_value::<UndoArgs>(value).unwrap(),
                undo(None)
            );
        }
        assert_eq!(
            serde_json::from_value::<UndoArgs>(serde_json::json!({ "doc": 1, "password": "user" }))
                .unwrap(),
            undo(Some("user"))
        );
    }

    #[test]
    fn a_redaction_summary_counts_what_a_document_can_have() {
        use crate::types::RedactionSummary;
        let summary = |marks: u32, pages: u32, annotations: u32, fields: u32| RedactionSummary {
            marks,
            pages,
            annotations,
            fields,
        };
        assert!(summary(0, 0, 0, 0).validate().is_ok());
        assert!(summary(3, 2, 1, 1).validate().is_ok());
        // More pages with marks than marks, or than a document has; counts beyond any document.
        for wrong in [
            summary(1, 2, 0, 0),
            summary(u32::MAX, MAX_PAGE_COUNT + 1, 0, 0),
            summary(u32::MAX, 1, 0, 0),
            summary(1, 1, u32::MAX, 0),
            summary(1, 1, 0, u32::MAX),
        ] {
            assert!(wrong.validate().is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn personal_data_query_and_matches_are_checked() {
        use crate::types::PersonalDataCategory;
        let valid_query = FindPersonalDataQuery {
            categories: vec![
                PersonalDataCategory::TaiwanId,
                PersonalDataCategory::MobilePhone,
                PersonalDataCategory::Keyword,
            ],
            keyword: Some("needle".to_owned()),
        };
        assert!(valid_query.validate().is_ok());

        let keyword_without_category = FindPersonalDataQuery {
            categories: vec![PersonalDataCategory::TaiwanId],
            keyword: Some("needle".to_owned()),
        };
        assert!(keyword_without_category.validate().is_err());

        let category_without_keyword = FindPersonalDataQuery {
            categories: vec![PersonalDataCategory::Keyword],
            keyword: None,
        };
        assert!(category_without_keyword.validate().is_err());

        let empty_kw_query = FindPersonalDataQuery {
            categories: vec![PersonalDataCategory::Keyword],
            keyword: Some("   ".to_owned()),
        };
        assert!(empty_kw_query.validate().is_err());

        let valid_match = PersonalDataMatch {
            category: PersonalDataCategory::TaiwanId,
            page: 0,
            rects: vec![Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 100.0,
                y1: 30.0,
            }],
            preview: "A12****789".to_owned(),
        };
        assert!(valid_match.validate().is_ok());

        let no_rects = PersonalDataMatch {
            category: PersonalDataCategory::TaiwanId,
            page: 0,
            rects: vec![],
            preview: "A12****789".to_owned(),
        };
        assert!(no_rects.validate().is_err());

        let matches = PersonalDataMatches {
            matches: vec![valid_match],
            has_more: false,
        };
        assert!(matches.validate().is_ok());
    }

    #[test]
    fn the_sensitive_mark_takes_a_password_only_as_an_unlock_one_and_nothing_else() {
        use crate::types::{SensitiveArgs, SensitiveFile, SensitiveId};
        let args = |password: Option<&str>| SensitiveArgs {
            doc: DocumentId(1),
            sensitive: true,
            password: password.map(|password| Password::new(password.to_owned())),
        };
        assert!(args(None).validate().is_ok());
        assert!(args(Some("owner")).validate().is_ok());
        assert!(args(Some("")).validate().is_err());
        assert!(args(Some("a\u{0}b")).validate().is_err());
        assert_eq!(
            serde_json::from_value::<SensitiveArgs>(
                serde_json::json!({ "doc": 1, "sensitive": true, "password": "owner" })
            )
            .unwrap(),
            args(Some("owner"))
        );
        // A path or an identifier of the page's choosing is no argument.
        for value in [
            serde_json::json!({ "doc": 1, "sensitive": true, "path": "C:/a.pdf" }),
            serde_json::json!({ "doc": 1, "sensitive": true, "identifier": [0, 0, 0, 0] }),
        ] {
            assert!(serde_json::from_value::<SensitiveArgs>(value).is_err());
        }

        // The list: names only, bounded.
        let file = |name: &str| SensitiveFile {
            id: SensitiveId(1),
            display_name: name.to_owned(),
            open: false,
        };
        assert!(file("機密.pdf").validate().is_ok());
        assert!(file("C:\\secret\\a.pdf").validate().is_err());
        let full = vec![file("a.pdf"); MAX_SENSITIVE_FILES as usize];
        assert!(full.as_slice().validate().is_ok());
        let more = vec![file("a.pdf"); MAX_SENSITIVE_FILES as usize + 1];
        assert!(more.as_slice().validate().is_err());
    }

    #[test]
    fn clipboard_text_is_some_bounded_and_whole() {
        assert!(check_clipboard_text("機密\nline two").is_ok());
        assert!(check_clipboard_text("").is_err());
        assert!(check_clipboard_text("before\u{0}after").is_err());
        let most = "a".repeat(MAX_CLIPBOARD_TEXT_BYTES as usize);
        assert!(check_clipboard_text(&most).is_ok());
        let more = "a".repeat(MAX_CLIPBOARD_TEXT_BYTES as usize + 1);
        assert!(check_clipboard_text(&more).is_err());
    }

    #[test]
    fn page_management_names_pages_once_and_places_within_bounds() {
        let edit = |edit: Edit| EditArgs {
            doc: DocumentId(1),
            edit,
        };
        let delete = |pages: Vec<u32>| edit(Edit::DeletePages { pages });
        assert!(delete(vec![2, 0]).validate().is_ok());
        assert!(delete(vec![]).validate().is_err());
        assert!(delete(vec![3, 3]).validate().is_err());
        assert!(delete((0..=MAX_PAGE_COUNT).collect()).validate().is_err());

        let move_ = |pages: Vec<u32>, before: u32| edit(Edit::MovePages { pages, before });
        assert!(move_(vec![4], 0).validate().is_ok());
        assert!(move_(vec![0, 1], MAX_PAGE_COUNT).validate().is_ok());
        assert!(move_(vec![], 0).validate().is_err());
        assert!(move_(vec![1, 1], 0).validate().is_err());
        assert!(move_(vec![1], MAX_PAGE_COUNT + 1).validate().is_err());

        let insert = |at: u32, like: u32| edit(Edit::InsertBlankPage { at, like });
        assert!(insert(0, 0).validate().is_ok());
        assert!(
            insert(MAX_PAGE_COUNT, MAX_PAGE_COUNT - 1)
                .validate()
                .is_ok()
        );
        assert!(insert(MAX_PAGE_COUNT + 1, 0).validate().is_err());
        assert!(insert(0, MAX_PAGE_COUNT).validate().is_err());

        // The frontend's form.
        assert_eq!(
            serde_json::from_value::<EditArgs>(serde_json::json!({
                "doc": 1,
                "edit": { "kind": "movePages", "pages": [4], "before": 0 }
            }))
            .unwrap(),
            move_(vec![4], 0)
        );
        assert_eq!(
            serde_json::from_value::<EditArgs>(serde_json::json!({
                "doc": 1,
                "edit": { "kind": "insertBlankPage", "at": 2, "like": 1 }
            }))
            .unwrap(),
            insert(2, 1)
        );

        let replace = |first: u32, count: u32, from: u32, to: u32| {
            edit(Edit::ReplacePages {
                first,
                count,
                source: SourceId(1),
                from,
                to,
            })
        };
        assert!(replace(0, 1, 0, 0).validate().is_ok());
        assert!(replace(2, 3, 1, 5).validate().is_ok());
        assert!(replace(0, 0, 0, 0).validate().is_err());
        assert!(replace(0, 1, 5, 2).validate().is_err());
        assert!(replace(MAX_PAGE_COUNT + 1, 1, 0, 0).validate().is_err());
        assert!(replace(0, MAX_PAGE_COUNT + 1, 0, 0).validate().is_err());
        assert!(
            replace(0, 1, MAX_PAGE_COUNT + 1, MAX_PAGE_COUNT + 1)
                .validate()
                .is_err()
        );
        assert!(replace(0, 1, 0, MAX_PAGE_COUNT + 1).validate().is_err());
        assert_eq!(
            serde_json::from_value::<EditArgs>(serde_json::json!({
                "doc": 1,
                "edit": { "kind": "replacePages", "first": 2, "count": 2, "source": 7, "from": 0, "to": 2 }
            }))
            .unwrap(),
            edit(Edit::ReplacePages {
                first: 2,
                count: 2,
                source: SourceId(7),
                from: 0,
                to: 2,
            })
        );
    }

    #[test]
    fn edited_pages_and_saved_files_are_bounded() {
        let edited = |pages: Vec<PageSize>| WorkerResponse::Edited {
            request: RequestId(1),
            pages,
            page_labels: None,
        };
        assert!(edited(vec![page(792.0, 612.0)]).validate().is_ok());
        assert!(edited(Vec::new()).validate().is_err());
        assert!(edited(vec![page(f32::NAN, 612.0)]).validate().is_err());

        // WorkerResponse::Edited validates page_labels count and contents (B5-07, Issue #444)
        let edited_with_labels =
            |pages: Vec<PageSize>, labels: Option<Vec<String>>| WorkerResponse::Edited {
                request: RequestId(1),
                pages,
                page_labels: labels,
            };
        assert!(
            edited_with_labels(
                vec![page(792.0, 612.0), page(792.0, 612.0)],
                Some(vec!["i".into(), "ii".into()])
            )
            .validate()
            .is_ok()
        );
        assert!(
            edited_with_labels(
                vec![page(792.0, 612.0)],
                Some(vec!["i".into(), "ii".into()])
            )
            .validate()
            .is_err()
        );
        assert!(
            edited_with_labels(vec![page(792.0, 612.0)], Some(vec!["bad\u{0000}".into()]))
                .validate()
                .is_err()
        );
        let saved = |bytes: u64| WorkerResponse::Saved {
            request: RequestId(1),
            bytes,
            incremental: false,
            redaction: None,
        };
        let created = |bytes: u64, pages: u32| WorkerResponse::Created {
            request: RequestId(1),
            bytes,
            pages,
        };
        assert!(created(1_000, 3).validate().is_ok());
        assert!(created(0, 3).validate().is_err());
        assert!(created(1_000, 0).validate().is_err());
        assert!(created(MAX_DOCUMENT_BYTES + 1, 3).validate().is_err());
        assert!(created(1_000, MAX_PAGE_COUNT + 1).validate().is_err());
        assert!(saved(1_234).validate().is_ok());
        assert!(saved(0).validate().is_err());
        assert!(saved(MAX_DOCUMENT_BYTES + 1).validate().is_err());
        let cleaned = |bytes: u64, pictures: u32, cleaned: u32| WorkerResponse::ExifCleaned {
            request: RequestId(1),
            bytes,
            pictures,
            cleaned,
        };
        assert!(cleaned(1_234, 3, 2).validate().is_ok());
        assert!(cleaned(1_234, 0, 0).validate().is_ok());
        assert!(cleaned(0, 3, 2).validate().is_err());
        assert!(cleaned(MAX_DOCUMENT_BYTES + 1, 3, 2).validate().is_err());
        assert!(cleaned(1_234, 2, 3).validate().is_err());
        assert!(
            cleaned(1_234, MAX_IMAGES_PER_DOCUMENT + 1, 0)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn the_copy_of_a_source_file_is_bounded_and_has_pages() {
        let source = |len: usize, pages: u32| WorkerResponse::Source {
            request: RequestId(1),
            bytes: vec![0; len],
            pages,
            security: SecurityReport::default(),
            has_layers: false,
            text_boxes: Vec::new(),
        };
        assert!(source(1_000, 3).validate().is_ok());
        assert!(source(MAX_SOURCE_BYTES, 1).validate().is_ok());
        assert!(source(MAX_SOURCE_BYTES + 1, 1).validate().is_err());
        assert!(source(1_000, 0).validate().is_err());
        assert!(source(1_000, MAX_PAGE_COUNT).validate().is_ok());
        assert!(source(1_000, MAX_PAGE_COUNT + 1).validate().is_err());
        // What the scan says is checked as it is for a document.
        let bad_report = SecurityReport {
            findings: vec![
                SecurityFinding {
                    kind: FindingKind::JavaScript,
                    count: 1,
                };
                20
            ],
            scan_complete: true,
            remote_addresses: Vec::new(),
        };
        assert!(
            WorkerResponse::Source {
                request: RequestId(1),
                bytes: Vec::new(),
                pages: 1,
                security: bad_report,
                has_layers: true,
                text_boxes: Vec::new(),
            }
            .validate()
            .is_err()
        );

        let valid_box = SourceTextBox {
            page: 0,
            rect: Rect {
                x0: 10.0,
                y0: 20.0,
                x1: 100.0,
                y1: 50.0,
            },
            text: "Hello".to_owned(),
            font_family: "Arial".to_owned(),
            style: TextBoxStyle {
                size: 12.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                align: TextAlign::Left,
            },
            callout: None,
        };
        assert!(valid_box.validate().is_ok());

        // Text box page beyond source page count is rejected.
        assert!(
            WorkerResponse::Source {
                request: RequestId(1),
                bytes: vec![0; 10],
                pages: 1,
                security: SecurityReport::default(),
                has_layers: false,
                text_boxes: vec![SourceTextBox {
                    page: 1,
                    ..valid_box.clone()
                }],
            }
            .validate()
            .is_err()
        );

        // Text boxes beyond limit are rejected.
        assert!(
            WorkerResponse::Source {
                request: RequestId(1),
                bytes: vec![0; 10],
                pages: 10,
                security: SecurityReport::default(),
                has_layers: false,
                text_boxes: vec![valid_box.clone(); MAX_SOURCE_TEXT_BOXES as usize + 1],
            }
            .validate()
            .is_err()
        );

        // MergeSourceAdded / MergeAppended / MergeWritten validation (B5-03, ADR 0032).
        let merge_added = |pages: u32,
                           outline_items: u32,
                           outline_max_depth: u16,
                           text_boxes: Vec<SourceTextBox>| {
            WorkerResponse::MergeSourceAdded {
                request: RequestId(1),
                pages,
                outline_items,
                outline_max_depth,
                outline_truncated: false,
                encrypted: false,
                signed: false,
                has_identifier: false,
                has_layers: false,
                text_boxes,
            }
        };
        assert!(
            merge_added(3, 10, 2, vec![valid_box.clone()])
                .validate()
                .is_ok()
        );
        assert!(merge_added(0, 0, 0, vec![]).validate().is_err());
        assert!(
            merge_added(MAX_PAGE_COUNT + 1, 0, 0, vec![])
                .validate()
                .is_err()
        );
        assert!(
            merge_added(1, MAX_OUTLINE_ITEMS + 1, 0, vec![])
                .validate()
                .is_err()
        );
        assert!(
            merge_added(1, 1, MAX_OUTLINE_DEPTH + 1, vec![])
                .validate()
                .is_err()
        );
        assert!(
            merge_added(
                1,
                0,
                0,
                vec![SourceTextBox {
                    page: 1,
                    ..valid_box.clone()
                }]
            )
            .validate()
            .is_err()
        );
        assert!(
            merge_added(
                10,
                0,
                0,
                vec![valid_box; MAX_SOURCE_TEXT_BOXES as usize + 1]
            )
            .validate()
            .is_err()
        );
        assert!(
            WorkerResponse::MergeSourceRemoved {
                request: RequestId(1)
            }
            .validate()
            .is_ok()
        );
        assert!(
            WorkerResponse::MergeAppended {
                request: RequestId(1),
                pages: 1
            }
            .validate()
            .is_ok()
        );
        assert!(
            WorkerResponse::MergeAppended {
                request: RequestId(1),
                pages: 0
            }
            .validate()
            .is_err()
        );
        assert!(
            WorkerResponse::MergeAppended {
                request: RequestId(1),
                pages: MAX_PAGE_COUNT + 1,
            }
            .validate()
            .is_err()
        );
        assert!(
            WorkerResponse::MergeWritten {
                request: RequestId(1),
                bytes: 500,
                pages: 2,
            }
            .validate()
            .is_ok()
        );
        assert!(
            WorkerResponse::MergeWritten {
                request: RequestId(1),
                bytes: 0,
                pages: 2,
            }
            .validate()
            .is_err()
        );
        assert!(
            WorkerResponse::MergeWritten {
                request: RequestId(1),
                bytes: MAX_DOCUMENT_BYTES + 1,
                pages: 2,
            }
            .validate()
            .is_err()
        );
        assert!(
            WorkerResponse::MergeWritten {
                request: RequestId(1),
                bytes: 500,
                pages: 0,
            }
            .validate()
            .is_err()
        );
        assert!(
            WorkerResponse::MergeWritten {
                request: RequestId(1),
                bytes: 500,
                pages: MAX_PAGE_COUNT + 1,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn prepare_text_boxes_batch_request_and_response_validation() {
        let sample = sample_model();

        // 1. WorkerResponse::TextBoxesPrepared validation
        let response = |models: Vec<PreparedTextBoxModel>| WorkerResponse::TextBoxesPrepared {
            request: RequestId(1),
            models,
        };

        // Valid responses (all Prepared, all Refused, mixed without Deferred, or Deferred preceded by Prepared)
        assert!(
            response(vec![PreparedTextBoxModel::Prepared(sample.clone())])
                .validate()
                .is_ok()
        );
        assert!(
            response(vec![PreparedTextBoxModel::Refused])
                .validate()
                .is_ok()
        );
        assert!(
            response(vec![
                PreparedTextBoxModel::Refused,
                PreparedTextBoxModel::Prepared(sample.clone()),
            ])
            .validate()
            .is_ok()
        );
        assert!(
            response(vec![
                PreparedTextBoxModel::Prepared(sample.clone()),
                PreparedTextBoxModel::Deferred,
            ])
            .validate()
            .is_ok()
        );
        assert!(
            response(vec![
                PreparedTextBoxModel::Refused,
                PreparedTextBoxModel::Prepared(sample.clone()),
                PreparedTextBoxModel::Deferred,
                PreparedTextBoxModel::Deferred,
            ])
            .validate()
            .is_ok()
        );
        assert!(
            response(vec![
                PreparedTextBoxModel::Prepared(sample.clone()),
                PreparedTextBoxModel::Refused,
                PreparedTextBoxModel::Deferred,
            ])
            .validate()
            .is_ok()
        );

        // Deferred rules violations (Issue #391)
        // [Deferred] without preceding Prepared is rejected
        assert!(
            response(vec![PreparedTextBoxModel::Deferred])
                .validate()
                .is_err()
        );
        // [Refused, Deferred] without preceding Prepared is rejected
        assert!(
            response(vec![
                PreparedTextBoxModel::Refused,
                PreparedTextBoxModel::Deferred,
            ])
            .validate()
            .is_err()
        );
        // [Prepared, Deferred, Prepared] where Prepared follows Deferred is rejected
        assert!(
            response(vec![
                PreparedTextBoxModel::Prepared(sample.clone()),
                PreparedTextBoxModel::Deferred,
                PreparedTextBoxModel::Prepared(sample.clone()),
            ])
            .validate()
            .is_err()
        );

        // Empty response is rejected
        assert!(response(Vec::new()).validate().is_err());

        // Exceeding MAX_PREPARE_TEXT_BOXES count is rejected
        assert!(
            response(vec![
                PreparedTextBoxModel::Prepared(sample.clone());
                MAX_PREPARE_TEXT_BOXES + 1
            ])
            .validate()
            .is_err()
        );

        // Invalid inner model is rejected
        let mut bad_model = sample.clone();
        bad_model.step = 0;
        assert!(
            response(vec![PreparedTextBoxModel::Prepared(bad_model)])
                .validate()
                .is_err()
        );

        // Total response subset bytes exceeding limit is rejected
        let mut large_subset_model = sample.clone();
        large_subset_model.subset = vec![0; MAX_PREPARE_TEXT_BOXES_RESPONSE_BYTES + 1];
        assert!(
            response(vec![PreparedTextBoxModel::Prepared(large_subset_model)])
                .validate()
                .is_err()
        );

        // 2. check_prepared_text_boxes_count
        assert!(
            check_prepared_text_boxes_count(&[PreparedTextBoxModel::Prepared(sample.clone())], 1)
                .is_ok()
        );
        assert!(
            check_prepared_text_boxes_count(
                &[
                    PreparedTextBoxModel::Prepared(sample.clone()),
                    PreparedTextBoxModel::Refused
                ],
                2
            )
            .is_ok()
        );
        assert!(
            check_prepared_text_boxes_count(
                &[
                    PreparedTextBoxModel::Prepared(sample.clone()),
                    PreparedTextBoxModel::Deferred,
                ],
                2
            )
            .is_ok()
        );
        assert!(
            check_prepared_text_boxes_count(
                &[
                    PreparedTextBoxModel::Refused,
                    PreparedTextBoxModel::Prepared(sample.clone()),
                    PreparedTextBoxModel::Deferred,
                    PreparedTextBoxModel::Deferred,
                ],
                4
            )
            .is_ok()
        );
        assert!(
            check_prepared_text_boxes_count(&[PreparedTextBoxModel::Prepared(sample.clone())], 2)
                .is_err()
        );
        assert!(
            check_prepared_text_boxes_count(
                &[
                    PreparedTextBoxModel::Prepared(sample.clone()),
                    PreparedTextBoxModel::Deferred
                ],
                1
            )
            .is_err()
        );
        // Violating deferred rules in check_prepared_text_boxes_count (Issue #391)
        assert!(check_prepared_text_boxes_count(&[PreparedTextBoxModel::Deferred], 1).is_err());
        assert!(
            check_prepared_text_boxes_count(
                &[
                    PreparedTextBoxModel::Refused,
                    PreparedTextBoxModel::Deferred,
                ],
                2
            )
            .is_err()
        );
        assert!(
            check_prepared_text_boxes_count(
                &[
                    PreparedTextBoxModel::Prepared(sample.clone()),
                    PreparedTextBoxModel::Deferred,
                    PreparedTextBoxModel::Prepared(sample.clone()),
                ],
                3
            )
            .is_err()
        );

        // 3. check_prepare_text_boxes_request
        let valid_texts: Vec<String> = vec!["Hello".to_owned(), "測試".to_owned()];
        assert!(check_prepare_text_boxes_request(&valid_texts).is_ok());

        // Empty texts rejected
        assert!(check_prepare_text_boxes_request(&[]).is_err());

        // Exceeding MAX_PREPARE_TEXT_BOXES count rejected
        let too_many_texts: Vec<String> = (0..=MAX_PREPARE_TEXT_BOXES)
            .map(|i| format!("text {i}"))
            .collect();
        assert!(check_prepare_text_boxes_request(&too_many_texts).is_err());

        // Total text bytes exceeding MAX_PREPARE_TEXT_BOXES_TEXT_BYTES rejected
        let huge_text = "a".repeat(MAX_TEXT_BOX_BYTES);
        let too_large_texts = vec![huge_text; MAX_PREPARE_TEXT_BOXES + 1];
        assert!(check_prepare_text_boxes_request(&too_large_texts).is_err());

        // Control characters inside text rejected
        let bad_texts = vec!["Valid text".to_owned(), "Bad\x01Text".to_owned()];
        assert!(check_prepare_text_boxes_request(&bad_texts).is_err());

        // Empty string inside text rejected
        let empty_inner = vec!["Valid".to_owned(), "   ".to_owned()];
        assert!(check_prepare_text_boxes_request(&empty_inner).is_err());
    }

    #[test]
    fn display_name_must_not_be_a_path() {
        let info = |display_name: &str| DocumentInfo {
            doc: DocumentId(1),
            display_name: display_name.to_owned(),
            pages: vec![page(612.0, 792.0)],
            has_outline: false,
            has_form: false,
            security: SecurityReport::default(),
            permissions: DocumentPermissions::ALL,
            unsaved: false,
            encrypted: false,
            can_undo: false,
            can_redo: false,
            recovery: Recovery::None,
            password_remembered: false,
            password_recalled: false,
            sensitive: false,
            page_labels: None,
            hidden_layer_count: 0,
            hidden_layers_truncated: false,
        };
        assert!(info("報告.pdf").validate().is_ok());
        assert!(info(r"C:\Users\someone\報告.pdf").validate().is_err());
        assert!(info("docs/報告.pdf").validate().is_err());
    }

    #[test]
    fn open_events_carry_no_paths() {
        let opening = |display_name: &str| OpenEvent::Opening {
            tab: TabId(1),
            display_name: display_name.to_owned(),
        };
        assert!(opening("報告.pdf").validate().is_ok());
        assert!(opening(r"C:\Users\someone\報告.pdf").validate().is_err());
        let failed = OpenEvent::Failed {
            tab: TabId(1),
            display_name: r"\\server\share\報告.pdf".to_owned(),
            error: IpcError {
                code: ErrorCode::Unreadable,
                message: String::new(),
            },
        };
        assert!(failed.validate().is_err());
        assert!(OpenEvent::DragHover { active: true }.validate().is_ok());
    }

    #[test]
    fn page_index_is_checked_against_the_page_count() {
        assert!(check_page_index(0, 1).is_ok());
        assert!(check_page_index(1, 1).is_err());
    }

    #[test]
    fn an_annotation_summary_holds_cleaned_text_within_its_limits() {
        let item = |kind: AnnotationSummaryKind, text: &str| AnnotationSummaryItem {
            id: AnnotationId(1),
            page_index: 0,
            kind,
            rect: Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 200.0,
                y1: 90.0,
            },
            text: text.to_owned(),
            author: None,
            date: None,
            replies: Vec::new(),
        };
        let summary = |items: Vec<AnnotationSummaryItem>| AnnotationSummary {
            items,
            truncated: false,
        };
        assert!(
            summary(vec![
                item(AnnotationSummaryKind::Highlight, "Privacy-first PDF Reader"),
                item(AnnotationSummaryKind::Highlight, ""),
                item(AnnotationSummaryKind::Note, "第一行\nsecond line"),
                item(AnnotationSummaryKind::TextBox, "A box"),
                item(AnnotationSummaryKind::Ink, ""),
                item(AnnotationSummaryKind::Stamp, ""),
            ])
            .validate()
            .is_ok()
        );
        for wrong in [
            // A highlighter mark's text is one line of display text.
            item(AnnotationSummaryKind::Highlight, "two\nlines"),
            item(AnnotationSummaryKind::Highlight, "bidi \u{202E}txt.exe"),
            item(AnnotationSummaryKind::Highlight, " padded"),
            item(AnnotationSummaryKind::Note, "tab\there"),
            item(AnnotationSummaryKind::TextBox, "bell\u{7}"),
            // Drawings and stamps are listed by kind only.
            item(AnnotationSummaryKind::Ink, "第 1 頁有手繪"),
            item(AnnotationSummaryKind::Stamp, "Draft"),
            item(
                AnnotationSummaryKind::Note,
                &"x".repeat(MAX_ANNOTATION_SUMMARY_TEXT_BYTES as usize + 1),
            ),
            AnnotationSummaryItem {
                page_index: MAX_PAGE_COUNT,
                ..item(AnnotationSummaryKind::Ink, "")
            },
            AnnotationSummaryItem {
                id: AnnotationId(0),
                ..item(AnnotationSummaryKind::Ink, "")
            },
            AnnotationSummaryItem {
                rect: Rect {
                    x0: f32::NAN,
                    y0: 0.0,
                    x1: 1.0,
                    y1: 1.0,
                },
                ..item(AnnotationSummaryKind::Ink, "")
            },
        ] {
            assert!(
                summary(vec![wrong.clone()]).validate().is_err(),
                "{wrong:?}"
            );
        }
        let too_many =
            vec![item(AnnotationSummaryKind::Ink, ""); MAX_ANNOTATION_SUMMARY_ITEMS as usize + 1];
        assert!(summary(too_many).validate().is_err());
        let line = "x".repeat(MAX_ANNOTATION_SUMMARY_TEXT_BYTES as usize);
        let count = MAX_ANNOTATION_SUMMARY_TOTAL_BYTES / MAX_ANNOTATION_SUMMARY_TEXT_BYTES;
        let full = vec![item(AnnotationSummaryKind::Highlight, &line); count as usize];
        assert!(summary(full.clone()).validate().is_ok());
        let mut over = full;
        over.push(item(AnnotationSummaryKind::Highlight, "x"));
        assert!(summary(over).validate().is_err());
    }

    #[test]
    fn exported_annotations_validate_all_bounds_and_limits() {
        use crate::worker::{ExportedAnnotationKind, ExportedLineEnding};

        let valid_item = || ExportedAnnotation {
            kind: ExportedAnnotationKind::Highlight,
            page: 0,
            rect: [72.0, 100.0, 200.0, 120.0],
            name: "annot-1".to_owned(),
            in_reply_to: None,
            color: Some([255, 255, 0]),
            interior: None,
            opacity: Some(0.5),
            width: Some(1.0),
            print: true,
            hidden: false,
            icon: Some("Approved".to_owned()),
            contents: Some("cleaned text".to_owned()),
            quads: vec![[72.0, 120.0, 200.0, 120.0, 72.0, 100.0, 200.0, 100.0]],
            ink: vec![vec![[10.0, 20.0]]],
            line: Some([10.0, 20.0, 30.0, 40.0]),
            line_endings: Some([ExportedLineEnding::None, ExportedLineEnding::OpenArrow]),
            text_style: Some(ExportedTextStyle {
                size: 12.0,
                color: [0, 0, 0],
                justification: 0,
                font_family: None,
            }),
            vertices: Vec::new(),
            cloudy: false,
            callout: None,
            fringe: None,
        };

        let wrap = |items: Vec<ExportedAnnotation>| ExportedAnnotations {
            items,
            skipped: 0,
            truncated: false,
        };

        assert!(wrap(vec![valid_item()]).validate().is_ok());

        // Boundary: name
        let mut item = valid_item();
        item.name = "a".repeat(64);
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.name = "a".repeat(65);
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.name = "".to_owned();
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.name = "has space".to_owned();
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // in_reply_to
        item = valid_item();
        item.in_reply_to = Some("valid_IRT-1:2.3".to_owned());
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.in_reply_to = Some("a".repeat(65));
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.in_reply_to = Some("has space".to_owned());
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // icon
        item = valid_item();
        item.icon = Some("A".repeat(32));
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.icon = Some("A".repeat(33));
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.icon = Some("with-dash".to_owned());
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // opacity
        item = valid_item();
        item.opacity = Some(0.0);
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.opacity = Some(1.0);
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.opacity = Some(1.001);
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.opacity = Some(-0.001);
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.opacity = Some(f32::NAN);
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // width
        item = valid_item();
        item.width = Some(0.0);
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.width = Some(100.0);
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.width = Some(100.1);
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.width = Some(-0.1);
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.width = Some(f32::NAN);
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // rect & coordinates
        item = valid_item();
        item.rect = [0.0, 0.0, MAX_PAGE_SIDE_PT, MAX_PAGE_SIDE_PT];
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.rect[0] = MAX_PAGE_SIDE_PT + 1.0;
        assert!(wrap(vec![item.clone()]).validate().is_err());
        item.rect[0] = f32::NAN;
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // page
        item = valid_item();
        item.page = MAX_PAGE_COUNT - 1;
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.page = MAX_PAGE_COUNT;
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // quads
        item = valid_item();
        item.quads = vec![[1.0; 8]; MAX_ANNOTATION_QUADS as usize];
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.quads.push([1.0; 8]);
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // ink strokes and points
        item = valid_item();
        item.ink = vec![vec![[1.0, 2.0]]; MAX_INK_STROKES as usize];
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.ink.push(vec![[1.0, 2.0]]);
        assert!(wrap(vec![item.clone()]).validate().is_err());

        item = valid_item();
        item.ink = vec![vec![[1.0, 2.0]; MAX_INK_POINTS as usize]];
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.ink[0].push([1.0, 2.0]);
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // contents text
        item = valid_item();
        item.contents = Some("x".repeat(MAX_ANNOTATION_SUMMARY_TEXT_BYTES as usize));
        assert!(wrap(vec![item.clone()]).validate().is_ok());
        item.contents = Some("x".repeat(MAX_ANNOTATION_SUMMARY_TEXT_BYTES as usize + 1));
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // text style
        item = valid_item();
        let mut style = item.text_style.unwrap();
        style.size = 0.0;
        item.text_style = Some(style.clone());
        assert!(wrap(vec![item.clone()]).validate().is_err());
        style.size = -5.0;
        item.text_style = Some(style.clone());
        assert!(wrap(vec![item.clone()]).validate().is_err());
        style.size = f32::NAN;
        item.text_style = Some(style.clone());
        assert!(wrap(vec![item.clone()]).validate().is_err());
        style.size = 12.0;
        style.justification = 3;
        item.text_style = Some(style);
        assert!(wrap(vec![item.clone()]).validate().is_err());

        // Total items limit
        let items = vec![valid_item(); MAX_ANNOTATION_SUMMARY_ITEMS as usize];
        assert!(wrap(items).validate().is_ok());
        let items_over = vec![valid_item(); MAX_ANNOTATION_SUMMARY_ITEMS as usize + 1];
        assert!(wrap(items_over).validate().is_err());

        // Total bytes limit
        let line = "x".repeat(MAX_ANNOTATION_SUMMARY_TEXT_BYTES as usize);
        let count = MAX_ANNOTATION_SUMMARY_TOTAL_BYTES / MAX_ANNOTATION_SUMMARY_TEXT_BYTES;
        let mut full_items: Vec<_> = (0..count)
            .map(|_| {
                let mut i = valid_item();
                i.contents = Some(line.clone());
                i
            })
            .collect();
        assert!(wrap(full_items.clone()).validate().is_ok());
        let mut over_item = valid_item();
        over_item.contents = Some("x".to_owned());
        full_items.push(over_item);
        assert!(wrap(full_items).validate().is_err());
    }

    #[test]
    fn signing_takes_a_password_one_line_of_reason_and_a_time_zone() {
        let args = |password: &str, reason: Option<&str>, utc_offset_minutes: i16| SignArgs {
            doc: DocumentId(1),
            key: SigningKey::File(SigningFileKey {
                file: 1,
                password: Password::new(password.to_owned()),
            }),
            place: None,
            reason: reason.map(str::to_owned),
            utc_offset_minutes,
            certify: None,
        };
        assert!(args("secret", None, 480).validate().is_ok());
        assert!(args("secret", Some("同意本合約"), -720).validate().is_ok());
        assert!(args("secret", Some("x"), 840).validate().is_ok());
        assert!(args("", None, 0).validate().is_err());
        assert!(args("a\0b", None, 0).validate().is_err());
        for reason in [
            "",
            "  ",
            "line\nbreak",
            "\u{202E}reversed",
            &"x".repeat(257),
        ] {
            assert!(
                args("secret", Some(reason), 0).validate().is_err(),
                "{reason:?}"
            );
        }
        assert!(args("secret", None, 841).validate().is_err());
        assert!(args("secret", None, -841).validate().is_err());
        // The page sends nothing else: no path of a certificate, no signer.
        let json = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":{"kind":"corner","pageIndex":0,"corner":"bottomRight"},"reason":null,"utcOffsetMinutes":0}"#;
        assert!(serde_json::from_str::<SignArgs>(json).is_ok());
        let more = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":null,"reason":null,"utcOffsetMinutes":0,"path":"C:/x.pfx"}"#;
        assert!(serde_json::from_str::<SignArgs>(more).is_err());
        let corner = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":{"kind":"corner","pageIndex":0,"corner":"middle"},"reason":null,"utcOffsetMinutes":0}"#;
        assert!(serde_json::from_str::<SignArgs>(corner).is_err());

        // Optional saved signature picture (#744): allowed in `place`, rejected when `place` is null.
        let with_pic_json = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":{"kind":"corner","pageIndex":0,"corner":"bottomRight","signatureImage":3},"reason":null,"utcOffsetMinutes":0}"#;
        let with_pic = serde_json::from_str::<SignArgs>(with_pic_json).unwrap();
        assert!(with_pic.validate().is_ok());
        assert_eq!(
            with_pic.place.and_then(|place| place.signature_image()),
            Some(crate::types::SignatureImageId(3))
        );
        let with_null_pic_json = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":{"kind":"corner","pageIndex":0,"corner":"bottomRight","signatureImage":null},"reason":null,"utcOffsetMinutes":0}"#;
        let with_null_pic = serde_json::from_str::<SignArgs>(with_null_pic_json).unwrap();
        assert_eq!(
            with_null_pic
                .place
                .and_then(|place| place.signature_image()),
            None
        );
        let invisible_with_pic_json = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":null,"signatureImage":3,"reason":null,"utcOffsetMinutes":0}"#;
        assert!(serde_json::from_str::<SignArgs>(invisible_with_pic_json).is_err());

        // DocMDP certification level (B9-03): accepts null or the three DocMDP levels only.
        for (raw, expected) in [
            ("null", None),
            (
                "\"noChanges\"",
                Some(crate::types::Certification::NoChanges),
            ),
            (
                "\"fillForms\"",
                Some(crate::types::Certification::FillForms),
            ),
            (
                "\"fillFormsAndAnnotate\"",
                Some(crate::types::Certification::FillFormsAndAnnotate),
            ),
        ] {
            let parsed = serde_json::from_str::<SignArgs>(&format!(
                r#"{{"doc":1,"key":{{"kind":"file","file":1,"password":"p"}},"place":null,"reason":null,"utcOffsetMinutes":0,"certify":{raw}}}"#
            ))
            .unwrap();
            assert_eq!(parsed.certify, expected, "{raw}");
            assert!(parsed.validate().is_ok(), "{raw}");
        }
        for bad in ["0", "1", "2", "3", "4", "\"other\"", "true", "{}"] {
            assert!(
                serde_json::from_str::<SignArgs>(&format!(
                    r#"{{"doc":1,"key":{{"kind":"file","file":1,"password":"p"}},"place":null,"reason":null,"utcOffsetMinutes":0,"certify":{bad}}}"#
                ))
                .is_err(),
                "{bad}"
            );
        }
        assert_eq!(crate::types::Certification::NoChanges.pdf_permission(), 1);
        assert_eq!(crate::types::Certification::FillForms.pdf_permission(), 2);
        assert_eq!(
            crate::types::Certification::FillFormsAndAnnotate.pdf_permission(),
            3
        );

        // Existing signature field (#902): carries only the field number (and optional picture).
        let field_json = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":{"kind":"field","field":12},"reason":null,"utcOffsetMinutes":0}"#;
        let field_args = serde_json::from_str::<SignArgs>(field_json).unwrap();
        assert!(field_args.validate().is_ok());
        assert_eq!(
            field_args.place,
            Some(SignaturePlace::Field {
                field: 12,
                signature_image: None
            })
        );
        let field_zero = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":{"kind":"field","field":0},"reason":null,"utcOffsetMinutes":0}"#;
        assert!(
            serde_json::from_str::<SignArgs>(field_zero)
                .unwrap()
                .validate()
                .is_err()
        );
        let field_extra = r#"{"doc":1,"key":{"kind":"file","file":1,"password":"p"},"place":{"kind":"field","field":12,"rect":[0,0,10,10]},"reason":null,"utcOffsetMinutes":0}"#;
        assert!(serde_json::from_str::<SignArgs>(field_extra).is_err());
    }

    #[test]
    fn empty_signature_fields_are_bounded_unique_and_clean() {
        let field = |number: u32, name: &str, page_index: u32| EmptySignatureField {
            field: number,
            name: name.to_owned(),
            page_index,
            visible: true,
            problem: None,
        };
        let response = |fields: Vec<EmptySignatureField>| WorkerResponse::EmptySignatureFields {
            request: RequestId(1),
            fields,
        };
        assert!(
            response(vec![field(5, "Section1.Sig1", 0)])
                .validate()
                .is_ok()
        );
        assert!(response(vec![field(5, "", 0)]).validate().is_ok());
        assert!(response(vec![field(0, "Sig1", 0)]).validate().is_err());
        assert!(
            response(vec![field(5, "Sig1", MAX_PAGE_COUNT)])
                .validate()
                .is_err()
        );
        assert!(
            response(vec![field(
                5,
                &"a".repeat(MAX_SIGNATURE_TEXT_BYTES as usize + 1),
                0
            )])
            .validate()
            .is_err()
        );
        assert!(
            response(vec![field(5, "Sig\u{202E}1", 0)])
                .validate()
                .is_err()
        );
        assert!(response(vec![field(5, "Sig\n1", 0)]).validate().is_err());
        assert!(
            response(vec![field(5, "A", 0), field(5, "B", 1)])
                .validate()
                .is_err()
        );
        let too_many: Vec<_> = (1..=MAX_EMPTY_SIGNATURE_FIELDS + 1)
            .map(|n| field(n, "Sig", 0))
            .collect();
        assert!(response(too_many).validate().is_err());
    }

    #[test]
    fn a_certificate_of_the_store_is_named_by_its_number_alone() {
        let store = |key: &str| {
            serde_json::from_str::<SignArgs>(&format!(
                r#"{{"doc":1,"key":{key},"place":null,"reason":null,"utcOffsetMinutes":480}}"#
            ))
        };
        let args = store(r#"{"kind":"store","certificate":2}"#).unwrap();
        assert_eq!(
            args.key,
            SigningKey::Store(crate::types::SigningStoreKey { certificate: 2 })
        );
        // No password, PIN or thumbprint: Windows asks for what the key needs.
        assert!(args.validate().is_ok());
        for key in [
            r#"{"kind":"store","certificate":2,"password":"p"}"#,
            r#"{"kind":"store","certificate":2,"pin":"1234"}"#,
            r#"{"kind":"store","thumbprint":"00"}"#,
            r#"{"kind":"file","file":1}"#,
            r#"{"kind":"card","certificate":2}"#,
        ] {
            assert!(store(key).is_err(), "{key}");
        }
    }

    #[test]
    fn the_room_for_a_signature_is_as_large_as_asked_and_inside_the_file() {
        let room = 2 * u64::from(SIGNATURE_RESERVE_BYTES) + 2;
        let prepared = |bytes: u64, contents_start: u64, contents_end: u64| {
            WorkerResponse::SignaturePrepared {
                request: RequestId(1),
                bytes,
                contents_start,
                contents_end,
            }
            .validate()
        };
        assert!(prepared(room + 1_000, 500, 500 + room).is_ok());
        assert!(prepared(room + 1_000, 500, 501 + room).is_err());
        assert!(prepared(room + 1_000, 500, 499 + room).is_err());
        assert!(prepared(room + 1_000, 0, room).is_err());
        assert!(prepared(room + 500, 500, 500 + room).is_err());
        assert!(prepared(room + 1_000, 1_000, 1_000 + room).is_err());
        assert!(prepared(MAX_DOCUMENT_BYTES + 1, 500, 500 + room).is_err());
        assert!(prepared(10, u64::MAX - 1, 5).is_err());
    }

    #[test]
    fn ipc_error_message_is_bounded() {
        let error = IpcError {
            code: ErrorCode::Internal,
            message: "x".repeat(MAX_ERROR_MESSAGE_BYTES as usize + 1),
        };
        assert!(error.validate().is_err());
    }

    #[test]
    fn page_marks_rules_and_limits_are_enforced() {
        let base_marks = PageMarks {
            page_number: Some(PageNumberMark {
                format: PageNumberFormat::Number,
                start: 1,
                position: PageMarkPosition::BottomCenter,
            }),
            bates: None,
            header_footer: None,
            font_size: 12.0,
            color: Rgb { r: 0, g: 0, b: 0 },
            margin_pt: 36.0,
            pages: PageMarkPages::All,
        };
        assert!(base_marks.validate().is_ok());

        // Font size bounds: 6.0..=72.0
        let mut invalid = base_marks.clone();
        invalid.font_size = 5.9;
        assert!(invalid.validate().is_err());
        invalid.font_size = 72.1;
        assert!(invalid.validate().is_err());
        invalid.font_size = f32::NAN;
        assert!(invalid.validate().is_err());

        // Margin bounds: 0.0..=144.0
        let mut invalid = base_marks.clone();
        invalid.margin_pt = -0.1;
        assert!(invalid.validate().is_err());
        invalid.margin_pt = 144.1;
        assert!(invalid.validate().is_err());
        invalid.margin_pt = f32::NAN;
        assert!(invalid.validate().is_err());

        // Four page number formats are allowed
        for format in [
            PageNumberFormat::Number,
            PageNumberFormat::Page,
            PageNumberFormat::PageOfTotal,
            PageNumberFormat::Custom {
                prefix: "Page ".to_owned(),
                suffix: " of end".to_owned(),
            },
        ] {
            let mut marks = base_marks.clone();
            marks.page_number = Some(PageNumberMark {
                format,
                start: 1,
                position: PageMarkPosition::BottomCenter,
            });
            assert!(marks.validate().is_ok());
        }

        // Custom prefix/suffix limits
        let mut invalid = base_marks.clone();
        invalid.page_number = Some(PageNumberMark {
            format: PageNumberFormat::Custom {
                prefix: "a".repeat(MAX_PAGE_MARK_CHARS + 1),
                suffix: String::new(),
            },
            start: 1,
            position: PageMarkPosition::BottomCenter,
        });
        assert!(invalid.validate().is_err());

        let mut invalid = base_marks.clone();
        invalid.page_number = Some(PageNumberMark {
            format: PageNumberFormat::Custom {
                prefix: "bad\nprefix".to_owned(),
                suffix: String::new(),
            },
            start: 1,
            position: PageMarkPosition::BottomCenter,
        });
        assert!(invalid.validate().is_err());

        // Bates digits: 1..=12
        let mut invalid = base_marks.clone();
        invalid.bates = Some(BatesMark {
            prefix: "DOC-".to_owned(),
            digits: 0,
            start: 1,
            position: PageMarkPosition::BottomRight,
        });
        assert!(invalid.validate().is_err());

        let mut invalid = base_marks.clone();
        invalid.bates = Some(BatesMark {
            prefix: "DOC-".to_owned(),
            digits: 13,
            start: 1,
            position: PageMarkPosition::BottomRight,
        });
        assert!(invalid.validate().is_err());

        // Bates prefix max 32 chars and plain text
        let mut invalid = base_marks.clone();
        invalid.bates = Some(BatesMark {
            prefix: "x".repeat(MAX_BATES_PREFIX_CHARS + 1),
            digits: 6,
            start: 1,
            position: PageMarkPosition::BottomRight,
        });
        assert!(invalid.validate().is_err());

        let mut invalid = base_marks.clone();
        invalid.bates = Some(BatesMark {
            prefix: "bad\rbates".to_owned(),
            digits: 6,
            start: 1,
            position: PageMarkPosition::BottomRight,
        });
        assert!(invalid.validate().is_err());

        // Bates start out of range
        let mut invalid = base_marks.clone();
        invalid.bates = Some(BatesMark {
            prefix: "DOC-".to_owned(),
            digits: 2,
            start: 100, // 2 digits can only hold 0..99
            position: PageMarkPosition::BottomRight,
        });
        assert!(invalid.validate().is_err());

        // Bates overflow with known Custom pages
        let mut invalid = base_marks.clone();
        invalid.pages = PageMarkPages::Custom {
            pages: vec![0, 1], // 2 pages
        };
        invalid.bates = Some(BatesMark {
            prefix: "DOC-".to_owned(),
            digits: 1,
            start: 9, // 9 + 2 - 1 = 10 >= 10
            position: PageMarkPosition::BottomRight,
        });
        assert!(invalid.validate().is_err());

        // Valid Bates at limit: start 8, 2 pages -> 8, 9 (ok)
        let mut valid_bates = invalid.clone();
        valid_bates.bates = Some(BatesMark {
            prefix: "DOC-".to_owned(),
            digits: 1,
            start: 8,
            position: PageMarkPosition::BottomRight,
        });
        assert!(valid_bates.validate().is_ok());

        // Header and footer slot rules
        let mut hf_marks = base_marks.clone();
        hf_marks.page_number = None;
        hf_marks.header_footer = Some(HeaderFooterMarks {
            header_left: Some("CONFIDENTIAL".to_owned()),
            header_center: None,
            header_right: Some("DRAFT".to_owned()),
            footer_left: None,
            footer_center: None,
            footer_right: None,
        });
        assert!(hf_marks.validate().is_ok());

        // Header text empty or too long
        let mut invalid = hf_marks.clone();
        invalid.header_footer = Some(HeaderFooterMarks {
            header_left: Some("   ".to_owned()),
            ..Default::default()
        });
        assert!(invalid.validate().is_err());

        let mut invalid = hf_marks.clone();
        invalid.header_footer = Some(HeaderFooterMarks {
            header_left: Some("a".repeat(MAX_PAGE_MARK_CHARS + 1)),
            ..Default::default()
        });
        assert!(invalid.validate().is_err());

        let mut invalid = hf_marks.clone();
        invalid.header_footer = Some(HeaderFooterMarks {
            header_left: Some("line1\nline2".to_owned()),
            ..Default::default()
        });
        assert!(invalid.validate().is_err());

        // Same slot collision: page_number and footer_center both use BottomCenter
        let mut collision = base_marks.clone();
        collision.header_footer = Some(HeaderFooterMarks {
            footer_center: Some("FOOTER".to_owned()),
            ..Default::default()
        });
        assert!(collision.validate().is_err());

        // Same slot collision: bates and page_number both use BottomCenter
        let mut collision = base_marks.clone();
        collision.bates = Some(BatesMark {
            prefix: "B-".to_owned(),
            digits: 4,
            start: 1,
            position: PageMarkPosition::BottomCenter,
        });
        assert!(collision.validate().is_err());

        // Same slot collision: bates and header_right both use TopRight
        let mut collision = base_marks.clone();
        collision.page_number = None;
        collision.bates = Some(BatesMark {
            prefix: "B-".to_owned(),
            digits: 4,
            start: 1,
            position: PageMarkPosition::TopRight,
        });
        collision.header_footer = Some(HeaderFooterMarks {
            header_right: Some("HEADER RIGHT".to_owned()),
            ..Default::default()
        });
        assert!(collision.validate().is_err());

        // Pages: Custom validation
        let mut invalid = base_marks.clone();
        invalid.pages = PageMarkPages::Custom { pages: vec![] };
        assert!(invalid.validate().is_err());

        let mut invalid = base_marks.clone();
        invalid.pages = PageMarkPages::Custom {
            pages: vec![1, 1], // repeat
        };
        assert!(invalid.validate().is_err());

        let mut invalid = base_marks.clone();
        invalid.pages = PageMarkPages::Custom {
            pages: vec![2, 1], // not ascending
        };
        assert!(invalid.validate().is_err());

        // No marks at all
        let mut empty = base_marks.clone();
        empty.page_number = None;
        empty.bates = None;
        empty.header_footer = None;
        assert!(empty.validate().is_err());

        // WorkerPageMarks validates localized Page and PageOfTotal parts as well.
        let zh_parts = crate::worker::PageNumberParts {
            page_before: "第 ",
            page_after: " 頁",
            total_before: "第 ",
            total_middle: " 頁／共 ",
            total_after: " 頁",
        };
        let en_parts = crate::worker::PageNumberParts {
            page_before: "Page ",
            page_after: "",
            total_before: "Page ",
            total_middle: " of ",
            total_after: "",
        };
        for parts in [zh_parts, en_parts] {
            for format in [
                PageNumberFormat::Number,
                PageNumberFormat::Page,
                PageNumberFormat::PageOfTotal,
                PageNumberFormat::Custom {
                    prefix: "Page ".to_owned(),
                    suffix: " of end".to_owned(),
                },
            ] {
                let mut marks = base_marks.clone();
                marks.page_number = Some(PageNumberMark {
                    format,
                    start: 1,
                    position: PageMarkPosition::BottomCenter,
                });
                let worker_marks = WorkerPageMarks::from_page_marks(marks, parts);
                assert!(worker_marks.validate().is_ok());
            }
        }

        // Legacy PageMarks JSON without localized text fields still deserializes to Page/PageOfTotal
        // and maps to Traditional Chinese when paired with zh-TW parts.
        let legacy_json =
            r#"{"format":{"kind":"pageOfTotal"},"start":1,"position":"bottomCenter"}"#;
        let legacy_mark: PageNumberMark = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy_mark.format, PageNumberFormat::PageOfTotal);
        let legacy_worker = crate::worker::WorkerPageNumberMark::from_mark(legacy_mark, zh_parts);
        assert_eq!(
            legacy_worker.format.format_number(1, 10),
            "第 1 頁／共 10 頁"
        );

        // Oversized or control/invisible parts in WorkerPageNumberFormat are rejected.
        for bad_format in [
            WorkerPageNumberFormat::Page {
                before: "a".repeat(MAX_PAGE_NUMBER_PART_CHARS + 1),
                after: String::new(),
            },
            WorkerPageNumberFormat::Page {
                before: String::new(),
                after: "bad\n".to_owned(),
            },
            WorkerPageNumberFormat::PageOfTotal {
                before: "\u{202E}Page ".to_owned(),
                middle: " of ".to_owned(),
                after: String::new(),
            },
            WorkerPageNumberFormat::PageOfTotal {
                before: "Page ".to_owned(),
                middle: "x".repeat(MAX_PAGE_NUMBER_PART_CHARS + 1),
                after: String::new(),
            },
            WorkerPageNumberFormat::PageOfTotal {
                before: "Page ".to_owned(),
                middle: " of ".to_owned(),
                after: "\u{200B}".to_owned(),
            },
        ] {
            let mut invalid = WorkerPageMarks::from_page_marks(base_marks.clone(), en_parts);
            invalid.page_number = Some(crate::worker::WorkerPageNumberMark {
                format: bad_format,
                start: 1,
                position: PageMarkPosition::BottomCenter,
            });
            assert!(invalid.validate().is_err());
        }

        // PageMarksCopyArgs validates
        let args = PageMarksCopyArgs {
            doc: DocumentId(1),
            marks: base_marks,
        };
        assert!(args.validate().is_ok());
    }

    #[test]
    fn an_index_search_needs_a_query_of_bounded_text() {
        let args = |query: &str| IndexSearchArgs {
            request: RequestId(1),
            query: query.to_owned(),
            case_sensitive: false,
        };
        assert!(args("harbour bridge").validate().is_ok());
        assert!(args("").validate().is_err());
        assert!(
            args(&"x".repeat(MAX_QUERY_BYTES as usize + 1))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn an_index_snippet_is_plain_text_of_bounded_length() {
        let snippet = |before: &str, matched: &str, after: &str| IndexSnippet {
            before: before.to_owned(),
            matched: matched.to_owned(),
            after: after.to_owned(),
        };
        let max = MAX_INDEX_SNIPPET_CHARS as usize;
        assert!(snippet("the ", "harbour", " bridge").validate().is_ok());
        assert!(snippet("", "harbour", "").validate().is_ok());
        assert!(
            snippet(&"字".repeat(max), "x", &"字".repeat(max))
                .validate()
                .is_ok()
        );
        assert!(snippet("the ", "", "").validate().is_err());
        assert!(snippet("a\nb ", "x", "").validate().is_err());
        assert!(snippet("a  b ", "x", "").validate().is_err());
        assert!(snippet("", "x", "\u{202E}").validate().is_err());
        assert!(snippet(&"字".repeat(max + 1), "x", "").validate().is_err());
        assert!(snippet("", "x", &"a".repeat(max + 1)).validate().is_err());
        assert!(
            snippet("", &"x".repeat(MAX_QUERY_BYTES as usize + 1), "")
                .validate()
                .is_err()
        );
    }

    #[test]
    fn an_index_result_has_a_file_name_and_a_bounded_list_of_pages_in_order() {
        let page = |page_index, hits| IndexPageHits {
            page_index,
            hits,
            snippet: IndexSnippet {
                before: "the ".to_owned(),
                matched: "harbour".to_owned(),
                after: " bridge".to_owned(),
            },
        };
        let found =
            |pages: Vec<IndexPageHits>, total_hits, pages_with_hits| IndexSearchEvent::Found {
                entry: IndexEntryId(1),
                display_name: "report.pdf".to_owned(),
                total_hits,
                pages,
                pages_with_hits,
                partial: false,
            };
        assert!(found(vec![page(0, 1), page(3, 2)], 3, 2).validate().is_ok());
        // More hits and pages than listed.
        assert!(found(vec![page(0, 1), page(3, 2)], 9, 5).validate().is_ok());
        let done = IndexSearchEvent::Done {
            documents: 0,
            found: 0,
        };
        assert!(done.validate().is_ok());

        assert!(found(vec![], 1, 1).validate().is_err());
        assert!(
            found(vec![page(3, 1), page(0, 1)], 2, 2)
                .validate()
                .is_err()
        );
        assert!(
            found(vec![page(0, 1), page(0, 1)], 2, 2)
                .validate()
                .is_err()
        );
        assert!(found(vec![page(0, 0)], 1, 1).validate().is_err());
        assert!(found(vec![page(0, 2)], 1, 1).validate().is_err());
        assert!(
            found(vec![page(0, 1), page(1, 1)], 2, 1)
                .validate()
                .is_err()
        );
        assert!(
            found(vec![page(0, 1)], MAX_SEARCH_HITS + 1, 1)
                .validate()
                .is_err()
        );
        assert!(
            found(vec![page(MAX_PAGE_COUNT, 1)], 1, 1)
                .validate()
                .is_err()
        );
        let many = (0..=MAX_INDEX_PAGES_PER_DOCUMENT)
            .map(|page_index| page(page_index, 1))
            .collect();
        let pages = MAX_INDEX_PAGES_PER_DOCUMENT + 1;
        assert!(found(many, pages, pages).validate().is_err());

        // A path is not a file name.
        let mut path = found(vec![page(0, 1)], 1, 1);
        if let IndexSearchEvent::Found { display_name, .. } = &mut path {
            *display_name = r"C:\Users\someone\report.pdf".to_owned();
        }
        assert!(path.validate().is_err());
    }

    #[test]
    fn compare_text_arguments_and_results_are_validated() {
        // CompareTextArgs: same doc rejected, distinct docs accepted.
        assert!(
            CompareTextArgs {
                doc_a: DocumentId(1),
                doc_b: DocumentId(1),
            }
            .validate()
            .is_err()
        );
        assert!(
            CompareTextArgs {
                doc_a: DocumentId(1),
                doc_b: DocumentId(2),
            }
            .validate()
            .is_ok()
        );

        // ExportCompareTextArgs: same doc rejected, distinct docs accepted.
        assert!(
            ExportCompareTextArgs {
                doc_a: DocumentId(1),
                doc_b: DocumentId(1),
                format: CompareExportFormat::Text,
            }
            .validate()
            .is_err()
        );
        assert!(
            ExportCompareTextArgs {
                doc_a: DocumentId(1),
                doc_b: DocumentId(2),
                format: CompareExportFormat::Markdown,
            }
            .validate()
            .is_ok()
        );

        // TextDiffItem: pages out of bounds rejected.
        let valid_item = TextDiffItem {
            page_a: 0,
            page_b: 0,
            deleted: "old".to_string(),
            inserted: "new".to_string(),
            truncated: false,
        };
        assert!(valid_item.validate().is_ok());

        let oob_a = TextDiffItem {
            page_a: MAX_PAGE_COUNT,
            ..valid_item.clone()
        };
        assert!(oob_a.validate().is_err());

        let oob_b = TextDiffItem {
            page_b: MAX_PAGE_COUNT,
            ..valid_item.clone()
        };
        assert!(oob_b.validate().is_err());

        // TextDiffItem: text length limit.
        let long_text = "a".repeat(MAX_COMPARE_TEXT_BYTES as usize + 1);
        let too_long_deleted = TextDiffItem {
            deleted: long_text.clone(),
            ..valid_item.clone()
        };
        assert!(too_long_deleted.validate().is_err());

        let too_long_inserted = TextDiffItem {
            inserted: long_text,
            ..valid_item.clone()
        };
        assert!(too_long_inserted.validate().is_err());

        // CompareTextResult: items count limit.
        let res_ok = CompareTextResult {
            items: vec![valid_item.clone(); 10],
            identical: false,
            empty: false,
            empty_a: false,
            empty_b: false,
            recognised: false,
            page_text_truncated: false,
            truncated: false,
        };
        assert!(res_ok.validate().is_ok());

        let res_too_many = CompareTextResult {
            items: vec![valid_item; MAX_COMPARE_DIFF_ITEMS as usize + 1],
            identical: false,
            empty: false,
            empty_a: false,
            empty_b: false,
            recognised: false,
            page_text_truncated: false,
            truncated: false,
        };
        assert!(res_too_many.validate().is_err());
    }

    #[test]
    fn speak_args_and_speech_settings_are_checked() {
        let valid = SpeakArgs {
            text: "你好 world".into(),
            voice_id: Some("voice-1".into()),
            rate: 1.0,
        };
        assert!(valid.validate().is_ok());

        let secret = "TOP_SECRET_SENTINEL_599";
        let too_long = SpeakArgs {
            text: format!("{secret}{}", "a".repeat(MAX_SPEECH_TEXT_BYTES as usize)),
            voice_id: None,
            rate: 1.0,
        };
        let err = too_long.validate().unwrap_err();
        assert!(!err.to_string().contains(secret));

        for bad_text in ["", "   \n\t ", "hello\u{0}world"] {
            let args = SpeakArgs {
                text: bad_text.into(),
                voice_id: None,
                rate: 1.0,
            };
            assert!(args.validate().is_err(), "{bad_text:?}");
        }
        for bad_rate in [0.0, 0.49, 6.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let args = SpeakArgs {
                text: "ok".into(),
                voice_id: None,
                rate: bad_rate,
            };
            assert!(args.validate().is_err(), "{bad_rate:?}");
            let settings = Settings {
                speech_rate: bad_rate,
                ..Settings::default()
            };
            assert!(settings.validate().is_err(), "settings rate {bad_rate:?}");
        }
        for bad_voice in [
            "",
            "bad\u{0}id",
            &"v".repeat(MAX_SPEECH_VOICE_ID_BYTES as usize + 1),
        ] {
            let args = SpeakArgs {
                text: "ok".into(),
                voice_id: Some(bad_voice.into()),
                rate: 1.0,
            };
            assert!(args.validate().is_err(), "{bad_voice:?}");
            let settings = Settings {
                speech_voice_id: Some(bad_voice.into()),
                ..Settings::default()
            };
            assert!(settings.validate().is_err(), "settings voice {bad_voice:?}");
        }
    }

    #[test]
    fn searchable_copy_response_is_bounded() {
        use crate::types::{SearchableSkipReason, SearchableSkippedPage};
        let valid = WorkerResponse::Searchable {
            request: RequestId(1),
            bytes: 1234,
            added_pages: 2,
            skipped: vec![SearchableSkippedPage {
                page_index: 0,
                reason: SearchableSkipReason::NotScan,
            }],
        };
        assert!(valid.validate().is_ok());

        let zero_bytes = WorkerResponse::Searchable {
            request: RequestId(1),
            bytes: 0,
            added_pages: 1,
            skipped: Vec::new(),
        };
        assert!(zero_bytes.validate().is_err());

        let oversized = WorkerResponse::Searchable {
            request: RequestId(1),
            bytes: MAX_DOCUMENT_BYTES + 1,
            added_pages: 1,
            skipped: Vec::new(),
        };
        assert!(oversized.validate().is_err());

        let oob_page = WorkerResponse::Searchable {
            request: RequestId(1),
            bytes: 1234,
            added_pages: 0,
            skipped: vec![SearchableSkippedPage {
                page_index: MAX_PAGE_COUNT,
                reason: SearchableSkipReason::Failed,
            }],
        };
        assert!(oob_page.validate().is_err());

        let too_many_total = WorkerResponse::Searchable {
            request: RequestId(1),
            bytes: 1234,
            added_pages: MAX_PAGE_COUNT,
            skipped: vec![SearchableSkippedPage {
                page_index: 0,
                reason: SearchableSkipReason::NoText,
            }],
        };
        assert!(too_many_total.validate().is_err());
    }

    #[test]
    fn test_new_link_uri_validation() {
        // Valid web and mailto URIs
        assert!(check_new_link_uri("https://example.com").is_ok());
        assert!(check_new_link_uri("http://localhost:8080/foo/bar?baz=1#hash").is_ok());
        assert!(check_new_link_uri("mailto:user@example.com").is_ok());
        assert!(check_new_link_uri("HTTP://EXAMPLE.COM/PATH").is_ok());
        assert!(check_new_link_uri("HTTPS://DOMAIN.ORG").is_ok());
        assert!(check_new_link_uri("mailto:A@B.COM").is_ok());

        // Empty
        assert!(check_new_link_uri("").is_err());

        // Whitespace
        assert!(check_new_link_uri(" https://example.com").is_err());
        assert!(check_new_link_uri("https://example.com ").is_err());
        assert!(check_new_link_uri("https://example.com/foo bar").is_err());
        assert!(check_new_link_uri("https://example.com\t").is_err());
        assert!(check_new_link_uri("https://example.com\n").is_err());

        // Control and invisible characters
        assert!(check_new_link_uri("https://example.com/\0").is_err());
        assert!(check_new_link_uri("https://example.com/\u{200B}").is_err()); // zero-width space
        assert!(check_new_link_uri("\u{FEFF}https://example.com").is_err()); // BOM
        assert!(check_new_link_uri("https://example.com/\u{202E}path").is_err()); // RLO

        // Bad schemes
        assert!(check_new_link_uri("javascript:alert(1)").is_err());
        assert!(check_new_link_uri("file:///c:/path").is_err());
        assert!(check_new_link_uri("smb://server/share").is_err());
        assert!(check_new_link_uri("ftp://ftp.example.com").is_err());
        assert!(check_new_link_uri("example.com").is_err());

        // Missing //
        assert!(check_new_link_uri("http:example.com").is_err());
        assert!(check_new_link_uri("https:example.com").is_err());

        // Empty host
        assert!(check_new_link_uri("https://").is_err());
        assert!(check_new_link_uri("https:///").is_err());
        assert!(check_new_link_uri("https://?query=1").is_err());
        assert!(check_new_link_uri("https://#hash").is_err());
        assert!(check_new_link_uri("http://").is_err());

        // Empty mailto
        assert!(check_new_link_uri("mailto:").is_err());

        // Length limit
        let long_uri = format!("https://example.com/{}", "a".repeat(MAX_URI_BYTES as usize));
        assert!(check_new_link_uri(&long_uri).is_err());
    }

    #[test]
    fn test_link_rect_validation() {
        let ok_rect = Rect {
            x0: 10.0,
            y0: 20.0,
            x1: 50.0,
            y1: 60.0,
        };
        assert!(check_link_rect(&ok_rect).is_ok());

        // Exactly MIN_LINK_SIDE_PT (4.0)
        let min_rect = Rect {
            x0: 10.0,
            y0: 20.0,
            x1: 14.0,
            y1: 24.0,
        };
        assert!(check_link_rect(&min_rect).is_ok());

        // Too narrow (< 4.0)
        let narrow_rect = Rect {
            x0: 10.0,
            y0: 20.0,
            x1: 13.9,
            y1: 24.0,
        };
        assert!(check_link_rect(&narrow_rect).is_err());

        // Too short (< 4.0)
        let short_rect = Rect {
            x0: 10.0,
            y0: 20.0,
            x1: 14.0,
            y1: 23.9,
        };
        assert!(check_link_rect(&short_rect).is_err());

        // Inverted
        let inv_rect = Rect {
            x0: 50.0,
            y0: 20.0,
            x1: 10.0,
            y1: 60.0,
        };
        assert!(check_link_rect(&inv_rect).is_err());

        // Non-finite
        let nan_rect = Rect {
            x0: f32::NAN,
            y0: 20.0,
            x1: 50.0,
            y1: 60.0,
        };
        assert!(check_link_rect(&nan_rect).is_err());
    }

    #[test]
    fn test_new_link_target_and_edit_validation() {
        let ok_rect = Rect {
            x0: 10.0,
            y0: 20.0,
            x1: 50.0,
            y1: 60.0,
        };

        // NewLinkTarget::Page
        assert!(NewLinkTarget::Page { page: 0 }.validate().is_ok());
        assert!(
            NewLinkTarget::Page {
                page: MAX_PAGE_COUNT - 1
            }
            .validate()
            .is_ok()
        );
        assert!(
            NewLinkTarget::Page {
                page: MAX_PAGE_COUNT
            }
            .validate()
            .is_err()
        );

        // NewLinkTarget::Uri
        assert!(
            NewLinkTarget::Uri {
                uri: "https://example.com".into()
            }
            .validate()
            .is_ok()
        );
        assert!(
            NewLinkTarget::Uri {
                uri: "invalid uri".into()
            }
            .validate()
            .is_err()
        );

        // Edit::AddLink
        assert!(
            Edit::AddLink {
                page: 0,
                rect: ok_rect,
                target: NewLinkTarget::Page { page: 1 },
            }
            .validate()
            .is_ok()
        );

        assert!(
            Edit::AddLink {
                page: MAX_PAGE_COUNT,
                rect: ok_rect,
                target: NewLinkTarget::Page { page: 1 },
            }
            .validate()
            .is_err()
        );

        assert!(
            Edit::AddLink {
                page: 0,
                rect: Rect {
                    x0: 0.0,
                    y0: 0.0,
                    x1: 1.0,
                    y1: 1.0,
                },
                target: NewLinkTarget::Page { page: 1 },
            }
            .validate()
            .is_err()
        );

        // Edit::SetLinkTarget
        assert!(
            Edit::SetLinkTarget {
                link: LinkId {
                    page_index: 0,
                    index: 1
                },
                target: NewLinkTarget::Uri {
                    uri: "https://example.com".into()
                },
            }
            .validate()
            .is_ok()
        );

        assert!(
            Edit::SetLinkTarget {
                link: LinkId {
                    page_index: 0,
                    index: 1
                },
                target: NewLinkTarget::Page {
                    page: MAX_PAGE_COUNT
                },
            }
            .validate()
            .is_err()
        );

        // Edit::DeleteLink
        assert!(
            Edit::DeleteLink {
                link: LinkId {
                    page_index: 0,
                    index: 1
                }
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn test_check_new_link_uri_property_classify_uri() {
        // Any URI accepted by check_new_link_uri must classify as LinkTarget::Uri in classify_uri.
        let candidates = [
            "https://example.com",
            "http://example.com",
            "https://sub.domain.org/path/to/page?q=hello&lang=en#heading-1",
            "http://127.0.0.1:8080/api/v1",
            "mailto:alice@example.com",
            "mailto:bob+tag@domain.co.uk",
            "HTTPS://WWW.GOOGLE.COM/SEARCH?Q=TEST",
            "HTTP://EXAMPLE.COM",
            "mailto:info@company.org",
        ];
        for uri in candidates {
            assert!(check_new_link_uri(uri).is_ok());
            let classified = classify_uri(uri);
            assert!(
                matches!(classified, LinkTarget::Uri { ref uri } if uri == uri),
                "classified mismatch for {}",
                uri
            );
        }
    }

    #[test]
    fn exported_annotation_polygons_polylines_and_cloudy_validate() {
        use crate::worker::ExportedAnnotationKind;

        let base = |kind: ExportedAnnotationKind| ExportedAnnotation {
            kind,
            page: 0,
            rect: [72.0, 100.0, 200.0, 200.0],
            name: "annot-poly".to_owned(),
            in_reply_to: None,
            color: Some([255, 0, 0]),
            interior: None,
            opacity: None,
            width: Some(2.0),
            print: true,
            hidden: false,
            icon: None,
            contents: None,
            quads: Vec::new(),
            ink: Vec::new(),
            line: None,
            line_endings: None,
            text_style: None,
            vertices: vec![[72.0, 100.0], [200.0, 100.0], [130.0, 200.0]],
            cloudy: false,
            callout: None,
            fringe: None,
        };
        let wrap = |item: ExportedAnnotation| ExportedAnnotations {
            items: vec![item],
            skipped: 0,
            truncated: false,
        };

        let mut cloudy_poly = base(ExportedAnnotationKind::Polygon);
        cloudy_poly.cloudy = true;
        assert!(wrap(cloudy_poly).validate().is_ok());

        let mut polyline = base(ExportedAnnotationKind::PolyLine);
        assert!(wrap(polyline.clone()).validate().is_ok());

        polyline.cloudy = true;
        assert!(wrap(polyline).validate().is_err());

        let mut rect_with_verts = base(ExportedAnnotationKind::Rectangle);
        assert!(wrap(rect_with_verts.clone()).validate().is_err());
        rect_with_verts.vertices.clear();
        rect_with_verts.cloudy = true;
        assert!(wrap(rect_with_verts).validate().is_ok());

        let mut nan_vert = base(ExportedAnnotationKind::Polygon);
        nan_vert.vertices[0][0] = f32::NAN;
        assert!(wrap(nan_vert).validate().is_err());
    }

    #[test]
    fn correct_recognised_text_edit_and_response_validate_bounds() {
        use crate::types::{Point, Quad, RecognisedWord, RecognisedWordsPage};

        let valid_edit = Edit::CorrectRecognisedText {
            page: 0,
            word: 1,
            expected: "Hel1o".to_owned(),
            text: "Hello".to_owned(),
        };
        assert!(valid_edit.validate().is_ok());

        for bad_text in [
            "",
            "   ",
            "bad\nword",
            "bad\u{202E}word",
            &"a".repeat(MAX_RECOGNISED_WORD_BYTES as usize + 1),
        ] {
            assert!(
                Edit::CorrectRecognisedText {
                    page: 0,
                    word: 0,
                    expected: "Hel1o".to_owned(),
                    text: bad_text.to_owned(),
                }
                .validate()
                .is_err(),
                "must reject invalid new text {bad_text:?}"
            );
            assert!(
                Edit::CorrectRecognisedText {
                    page: 0,
                    word: 0,
                    expected: bad_text.to_owned(),
                    text: "Hello".to_owned(),
                }
                .validate()
                .is_err(),
                "must reject invalid expected text {bad_text:?}"
            );
        }

        assert!(
            Edit::CorrectRecognisedText {
                page: MAX_PAGE_COUNT,
                word: 0,
                expected: "Hel1o".to_owned(),
                text: "Hello".to_owned(),
            }
            .validate()
            .is_err()
        );

        let word = |id: u32, text: &str| RecognisedWord {
            id,
            text: text.to_owned(),
            rect: Rect {
                x0: 72.0,
                y0: 100.0,
                x1: 120.0,
                y1: 116.0,
            },
            quad: Quad {
                ul: Point { x: 72.0, y: 100.0 },
                ur: Point { x: 120.0, y: 100.0 },
                ll: Point { x: 72.0, y: 116.0 },
                lr: Point { x: 120.0, y: 116.0 },
            },
        };

        assert!(
            RecognisedWordsPage::Usable {
                words: vec![word(0, "Hel1o"), word(1, "W0rld")],
            }
            .validate()
            .is_ok()
        );
        assert!(
            RecognisedWordsPage::Usable {
                words: vec![word(0, "Hel1o"), word(0, "Duplicate")],
            }
            .validate()
            .is_err()
        );
        assert!(
            RecognisedWordsPage::Usable {
                words: vec![word(0, "bad\x00word")],
            }
            .validate()
            .is_err()
        );
        assert!(
            RecognisedWordsPage::Usable {
                words: (0..=MAX_RECOGNISED_WORDS_PER_PAGE)
                    .map(|i| word(i, "x"))
                    .collect(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn accessibility_report_validates_bounds_and_invariants() {
        use crate::types::AccessibilityCheckId;
        let all_ids = [
            AccessibilityCheckId::Tagged,
            AccessibilityCheckId::Title,
            AccessibilityCheckId::Language,
            AccessibilityCheckId::ExtractableText,
            AccessibilityCheckId::FigureAltText,
            AccessibilityCheckId::Bookmarks,
            AccessibilityCheckId::Permissions,
            AccessibilityCheckId::FormFieldDescriptions,
            AccessibilityCheckId::TabOrder,
            AccessibilityCheckId::TableHeaders,
        ];
        let valid_report = || AccessibilityReport {
            items: all_ids
                .iter()
                .map(|&id| AccessibilityCheckItem {
                    id,
                    status: AccessibilityStatus::Pass,
                    count: 0,
                    pages: Vec::new(),
                    pages_truncated: false,
                })
                .collect(),
        };
        assert!(valid_report().validate().is_ok());

        // Valid failure with truncated page list at exact cap.
        let mut full_pages = valid_report();
        full_pages.items[3] = AccessibilityCheckItem {
            id: AccessibilityCheckId::ExtractableText,
            status: AccessibilityStatus::Fail,
            count: MAX_ACCESSIBILITY_PAGES + 5,
            pages: (0..MAX_ACCESSIBILITY_PAGES).collect(),
            pages_truncated: true,
        };
        assert!(full_pages.validate().is_ok());

        // Too many pages (> MAX_ACCESSIBILITY_PAGES) is rejected.
        let mut too_many_pages = valid_report();
        too_many_pages.items[3] = AccessibilityCheckItem {
            id: AccessibilityCheckId::ExtractableText,
            status: AccessibilityStatus::Fail,
            count: MAX_ACCESSIBILITY_PAGES + 1,
            pages: (0..=MAX_ACCESSIBILITY_PAGES).collect(),
            pages_truncated: true,
        };
        assert!(too_many_pages.validate().is_err());

        // Duplicate or unsorted pages are rejected.
        let mut dup_pages = valid_report();
        dup_pages.items[3] = AccessibilityCheckItem {
            id: AccessibilityCheckId::ExtractableText,
            status: AccessibilityStatus::Fail,
            count: 2,
            pages: vec![2, 2],
            pages_truncated: false,
        };
        assert!(dup_pages.validate().is_err());

        let mut unsorted = valid_report();
        unsorted.items[3] = AccessibilityCheckItem {
            id: AccessibilityCheckId::ExtractableText,
            status: AccessibilityStatus::Fail,
            count: 2,
            pages: vec![3, 1],
            pages_truncated: false,
        };
        assert!(unsorted.validate().is_err());

        // Page >= MAX_PAGE_COUNT is rejected.
        let mut oob_page = valid_report();
        oob_page.items[3] = AccessibilityCheckItem {
            id: AccessibilityCheckId::ExtractableText,
            status: AccessibilityStatus::Fail,
            count: 1,
            pages: vec![MAX_PAGE_COUNT],
            pages_truncated: false,
        };
        assert!(oob_page.validate().is_err());

        // Non-failing item with count or pages is rejected.
        let mut bad_pass = valid_report();
        bad_pass.items[0].count = 1;
        assert!(bad_pass.validate().is_err());

        // Failing item with count 0 is rejected.
        let mut zero_fail = valid_report();
        zero_fail.items[0].status = AccessibilityStatus::Fail;
        assert!(zero_fail.validate().is_err());

        // pages_truncated when fewer than MAX_ACCESSIBILITY_PAGES is rejected.
        let mut bad_trunc = valid_report();
        bad_trunc.items[3] = AccessibilityCheckItem {
            id: AccessibilityCheckId::ExtractableText,
            status: AccessibilityStatus::Fail,
            count: 2,
            pages: vec![0, 1],
            pages_truncated: true,
        };
        assert!(bad_trunc.validate().is_err());

        // Wrong number of items or duplicate check id is rejected.
        let mut short = valid_report();
        short.items.pop();
        assert!(short.validate().is_err());

        let mut dup_id = valid_report();
        dup_id.items[9].id = AccessibilityCheckId::Tagged;
        assert!(dup_id.validate().is_err());
    }

    #[test]
    fn validates_annotation_replies_and_author_display_name() {
        // Author display name rules: up to 64 Unicode chars, single-line, no control or invisible format chars.
        assert!(check_author_name("").is_ok());
        assert!(check_author_name("   ").is_ok());
        assert!(check_author_name(&"名".repeat(MAX_AUTHOR_NAME_CHARS)).is_ok());
        assert!(check_author_name(&"名".repeat(MAX_AUTHOR_NAME_CHARS + 1)).is_err());
        assert!(check_author_name("Alice\nBob").is_err());
        assert!(check_author_name("Alice\tBob").is_err());
        assert!(check_author_name("Alice\u{202E}Bob").is_err());
        assert!(check_author_name("Alice\u{200B}Bob").is_err());

        assert_eq!(normalize_author_name("   "), None);
        assert_eq!(normalize_author_name("  Alice  "), Some("Alice".to_owned()));

        assert!(can_edit_reply(None, ""));
        assert!(can_edit_reply(None, "Alice"));
        assert!(!can_edit_reply(Some("Alice"), ""));
        assert!(can_edit_reply(Some("Alice"), "Alice"));
        assert!(can_edit_reply(Some("Alice Bob"), "  Alice  Bob  "));
        assert!(!can_edit_reply(Some("Alice"), "Bob"));

        // AddReply validation.
        let ok = Edit::AddReply {
            page: 0,
            in_reply_to: AnnotationId(5),
            text: "Looks good".to_owned(),
            author: None,
        };
        assert!(ok.validate().is_ok());
        assert!(!ok.has_author());

        let zero_target = Edit::AddReply {
            page: 0,
            in_reply_to: AnnotationId(0),
            text: "Looks good".to_owned(),
            author: None,
        };
        assert!(zero_target.validate().is_err());

        let empty_text = Edit::AddReply {
            page: 0,
            in_reply_to: AnnotationId(5),
            text: "   ".to_owned(),
            author: None,
        };
        assert!(empty_text.validate().is_err());

        let untrimmed_author = Edit::AddReply {
            page: 0,
            in_reply_to: AnnotationId(5),
            text: "Hi".to_owned(),
            author: Some(" Alice ".to_owned()),
        };
        assert!(untrimmed_author.has_author());
        assert!(untrimmed_author.validate().is_err());

        // AnnotationReply validation.
        let reply = AnnotationReply {
            id: AnnotationId(10),
            text: "Reply text".to_owned(),
            author: Some("Alice".to_owned()),
            date: None,
            editable: true,
        };
        assert!(reply.validate().is_ok());

        let bad_reply_id = AnnotationReply {
            id: AnnotationId(0),
            ..reply.clone()
        };
        assert!(bad_reply_id.validate().is_err());

        let bad_reply_author = AnnotationReply {
            author: Some(String::new()),
            ..reply
        };
        assert!(bad_reply_author.validate().is_err());
    }

    #[test]
    fn scan_source_built_response_validates_pdf_header_size_and_pages() {
        let make = |bytes: Vec<u8>, pages: u32| WorkerResponse::ScanSourceBuilt {
            request: RequestId(1),
            bytes,
            pages,
        };
        assert!(make(b"%PDF-1.7\n".to_vec(), 1).validate().is_ok());
        assert!(
            make(b"%PDF-1.7\n".to_vec(), MAX_SCAN_PAGES as u32)
                .validate()
                .is_ok()
        );
        // Empty or non-PDF bytes are rejected.
        assert!(make(Vec::new(), 1).validate().is_err());
        assert!(make(b"not a pdf".to_vec(), 1).validate().is_err());
        // Zero or > MAX_SCAN_PAGES rejected.
        assert!(make(b"%PDF-1.7\n".to_vec(), 0).validate().is_err());
        assert!(
            make(b"%PDF-1.7\n".to_vec(), MAX_SCAN_PAGES as u32 + 1)
                .validate()
                .is_err()
        );
        // Oversized (> MAX_SOURCE_BYTES) rejected.
        let mut big = vec![b' '; MAX_SOURCE_BYTES + 1];
        big[..5].copy_from_slice(b"%PDF-");
        assert!(make(big, 1).validate().is_err());
    }

    #[test]
    fn exported_form_data_validation_checks_names_values_duplicates_and_limits() {
        use crate::types::FieldKind;

        let ok = ExportedFormData {
            fields: vec![
                ExportedFormField {
                    name: "person.name".to_owned(),
                    kind: FieldKind::Text,
                    value: "line 1\nline 2".to_owned(),
                },
                ExportedFormField {
                    name: "agree".to_owned(),
                    kind: FieldKind::Checkbox,
                    value: "Yes".to_owned(),
                },
            ],
            truncated: false,
            several_choices: 0,
        };
        assert!(
            WorkerResponse::FormDataExport {
                request: RequestId(1),
                data: ok.clone(),
            }
            .validate()
            .is_ok()
        );

        // More left out than fields can be listed.
        assert!(
            ExportedFormData {
                several_choices: MAX_FORM_DATA_FIELDS + 1,
                ..ok.clone()
            }
            .validate()
            .is_err()
        );

        // Empty name rejected.
        assert!(
            ExportedFormData {
                fields: vec![ExportedFormField {
                    name: String::new(),
                    kind: FieldKind::Text,
                    value: "v".to_owned(),
                }],
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );

        // Empty hierarchy segment rejected.
        for bad_name in [".name", "name.", "a..b"] {
            assert!(
                ExportedFormData {
                    fields: vec![ExportedFormField {
                        name: bad_name.to_owned(),
                        kind: FieldKind::Text,
                        value: "v".to_owned(),
                    }],
                    truncated: false,
                    several_choices: 0,
                }
                .validate()
                .is_err(),
                "expected {bad_name:?} to fail validation"
            );
        }

        // Control or invisible chars in name or value rejected.
        assert!(
            ExportedFormData {
                fields: vec![ExportedFormField {
                    name: "bad\nname".to_owned(),
                    kind: FieldKind::Text,
                    value: "v".to_owned(),
                }],
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );
        assert!(
            ExportedFormData {
                fields: vec![ExportedFormField {
                    name: "ok".to_owned(),
                    kind: FieldKind::Text,
                    value: "bad\u{202E}value".to_owned(),
                }],
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );

        // Duplicate field names rejected.
        assert!(
            ExportedFormData {
                fields: vec![
                    ExportedFormField {
                        name: "dup".to_owned(),
                        kind: FieldKind::Text,
                        value: "1".to_owned(),
                    },
                    ExportedFormField {
                        name: "dup".to_owned(),
                        kind: FieldKind::Text,
                        value: "2".to_owned(),
                    },
                ],
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );

        // Button with empty or multiline value rejected.
        assert!(
            ExportedFormData {
                fields: vec![ExportedFormField {
                    name: "cb".to_owned(),
                    kind: FieldKind::Checkbox,
                    value: String::new(),
                }],
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );
        assert!(
            ExportedFormData {
                fields: vec![ExportedFormField {
                    name: "rb".to_owned(),
                    kind: FieldKind::Radio,
                    value: "a\nb".to_owned(),
                }],
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );

        // Value over MAX_FIELD_VALUE_BYTES rejected.
        assert!(
            ExportedFormData {
                fields: vec![ExportedFormField {
                    name: "big".to_owned(),
                    kind: FieldKind::Text,
                    value: "a".repeat(MAX_FIELD_VALUE_BYTES as usize + 1),
                }],
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );

        // Over MAX_FORM_DATA_FIELDS rejected.
        let too_many = (0..=MAX_FORM_DATA_FIELDS)
            .map(|i| ExportedFormField {
                name: format!("f{i}"),
                kind: FieldKind::Text,
                value: String::new(),
            })
            .collect();
        assert!(
            ExportedFormData {
                fields: too_many,
                truncated: false,
                several_choices: 0,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn store_certificates_allow_at_most_one_last_used() {
        let cert = |certificate: u32, last_used: bool| StoreCertificate {
            certificate,
            subject: format!("Signer {certificate}"),
            issuer: "Test CA".to_owned(),
            expires: crate::types::CertificateDate {
                year: 2036,
                month: 1,
                day: 1,
            },
            problem: None,
            last_used,
        };
        assert!([cert(1, false), cert(2, false)].validate().is_ok());
        assert!([cert(1, true), cert(2, false)].validate().is_ok());
        assert!([cert(1, true), cert(2, true)].validate().is_err());

        let dirty = StoreCertificate {
            subject: "Signer\u{202E}Evil".to_owned(),
            ..cert(1, false)
        };
        assert!([dirty].validate().is_err());
    }

    #[test]
    fn form_field_edit_validation_and_round_trips() {
        use crate::types::{FieldBorderStyle, FieldColor, FieldFont, Rgb, TextAlign};
        use crate::worker::{WorkerEdit, WorkerRequest};

        let rect = Rect {
            x0: 50.0,
            y0: 50.0,
            x1: 200.0,
            y1: 74.0,
        };

        // Valid AddField across all 6 kinds
        let add_text = Edit::AddField {
            page: 0,
            field_kind: NewFieldKind::Text,
            rect,
            properties: NewFieldProperties {
                name: Some("姓名".to_owned()),
                tooltip: Some("請輸入姓名".to_owned()),
                border_color: Some(Rgb { r: 0, g: 0, b: 0 }),
                background_color: Some(Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                }),
                border_width: 1.5,
                border_style: FieldBorderStyle::Dashed,
                font: FieldFont::Times,
                font_size: 0.0,
                text_color: Rgb {
                    r: 10,
                    g: 20,
                    b: 30,
                },
                default_value: Some("王小明".to_owned()),
                max_len: Some(10),
                comb: true,
                align: TextAlign::Center,
                do_not_scroll: true,
                do_not_spell_check: true,
                ..NewFieldProperties::default()
            },
        };
        assert!(add_text.validate().is_ok());

        // JSON with omitted optional fields & null fields, plus postcard round-trip.
        let props_omitted: NewFieldProperties = serde_json::from_str("{}").expect("default props");
        assert_eq!(props_omitted, NewFieldProperties::default());
        let props_null: NewFieldProperties =
            serde_json::from_str(r#"{"name":null,"tooltip":null,"borderColor":null}"#)
                .expect("null props");
        assert_eq!(props_null, NewFieldProperties::default());
        let patch_omitted: FieldPropertiesPatch =
            serde_json::from_str(r#"{"borderColor":"transparent"}"#).expect("patch");
        assert_eq!(patch_omitted.border_color, Some(FieldColor::Transparent));
        assert!(patch_omitted.name.is_none());

        // Postcard round-trip via WorkerRequest::Edit for all 5 new edits.
        let edits = [
            add_text.clone(),
            Edit::UpdateField {
                field: FieldId(5),
                properties: patch_omitted,
            },
            Edit::MoveField {
                field: FieldId(5),
                rect,
            },
            Edit::DeleteField { field: FieldId(5) },
            Edit::SetTabOrder {
                page: 0,
                fields: vec![FieldId(5), FieldId(6)],
            },
        ];
        for edit in &edits {
            assert!(edit.validate().is_ok(), "expected valid edit: {edit:?}");
            let json = serde_json::to_string(edit).expect("json encode");
            let from_json: Edit = serde_json::from_str(&json).expect("json decode");
            assert_eq!(&from_json, edit);
            let w_edit = WorkerEdit::of(edit, |_| None, |_| None, |_| None, |_| None, |_| None)
                .expect("to WorkerEdit");
            let req = WorkerRequest::Edit {
                request: crate::types::RequestId(1),
                doc: crate::types::DocumentId(1),
                edit: w_edit,
            };
            let bytes = crate::frame::encode(&req).expect("postcard encode");
            let decoded: WorkerRequest = crate::frame::decode(&bytes).expect("postcard decode");
            assert_eq!(decoded, req);
        }

        // Invalid cases
        // 1. Name with '.' or control char or too long
        for bad_name in [
            "a.b",
            "bad\x07name",
            "line\nbreak",
            "   ",
            &*"a".repeat(MAX_FIELD_NAME_BYTES as usize + 1),
        ] {
            let e = Edit::AddField {
                page: 0,
                field_kind: NewFieldKind::Text,
                rect,
                properties: NewFieldProperties {
                    name: Some(bad_name.to_owned()),
                    ..NewFieldProperties::default()
                },
            };
            assert!(e.validate().is_err(), "name `{bad_name}` must be rejected");
        }
        // 2. Comb without maxLen or with multiline
        assert!(
            Edit::AddField {
                page: 0,
                field_kind: NewFieldKind::Text,
                rect,
                properties: NewFieldProperties {
                    comb: true,
                    max_len: None,
                    ..NewFieldProperties::default()
                },
            }
            .validate()
            .is_err()
        );
        assert!(
            Edit::AddField {
                page: 0,
                field_kind: NewFieldKind::Text,
                rect,
                properties: NewFieldProperties {
                    comb: true,
                    multiline: true,
                    max_len: Some(4),
                    ..NewFieldProperties::default()
                },
            }
            .validate()
            .is_err()
        );
        // 3. Rect too small or NaN
        assert!(
            Edit::MoveField {
                field: FieldId(5),
                rect: Rect {
                    x0: 10.0,
                    y0: 10.0,
                    x1: 15.0,
                    y1: 20.0,
                },
            }
            .validate()
            .is_err()
        );
        assert!(
            Edit::MoveField {
                field: FieldId(5),
                rect: Rect {
                    x0: f32::NAN,
                    y0: 10.0,
                    x1: 100.0,
                    y1: 30.0,
                },
            }
            .validate()
            .is_err()
        );
        // 4. Font size & border width bounds
        for bad_size in [-1.0, 2.0, 145.0, f32::INFINITY] {
            assert!(check_field_font_size(bad_size).is_err());
        }
        assert!(check_field_font_size(0.0).is_ok());
        assert!(check_field_font_size(4.0).is_ok());
        assert!(check_field_font_size(144.0).is_ok());
        for bad_w in [-0.1, 12.5, f32::NAN] {
            assert!(check_field_border_width(bad_w).is_err());
        }
        assert!(check_field_border_width(0.0).is_ok());
        assert!(check_field_border_width(12.0).is_ok());
        // 5. Export value "Off", empty UpdateField, zero FieldId, duplicate/empty SetTabOrder
        assert!(check_field_export_value("Off").is_err());
        assert!(
            Edit::UpdateField {
                field: FieldId(5),
                properties: FieldPropertiesPatch::default(),
            }
            .validate()
            .is_err()
        );
        assert!(Edit::DeleteField { field: FieldId(0) }.validate().is_err());
        assert!(
            Edit::SetTabOrder {
                page: 0,
                fields: vec![],
            }
            .validate()
            .is_err()
        );
        assert!(
            Edit::SetTabOrder {
                page: 0,
                fields: vec![FieldId(5), FieldId(5)],
            }
            .validate()
            .is_err()
        );
        // 6. Options exceeding MAX_FIELD_OPTIONS
        let too_many_opts: Vec<FieldOption> = (0..=MAX_FIELD_OPTIONS)
            .map(|i| FieldOption {
                value: format!("v{i}"),
                label: format!("l{i}"),
            })
            .collect();
        assert!(
            Edit::AddField {
                page: 0,
                field_kind: NewFieldKind::List,
                rect,
                properties: NewFieldProperties {
                    options: too_many_opts,
                    ..NewFieldProperties::default()
                },
            }
            .validate()
            .is_err()
        );
        // 7. Signature field cannot take default_value
        assert!(
            Edit::AddField {
                page: 0,
                field_kind: NewFieldKind::Signature,
                rect,
                properties: NewFieldProperties {
                    default_value: Some("bad".to_owned()),
                    ..NewFieldProperties::default()
                },
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn page_field_properties_round_trips_and_validates() {
        use crate::types::{
            FieldBorderStyle, FieldColorValue, FieldFont, FieldTextColorValue, FormEditUnusable,
            Rgb, TextAlign,
        };

        let sample = EditableFormField {
            id: FieldId(10),
            group: FieldId(10),
            widget_count: 1,
            kind: NewFieldKind::Text,
            rect: Rect {
                x0: 10.0,
                y0: 20.0,
                x1: 110.0,
                y1: 44.0,
            },
            has_script: false,
            password: false,
            name: "Field1".to_owned(),
            ancestor_prefix: String::new(),
            tooltip: "Tooltip".to_owned(),
            read_only: false,
            required: true,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Rgb(Rgb { r: 0, g: 0, b: 0 }),
            background_color: FieldColorValue::Other,
            border_width: Some(1.0),
            border_style: Some(FieldBorderStyle::Solid),
            font: Some(FieldFont::Helvetica),
            font_size: Some(12.0),
            text_color: FieldTextColorValue::Rgb(Rgb { r: 0, g: 0, b: 0 }),
            default_value: "abc".to_owned(),
            multiline: false,
            max_len: FieldMaxLenValue::Limit(10),
            comb: false,
            align: Some(TextAlign::Left),
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: None,
            checked: false,
            options: Vec::new(),
            editable: false,
        };
        let usable = PageFieldProperties::Usable {
            fields: vec![sample.clone()],
        };
        usable.validate().expect("valid usable");

        // JSON tagged round-trip
        let json = serde_json::to_string(&usable).expect("json encode");
        assert!(json.contains("\"status\":\"usable\""));
        let decoded_json: PageFieldProperties = serde_json::from_str(&json).expect("json decode");
        assert_eq!(decoded_json, usable);

        // Postcard round-trip via WorkerResponse
        let resp = WorkerResponse::PageFieldProperties {
            request: RequestId(1),
            page_index: 0,
            result: usable.clone(),
        };
        let wire = postcard::to_allocvec(&resp).expect("postcard encode");
        let decoded_wire: WorkerResponse = postcard::from_bytes(&wire).expect("postcard decode");
        assert_eq!(decoded_wire, resp);
        decoded_wire.validate().expect("validate decoded response");

        let unusable = PageFieldProperties::Unusable {
            reason: FormEditUnusable::Xfa,
        };
        let json_u = serde_json::to_string(&unusable).expect("json encode unusable");
        assert!(json_u.contains("\"status\":\"unusable\""));
        assert_eq!(
            serde_json::from_str::<PageFieldProperties>(&json_u).expect("decode unusable"),
            unusable
        );

        // Duplicate field ID rejected
        let dup = PageFieldProperties::Usable {
            fields: vec![sample.clone(), sample.clone()],
        };
        assert!(dup.validate().is_err());

        // Password field with non-empty default_value rejected
        let mut bad_pw = sample.clone();
        bad_pw.password = true;
        assert!(bad_pw.validate().is_err());

        // Zero widget_count rejected
        let mut zero_count = sample.clone();
        zero_count.widget_count = 0;
        assert!(zero_count.validate().is_err());

        // Control char in name rejected
        let mut bad_name = sample;
        bad_name.name = "bad\x07name".to_owned();
        assert!(bad_name.validate().is_err());
    }
}
