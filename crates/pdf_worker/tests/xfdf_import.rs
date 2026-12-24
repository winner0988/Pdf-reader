//! Integration tests for XFDF annotation import (B5-10, #447, ADR 0033).

use std::path::{Path, PathBuf};
use std::process::Command;

use ipc_contract::limits::{
    MAX_ANNOTATION_QUADS, MAX_ANNOTATIONS_PER_PAGE, MAX_INK_STROKES, MAX_NOTE_TEXT_BYTES,
    MAX_SOURCE_ANNOTATIONS, MAX_SOURCE_TEXT_BOXES, MAX_XFDF_BYTES, MAX_XFDF_DEPTH,
};
use ipc_contract::types::{
    AnnotationKind, HighlightColor, InkColor, InkWidth, Point, Rect, RequestId, Rgb, Shape,
    TextAlign, XfdfRefusalReason,
};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{
    ParsedXfdfAnnotation, ParsedXfdfOutcome, PreparedXfdfAnnotation, WorkerEdit, WorkerRequest,
    WorkerResponse,
};
use pdf_worker::engine::{PdfDocument, TextBoxFont, prepare_text_box};
use worker_host::{HostConfig, WorkerHost};

fn corpus_path(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("corpus")
        .join(rel)
}

fn corpus(rel: &str) -> Vec<u8> {
    let p = corpus_path(rel);
    std::fs::read(&p).unwrap_or_else(|e| panic!("failed to read {}: {e}", p.display()))
}

fn droid() -> &'static [u8] {
    mupdf_fonts_droid::find_by_name("Droid Sans Fallback", false, false)
        .expect("bundled Droid Sans Fallback font")
        .data
}

fn worker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pdf_worker"))
}

fn run_qpdf_check(pdf_bytes: &[u8], tag: &str) {
    let qpdf = match std::env::var("QPDF") {
        Ok(val) if !val.is_empty() => PathBuf::from(val),
        _ => PathBuf::from("qpdf"),
    };
    let tmp = std::env::temp_dir().join(format!(
        "pdf-reader-xfdf-import-{}-{tag}.pdf",
        std::process::id()
    ));
    std::fs::write(&tmp, pdf_bytes).expect("write temp pdf");
    let output = Command::new(&qpdf)
        .arg("--check")
        .arg(&tmp)
        .output()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", qpdf.display()));
    let _ = std::fs::remove_file(&tmp);
    assert!(
        output.status.success(),
        "qpdf --check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn prepare_items(parsed: &[ParsedXfdfAnnotation]) -> Vec<PreparedXfdfAnnotation> {
    let font_bytes = droid();
    let tb_font = TextBoxFont {
        bytes: font_bytes,
        face: 0,
        name: "Droid Sans Fallback",
    };
    parsed
        .iter()
        .map(|item| match item {
            ParsedXfdfAnnotation::Highlight {
                mark_kind,
                page,
                quads,
                color,
            } => PreparedXfdfAnnotation::Highlight {
                mark_kind: *mark_kind,
                page: *page,
                quads: quads.clone(),
                color: *color,
            },
            ParsedXfdfAnnotation::Note { page, at, text } => PreparedXfdfAnnotation::Note {
                page: *page,
                at: *at,
                text: text.clone(),
            },
            ParsedXfdfAnnotation::Ink {
                page,
                strokes,
                color,
                width,
            } => PreparedXfdfAnnotation::Ink {
                page: *page,
                strokes: strokes.clone(),
                color: *color,
                width: *width,
            },
            ParsedXfdfAnnotation::Stamp { page, rect, stamp } => PreparedXfdfAnnotation::Stamp {
                page: *page,
                rect: *rect,
                stamp: *stamp,
            },
            ParsedXfdfAnnotation::Shape {
                page,
                shape,
                color,
                width,
            } => PreparedXfdfAnnotation::Shape {
                page: *page,
                shape: shape.clone(),
                color: *color,
                width: *width,
            },
            ParsedXfdfAnnotation::TextBox {
                page,
                rect,
                text,
                style,
                ..
            } => {
                let model = prepare_text_box(&tb_font, text).expect("prepare text box");
                PreparedXfdfAnnotation::TextBox {
                    page: *page,
                    rect: *rect,
                    model,
                    style: *style,
                }
            }
        })
        .collect()
}

#[test]
fn malicious_and_malformed_xfdf_are_refused_and_sandboxed_worker_keeps_serving() {
    let mut host = WorkerHost::new(worker_bin(), HostConfig::default());
    let (doc_id, opened) = host
        .open(&corpus_path("benign/single-page.pdf"))
        .expect("open doc");
    assert!(matches!(opened, WorkerResponse::Opened { .. }));

    // Build deep nesting (> MAX_XFDF_DEPTH, up to 10,000 levels)
    let mut deep = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots>"#);
    for _ in 0..10_000 {
        deep.push_str("<a>");
    }
    for _ in 0..10_000 {
        deep.push_str("</a>");
    }
    deep.push_str("</annots></xfdf>");

    // Build > MAX_SOURCE_ANNOTATIONS (10,001 notes)
    let mut too_many = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots>"#);
    for i in 0..=(MAX_SOURCE_ANNOTATIONS as usize) {
        too_many.push_str(&format!(
            r#"<text page="0" rect="10,10,30,30"><contents>n{i}</contents></text>"#
        ));
    }
    too_many.push_str("</annots></xfdf>");

    // Build > MAX_XFDF_IMPORT_BYTES (3 MiB projected journal bytes) with ~1,000 4000-byte notes (~4 MiB)
    let mut too_much_data = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots>"#);
    let long_body = "A".repeat(3800);
    for _ in 0..1000 {
        too_much_data.push_str(&format!(
            r#"<text page="0" rect="10,10,30,30"><contents>{long_body}</contents></text>"#
        ));
    }
    too_much_data.push_str("</annots></xfdf>");

    // UTF-16 LE BOM
    let mut utf16_le = vec![0xFFu8, 0xFEu8];
    for ch in "<xfdf/>".encode_utf16() {
        utf16_le.extend_from_slice(&ch.to_le_bytes());
    }

    // UTF-16 BE BOM
    let mut utf16_be = vec![0xFEu8, 0xFFu8];
    for ch in "<xfdf/>".encode_utf16() {
        utf16_be.extend_from_slice(&ch.to_be_bytes());
    }

    let cases: Vec<(&str, Vec<u8>, XfdfRefusalReason)> = vec![
        (
            "billion laughs DOCTYPE",
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xfdf [
  <!ENTITY a "aaaaaaaaaa">
  <!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;">
]>
<xfdf><annots><text page="0" rect="10,10,30,30"><contents>&b;</contents></text></annots></xfdf>"#
                .to_vec(),
            XfdfRefusalReason::DocTypeForbidden,
        ),
        (
            "external entity file://",
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xfdf [<!ENTITY xxe SYSTEM "file:///C:/Windows/win.ini">]>
<xfdf><annots><text page="0" rect="10,10,30,30"><contents>&xxe;</contents></text></annots></xfdf>"#
                .to_vec(),
            XfdfRefusalReason::DocTypeForbidden,
        ),
        (
            "external entity http://",
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xfdf [<!ENTITY xxe SYSTEM "http://127.0.0.1:9/evil">]>
<xfdf><annots><text page="0" rect="10,10,30,30"><contents>&xxe;</contents></text></annots></xfdf>"#
                .to_vec(),
            XfdfRefusalReason::DocTypeForbidden,
        ),
        (
            "undeclared entity in text",
            br#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots><text page="0" rect="10,10,30,30"><contents>&secret;</contents></text></annots></xfdf>"#
                .to_vec(),
            XfdfRefusalReason::EntityForbidden,
        ),
        (
            "undeclared entity in attribute",
            br#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots><text page="0" rect="&secret;"><contents>x</contents></text></annots></xfdf>"#
                .to_vec(),
            XfdfRefusalReason::EntityForbidden,
        ),
        (
            "10,000-level nesting",
            deep.into_bytes(),
            XfdfRefusalReason::DepthExceeded,
        ),
        (
            "exceeds MAX_SOURCE_ANNOTATIONS",
            too_many.into_bytes(),
            XfdfRefusalReason::TooManyAnnotations,
        ),
        (
            "exceeds MAX_XFDF_IMPORT_BYTES",
            too_much_data.into_bytes(),
            XfdfRefusalReason::TooMuchData,
        ),
        (
            "exceeds MAX_XFDF_BYTES",
            vec![b' '; MAX_XFDF_BYTES + 1],
            XfdfRefusalReason::TooLargeFile,
        ),
        ("UTF-16 LE BOM", utf16_le, XfdfRefusalReason::UnsupportedEncoding),
        ("UTF-16 BE BOM", utf16_be, XfdfRefusalReason::UnsupportedEncoding),
        (
            "non-UTF-8 encoding declaration",
            br#"<?xml version="1.0" encoding="ISO-8859-1"?><xfdf><annots/></xfdf>"#.to_vec(),
            XfdfRefusalReason::UnsupportedEncoding,
        ),
        (
            "invalid UTF-8 bytes",
            vec![b'<', b'x', b'f', b'd', b'f', b'>', 0xFF, 0xFE],
            XfdfRefusalReason::UnsupportedEncoding,
        ),
        (
            "wrong root element",
            br#"<?xml version="1.0" encoding="UTF-8"?><html/>"#.to_vec(),
            XfdfRefusalReason::NotXfdf,
        ),
        (
            "wrong namespace",
            br#"<?xml version="1.0" encoding="UTF-8"?><xfdf xmlns="http://example.invalid/bad"/>"#
                .to_vec(),
            XfdfRefusalReason::NotXfdf,
        ),
        (
            "mismatched tags",
            br#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots></xfdf>"#.to_vec(),
            XfdfRefusalReason::MalformedXml,
        ),
        (
            "two root elements",
            br#"<?xml version="1.0" encoding="UTF-8"?><xfdf/><xfdf/>"#.to_vec(),
            XfdfRefusalReason::MalformedXml,
        ),
        (
            "duplicate attribute",
            br#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots><text page="0" page="0" rect="10,10,30,30"><contents>hi</contents></text></annots></xfdf>"#
                .to_vec(),
            XfdfRefusalReason::MalformedXml,
        ),
    ];

    for (name, payload, expected) in cases {
        let resp = host
            .request(|request: RequestId| WorkerRequest::ParseXfdf {
                request,
                doc: doc_id,
                bytes: payload,
            })
            .unwrap_or_else(|e| panic!("worker failed on case '{name}': {e:?}"));
        resp.validate()
            .unwrap_or_else(|e| panic!("response validation failed on '{name}': {e:?}"));
        match resp {
            WorkerResponse::XfdfParsed {
                outcome: ParsedXfdfOutcome::Refused(reason),
                ..
            } => {
                assert_eq!(reason, expected, "wrong refusal reason for '{name}'");
            }
            other => panic!("expected Refused({expected:?}) for '{name}', got {other:?}"),
        }
    }

    // Worker must still be healthy and serving subsequent valid requests.
    let ok_resp = host
        .request(|request| WorkerRequest::ParseXfdf {
            request,
            doc: doc_id,
            bytes: br#"<?xml version="1.0" encoding="UTF-8"?><xfdf xmlns="http://ns.adobe.com/xfdf/"><annots><text page="0" rect="50,500,70,520"><contents>Still alive</contents></text></annots><f href="C:\secret\dir\report.pdf"/></xfdf>"#.to_vec(),
        })
        .expect("worker still serves");
    ok_resp.validate().expect("valid response");
    let WorkerResponse::XfdfParsed {
        outcome: ParsedXfdfOutcome::Parsed(parsed),
        ..
    } = ok_resp
    else {
        panic!("expected Parsed, got {ok_resp:?}");
    };
    assert_eq!(parsed.items.len(), 1);
    assert_eq!(parsed.source_name.as_deref(), Some("report.pdf"));

    // Depth exactly at MAX_XFDF_DEPTH is allowed, MAX_XFDF_DEPTH + 1 is refused.
    let mut exact = String::from("<xfdf><annots>");
    for _ in 0..(MAX_XFDF_DEPTH - 2) {
        exact.push_str("<a>");
    }
    for _ in 0..(MAX_XFDF_DEPTH - 2) {
        exact.push_str("</a>");
    }
    exact.push_str("</annots></xfdf>");
    let exact_resp = host
        .request(|request| WorkerRequest::ParseXfdf {
            request,
            doc: doc_id,
            bytes: exact.into_bytes(),
        })
        .expect("exact depth");
    assert!(matches!(
        exact_resp,
        WorkerResponse::XfdfParsed {
            outcome: ParsedXfdfOutcome::Parsed(_),
            ..
        }
    ));
}

#[test]
fn imports_all_11_kinds_strips_private_metadata_and_passes_qpdf_check() {
    let mut doc = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");

    // UTF-8 BOM + all 11 annotation kinds + author/date/subject/name/action/appearance that MUST be ignored
    let mut xfdf_bytes = vec![0xEF, 0xBB, 0xBF];
    xfdf_bytes.extend_from_slice(
        br##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/" xml:space="preserve">
<annots>
  <highlight page="0" rect="72,700,200,720" color="#FFEB00" title="EvilAuthor" date="D:20260101" creationdate="D:20260101" subject="Secret" name="nm-1" coords="72,720,200,720,72,700,200,700">
    <appearance>AAAA</appearance>
    <popup open="yes"/>
  </highlight>
  <underline page="0" rect="72,670,200,685" color="#73BFFF" coords="72,685,200,685,72,670,200,670"/>
  <strikeout page="0" rect="72,640,200,655" color="#8CE659" coords="72,655,200,655,72,640,200,640"/>
  <squiggly page="0" rect="72,610,200,625" color="#FF8CBF" coords="72,625,200,625,72,610,200,610"/>
  <text page="0" rect="50,550,70,570" title="Alice" icon="Key" color="#123456">
    <contents-richtext><body xmlns="http://www.w3.org/1999/xhtml"><p>Hello &amp; welcome</p><p>Line 2<br/>Line 3</p><script>alert(1)</script></body></contents-richtext>
  </text>
  <ink page="0" rect="100,480,200,520" color="#D91A1A" width="2.5">
    <inklist><gesture>100,480;150,500;200,520</gesture></inklist>
  </ink>
  <stamp page="0" rect="100,400,250,440" icon="Approved"/>
  <freetext page="0" rect="100,300,300,360" justification="centered">
    <defaultappearance>/Helvetica 16 Tf 0.1 0.2 0.3 rg</defaultappearance>
    <defaultstyle>font-family: "Microsoft JhengHei"; font-size: 16pt; color: #112233</defaultstyle>
    <contents><![CDATA[Text box line 1
Line 2]]></contents>
  </freetext>
  <square page="0" rect="100,200,200,260" color="#000000" width="1"/>
  <circle page="0" rect="220,200,320,260" color="#1A9933" width="5"/>
  <line page="0" rect="100,100,220,140" start="220,140" end="100,100" head="OpenArrow" tail="None" color="#1A4DD9" width="2.5"/>
</annots>
<fields><field name="secret"><value>ignored</value></field></fields>
<ids original="001122" modified="334455"/>
<f href="/some/unix/path/single-page.pdf"/>
</xfdf>
"##,
    );

    let ParsedXfdfOutcome::Parsed(parsed) = doc.parse_xfdf(&xfdf_bytes).expect("parse") else {
        panic!("expected Parsed");
    };
    parsed.validate().expect("valid parsed");
    assert_eq!(parsed.items.len(), 11);
    assert_eq!(parsed.skipped.total(), 0);
    assert_eq!(parsed.style_adjusted, 0);
    assert_eq!(parsed.source_name.as_deref(), Some("single-page.pdf"));

    // Verify note took richtext plain text without <script> content
    let note = parsed
        .items
        .iter()
        .find_map(|i| match i {
            ParsedXfdfAnnotation::Note { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("note");
    assert_eq!(note, "Hello & welcome\nLine 2\nLine 3");

    // Verify freetext parsed font_family, justification, size, color
    let tb = parsed
        .items
        .iter()
        .find_map(|i| match i {
            ParsedXfdfAnnotation::TextBox {
                font_family, style, ..
            } => Some((font_family.as_deref(), *style)),
            _ => None,
        })
        .expect("freetext");
    assert_eq!(tb.0, Some("Microsoft JhengHei"));
    assert_eq!(tb.1.size, 16.0);
    assert_eq!(
        tb.1.color,
        Rgb {
            r: 0x11,
            g: 0x22,
            b: 0x33
        }
    );
    assert_eq!(tb.1.align, TextAlign::Center);

    // Verify line with head=OpenArrow swapped endpoints so arrow is at `to`
    let arrow = parsed
        .items
        .iter()
        .find_map(|i| match i {
            ParsedXfdfAnnotation::Shape {
                shape: Shape::Line { from, to, arrow },
                ..
            } => Some((*from, *to, *arrow)),
            _ => None,
        })
        .expect("arrow");
    assert!(arrow.2, "line must become arrow");
    assert!(arrow.1.x > arrow.0.x, "head=OpenArrow must swap start/end");

    // Apply all 11 items
    let prepared = prepare_items(&parsed.items);
    doc.import_annotations(&prepared).expect("import");

    // Verify all 11 annotations exist on page 0
    let page_annots = doc.page_annotations(0).expect("page annotations");
    assert_eq!(page_annots.len(), 11);
    assert!(page_annots.iter().any(|a| a.kind == AnnotationKind::Highlight && a.color == Some(HighlightColor::Yellow)));
    assert!(
        page_annots
            .iter()
            .any(|a| a.kind == AnnotationKind::Underline && a.color == Some(HighlightColor::Blue))
    );
    assert!(
        page_annots
            .iter()
            .any(|a| a.kind == AnnotationKind::StrikeOut && a.color == Some(HighlightColor::Green))
    );
    assert!(
        page_annots
            .iter()
            .any(|a| a.kind == AnnotationKind::Squiggly && a.color == Some(HighlightColor::Pink))
    );
    assert!(page_annots.iter().any(|a| a.kind == AnnotationKind::Note));
    assert!(page_annots.iter().any(|a| a.kind == AnnotationKind::Ink));
    assert!(page_annots.iter().any(|a| a.kind == AnnotationKind::Stamp));
    assert!(
        page_annots
            .iter()
            .any(|a| a.kind == AnnotationKind::TextBox)
    );
    assert!(
        page_annots
            .iter()
            .any(|a| a.kind == AnnotationKind::Rectangle
                && a.shape_color == Some(InkColor::Black)
                && a.shape_width == Some(InkWidth::Thin))
    );
    assert!(page_annots.iter().any(|a| a.kind == AnnotationKind::Ellipse
        && a.shape_color == Some(InkColor::Green)
        && a.shape_width == Some(InkWidth::Thick)));
    assert!(page_annots.iter().any(|a| a.kind == AnnotationKind::Arrow
        && a.shape_color == Some(InkColor::Blue)
        && a.shape_width == Some(InkWidth::Medium)));

    // Save PDF and check with qpdf + verify forbidden keys absent
    let mut saved = Vec::new();
    doc.save(&mut saved).expect("save");
    run_qpdf_check(&saved, "all-11");

    let saved_str = String::from_utf8_lossy(&saved);
    assert!(!saved_str.contains("/JS"), "saved PDF must not contain /JS");
    assert!(
        !saved_str.contains("/JavaScript"),
        "saved PDF must not contain /JavaScript"
    );
    assert!(
        !saved_str.contains("/Launch"),
        "saved PDF must not contain /Launch"
    );
    assert!(
        !saved_str.contains("EvilAuthor"),
        "author must not be imported"
    );

    // Reopen saved PDF and inspect annotation dictionaries directly
    let reopened = mupdf::pdf::PdfDocument::from_bytes(&saved).expect("reopen mupdf");
    let page = reopened.load_pdf_page(0).expect("page 0");
    let mut checked = 0usize;
    for annot in page.annotations() {
        let dict = annot.object();
        if dict
            .get_dict("Subtype")
            .ok()
            .flatten()
            .and_then(|o| o.as_name().ok())
            .as_deref()
            == Some(b"Popup")
        {
            continue;
        }
        for forbidden in ["T", "M", "CreationDate", "NM", "A", "AA", "JS"] {
            assert!(
                dict.get_dict(forbidden).ok().flatten().is_none(),
                "imported annotation must not have /{forbidden}"
            );
        }
        assert!(
            dict.get_dict("AP").ok().flatten().is_some(),
            "imported annotation must have app-generated /AP"
        );
        checked += 1;
    }
    assert_eq!(checked, 11);
}

#[test]
fn rotated_page_and_shifted_mediabox_coordinates_round_trip() {
    // Page 1 has /Rotate 90; also shift MediaBox away from origin.
    let mut doc = {
        let raw_doc = mupdf::pdf::PdfDocument::from_bytes(&corpus("benign/rotated-page.pdf"))
            .expect("open raw");
        let page = raw_doc.load_pdf_page(1).expect("page 1");
        let mut mbox = raw_doc.new_array().expect("array");
        for v in [50.0, 40.0, 662.0, 832.0] {
            mbox.array_push(mupdf::pdf::PdfObject::new_real(v).expect("real"))
                .expect("push");
        }
        page.object().dict_put("MediaBox", mbox).expect("MediaBox");
        let mut shifted_bytes = Vec::new();
        raw_doc.write_to(&mut shifted_bytes).expect("write");
        PdfDocument::from_bytes(&shifted_bytes).expect("reopen shifted")
    };

    // Add a note and rectangle on page 1 at known page-space coordinates
    let orig_note_at = Point { x: 120.0, y: 150.0 };
    let orig_rect = Rect {
        x0: 200.0,
        y0: 180.0,
        x1: 320.0,
        y1: 260.0,
    };
    doc.add_note(1, orig_note_at, "Rotated note")
        .expect("add note");
    doc.add_shape(
        1,
        &Shape::Rectangle {
            rect: orig_rect,
            cloudy: false,
        },
        InkColor::Blue,
        InkWidth::Medium,
    )
    .expect("add rect");

    let orig_page_rect = doc
        .page_annotations(1)
        .expect("page 1 annots")
        .into_iter()
        .find(|a| a.kind == AnnotationKind::Rectangle)
        .expect("orig rect annot")
        .rect;

    let exported = doc.annotation_export().expect("export");
    assert_eq!(exported.items.len(), 2);

    // Build XFDF from exported user-space coordinates
    let note_exp = exported
        .items
        .iter()
        .find(|i| i.contents.as_deref() == Some("Rotated note"))
        .unwrap();
    let rect_exp = exported
        .items
        .iter()
        .find(|i| i.contents.is_none())
        .unwrap();
    let xfdf = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
<annots>
<text page="1" rect="{},{},{},{}"><contents>Rotated note</contents></text>
<square page="1" rect="{},{},{},{}" color="#1A4DD9" width="2.5"/>
</annots>
</xfdf>"##,
        note_exp.rect[0],
        note_exp.rect[1],
        note_exp.rect[2],
        note_exp.rect[3],
        rect_exp.rect[0],
        rect_exp.rect[1],
        rect_exp.rect[2],
        rect_exp.rect[3],
    );

    let ParsedXfdfOutcome::Parsed(parsed) = doc.parse_xfdf(xfdf.as_bytes()).expect("parse") else {
        panic!("expected Parsed");
    };
    assert_eq!(parsed.items.len(), 2);

    let imported_note = parsed
        .items
        .iter()
        .find_map(|i| match i {
            ParsedXfdfAnnotation::Note { page, at, .. } => Some((*page, *at)),
            _ => None,
        })
        .expect("note");
    assert_eq!(imported_note.0, 1);
    assert!(
        (imported_note.1.x - orig_note_at.x).abs() < 0.05,
        "note x mismatch: {:?}",
        imported_note.1
    );
    assert!(
        (imported_note.1.y - orig_note_at.y).abs() < 0.05,
        "note y mismatch: {:?}",
        imported_note.1
    );

    let imported_rect = parsed
        .items
        .iter()
        .find_map(|i| match i {
            ParsedXfdfAnnotation::Shape {
                page,
                shape: Shape::Rectangle { rect, .. },
                ..
            } => Some((*page, *rect)),
            _ => None,
        })
        .expect("rect");
    assert_eq!(imported_rect.0, 1);
    assert!(
        (imported_rect.1.x0 - orig_page_rect.x0).abs() < 0.05,
        "rect x0 mismatch: imported={:?} orig_page={:?}",
        imported_rect.1,
        orig_page_rect,
    );
    assert!((imported_rect.1.y0 - orig_page_rect.y0).abs() < 0.05);
    assert!((imported_rect.1.x1 - orig_page_rect.x1).abs() < 0.05);
    assert!((imported_rect.1.y1 - orig_page_rect.y1).abs() < 0.05);
}

#[test]
fn skips_all_reasons_and_handles_boundaries_and_style_adjustments() {
    let doc = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");

    let too_many_quads: String = (0..=(MAX_ANNOTATION_QUADS as usize))
        .map(|_| "72,720,100,720,72,700,100,700")
        .collect::<Vec<_>>()
        .join(",");
    let too_many_gestures: String = (0..=(MAX_INK_STROKES as usize))
        .map(|_| "<gesture>10,10;20,20</gesture>")
        .collect();
    let too_long_note = "x".repeat(MAX_NOTE_TEXT_BYTES as usize + 10);

    let xfdf = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
<annots>
  <!-- UnsupportedKind: polygon, hidden flag, noview flag, non-app stamp, app symbol stamp, stamp with imagedata -->
  <polygon page="0" rect="10,10,50,50"><vertices>10,10;50,10;30,50</vertices></polygon>
  <text page="0" rect="10,10,30,30" flags="print,hidden"><contents>hidden</contents></text>
  <text page="0" rect="10,10,30,30" flags="noview"><contents>noview</contents></text>
  <stamp page="0" rect="100,100,200,140" icon="Sold"/>
  <stamp page="0" rect="100,100,116,116" icon="PdfReaderSymbolCheck"/>
  <stamp page="0" rect="100,100,200,140" icon="Approved"><imagedata>AAAA</imagedata></stamp>
  <!-- Reply -->
  <text page="0" rect="10,10,30,30" inreplyto="parent-1"><contents>reply</contents></text>
  <!-- PageOutOfRange: missing, negative, >= page_count -->
  <text rect="10,10,30,30"><contents>no page</contents></text>
  <text page="-1" rect="10,10,30,30"><contents>neg page</contents></text>
  <text page="5" rect="10,10,30,30"><contents>oob page</contents></text>
  <!-- InvalidGeometry: NaN, 1e39, outside page, too small stamp, empty note -->
  <square page="0" rect="NaN,10,50,50"/>
  <square page="0" rect="1e39,10,50,50"/>
  <square page="0" rect="2000,2000,2100,2100"/>
  <stamp page="0" rect="10,10,14,14" icon="Approved"/>
  <text page="0" rect="10,10,30,30"><contents>   </contents></text>
  <!-- ExceedsLimit: quads, ink strokes, note text -->
  <highlight page="0" rect="72,700,100,720" coords="{too_many_quads}"/>
  <ink page="0" rect="10,10,20,20"><inklist>{too_many_gestures}</inklist></ink>
  <text page="0" rect="10,10,30,30"><contents>{too_long_note}</contents></text>
  <!-- Valid with style adjustment: pure #FFFF00 highlight, invalid font-family & clamped font-size -->
  <highlight page="0" rect="72,700,200,720" color="#FFFF00" coords="72,720,200,720,72,700,200,700"/>
  <freetext page="0" rect="100,300,300,360">
    <defaultstyle>font-family: "Bad;Font&lt;Name"; font-size: 500pt; color: #000000</defaultstyle>
    <contents>Clamped</contents>
  </freetext>
</annots>
</xfdf>"##
    );

    let ParsedXfdfOutcome::Parsed(parsed) = doc.parse_xfdf(xfdf.as_bytes()).expect("parse") else {
        panic!("expected Parsed");
    };
    parsed.validate().expect("valid");
    assert_eq!(parsed.skipped.unsupported_kind, 6);
    assert_eq!(parsed.skipped.reply, 1);
    assert_eq!(parsed.skipped.page_out_of_range, 3);
    assert_eq!(parsed.skipped.invalid_geometry, 5);
    assert_eq!(parsed.skipped.exceeds_limit, 3);
    assert_eq!(parsed.items.len(), 2);
    assert_eq!(parsed.style_adjusted, 2);

    // Invalid font_family in `<defaultstyle>` must become None and size clamped to 288.0
    let tb = parsed
        .items
        .iter()
        .find_map(|i| match i {
            ParsedXfdfAnnotation::TextBox {
                font_family, style, ..
            } => Some((font_family.as_deref(), style.size)),
            _ => None,
        })
        .expect("freetext");
    assert_eq!(tb.0, None);
    assert_eq!(tb.1, 288.0);
}

#[test]
fn skips_annotations_beyond_per_page_and_text_box_limits() {
    // 1. Page limit: fill page with MAX_ANNOTATIONS_PER_PAGE - 1 notes, import 2 -> 1 imported, 1 skipped (exceeds_limit)
    let mut doc = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    for _ in 0..(MAX_ANNOTATIONS_PER_PAGE - 1) {
        doc.add_note(0, Point { x: 10.0, y: 10.0 }, "e")
            .expect("add");
    }
    let xfdf = r#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots>
      <text page="0" rect="10,700,30,720"><contents>a</contents></text>
      <text page="0" rect="40,700,60,720"><contents>b</contents></text>
    </annots></xfdf>"#;
    let ParsedXfdfOutcome::Parsed(parsed) = doc.parse_xfdf(xfdf.as_bytes()).expect("parse") else {
        panic!("expected Parsed");
    };
    assert_eq!(parsed.items.len(), 1);
    assert_eq!(parsed.skipped.exceeds_limit, 1);

    // 2. Text box limit: MAX_SOURCE_TEXT_BOXES + 1 text boxes -> 1 skipped (exceeds_limit)
    let clean_doc = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    let mut tb_xfdf = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><xfdf><annots>"#);
    for _ in 0..=(MAX_SOURCE_TEXT_BOXES as usize) {
        tb_xfdf.push_str(
            r#"<freetext page="0" rect="10,10,100,40"><contents>hi</contents></freetext>"#,
        );
    }
    tb_xfdf.push_str("</annots></xfdf>");
    let ParsedXfdfOutcome::Parsed(tb_parsed) =
        clean_doc.parse_xfdf(tb_xfdf.as_bytes()).expect("parse")
    else {
        panic!("expected Parsed");
    };
    assert_eq!(tb_parsed.items.len(), MAX_SOURCE_TEXT_BOXES as usize);
    assert_eq!(tb_parsed.skipped.exceeds_limit, 1);
}

#[test]
fn sandboxed_worker_edit_import_annotations_round_trips() {
    let mut host = WorkerHost::new(worker_bin(), HostConfig::default());
    let (doc_id, _) = host
        .open(&corpus_path("benign/single-page.pdf"))
        .expect("open doc");

    let xfdf = br#"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
<annots>
  <text page="0" rect="50,600,70,620"><contents>Via worker</contents></text>
  <stamp page="0" rect="100,400,250,440" icon="Final"/>
</annots>
</xfdf>"#;

    let WorkerResponse::XfdfParsed {
        outcome: ParsedXfdfOutcome::Parsed(parsed),
        ..
    } = host
        .request(|request| WorkerRequest::ParseXfdf {
            request,
            doc: doc_id,
            bytes: xfdf.to_vec(),
        })
        .expect("parse")
    else {
        panic!("expected Parsed");
    };
    let prepared = prepare_items(&parsed.items);

    let edited = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc: doc_id,
            edit: WorkerEdit::ImportAnnotations { items: prepared },
        })
        .expect("edit");
    assert!(matches!(edited, WorkerResponse::Edited { .. }));

    let WorkerResponse::PageAnnotations { annotations, .. } = host
        .request(|request| WorkerRequest::GetPageAnnotations {
            request,
            doc: doc_id,
            page_index: 0,
        })
        .expect("get annots")
    else {
        panic!("expected PageAnnotations");
    };
    assert_eq!(annotations.len(), 2);
}
