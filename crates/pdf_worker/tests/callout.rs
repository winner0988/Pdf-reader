//! Integration tests for FreeText callout annotations (`/IT /FreeTextCallout`, B7-10, Issue #745).

#[allow(dead_code)]
mod common;

use ipc_contract::types::{
    AnnotationKind, AnnotationSummaryKind, CalloutLine, Point, Rect, Rgb, TextAlign, TextBoxStyle,
};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{ExportedAnnotationKind, ExportedLineEnding, InsertedTextBox};
use mupdf::pdf::PdfDocument as MuPdf;
use pdf_worker::engine::{PdfDocument, RenderedPage, TextBoxFont, prepare_text_box};

const BOX: Rect = Rect {
    x0: 260.0,
    y0: 140.0,
    x1: 420.0,
    y1: 190.0,
};

const BLUE: Rgb = Rgb {
    r: 26,
    g: 51,
    b: 153,
};

fn droid() -> &'static [u8] {
    mupdf_fonts_droid::find_by_name("Droid Sans Fallback", false, false)
        .expect("the bundled font")
        .data
}

fn font(bytes: &[u8]) -> TextBoxFont<'_> {
    TextBoxFont {
        bytes,
        face: 0,
        name: "Droid Sans Fallback",
    }
}

fn style() -> TextBoxStyle {
    TextBoxStyle {
        size: 16.0,
        color: BLUE,
        align: TextAlign::Left,
    }
}

fn blank() -> PdfDocument {
    PdfDocument::from_bytes(&common::one_page("")).expect("a page")
}

fn saved(doc: &mut PdfDocument) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save(&mut out).expect("save");
    out
}

fn render(bytes: &[u8]) -> RenderedPage {
    PdfDocument::from_bytes(bytes)
        .expect("open")
        .render(0, 1.0, 0)
        .expect("render")
}

fn blue_pixels(page: &RenderedPage, area: [usize; 4]) -> usize {
    let [x0, y0, x1, y1] = area;
    let mut count = 0;
    for y in y0..y1.min(page.height as usize) {
        for x in x0..x1.min(page.width as usize) {
            let at = (y * page.width as usize + x) * 4;
            let [r, g, b] = [page.rgba[at], page.rgba[at + 1], page.rgba[at + 2]].map(i32::from);
            if b > r + 40 && b > g + 20 {
                count += 1;
            }
        }
    }
    count
}

fn sample_callout_3pt() -> CalloutLine {
    CalloutLine {
        points: vec![
            Point { x: 100.0, y: 220.0 },
            Point { x: 220.0, y: 165.0 },
            Point { x: 260.0, y: 165.0 },
        ],
        arrow: true,
    }
}

#[test]
fn callout_saves_reopens_passes_qpdf_renders_leader_and_has_no_privacy_metadata() {
    let mut doc = blank();
    let model = prepare_text_box(&font(droid()), "圖說測試 Callout").expect("model");
    let callout = sample_callout_3pt();
    doc.place_text_box(0, BOX, &model, &style(), Some(&callout))
        .expect("place callout");

    let bytes1 = saved(&mut doc);
    common::check_qpdf_bytes(&bytes1);

    // Deterministic save (stripping trailer /ID if present).
    let mut doc_again = PdfDocument::from_bytes(&bytes1).expect("reopen");
    let bytes2 = saved(&mut doc_again);
    let stripped1 = common::without_trailer_id(&bytes1).unwrap_or_else(|_| bytes1.clone());
    let stripped2 = common::without_trailer_id(&bytes2).unwrap_or_else(|_| bytes2.clone());
    assert_eq!(
        stripped1, stripped2,
        "re-saving should be identical without /ID"
    );

    // Inspect raw PDF dictionary entries per ISO 32000-1 Table 174.
    let mupdf = MuPdf::from_bytes(&bytes1).expect("mupdf open");
    let page = mupdf.load_pdf_page(0).expect("page");
    let annot = page.annotations().next().expect("annot");
    let dict = annot.object();

    assert_eq!(
        dict.get_dict("Subtype")
            .unwrap()
            .unwrap()
            .as_name()
            .unwrap(),
        b"FreeText"
    );
    assert_eq!(
        dict.get_dict("IT").unwrap().unwrap().as_name().unwrap(),
        b"FreeTextCallout"
    );
    assert_eq!(
        dict.get_dict("LE").unwrap().unwrap().as_name().unwrap(),
        b"OpenArrow"
    );
    let cl = dict.get_dict("CL").unwrap().expect("/CL array");
    assert_eq!(
        cl.len().unwrap(),
        6,
        "3-point callout has 6 coordinates in /CL"
    );
    let rd = dict.get_dict("RD").unwrap().expect("/RD array");
    assert_eq!(rd.len().unwrap(), 4);
    for i in 0..4 {
        let v = rd.get_array(i).unwrap().unwrap().as_float().unwrap();
        assert!(v.is_finite() && v >= 0.0, "/RD[{i}] = {v}");
    }

    // Privacy: no /T, /M, /CreationDate, /NM.
    for forbidden in ["T", "M", "CreationDate", "NM"] {
        assert!(
            dict.get_dict(forbidden).unwrap().is_none(),
            "forbidden privacy key /{forbidden} must be absent"
        );
    }

    // Reopen through worker engine: box rect & callout points match, summary kind is Callout.
    let reopened = PdfDocument::from_bytes(&bytes1).expect("reopen worker");
    let annots = reopened.page_annotations(0).expect("page_annotations");
    assert_eq!(annots.len(), 1);
    assert_eq!(annots[0].kind, AnnotationKind::TextBox);
    assert!((annots[0].rect.x0 - BOX.x0).abs() < 0.1);
    assert!((annots[0].rect.y0 - BOX.y0).abs() < 0.1);
    assert!((annots[0].rect.x1 - BOX.x1).abs() < 0.1);
    assert!((annots[0].rect.y1 - BOX.y1).abs() < 0.1);
    let got = annots[0].callout.as_ref().expect("callout preserved");
    assert!(got.arrow);
    assert_eq!(got.points.len(), 3);
    assert!((got.points[0].x - 100.0).abs() < 0.1);
    assert!((got.points[0].y - 220.0).abs() < 0.1);
    assert!((got.points[1].x - 220.0).abs() < 0.1);
    assert!((got.points[1].y - 165.0).abs() < 0.1);

    let summary = reopened.annotation_summary().expect("summary");
    assert_eq!(summary.items.len(), 1);
    assert_eq!(summary.items[0].kind, AnnotationSummaryKind::Callout);
    assert!((summary.items[0].rect.x0 - BOX.x0).abs() < 0.1);
    assert!((summary.items[0].rect.y0 - BOX.y0).abs() < 0.1);

    // Rendering check: blue pixels exist both inside the text box and along the leader line outside it.
    let rendered = render(&bytes1);
    let box_blue = blue_pixels(&rendered, [260, 140, 420, 190]);
    let leader_blue = blue_pixels(&rendered, [90, 155, 255, 235]);
    assert!(box_blue > 50, "text box pixels should be drawn: {box_blue}");
    assert!(
        leader_blue > 30,
        "callout leader and arrow pixels should be drawn: {leader_blue}"
    );
}

#[test]
fn callout_supports_dragging_endpoints_moving_editing_text_and_removing_leader() {
    let mut doc = blank();
    let model = prepare_text_box(&font(droid()), "First text").expect("model");
    doc.place_text_box(0, BOX, &model, &style(), Some(&sample_callout_3pt()))
        .expect("place");
    let id = doc.page_annotations(0).expect("list")[0].id;

    // 1. Update callout to 2-point without arrow.
    let straight = CalloutLine {
        points: vec![Point { x: 120.0, y: 165.0 }, Point { x: 260.0, y: 165.0 }],
        arrow: false,
    };
    doc.set_text_box_callout(0, id, Some(&straight))
        .expect("update callout");
    let bytes = saved(&mut doc);
    let mupdf = MuPdf::from_bytes(&bytes).expect("open");
    let dict = mupdf
        .load_pdf_page(0)
        .unwrap()
        .annotations()
        .next()
        .unwrap()
        .object();
    assert_eq!(dict.get_dict("CL").unwrap().unwrap().len().unwrap(), 4);
    assert_eq!(
        dict.get_dict("LE").unwrap().unwrap().as_name().unwrap(),
        b"None"
    );

    // 2. Move the entire callout (+30, +20): box and leader points both shift.
    let moved_box = Rect {
        x0: BOX.x0 + 30.0,
        y0: BOX.y0 + 20.0,
        x1: BOX.x1 + 30.0,
        y1: BOX.y1 + 20.0,
    };
    doc.set_annotation_rect(0, id, moved_box).expect("move");
    let annots = doc.page_annotations(0).expect("list");
    let moved_callout = annots[0].callout.as_ref().expect("callout still present");
    assert!((moved_callout.points[0].x - 150.0).abs() < 0.2);
    assert!((moved_callout.points[0].y - 185.0).abs() < 0.2);

    // 3. Edit text: callout stays attached.
    let updated_model = prepare_text_box(&font(droid()), "Updated words").expect("model 2");
    doc.set_text_box(0, id, Some(&updated_model), &style(), None)
        .expect("set text");
    let annots = doc.page_annotations(0).expect("list");
    assert!(annots[0].callout.is_some());
    assert_eq!(annots[0].text.as_deref(), Some("Updated words"));

    // 4. Remove callout: reverts to plain FreeTextTypeWriter without /CL, /LE, /RD.
    doc.set_text_box_callout(0, id, None)
        .expect("remove callout");
    let bytes_plain = saved(&mut doc);
    common::check_qpdf_bytes(&bytes_plain);
    let mupdf_plain = MuPdf::from_bytes(&bytes_plain).expect("open");
    let dict_plain = mupdf_plain
        .load_pdf_page(0)
        .unwrap()
        .annotations()
        .next()
        .unwrap()
        .object();
    assert_eq!(
        dict_plain
            .get_dict("IT")
            .unwrap()
            .unwrap()
            .as_name()
            .unwrap(),
        b"FreeTextTypeWriter"
    );
    assert!(dict_plain.get_dict("CL").unwrap().is_none());
    assert!(dict_plain.get_dict("LE").unwrap().is_none());
    assert!(dict_plain.get_dict("RD").unwrap().is_none());

    let rendered_plain = render(&bytes_plain);
    assert_eq!(
        blue_pixels(&rendered_plain, [100, 150, 280, 220]),
        0,
        "leader line pixels should vanish after removing callout"
    );
}

#[test]
fn callout_rejects_invalid_points_and_keeps_foreign_callout_uneditable() {
    let bad_callouts = [
        // NaN
        CalloutLine {
            points: vec![
                Point {
                    x: f32::NAN,
                    y: 100.0,
                },
                Point { x: 260.0, y: 165.0 },
            ],
            arrow: true,
        },
        // 1e39 (infinity / out of range)
        CalloutLine {
            points: vec![
                Point {
                    x: 1e39_f64 as f32,
                    y: 100.0,
                },
                Point { x: 260.0, y: 165.0 },
            ],
            arrow: true,
        },
        // 1 point
        CalloutLine {
            points: vec![Point { x: 100.0, y: 100.0 }],
            arrow: true,
        },
        // 4 points
        CalloutLine {
            points: vec![
                Point { x: 100.0, y: 100.0 },
                Point { x: 150.0, y: 120.0 },
                Point { x: 200.0, y: 140.0 },
                Point { x: 260.0, y: 165.0 },
            ],
            arrow: true,
        },
        // Adjacent identical points
        CalloutLine {
            points: vec![
                Point { x: 200.0, y: 165.0 },
                Point { x: 200.0, y: 165.0 },
                Point { x: 260.0, y: 165.0 },
            ],
            arrow: true,
        },
    ];
    for bad in &bad_callouts {
        assert!(bad.validate().is_err(), "contract must reject {bad:?}");
    }

    // Worker also rejects out-of-page points and invalid callouts.
    let mut doc = blank();
    let model = prepare_text_box(&font(droid()), "Check").expect("model");
    let off_page = CalloutLine {
        points: vec![Point { x: -10.0, y: 100.0 }, Point { x: 260.0, y: 165.0 }],
        arrow: true,
    };
    assert!(
        doc.place_text_box(0, BOX, &model, &style(), Some(&off_page))
            .is_err()
    );
    let beyond_page = CalloutLine {
        points: vec![Point { x: 700.0, y: 100.0 }, Point { x: 260.0, y: 165.0 }],
        arrow: true,
    };
    assert!(
        doc.place_text_box(0, BOX, &model, &style(), Some(&beyond_page))
            .is_err()
    );

    // Foreign FreeTextCallout without PdfReaderTextBox must remain AnnotationKind::Other and uneditable.
    let foreign_pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [4 0 R] >>"
            .to_owned(),
        "<< /Type /Annot /Subtype /FreeText /Rect [100 500 350 650] /RD [120 40 0 0] \
         /IT /FreeTextCallout /CL [105 505 200 590 220 590] /LE /OpenArrow \
         /Contents (Foreign callout) /DA (/Helv 12 Tf 0 0 0 rg) /F 4 >>"
            .to_owned(),
    ]);
    let mut foreign = PdfDocument::from_bytes(&foreign_pdf).expect("open foreign");
    let annots = foreign.page_annotations(0).expect("list");
    assert_eq!(annots.len(), 1);
    assert_eq!(annots[0].kind, AnnotationKind::Other);
    assert!(annots[0].callout.is_none());
    assert!(foreign.set_text_box_callout(0, annots[0].id, None).is_err());
    assert!(
        foreign
            .set_text_box(0, annots[0].id, None, &style(), None)
            .is_err()
    );
    assert!(foreign.set_annotation_rect(0, annots[0].id, BOX).is_err());
}

#[test]
fn v1_private_entry_text_box_remains_readable_and_upgradable_to_callout() {
    let mut doc = blank();
    let model = prepare_text_box(&font(droid()), "Legacy v1").expect("model");
    doc.place_text_box(0, BOX, &model, &style(), None)
        .expect("place plain");
    let bytes = saved(&mut doc);

    // Patch /V to 1 explicitly (simulating a pre-1.2.0 PDF) and verify round-trip.
    let mupdf = MuPdf::from_bytes(&bytes).expect("open");
    {
        let page = mupdf.load_pdf_page(0).unwrap();
        let annot = page.annotations().next().unwrap();
        let mut entry = annot
            .object()
            .get_dict("PdfReaderTextBox")
            .unwrap()
            .unwrap();
        entry
            .dict_put("V", mupdf::pdf::PdfObject::new_int(1).unwrap())
            .unwrap();
    }
    let mut v1_bytes = Vec::new();
    mupdf.write_to(&mut v1_bytes).unwrap();

    let mut reopened = PdfDocument::from_bytes(&v1_bytes).expect("open v1");
    let annots = reopened.page_annotations(0).expect("list v1");
    assert_eq!(annots.len(), 1);
    assert_eq!(annots[0].kind, AnnotationKind::TextBox);
    assert!(annots[0].callout.is_none());

    reopened
        .set_text_box_callout(0, annots[0].id, Some(&sample_callout_3pt()))
        .expect("upgrade v1 text box to callout");
    let after = reopened.page_annotations(0).expect("after upgrade");
    assert!(after[0].callout.is_some());
}

#[test]
fn callout_survives_page_merge_and_exports_to_xfdf_and_works_on_rotated_page() {
    let mut src = blank();
    let model = prepare_text_box(&font(droid()), "Merged callout").expect("model");
    let callout = sample_callout_3pt();
    src.place_text_box(0, BOX, &model, &style(), Some(&callout))
        .expect("place");
    let src_bytes = saved(&mut src);

    // XFDF export carries callout, fringe, and OpenArrow head.
    let src_open = PdfDocument::from_bytes(&src_bytes).expect("open src");
    let exported = src_open.annotation_export().expect("xfdf export");
    assert_eq!(exported.items.len(), 1);
    let item = &exported.items[0];
    assert_eq!(item.kind, ExportedAnnotationKind::TextBox);
    assert_eq!(item.callout.as_ref().map(Vec::len), Some(3));
    assert!(item.fringe.is_some());
    assert_eq!(
        item.line_endings,
        Some([ExportedLineEnding::OpenArrow, ExportedLineEnding::None])
    );

    // Page merge (ADR 0019): extract source text box with callout and recreate on target.
    let prepared = PdfDocument::prepare_source(&src_bytes, None).expect("prepare source");
    assert_eq!(prepared.text_boxes.len(), 1);
    assert!(prepared.text_boxes[0].callout.is_some());

    let mut target = blank();
    let inserted = vec![InsertedTextBox {
        page: prepared.text_boxes[0].page,
        rect: prepared.text_boxes[0].rect,
        model: model.clone(),
        style: prepared.text_boxes[0].style,
        callout: prepared.text_boxes[0].callout.clone(),
    }];
    target
        .insert_pages(1, &prepared.bytes, &inserted)
        .expect("insert pages");
    let merged_annots = target.page_annotations(1).expect("merged page annots");
    assert_eq!(merged_annots.len(), 1);
    assert_eq!(merged_annots[0].kind, AnnotationKind::TextBox);
    let merged_callout = merged_annots[0].callout.as_ref().expect("merged callout");
    assert_eq!(merged_callout.points.len(), 3);
    assert!(merged_callout.arrow);

    // Rotated page (90 degrees): callout renders leader line and survives save/reopen.
    let mut rotated = blank();
    rotated.rotate_pages(&[0], 90).expect("rotate 90");
    rotated
        .place_text_box(0, BOX, &model, &style(), Some(&callout))
        .expect("place on rotated page");
    let rot_bytes = saved(&mut rotated);
    common::check_qpdf_bytes(&rot_bytes);
    let rot_reopened = PdfDocument::from_bytes(&rot_bytes).expect("reopen rotated");
    let rot_annots = rot_reopened.page_annotations(0).expect("rot annots");
    assert_eq!(rot_annots.len(), 1);
    let rot_callout = rot_annots[0].callout.as_ref().expect("rot callout");
    assert!((rot_callout.points[0].x - 100.0).abs() < 0.2);
    assert!((rot_callout.points[0].y - 220.0).abs() < 0.2);
    let rot_rendered = render(&rot_bytes);
    assert!(blue_pixels(&rot_rendered, [90, 155, 255, 235]) > 30);
}
