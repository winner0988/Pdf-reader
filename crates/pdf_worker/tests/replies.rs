//! Integration tests for annotation replies and optional display name (B5-08, ADR 0035).

mod common;

use std::path::PathBuf;

use ipc_contract::limits::{MAX_NOTE_TEXT_BYTES, MAX_REPLY_DEPTH, MAX_TEXT_BYTES};
use ipc_contract::types::{
    AnnotationKind, HighlightColor, HighlightMark, InkColor, InkWidth, Point, Quad, RasterRegion,
    Rect, Rgb, Rotation, SanitizeAnnotations, SanitizeOptions, Shape, StampName, TextAlign,
    TextBoxStyle, TextMarkKind,
};
use ipc_contract::validate::Validate;
use mupdf::pdf::PdfDocument as MuPdf;
use pdf_worker::engine::{PdfDocument, TextBoxFont, prepare_stamp_picture, prepare_text_box};

fn corpus(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn saved(doc: &PdfDocument) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save(&mut out).expect("save");
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn droid_font() -> &'static [u8] {
    mupdf_fonts_droid::find_by_name("Droid Sans Fallback", false, false)
        .expect("the bundled font")
        .data
}

fn solid_png() -> Vec<u8> {
    let raw = corpus("images/stamp-metadata.png");
    let prepared = prepare_stamp_picture(&raw).expect("prepare");
    prepared.png
}

#[test]
fn reads_reply_threads_edge_cases_and_sanitizes_untrusted_fields() {
    let bytes = corpus("benign/annotation-replies.pdf");
    let doc = PdfDocument::from_bytes(&bytes).expect("open");
    let annots = doc.page_annotations(0).expect("page 0 annotations");
    let summary = doc.annotation_summary().expect("annotation summary");
    summary.validate().expect("valid summary");

    // 1. Highlight has author, parsed /M date, and 1 attached reply with /CreationDate.
    let highlight = annots
        .iter()
        .find(|a| a.kind == AnnotationKind::Highlight)
        .expect("highlight");
    assert_eq!(highlight.author.as_deref(), Some("Reviewer A"));
    let hl_date = highlight.date.as_ref().expect("highlight date");
    assert_eq!((hl_date.year, hl_date.month, hl_date.day), (2026, 11, 24));
    assert_eq!(highlight.replies.len(), 1);
    assert_eq!(highlight.replies[0].text, "Reply on highlight");
    assert_eq!(highlight.replies[0].author.as_deref(), Some("Bob"));
    assert!(highlight.replies[0].date.is_some());

    // 2. Parent note has 3 visible replies (direct, 2nd-level nested, and long author/text);
    // the review state (/State, /StateModel) is omitted.
    let parent = annots
        .iter()
        .find(|a| a.text.as_deref() == Some("Parent discussion note"))
        .expect("parent note");
    assert_eq!(parent.author.as_deref(), Some("Reviewer A"));
    assert!(parent.date.is_some());
    assert_eq!(parent.replies.len(), 3);
    assert_eq!(parent.replies[0].text, "First reply");
    assert_eq!(parent.replies[0].author.as_deref(), Some("Bob"));
    assert!(parent.replies[0].date.is_some());

    // 2nd-level nested reply attaches to root parent, strips bidi controls, omits invalid date.
    assert_eq!(parent.replies[1].text, "Nested reply");
    assert_eq!(parent.replies[1].author.as_deref(), Some("AliceHidden"));
    assert!(parent.replies[1].date.is_none());

    // Long author and text are clamped to MAX_TEXT_BYTES and MAX_NOTE_TEXT_BYTES.
    let long_author = parent.replies[2].author.as_deref().expect("long author");
    assert_eq!(long_author.len(), MAX_TEXT_BYTES as usize);
    assert_eq!(parent.replies[2].text.len(), MAX_NOTE_TEXT_BYTES as usize);

    // Review state is never listed as a standalone note or a reply.
    for a in &annots {
        assert_ne!(a.text.as_deref(), Some("Accepted set by Reviewer A"));
        for r in &a.replies {
            assert_ne!(r.text, "Accepted set by Reviewer A");
        }
    }

    // 3. /RT /Group, dangling /IRT, cross-page /IRT, and mutual cycle remain standalone notes.
    for expected in [
        "Grouped note",
        "Dangling IRT note",
        "Cross-page IRT note",
        "Cycle A",
        "Cycle B",
        "Depth 65",
        "Depth 66",
    ] {
        assert!(
            annots.iter().any(|a| a.text.as_deref() == Some(expected)),
            "expected standalone note: {expected}"
        );
    }

    // 4. Deep chain: depths 1..=MAX_REPLY_DEPTH attach to Deep root in page /Annots order.
    let deep_root = annots
        .iter()
        .find(|a| a.text.as_deref() == Some("Deep root"))
        .expect("deep root");
    assert_eq!(deep_root.replies.len(), MAX_REPLY_DEPTH as usize);
    assert_eq!(deep_root.replies.first().unwrap().text, "Depth 1");
    assert_eq!(
        deep_root.replies.last().unwrap().text,
        format!("Depth {MAX_REPLY_DEPTH}")
    );

    // 5. Annotation summary matches page 0 thread structure and excludes review states.
    let summary_parent = summary
        .items
        .iter()
        .find(|i| i.text == "Parent discussion note")
        .expect("summary parent");
    assert_eq!(summary_parent.replies.len(), 3);
    assert!(
        !summary
            .items
            .iter()
            .any(|i| i.text == "Accepted set by Reviewer A")
    );
}

#[test]
fn replies_and_review_states_stay_hidden_on_every_render_path_and_do_not_alter_saved_bytes() {
    // Baseline: single page with a parent highlight and a parent note (no replies).
    let mut base = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    base.add_highlights(
        &[HighlightMark {
            page: 0,
            quads: vec![Quad {
                ul: Point { x: 72.0, y: 72.0 },
                ur: Point { x: 200.0, y: 72.0 },
                ll: Point { x: 72.0, y: 92.0 },
                lr: Point { x: 200.0, y: 92.0 },
            }],
        }],
        HighlightColor::Yellow,
    )
    .expect("highlight");
    base.add_note(0, Point { x: 72.0, y: 140.0 }, "Parent note")
        .expect("note");

    let region = RasterRegion {
        x: 0,
        y: 0,
        width: 500,
        height: 400,
    };
    let base_page = base.render(0, 1.0, 0).expect("base page");
    let base_thumb = base.render(0, 0.25, 0).expect("base thumb");
    let base_print = base.render(0, 2.0, 0).expect("base print");
    let base_region = base
        .render_region(0, 1.5, Rotation::None, region, false)
        .expect("base region");
    let base_png = base.render_png(0, 1.0).expect("base png");
    let base_jpeg = base.render_jpeg(0, 1.0).expect("base jpeg");
    let base_tiff = base.render_tiff(0, 1.0).expect("base tiff");

    // Add app replies to both the highlight and the note.
    let annots = base.page_annotations(0).expect("annots");
    assert_eq!(annots.len(), 2);
    let hl_id = annots[0].id;
    let note_id = annots[1].id;
    base.add_reply(0, hl_id, "Reply to highlight", Some("Alice"))
        .expect("reply hl");
    base.add_reply(0, note_id, "Reply to note", None)
        .expect("reply note");

    // Every render path immediately after adding replies must be pixel-identical to baseline.
    assert_eq!(base.render(0, 1.0, 0).unwrap().rgba, base_page.rgba);
    assert_eq!(base.render(0, 0.25, 0).unwrap().rgba, base_thumb.rgba);
    assert_eq!(base.render(0, 2.0, 0).unwrap().rgba, base_print.rgba);
    assert_eq!(
        base.render_region(0, 1.5, Rotation::None, region, false)
            .unwrap()
            .rgba,
        base_region.rgba
    );
    assert_eq!(base.render_png(0, 1.0).unwrap(), base_png);
    assert_eq!(base.render_jpeg(0, 1.0).unwrap(), base_jpeg);
    assert_eq!(base.render_tiff(0, 1.0).unwrap(), base_tiff);

    // Save an untouched reopened copy vs one that went through every render path (calling
    // `set_hidden_for_editing`): bytes (without /ID) must match, proving the flag stays in memory
    // and never mutates the saved PDF flags.
    let saved_once = saved(&base);
    common::check_qpdf_bytes(&saved_once);
    let reopened_unrendered = PdfDocument::from_bytes(&saved_once).expect("reopen unrendered");
    let saved_before_render = saved(&reopened_unrendered);

    let reopened = PdfDocument::from_bytes(&saved_once).expect("reopen");
    assert_eq!(reopened.render(0, 1.0, 0).unwrap().rgba, base_page.rgba);
    assert_eq!(reopened.render(0, 0.25, 0).unwrap().rgba, base_thumb.rgba);
    assert_eq!(reopened.render(0, 2.0, 0).unwrap().rgba, base_print.rgba);
    assert_eq!(
        reopened
            .render_region(0, 1.5, Rotation::None, region, false)
            .unwrap()
            .rgba,
        base_region.rgba
    );
    assert_eq!(reopened.render_png(0, 1.0).unwrap(), base_png);
    assert_eq!(reopened.render_jpeg(0, 1.0).unwrap(), base_jpeg);
    assert_eq!(reopened.render_tiff(0, 1.0).unwrap(), base_tiff);

    let saved_after_render = saved(&reopened);
    assert_eq!(
        common::without_trailer_id(&saved_before_render).unwrap(),
        common::without_trailer_id(&saved_after_render).unwrap()
    );

    // Corpus file with bright-red /AP streams on replies & review states at x=300..440, y=132..152:
    // verify none of those red pixels appear on the rendered page.
    let corpus_doc =
        PdfDocument::from_bytes(&corpus("benign/annotation-replies.pdf")).expect("open corpus");
    let rendered = corpus_doc.render(0, 1.0, 0).expect("render corpus");
    let pixel = |x: u32, y: u32| -> [u8; 3] {
        let idx = ((y * rendered.width + x) * 4) as usize;
        [
            rendered.rgba[idx],
            rendered.rgba[idx + 1],
            rendered.rgba[idx + 2],
        ]
    };
    // Reply1 is at [300 640 320 660] -> page space y = 792 - 660..792 - 640 = 132..152.
    // ReviewState is at [380 640 400 660]. Both have solid red /AP; page must stay white there.
    for x in [310, 350, 390, 430] {
        assert_eq!(pixel(x, 142), [255, 255, 255], "red pixel leaked at x={x}");
    }
}

#[test]
fn add_reply_dictionary_structure_and_author_on_all_annotation_kinds() {
    // 1. Without author: NO /T, /M, /CreationDate, /NM on any newly created annotation or reply.
    let mut doc = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    doc.add_text_marks_with_author(
        TextMarkKind::Highlight,
        &[HighlightMark {
            page: 0,
            quads: vec![Quad {
                ul: Point { x: 72.0, y: 72.0 },
                ur: Point { x: 200.0, y: 72.0 },
                ll: Point { x: 72.0, y: 90.0 },
                lr: Point { x: 200.0, y: 90.0 },
            }],
        }],
        HighlightColor::Yellow,
        None,
    )
    .expect("highlight");
    doc.add_note_with_author(0, Point { x: 72.0, y: 120.0 }, "Root note", None)
        .expect("note");
    doc.add_ink_with_author(
        0,
        &[vec![
            Point { x: 72.0, y: 180.0 },
            Point { x: 140.0, y: 190.0 },
        ]],
        InkColor::Blue,
        InkWidth::Medium,
        None,
    )
    .expect("ink");
    doc.add_stamp_with_author(
        0,
        Rect {
            x0: 72.0,
            y0: 220.0,
            x1: 200.0,
            y1: 260.0,
        },
        StampName::Approved,
        None,
    )
    .expect("stamp");
    doc.add_image_stamp_with_author(
        0,
        Rect {
            x0: 220.0,
            y0: 220.0,
            x1: 300.0,
            y1: 260.0,
        },
        &solid_png(),
        None,
    )
    .expect("image stamp");
    doc.add_shape_with_author(
        0,
        &Shape::Rectangle {
            rect: Rect {
                x0: 72.0,
                y0: 280.0,
                x1: 160.0,
                y1: 330.0,
            },
            cloudy: false,
        },
        InkColor::Red,
        InkWidth::Thin,
        None,
    )
    .expect("shape");
    let model = prepare_text_box(
        &TextBoxFont {
            bytes: droid_font(),
            face: 0,
            name: "Droid Sans Fallback",
        },
        "Box text",
    )
    .expect("model");
    doc.place_text_box_with_author(
        0,
        Rect {
            x0: 72.0,
            y0: 360.0,
            x1: 220.0,
            y1: 400.0,
        },
        &model,
        &TextBoxStyle {
            size: 12.0,
            color: Rgb { r: 0, g: 0, b: 0 },
            align: TextAlign::Left,
        },
        None,
        None,
    )
    .expect("text box");

    // Add a reply to every single one of those annotations (no author).
    let parents = doc.page_annotations(0).expect("parents");
    assert_eq!(parents.len(), 7);
    for parent in &parents {
        doc.add_reply(0, parent.id, "No-author reply", None)
            .expect("add_reply");
    }

    // Edit one reply's text and make sure it stays without /Popup.
    let after_replies = doc.page_annotations(0).expect("after replies");
    let first_reply_id = after_replies[1].replies[0].id;
    doc.set_note_text(0, first_reply_id, "Edited reply text")
        .expect("edit reply");

    let bytes_no_author = saved(&doc);
    common::check_qpdf_bytes(&bytes_no_author);

    let raw_no_author = MuPdf::from_bytes(&bytes_no_author).expect("mupdf");
    let page0 = raw_no_author.load_pdf_page(0).expect("page0");
    let mut reply_count = 0usize;
    for annot in page0.annotations() {
        let dict = annot.object();
        for key in ["T", "M", "CreationDate", "NM"] {
            assert!(
                dict.get_dict(key).unwrap().is_none(),
                "unexpected /{key} when author is None"
            );
        }
        if dict.get_dict("IRT").unwrap().is_some() {
            reply_count += 1;
            assert!(
                dict.get_dict("RT").unwrap().is_none(),
                "reply must not write /RT"
            );
            assert!(
                dict.get_dict("Popup").unwrap().is_none(),
                "reply must not have /Popup"
            );
            assert!(
                dict.get_dict("IRT")
                    .unwrap()
                    .unwrap()
                    .is_indirect()
                    .unwrap(),
                "/IRT must be an indirect ref"
            );
        }
    }
    assert_eq!(reply_count, 7);

    // Check page /Annots has no orphan /Popup belonging to any reply (only the 1 root note has a Popup).
    let annots_array = page0.object().get_dict("Annots").unwrap().unwrap();
    let mut popup_count = 0usize;
    for i in 0..annots_array.len().unwrap() {
        let item = annots_array.get_array(i as i32).unwrap().unwrap();
        let subtype = item
            .get_dict("Subtype")
            .unwrap()
            .and_then(|s| s.as_name().ok());
        if subtype.as_deref() == Some(b"Popup") {
            popup_count += 1;
        }
    }
    assert_eq!(
        popup_count, 1,
        "only the standalone Note should have a Popup"
    );

    // 2. With author: /T is written on every annotation kind and reply; still no /M, /CreationDate, /NM.
    let mut authored = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    let name = Some("王小明");
    authored
        .add_text_marks_with_author(
            TextMarkKind::Highlight,
            &[HighlightMark {
                page: 0,
                quads: vec![Quad {
                    ul: Point { x: 72.0, y: 72.0 },
                    ur: Point { x: 200.0, y: 72.0 },
                    ll: Point { x: 72.0, y: 90.0 },
                    lr: Point { x: 200.0, y: 90.0 },
                }],
            }],
            HighlightColor::Green,
            name,
        )
        .expect("hl");
    authored
        .add_note_with_author(0, Point { x: 72.0, y: 120.0 }, "Authored note", name)
        .expect("note");
    authored
        .add_ink_with_author(
            0,
            &[vec![
                Point { x: 72.0, y: 180.0 },
                Point { x: 140.0, y: 190.0 },
            ]],
            InkColor::Black,
            InkWidth::Thin,
            name,
        )
        .expect("ink");
    authored
        .add_stamp_with_author(
            0,
            Rect {
                x0: 72.0,
                y0: 220.0,
                x1: 200.0,
                y1: 260.0,
            },
            StampName::Draft,
            name,
        )
        .expect("stamp");
    authored
        .add_image_stamp_with_author(
            0,
            Rect {
                x0: 220.0,
                y0: 220.0,
                x1: 300.0,
                y1: 260.0,
            },
            &solid_png(),
            name,
        )
        .expect("img");
    authored
        .add_shape_with_author(
            0,
            &Shape::Ellipse {
                rect: Rect {
                    x0: 72.0,
                    y0: 280.0,
                    x1: 160.0,
                    y1: 330.0,
                },
            },
            InkColor::Green,
            InkWidth::Thick,
            name,
        )
        .expect("shape");
    authored
        .place_text_box_with_author(
            0,
            Rect {
                x0: 72.0,
                y0: 360.0,
                x1: 220.0,
                y1: 400.0,
            },
            &model,
            &TextBoxStyle {
                size: 12.0,
                color: Rgb { r: 0, g: 0, b: 0 },
                align: TextAlign::Left,
            },
            None,
            name,
        )
        .expect("tb");
    let authored_parents = authored.page_annotations(0).expect("authored parents");
    authored
        .add_reply(0, authored_parents[1].id, "Authored reply", name)
        .expect("reply");

    let bytes_authored = saved(&authored);
    common::check_qpdf_bytes(&bytes_authored);
    let reopened = PdfDocument::from_bytes(&bytes_authored).expect("reopen authored");
    let listed = reopened.page_annotations(0).expect("listed");
    assert_eq!(listed.len(), 7);
    for a in &listed {
        assert_eq!(
            a.author.as_deref(),
            Some("王小明"),
            "missing /T on {:?}",
            a.kind
        );
        assert!(a.date.is_none());
    }
    assert_eq!(listed[1].replies.len(), 1);
    assert_eq!(listed[1].replies[0].author.as_deref(), Some("王小明"));
    assert!(listed[1].replies[0].date.is_none());

    // Privacy export and sanitize (hidden_data = true) strip the display name `/T`.
    let mut priv_out = Vec::new();
    reopened
        .privacy_copy(&[0x42; 16], &mut priv_out)
        .expect("privacy copy");
    let priv_doc = PdfDocument::from_bytes(&priv_out).expect("reopen privacy");
    for a in priv_doc.page_annotations(0).expect("priv annots") {
        assert!(a.author.is_none(), "privacy export kept /T on {:?}", a.kind);
        for r in &a.replies {
            assert!(r.author.is_none(), "privacy export kept /T on reply");
        }
    }

    let mut san_out = Vec::new();
    reopened
        .sanitized_copy(
            &[0x24; 16],
            SanitizeOptions {
                actions: true,
                attachments: true,
                form_scripts: true,
                xfa: true,
                rich_media: true,
                hidden_data: true,
                annotations: SanitizeAnnotations::Keep,
                keep_web_links: false,
            },
            &mut san_out,
        )
        .expect("sanitize");
    let san_doc = PdfDocument::from_bytes(&san_out).expect("reopen sanitized");
    for a in san_doc.page_annotations(0).expect("san annots") {
        assert!(a.author.is_none(), "sanitize kept /T on {:?}", a.kind);
        for r in &a.replies {
            assert!(r.author.is_none(), "sanitize kept /T on reply");
        }
    }
}

#[test]
fn cascade_deletion_middle_reply_cross_page_unlink_redaction_and_delete_page() {
    // 1. Deleting a middle reply removes it and its child reply while keeping parent and sibling.
    let mut doc =
        PdfDocument::from_bytes(&corpus("benign/annotation-replies.pdf")).expect("open corpus");
    let annots = doc.page_annotations(0).expect("annots");
    let parent = annots
        .iter()
        .find(|a| a.text.as_deref() == Some("Parent discussion note"))
        .expect("parent");
    let reply1_id = parent.replies[0].id; // "First reply" -> has child "Nested reply"
    doc.delete_annotation(0, reply1_id)
        .expect("delete middle reply");
    let after_mid = doc.page_annotations(0).expect("after mid");
    let parent_after = after_mid
        .iter()
        .find(|a| a.id == parent.id)
        .expect("parent stays");
    assert_eq!(parent_after.replies.len(), 1); // only long_reply remains
    let mid_bytes = saved(&doc);
    common::check_qpdf_bytes(&mid_bytes);
    assert!(!contains(&mid_bytes, b"First reply"));
    assert!(!contains(&mid_bytes, b"Nested reply"));

    // 2. Deleting the parent deletes the remaining reply and the hidden review state too.
    doc.delete_annotation(0, parent.id).expect("delete parent");
    let parent_del_bytes = saved(&doc);
    common::check_qpdf_bytes(&parent_del_bytes);
    assert!(!contains(&parent_del_bytes, b"Parent discussion note"));
    assert!(!contains(&parent_del_bytes, b"Accepted set by Reviewer A"));

    // 3. Deleting the page 2 target note keeps page 1's cross-page /IRT note and unlinks its /IRT to null.
    let page2_annots = doc.page_annotations(1).expect("page 2");
    assert_eq!(page2_annots.len(), 1);
    doc.delete_annotation(1, page2_annots[0].id)
        .expect("delete page 2 target");
    let unlink_bytes = saved(&doc);
    common::check_qpdf_bytes(&unlink_bytes);
    assert!(!contains(&unlink_bytes, b"Page 2 target note"));
    let reopened = PdfDocument::from_bytes(&unlink_bytes).expect("reopen");
    assert!(
        reopened
            .page_annotations(0)
            .unwrap()
            .iter()
            .any(|a| a.text.as_deref() == Some("Cross-page IRT note"))
    );
    let raw = MuPdf::from_bytes(&unlink_bytes).expect("raw");
    let p0 = raw.load_pdf_page(0).expect("p0");
    let cross_dict = p0
        .annotations()
        .find(|a| a.contents().ok().flatten() == Some("Cross-page IRT note"))
        .expect("cross-page note")
        .object();
    assert!(
        cross_dict
            .get_dict("IRT")
            .unwrap()
            .is_none_or(|v| v.is_null().unwrap()),
        "cross-page /IRT must be unlinked to null"
    );

    // 4. Redaction counts and removes the whole reply thread (even replies whose rects are elsewhere!).
    let mut red =
        PdfDocument::from_bytes(&corpus("benign/annotation-replies.pdf")).expect("open for redact");
    // Mark only over Parent discussion note [72 640 92 660] -> page space y = 132..152, x = 72..92.
    // Its replies are at x=300..440 (outside the redaction box!).
    red.add_redaction(
        0,
        Rect {
            x0: 65.0,
            y0: 125.0,
            x1: 100.0,
            y1: 160.0,
        },
    )
    .expect("mark redaction");
    let summary = red.redaction_summary().expect("redaction summary");
    // Parent + reply1 + reply2 + review_state + long_reply = 5 annotations!
    assert_eq!(
        summary.annotations, 5,
        "summary must include entire reply thread"
    );
    red.apply_redactions().expect("apply redactions");
    let red_bytes = saved(&red);
    common::check_qpdf_bytes(&red_bytes);
    for gone in [
        &b"Parent discussion note"[..],
        b"First reply",
        b"Nested reply",
        b"Accepted set by Reviewer A",
    ] {
        assert!(
            !contains(&red_bytes, gone),
            "redacted reply text leaked: {}",
            String::from_utf8_lossy(gone)
        );
    }

    // 5. Deleting page 2 unlinks cross-page /IRT from page 1 as well.
    let mut del_page =
        PdfDocument::from_bytes(&corpus("benign/annotation-replies.pdf")).expect("open");
    del_page.delete_pages(&[1]).expect("delete page 2");
    let del_page_bytes = saved(&del_page);
    common::check_qpdf_bytes(&del_page_bytes);
    assert!(!contains(&del_page_bytes, b"Page 2 target note"));
}

/// Helper returning Err if any annotation in `bytes` has `/T`, `/M`, `/CreationDate`, or `/NM`.
fn check_no_identifying_fields(bytes: &[u8]) -> Result<(), String> {
    let raw = MuPdf::from_bytes(bytes).map_err(|e| e.to_string())?;
    for i in 0..raw.page_count().map_err(|e| e.to_string())? {
        let page = raw.load_pdf_page(i).map_err(|e| e.to_string())?;
        for annot in page.annotations() {
            let dict = annot.object();
            for key in ["T", "M", "CreationDate", "NM"] {
                if dict.get_dict(key).map_err(|e| e.to_string())?.is_some() {
                    return Err(format!("found /{key}"));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn negative_controls_catch_unexpected_author_and_missing_cascade_or_unlink() {
    // 1. Negative control for author metadata: empty display name passes; writing /T fails the check.
    let mut without_author =
        PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    without_author
        .add_note_with_author(0, Point { x: 72.0, y: 120.0 }, "Plain note", None)
        .expect("note");
    let pid = without_author.page_annotations(0).unwrap()[0].id;
    without_author
        .add_reply(0, pid, "Plain reply", None)
        .expect("reply");
    assert!(check_no_identifying_fields(&saved(&without_author)).is_ok());

    let mut with_author = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
    with_author
        .add_note_with_author(0, Point { x: 72.0, y: 120.0 }, "Authored note", None)
        .expect("note");
    let apid = with_author.page_annotations(0).unwrap()[0].id;
    with_author
        .add_reply(0, apid, "Authored reply", Some("Alice"))
        .expect("reply");
    assert!(
        check_no_identifying_fields(&saved(&with_author)).is_err(),
        "negative control: writing /T must fail the no-identifying-fields check"
    );

    // 2. Negative control for cascade delete & cross-page unlink:
    // Calling raw MuPDF `delete_annotation` without cascade leaves same-page reply text behind,
    // and without `unlink` leaves cross-page `/IRT` pointing at the deleted object number.
    let raw = MuPdf::from_bytes(&corpus("benign/annotation-replies.pdf")).expect("open raw");
    let mut p0 = raw.load_pdf_page(0).expect("p0");
    let parent_raw = p0
        .annotations()
        .find(|a| a.contents().ok().flatten() == Some("Parent discussion note"))
        .expect("parent raw");
    p0.delete_annotation(parent_raw).expect("raw delete parent");
    let mut p1 = raw.load_pdf_page(1).expect("p1");
    let p2_target = p1.annotations().next().expect("p2 target");
    let p2_target_xref = p2_target.xref().expect("xref");
    p1.delete_annotation(p2_target).expect("raw delete p2");
    let mut raw_bytes = Vec::new();
    let mut opts = mupdf::pdf::PdfWriteOptions::default();
    opts.set_garbage(true);
    raw.write_to_with_options(&mut raw_bytes, opts)
        .expect("write raw");
    // Without cascade delete, the reply text survives in the rewritten PDF!
    assert!(
        contains(&raw_bytes, b"First reply"),
        "negative control: without cascade delete, reply text survives"
    );
    // Without unlink, the cross-page note's /IRT still points at the deleted page-2 object number!
    let raw_reopened = MuPdf::from_bytes(&raw_bytes).expect("reopen raw");
    let cross_raw = raw_reopened
        .load_pdf_page(0)
        .unwrap()
        .annotations()
        .find(|a| a.contents().ok().flatten() == Some("Cross-page IRT note"))
        .expect("cross raw")
        .object();
    assert_eq!(
        cross_raw
            .get_dict("IRT")
            .unwrap()
            .and_then(|v| v.as_indirect().ok()),
        Some(p2_target_xref),
        "negative control: without unlink, cross-page /IRT still holds the deleted xref"
    );
}
