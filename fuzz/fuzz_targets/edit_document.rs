//! Edits, saves, and copies of an untrusted PDF (Issues #427, #515, ADR 0013):
//! The first 32 bytes of input select 1..=4 typed edits and parameters (main-process validated),
//! apply them in the worker engine, save the document (full rewrite or incremental if signed),
//! re-open and render page 0 at small scale, then execute one secondary operation:
//! SavePages, Revert, PrepareSource + InsertPages, or one of 8 copies (PrivacyCopy, SanitizedCopy,
//! EncryptedCopy, DecryptedCopy, WatermarkCopy, PageMarksCopy, WriteIdentifier, PrepareSignature).
#![no_main]

use std::io::sink;
use std::sync::OnceLock;

use ipc_contract::form_detection::{FieldDetection, NewField};
use ipc_contract::types::{
    AnnotationId, AnnotationImportId, AttachmentFileId, AttachmentId, BookmarkId, CalloutLine,
    Certification, CropMargins, Edit, EditableLinesPage, FieldBorderStyle, FieldColor, FieldFont,
    FieldId, FieldKind, FieldMaxLen, FieldOption, FieldPropertiesPatch, FormDataImportId,
    HighlightColor, HighlightMark, InkColor, InkWidth, LinkId, NewFieldKind, NewFieldProperties,
    NewLinkTarget, PageCorner, PageMarkPages, PageMarkPosition, PageMarks, PageNumberFormat,
    PageNumberMark, Point, Quad, Rect, Restrictions, Rgb, Rotation, SanitizeOptions, Shape,
    SourceId, StampImageId, StampName, SymbolKind, TextAlign, TextBoxModelId, TextBoxStyle,
    TextMarkKind, Watermark, WatermarkContent, WatermarkPages, WatermarkPlace,
};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{
    ExistingFieldSignature, FieldWidget, NewSignature, PageNumberParts, PreparedFieldValue,
    PreparedXfdfAnnotation, SignatureTarget, SigningTime, VisibleSignature, WorkerEdit,
    WorkerPageMarks,
};
use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;
use pdf_worker::engine::{
    PdfDocument, prepare_signature, sample_stamp_png, sample_text_box_model, write_identifier,
};

/// Fixed header length used to pick actions and parameters.
const HEADER_LEN: usize = 32;

fn cached_stamp_png() -> &'static [u8] {
    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(sample_stamp_png)
}

fn cached_text_box_model() -> &'static Option<ipc_contract::worker::TextBoxModel> {
    static MODEL: OnceLock<Option<ipc_contract::worker::TextBoxModel>> = OnceLock::new();
    MODEL.get_or_init(|| sample_text_box_model("Fuzz TextBox"))
}

fn sample_shape_rect(u: &mut Unstructured) -> Rect {
    match u.int_in_range(0..=4).unwrap_or(0) {
        0 => Rect {
            x0: 50.0,
            y0: 50.0,
            x1: 200.0,
            y1: 150.0,
        },
        1 => Rect {
            x0: 60.0,
            y0: 60.0,
            x1: 180.0,
            y1: 180.0,
        },
        2 => Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 100.0,
        },
        3 => Rect {
            x0: 100.0,
            y0: 100.0,
            x1: 50.0,
            y1: 50.0,
        },
        _ => Rect {
            x0: 100.0,
            y0: 100.0,
            x1: 100.0,
            y1: 100.0,
        },
    }
}

fn sample_line_ends(u: &mut Unstructured) -> (Point, Point) {
    match u.int_in_range(0..=4).unwrap_or(0) {
        0 => (Point { x: 72.0, y: 72.0 }, Point { x: 288.0, y: 144.0 }),
        1 => (Point { x: 100.0, y: 200.0 }, Point { x: 300.0, y: 200.0 }),
        2 => (Point { x: 0.0, y: 0.0 }, Point { x: 150.0, y: 150.0 }),
        3 => (Point { x: 100.0, y: 100.0 }, Point { x: 100.0, y: 100.0 }),
        _ => (Point { x: 0.0, y: 0.0 }, Point { x: 0.0, y: 0.0 }),
    }
}

fn sample_shape_vertices(u: &mut Unstructured) -> Vec<Point> {
    match u.int_in_range(0..=3).unwrap_or(0) {
        0 => vec![
            Point { x: 80.0, y: 80.0 },
            Point { x: 180.0, y: 80.0 },
            Point { x: 130.0, y: 160.0 },
        ],
        1 => vec![
            Point { x: 50.0, y: 50.0 },
            Point { x: 150.0, y: 50.0 },
            Point { x: 150.0, y: 150.0 },
            Point { x: 50.0, y: 150.0 },
        ],
        2 => vec![Point { x: 100.0, y: 100.0 }, Point { x: 200.0, y: 200.0 }],
        _ => vec![Point { x: 72.0, y: 72.0 }, Point { x: 72.0, y: 72.0 }],
    }
}

fn sample_callout_line(u: &mut Unstructured) -> CalloutLine {
    let arrow = u.int_in_range(0..=1).unwrap_or(0) == 1;
    let points = match u.int_in_range(0..=2).unwrap_or(0) {
        0 => vec![
            Point { x: 40.0, y: 150.0 },
            Point { x: 80.0, y: 150.0 },
            Point { x: 100.0, y: 150.0 },
        ],
        1 => vec![Point { x: 40.0, y: 120.0 }, Point { x: 100.0, y: 150.0 }],
        _ => vec![Point { x: 40.0, y: 120.0 }, Point { x: 40.0, y: 120.0 }],
    };
    CalloutLine { points, arrow }
}

fn sample_ink_color(u: &mut Unstructured) -> InkColor {
    match u.int_in_range(0..=3).unwrap_or(0) {
        0 => InkColor::Black,
        1 => InkColor::Red,
        2 => InkColor::Blue,
        _ => InkColor::Green,
    }
}

fn sample_ink_width(u: &mut Unstructured) -> InkWidth {
    match u.int_in_range(0..=2).unwrap_or(0) {
        0 => InkWidth::Thin,
        1 => InkWidth::Medium,
        _ => InkWidth::Thick,
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() < HEADER_LEN {
        return;
    }
    let (header, pdf_bytes) = data.split_at(HEADER_LEN);
    if pdf_bytes.is_empty() || pdf_bytes.len() > 1_048_576 {
        return;
    }

    let Ok(mut document) = PdfDocument::open(pdf_bytes, None) else {
        return;
    };
    let Ok(page_count) = document.page_count() else {
        return;
    };
    if page_count == 0 || page_count > 100 {
        return;
    }

    let mut u = Unstructured::new(header);
    let secondary = u.int_in_range(0..=10).unwrap_or(0);
    let num_edits = u.int_in_range(1..=4).unwrap_or(1);

    let stamp_png = cached_stamp_png();
    let text_box_model = cached_text_box_model();

    let mut applied_edits = Vec::new();

    for _ in 0..num_edits {
        let kind = u.int_in_range(0..=52).unwrap_or(0);
        let p = (u.int_in_range(0..=255).unwrap_or(0) as u32) % page_count;

        let edit = match kind {
            0 => {
                let by = match u.int_in_range(0..=2).unwrap_or(0) {
                    0 => Rotation::Cw90,
                    1 => Rotation::Cw180,
                    _ => Rotation::Cw270,
                };
                Edit::RotatePages { pages: vec![p], by }
            }
            1 => {
                if page_count > 1 {
                    Edit::DeletePages { pages: vec![p] }
                } else {
                    Edit::RotatePages {
                        pages: vec![0],
                        by: Rotation::Cw90,
                    }
                }
            }
            2 => {
                let before = (u.int_in_range(0..=255).unwrap_or(0) as u32) % (page_count + 1);
                Edit::MovePages {
                    pages: vec![p],
                    before,
                }
            }
            3 => {
                let at = (u.int_in_range(0..=255).unwrap_or(0) as u32) % (page_count + 1);
                Edit::InsertBlankPage { at, like: p }
            }
            4 => {
                let at = (u.int_in_range(0..=255).unwrap_or(0) as u32) % (page_count + 1);
                Edit::InsertPages {
                    at,
                    source: SourceId(1),
                }
            }
            5 => {
                let mark_kind = match u.int_in_range(0..=3).unwrap_or(0) {
                    0 => TextMarkKind::Highlight,
                    1 => TextMarkKind::Underline,
                    2 => TextMarkKind::StrikeOut,
                    _ => TextMarkKind::Squiggly,
                };
                let color = match u.int_in_range(0..=3).unwrap_or(0) {
                    0 => HighlightColor::Yellow,
                    1 => HighlightColor::Green,
                    2 => HighlightColor::Blue,
                    _ => HighlightColor::Pink,
                };
                let mark = HighlightMark {
                    page: p,
                    quads: vec![Quad {
                        ul: Point { x: 72.0, y: 72.0 },
                        ur: Point { x: 200.0, y: 72.0 },
                        ll: Point { x: 72.0, y: 84.0 },
                        lr: Point { x: 200.0, y: 84.0 },
                    }],
                };
                Edit::AddHighlight {
                    mark_kind,
                    marks: vec![mark],
                    color,
                    author: None,
                }
            }
            6 => Edit::AddNote {
                page: p,
                at: Point { x: 72.0, y: 72.0 },
                text: "Fuzz note".to_string(),
                author: None,
            },
            7 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::DeleteAnnotation {
                    page: p,
                    annotation: AnnotationId(id),
                }
            }
            8 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                let color = match u.int_in_range(0..=3).unwrap_or(0) {
                    0 => HighlightColor::Yellow,
                    1 => HighlightColor::Green,
                    2 => HighlightColor::Blue,
                    _ => HighlightColor::Pink,
                };
                Edit::SetHighlightColor {
                    page: p,
                    annotation: AnnotationId(id),
                    color,
                }
            }
            9 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::SetNoteText {
                    page: p,
                    annotation: AnnotationId(id),
                    text: "Edited note".to_string(),
                }
            }
            10 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::SetFieldValue {
                    page: p,
                    field: FieldId(id),
                    value: "Value".to_string(),
                }
            }
            11 => Edit::FlattenForm,
            12 => Edit::AddRedaction {
                page: p,
                rect: Rect {
                    x0: 50.0,
                    y0: 50.0,
                    x1: 150.0,
                    y1: 100.0,
                },
            },
            13 => Edit::AddRedactionGroup {
                page: p,
                rects: vec![Rect {
                    x0: 50.0,
                    y0: 50.0,
                    x1: 150.0,
                    y1: 100.0,
                }],
            },
            14 => Edit::ApplyRedactions,
            15 => {
                let color = match u.int_in_range(0..=3).unwrap_or(0) {
                    0 => InkColor::Black,
                    1 => InkColor::Red,
                    2 => InkColor::Blue,
                    _ => InkColor::Green,
                };
                let width = match u.int_in_range(0..=2).unwrap_or(0) {
                    0 => InkWidth::Thin,
                    1 => InkWidth::Medium,
                    _ => InkWidth::Thick,
                };
                Edit::AddInk {
                    page: p,
                    strokes: vec![vec![
                        Point { x: 100.0, y: 100.0 },
                        Point { x: 150.0, y: 150.0 },
                    ]],
                    color,
                    width,
                    author: None,
                }
            }
            16 => {
                let stamp = match u.int_in_range(0..=7).unwrap_or(0) {
                    0 => StampName::Approved,
                    1 => StampName::NotApproved,
                    2 => StampName::Draft,
                    3 => StampName::Final,
                    4 => StampName::Confidential,
                    5 => StampName::ForComment,
                    6 => StampName::AsIs,
                    _ => StampName::TopSecret,
                };
                Edit::AddStamp {
                    page: p,
                    rect: Rect {
                        x0: 100.0,
                        y0: 100.0,
                        x1: 200.0,
                        y1: 150.0,
                    },
                    stamp,
                    author: None,
                }
            }
            17 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::SetAnnotationRect {
                    page: p,
                    annotation: AnnotationId(id),
                    rect: Rect {
                        x0: 50.0,
                        y0: 50.0,
                        x1: 150.0,
                        y1: 100.0,
                    },
                }
            }
            18 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                let deg = [0.0, 90.0, 180.0, 270.0][(u.int_in_range(0..=3).unwrap_or(0)) as usize];
                Edit::SetPictureAngle {
                    page: p,
                    annotation: AnnotationId(id),
                    degrees: deg,
                }
            }
            19 => Edit::AddImageStamp {
                page: p,
                rect: Rect {
                    x0: 100.0,
                    y0: 100.0,
                    x1: 200.0,
                    y1: 150.0,
                },
                image: StampImageId(1),
                author: None,
            },
            20 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                let style = TextBoxStyle {
                    size: 14.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    align: TextAlign::Left,
                };
                let rect = if u.int_in_range(0..=1).unwrap_or(0) == 1 {
                    Some(sample_shape_rect(&mut u))
                } else {
                    None
                };
                Edit::SetTextBox {
                    page: p,
                    annotation: AnnotationId(id),
                    model: Some(TextBoxModelId(1)),
                    style,
                    rect,
                }
            }
            21 => {
                let style = TextBoxStyle {
                    size: 14.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    align: TextAlign::Left,
                };
                let callout = if u.int_in_range(0..=1).unwrap_or(0) == 1 {
                    Some(sample_callout_line(&mut u))
                } else {
                    None
                };
                Edit::AddTextBox {
                    page: p,
                    rect: Rect {
                        x0: 100.0,
                        y0: 100.0,
                        x1: 300.0,
                        y1: 200.0,
                    },
                    model: TextBoxModelId(1),
                    style,
                    callout,
                    author: None,
                }
            }
            22 => Edit::AddBookmark {
                parent: None,
                index: 0,
                title: "Bookmark".to_string(),
                page: p,
            },
            23 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::RenameBookmark {
                    id: BookmarkId(id),
                    title: "Renamed".to_string(),
                }
            }
            24 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::DeleteBookmark { id: BookmarkId(id) }
            }
            25 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::MoveBookmark {
                    id: BookmarkId(id),
                    parent: None,
                    index: 0,
                }
            }
            26 => {
                let color = sample_ink_color(&mut u);
                let width = sample_ink_width(&mut u);
                let cloudy = u.int_in_range(0..=1).unwrap_or(0) == 1;
                let shape = match u.int_in_range(0..=5).unwrap_or(0) {
                    0 => Shape::Rectangle {
                        rect: sample_shape_rect(&mut u),
                        cloudy,
                    },
                    1 => Shape::Ellipse {
                        rect: sample_shape_rect(&mut u),
                    },
                    2 => {
                        let (from, to) = sample_line_ends(&mut u);
                        Shape::Line {
                            from,
                            to,
                            arrow: false,
                        }
                    }
                    3 => {
                        let (from, to) = sample_line_ends(&mut u);
                        Shape::Line {
                            from,
                            to,
                            arrow: true,
                        }
                    }
                    4 => Shape::Polygon {
                        vertices: sample_shape_vertices(&mut u),
                        cloudy,
                    },
                    _ => Shape::PolyLine {
                        vertices: sample_shape_vertices(&mut u),
                    },
                };
                Edit::AddShape {
                    page: p,
                    shape,
                    color,
                    width,
                    author: None,
                }
            }
            27 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                let (from, to) = sample_line_ends(&mut u);
                Edit::SetLineEnds {
                    page: p,
                    annotation: AnnotationId(id),
                    from,
                    to,
                }
            }
            28 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                let color = sample_ink_color(&mut u);
                let width = sample_ink_width(&mut u);
                Edit::SetShapeStyle {
                    page: p,
                    annotation: AnnotationId(id),
                    color,
                    width,
                }
            }
            29 => {
                let top = u.int_in_range(0..=400).unwrap_or(0) as f32;
                let right = u.int_in_range(0..=400).unwrap_or(0) as f32;
                let bottom = u.int_in_range(0..=400).unwrap_or(0) as f32;
                let left = u.int_in_range(0..=400).unwrap_or(0) as f32;
                Edit::CropPages {
                    pages: vec![p],
                    margins: CropMargins {
                        top,
                        right,
                        bottom,
                        left,
                    },
                }
            }
            30 => {
                let opacity = u.int_in_range(1..=100).unwrap_or(50);
                let diagonal = u.int_in_range(0..=1).unwrap_or(0) == 1;
                let place = match u.int_in_range(0..=2).unwrap_or(0) {
                    0 => WatermarkPlace::Center,
                    1 => WatermarkPlace::Top,
                    _ => WatermarkPlace::Bottom,
                };
                let content_kind = u.int_in_range(0..=1).unwrap_or(0);
                let (content, image) = if content_kind == 0 {
                    (
                        WatermarkContent::Text {
                            text: "FUZZ WATERMARK".to_string(),
                            size: 36.0,
                            color: Rgb { r: 255, g: 0, b: 0 },
                        },
                        None,
                    )
                } else {
                    (
                        WatermarkContent::Picture { width_pt: 120.0 },
                        Some(StampImageId(0)),
                    )
                };
                Edit::AddWatermark {
                    pages: vec![p],
                    watermark: Watermark {
                        content,
                        opacity,
                        diagonal,
                        place,
                        pages: WatermarkPages::All,
                    },
                    image,
                }
            }
            31 => {
                let first = p;
                let count = (u.int_in_range(1..=5).unwrap_or(1) as u32).min(page_count - first);
                let from = u.int_in_range(0..=2).unwrap_or(0) as u32;
                let to = from + (u.int_in_range(0..=2).unwrap_or(0) as u32);
                Edit::ReplacePages {
                    first,
                    count: count.max(1),
                    source: SourceId(1),
                    from,
                    to,
                }
            }
            32 => {
                let target = match u.int_in_range(0..=1).unwrap_or(0) {
                    0 => NewLinkTarget::Page {
                        page: (u.int_in_range(0..=255).unwrap_or(0) as u32) % page_count,
                    },
                    _ => NewLinkTarget::Uri {
                        uri: "https://example.com/fuzz".to_string(),
                    },
                };
                Edit::AddLink {
                    page: p,
                    rect: Rect {
                        x0: 72.0,
                        y0: 72.0,
                        x1: 200.0,
                        y1: 100.0,
                    },
                    target,
                }
            }
            33 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                let target = match u.int_in_range(0..=1).unwrap_or(0) {
                    0 => NewLinkTarget::Page {
                        page: (u.int_in_range(0..=255).unwrap_or(0) as u32) % page_count,
                    },
                    _ => NewLinkTarget::Uri {
                        uri: "https://example.com/retarget".to_string(),
                    },
                };
                Edit::SetLinkTarget {
                    link: LinkId {
                        page_index: p,
                        index: id,
                    },
                    target,
                }
            }
            34 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::SetShapeVertices {
                    page: p,
                    annotation: AnnotationId(id),
                    vertices: sample_shape_vertices(&mut u),
                }
            }
            35 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::SetShapeCloudy {
                    page: p,
                    annotation: AnnotationId(id),
                    cloudy: u.int_in_range(0..=1).unwrap_or(0) == 1,
                }
            }
            36 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                Edit::DeleteLink {
                    link: LinkId {
                        page_index: p,
                        index: id,
                    },
                }
            }
            37 => {
                let id = u.int_in_range(0..=10).unwrap_or(0);
                let callout = if u.int_in_range(0..=1).unwrap_or(0) == 1 {
                    Some(sample_callout_line(&mut u))
                } else {
                    None
                };
                Edit::SetTextBoxCallout {
                    page: p,
                    annotation: AnnotationId(id),
                    callout,
                }
            }
            38 => {
                let word = u.int_in_range(0..=10).unwrap_or(0) as u32;
                let expected = match u.int_in_range(0..=2).unwrap_or(0) {
                    0 => "Hel1o".to_owned(),
                    1 => "W0rld".to_owned(),
                    _ => format!("w{}", u.int_in_range(0..=99).unwrap_or(0)),
                };
                let text = format!("fix{}", u.int_in_range(0..=999).unwrap_or(0));
                Edit::CorrectRecognisedText {
                    page: p,
                    word,
                    expected,
                    text,
                }
            }
            39 => {
                // Edit text (B7-13, #750): a line the page lists, so that the edit gets past the
                // check of what the line says; listing a fuzzed page is fuzzed with it.
                let listed = match document.editable_lines(p) {
                    Ok(EditableLinesPage::Usable { lines, .. }) => lines,
                    _ => Vec::new(),
                };
                let pick = u.int_in_range(0..=20).unwrap_or(0);
                let (line, expected) = listed
                    .get(pick % listed.len().max(1))
                    .map_or((pick as u32, "Hello World".to_owned()), |line| {
                        (line.id, line.text.clone())
                    });
                // The sample model sets only its own words.
                let with_model = u.int_in_range(0..=1).unwrap_or(0) == 1;
                let text = if with_model {
                    "Fuzz TextBox".to_owned()
                } else {
                    format!("edit {}", u.int_in_range(0..=999).unwrap_or(0))
                };
                Edit::EditTextLine {
                    page: p,
                    line,
                    expected,
                    text,
                    model: with_model.then_some(TextBoxModelId(1)),
                    ocr_lines: None,
                }
            }
            40 => {
                let id = u.int_in_range(1..=10).unwrap_or(1);
                Edit::AddReply {
                    page: p,
                    in_reply_to: AnnotationId(id),
                    text: "Fuzz reply".to_string(),
                    author: None,
                }
            }
            41 => Edit::ResetForm,
            42 => {
                let symbol = match u.int_in_range(0..=2).unwrap_or(0) {
                    0 => SymbolKind::Check,
                    1 => SymbolKind::Cross,
                    _ => SymbolKind::Dot,
                };
                let color = sample_ink_color(&mut u);
                Edit::AddSymbol {
                    page: p,
                    rect: Rect {
                        x0: 100.0,
                        y0: 100.0,
                        x1: 116.0,
                        y1: 116.0,
                    },
                    symbol,
                    color,
                    author: None,
                }
            }
            43 => Edit::ImportAnnotations {
                import: AnnotationImportId(1),
            },
            44 => {
                let field_kind = match u.int_in_range(0..=5).unwrap_or(0) {
                    0 => NewFieldKind::Text,
                    1 => NewFieldKind::Checkbox,
                    2 => NewFieldKind::Radio,
                    3 => NewFieldKind::Combo,
                    4 => NewFieldKind::List,
                    _ => NewFieldKind::Signature,
                };
                let font = match u.int_in_range(0..=2).unwrap_or(0) {
                    0 => FieldFont::Helvetica,
                    1 => FieldFont::Times,
                    _ => FieldFont::Courier,
                };
                let border_style = match u.int_in_range(0..=4).unwrap_or(0) {
                    0 => FieldBorderStyle::Solid,
                    1 => FieldBorderStyle::Dashed,
                    2 => FieldBorderStyle::Beveled,
                    3 => FieldBorderStyle::Inset,
                    _ => FieldBorderStyle::Underline,
                };
                let name = match u.int_in_range(0..=3).unwrap_or(0) {
                    0 => None,
                    1 => Some(format!("FuzzField{}", u.int_in_range(0..=9).unwrap_or(0))),
                    2 => Some("中文欄位".to_owned()),
                    _ => Some("bad.name".to_owned()),
                };
                let mut props = NewFieldProperties {
                    name,
                    tooltip: Some("Fuzz tooltip 提示".to_owned()),
                    border_color: Some(Rgb { r: 0, g: 0, b: 0 }),
                    background_color: Some(Rgb {
                        r: 245,
                        g: 245,
                        b: 245,
                    }),
                    border_width: u.int_in_range(0..=4).unwrap_or(1) as f32,
                    border_style,
                    font,
                    font_size: if u.int_in_range(0..=1).unwrap_or(0) == 0 {
                        12.0
                    } else {
                        0.0
                    },
                    ..NewFieldProperties::default()
                };
                match field_kind {
                    NewFieldKind::Text => {
                        props.default_value = Some("王小明 Test".to_owned());
                        let mode = u.int_in_range(0..=2).unwrap_or(0);
                        if mode == 1 {
                            props.multiline = true;
                        } else if mode == 2 {
                            props.max_len = Some(12);
                            props.comb = true;
                        }
                    }
                    NewFieldKind::Checkbox => {
                        props.export_value = Some("Agree".to_owned());
                        props.checked = u.int_in_range(0..=1).unwrap_or(0) == 1;
                    }
                    NewFieldKind::Radio => {
                        let listed = document.page_fields(p).unwrap_or_default();
                        if u.int_in_range(0..=1).unwrap_or(0) == 1
                            && let Some(radio) = listed.iter().find(|f| f.kind == FieldKind::Radio)
                        {
                            props.name = None;
                            props.radio_group = Some(radio.group);
                        }
                        props.export_value =
                            Some(format!("Opt{}", u.int_in_range(1..=5).unwrap_or(1)));
                        props.checked = u.int_in_range(0..=1).unwrap_or(0) == 1;
                    }
                    NewFieldKind::Combo | NewFieldKind::List => {
                        props.options = vec![
                            FieldOption {
                                value: "a".to_owned(),
                                label: "選項 A".to_owned(),
                            },
                            FieldOption {
                                value: "b".to_owned(),
                                label: "選項 B".to_owned(),
                            },
                        ];
                        props.default_value = Some("a".to_owned());
                        if field_kind == NewFieldKind::Combo {
                            props.editable = u.int_in_range(0..=1).unwrap_or(0) == 1;
                        }
                    }
                    NewFieldKind::Signature => {}
                }
                Edit::AddField {
                    page: p,
                    field_kind,
                    rect: sample_shape_rect(&mut u),
                    properties: props,
                }
            }
            45 => {
                let listed = document.page_fields(p).unwrap_or_default();
                let pick = u.int_in_range(0..=10).unwrap_or(0) as usize;
                let target = listed
                    .get(pick % listed.len().max(1))
                    .map_or(FieldId(pick as u32 + 1), |f| f.id);
                let mut patch = FieldPropertiesPatch::default();
                match u.int_in_range(0..=4).unwrap_or(0) {
                    0 => {
                        patch.tooltip = Some("Updated 提示".to_owned());
                        patch.border_color = Some(FieldColor::Rgb(Rgb {
                            r: 20,
                            g: 40,
                            b: 180,
                        }));
                    }
                    1 => {
                        patch.name = Some(format!("Renamed{}", u.int_in_range(0..=9).unwrap_or(0)));
                        patch.read_only = Some(u.int_in_range(0..=1).unwrap_or(0) == 1);
                    }
                    2 => {
                        patch.default_value = Some("New value".to_owned());
                        patch.max_len = Some(FieldMaxLen::Limit(32));
                    }
                    3 => {
                        patch.background_color = Some(FieldColor::Transparent);
                        patch.border_width = Some(2.0);
                        patch.border_style = Some(FieldBorderStyle::Dashed);
                    }
                    _ => {
                        patch.checked = Some(u.int_in_range(0..=1).unwrap_or(0) == 1);
                    }
                }
                Edit::UpdateField {
                    field: target,
                    properties: patch,
                }
            }
            46 => {
                let listed = document.page_fields(p).unwrap_or_default();
                let pick = u.int_in_range(0..=10).unwrap_or(0) as usize;
                let target = listed
                    .get(pick % listed.len().max(1))
                    .map_or(FieldId(pick as u32 + 1), |f| f.id);
                Edit::MoveField {
                    field: target,
                    rect: sample_shape_rect(&mut u),
                }
            }
            47 => {
                let listed = document.page_fields(p).unwrap_or_default();
                let pick = u.int_in_range(0..=10).unwrap_or(0) as usize;
                let target = listed
                    .get(pick % listed.len().max(1))
                    .map_or(FieldId(pick as u32 + 1), |f| f.id);
                Edit::DeleteField { field: target }
            }
            48 => Edit::ImportFormData {
                import: FormDataImportId(1),
            },
            50 => {
                // What the page suggests, as the app sends it back; else two made-up fields.
                let detected = match document.detect_form_fields(p) {
                    Ok(FieldDetection::Found(fields)) if !fields.is_empty() => fields
                        .into_iter()
                        .map(|field| (field.kind, field.rect, field.name))
                        .collect(),
                    _ => vec![
                        (
                            NewFieldKind::Text,
                            sample_shape_rect(&mut u),
                            "姓名".to_owned(),
                        ),
                        (
                            NewFieldKind::Checkbox,
                            sample_shape_rect(&mut u),
                            format!("FuzzField{}", u.int_in_range(0..=9).unwrap_or(0)),
                        ),
                    ],
                };
                let fields = detected
                    .into_iter()
                    .map(|(field_kind, rect, name)| NewField {
                        field_kind,
                        rect,
                        properties: NewFieldProperties {
                            name: Some(name),
                            tooltip: Some("Fuzz tooltip 提示".to_owned()),
                            ..NewFieldProperties::default()
                        },
                    })
                    .collect();
                Edit::AddFields { page: p, fields }
            }
            49 => Edit::AddAttachment {
                file: AttachmentFileId(1),
            },
            51 => {
                // One the document has, when it has any: what is attached twice, in a damaged name
                // tree or on a page is the document's.
                let listed = document.list_attachments();
                let pick = u.int_in_range(0..=255).unwrap_or(0) as usize;
                let attachment = match listed.len() {
                    0 => AttachmentId(1),
                    count => listed[pick % count].id,
                };
                Edit::DeleteAttachment { attachment }
            }
            _ => {
                let mut ids: Vec<FieldId> = document
                    .page_fields(p)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|f| f.id)
                    .collect();
                if ids.is_empty() {
                    ids.push(FieldId(u.int_in_range(1..=10).unwrap_or(1)));
                } else {
                    ids.reverse();
                }
                Edit::SetTabOrder {
                    page: p,
                    fields: ids,
                }
            }
        };

        if edit.validate().is_err() {
            continue;
        }

        let w_edit = match WorkerEdit::of(
            &edit,
            |_source_id| Some((pdf_bytes.to_vec(), vec![])),
            |_image_id| Some(stamp_png.to_vec()),
            |_model_id| text_box_model.clone(),
            |_import_id| {
                let mut items = vec![
                    PreparedXfdfAnnotation::Note {
                        page: p,
                        at: Point { x: 72.0, y: 72.0 },
                        text: "Fuzz import".to_string(),
                    },
                    PreparedXfdfAnnotation::Highlight {
                        mark_kind: TextMarkKind::Highlight,
                        page: p,
                        quads: vec![Quad {
                            ul: Point { x: 72.0, y: 72.0 },
                            ur: Point { x: 200.0, y: 72.0 },
                            ll: Point { x: 72.0, y: 84.0 },
                            lr: Point { x: 200.0, y: 84.0 },
                        }],
                        color: HighlightColor::Yellow,
                    },
                ];
                if let Some(model) = text_box_model.clone() {
                    items.push(PreparedXfdfAnnotation::TextBox {
                        page: p,
                        rect: Rect {
                            x0: 72.0,
                            y0: 120.0,
                            x1: 240.0,
                            y1: 160.0,
                        },
                        model,
                        style: TextBoxStyle {
                            size: 14.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                    });
                }
                Some(items)
            },
            |_import_id| {
                let listed = document.page_fields(p).unwrap_or_default();
                Some(
                    listed
                        .into_iter()
                        .take(16)
                        .map(|field| PreparedFieldValue {
                            value: field.on_value.unwrap_or_else(|| "Fuzz import".to_owned()),
                            widgets: vec![FieldWidget {
                                page: p,
                                field: field.id,
                            }],
                        })
                        .collect(),
                )
            },
            |_file_id| Some(("fuzz 附件.bin".to_owned(), stamp_png.to_vec())),
        ) {
            Ok(w) => w,
            Err(_) => continue,
        };

        let _ = pdf_worker::serve::apply(&mut document, &w_edit);
        applied_edits.push(w_edit);
    }

    // Save and re-open to render
    let mut saved = Vec::new();
    if document.save_checked(&mut saved).is_ok() {
        if let Ok(again) = PdfDocument::from_bytes(&saved) {
            let _ = again.render(0, 0.1, 0);
        }
    }

    // Execute selected secondary action
    match secondary {
        0 => {
            let pages_to_save: Vec<u32> = (0..page_count.min(2)).collect();
            let _ = document.pages_copy(&pages_to_save, &mut sink());
        }
        1 => {
            if let Ok(mut reverted) = PdfDocument::open(pdf_bytes, None) {
                for edit in &applied_edits {
                    let _ = pdf_worker::serve::apply(&mut reverted, edit);
                }
                // The same document takes its place, as when a signed one is saved again.
                let _ = reverted.take_view(&mut document);
                let _ = reverted.save_checked(&mut sink());
            }
        }
        2 => {
            let id = [0x42u8; 16];
            let _ = document.privacy_copy(&id, &mut sink());
        }
        3 => {
            let id = [0x43u8; 16];
            let _ = document.sanitized_copy(&id, SanitizeOptions::default(), &mut sink());
        }
        4 => {
            let restrictions = Restrictions::default();
            let _ = document.encrypted_copy(Some("user"), "owner", restrictions, &mut sink());
        }
        5 => {
            let watermark = Watermark {
                content: WatermarkContent::Text {
                    text: "CONFIDENTIAL".to_string(),
                    size: 36.0,
                    color: Rgb {
                        r: 128,
                        g: 128,
                        b: 128,
                    },
                },
                opacity: 50,
                diagonal: true,
                place: WatermarkPlace::Center,
                pages: WatermarkPages::All,
            };
            let _ = document.watermark_copy(&watermark, None, &mut sink());
        }
        6 => {
            let marks = PageMarks {
                page_number: Some(PageNumberMark {
                    format: PageNumberFormat::PageOfTotal,
                    start: 1,
                    position: PageMarkPosition::BottomCenter,
                }),
                bates: None,
                header_footer: None,
                font_size: 10.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                margin_pt: 36.0,
                pages: PageMarkPages::All,
            };
            let worker_marks = WorkerPageMarks::from_page_marks(
                marks,
                PageNumberParts {
                    page_before: "Page ",
                    page_after: "",
                    total_before: "Page ",
                    total_middle: " of ",
                    total_after: "",
                },
            );
            let _ = document.page_marks_copy(&worker_marks, &mut sink());
        }
        7 => {
            let id = [0x44u8; 16];
            let _ = write_identifier(pdf_bytes, None, Some(&id), &mut sink());
        }
        8 => {
            let picture = (header[1] & 1 == 1).then(|| stamp_png.to_vec());
            let target = match header[2] % 3 {
                0 => SignatureTarget::Corner(VisibleSignature {
                    page_index: 0,
                    corner: PageCorner::BottomRight,
                    lines: vec!["Digitally signed".to_string()],
                    picture,
                }),
                1 => {
                    let field = document
                        .empty_signature_fields()
                        .ok()
                        .and_then(|fields| fields.first().map(|f| f.field))
                        .unwrap_or(u32::from(header[3]).max(1));
                    SignatureTarget::ExistingField(ExistingFieldSignature {
                        field,
                        lines: vec!["Digitally signed".to_string()],
                        picture,
                    })
                }
                _ => SignatureTarget::Invisible,
            };
            let signature = NewSignature {
                signer: "Signer".to_string(),
                reason: Some("Fuzz".to_string()),
                time: SigningTime {
                    year: 2026,
                    month: 11,
                    day: 5,
                    hour: 12,
                    minute: 0,
                    second: 0,
                    utc_offset_minutes: 0,
                },
                target,
                certify: match (header[1] >> 1) & 3 {
                    1 => Some(Certification::NoChanges),
                    2 => Some(Certification::FillForms),
                    3 => Some(Certification::FillFormsAndAnnotate),
                    _ => None,
                },
            };
            let _ = prepare_signature(pdf_bytes, &signature, &mut sink());
        }
        9 => {
            let _ = document.decrypted_copy("owner", &mut sink());
        }
        _ => {
            if let Ok(source) = PdfDocument::prepare_source(pdf_bytes, None) {
                let _ = document.insert_pages(0, &source.bytes, &[]);
                let _ = document.save_checked(&mut sink());
            }
        }
    }
});
