//! Looking for form fields on real pages and adding them (B9-09, #929, ADR 0030).

#[allow(dead_code)]
mod common;

use std::path::PathBuf;

use common::{build_pdf, check_qpdf_bytes};
use ipc_contract::form_detection::{DetectedField, FieldDetection, NewField};
use ipc_contract::types::{
    FormEditUnusable, NewFieldKind, NewFieldProperties, PageFieldProperties, Rect,
};
use ipc_contract::validate::Validate;
use pdf_worker::engine::{EngineError, PdfDocument};

fn corpus(rel: &str) -> PdfDocument {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(rel);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read corpus {rel}: {e}"));
    PdfDocument::open(&bytes, None).unwrap()
}

fn detect(document: &PdfDocument, page: u32) -> FieldDetection {
    let result = document.detect_form_fields(page).unwrap();
    result.validate().unwrap();
    result
}

fn found(document: &PdfDocument, page: u32) -> Vec<DetectedField> {
    match detect(document, page) {
        FieldDetection::Found(fields) => fields,
        other => panic!("expected suggestions, got {other:?}"),
    }
}

fn names(fields: &[DetectedField]) -> Vec<&str> {
    fields.iter().map(|field| field.name.as_str()).collect()
}

/// `fields` as the app sends them back.
fn accepted(fields: &[DetectedField]) -> Vec<NewField> {
    fields
        .iter()
        .map(|field| NewField {
            field_kind: field.kind,
            rect: field.rect,
            properties: NewFieldProperties {
                name: Some(field.name.clone()),
                tooltip: (!field.label.is_empty()).then(|| field.label.clone()),
                ..NewFieldProperties::default()
            },
        })
        .collect()
}

fn names_on(document: &PdfDocument, page: u32) -> Vec<String> {
    match document.page_field_properties(page).unwrap() {
        PageFieldProperties::Usable { fields } => fields.into_iter().map(|f| f.name).collect(),
        other => panic!("expected usable fields, got {other:?}"),
    }
}

/// An object of its own, not written in the page's resources: MuPDF compares such a font with
/// those of every open document, also of one that another test's thread is changing just then.
/// (The worker has all its documents on one thread.)
const SHARED_FONT: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";

/// A page with only `content` on it.
fn drawn(content: &str) -> PdfDocument {
    let bytes = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font \
         << /F1 5 0 R >> >> >>"
            .to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        SHARED_FONT.to_owned(),
    ]);
    PdfDocument::open(&bytes, None).unwrap()
}

fn close(actual: &Rect, expected: [f32; 4]) {
    let sides = [actual.x0, actual.y0, actual.x1, actual.y1];
    for (a, b) in sides.iter().zip(expected) {
        assert!((a - b).abs() < 2.0, "{actual:?} is not about {expected:?}");
    }
}

#[test]
fn a_printed_form_gives_the_fields_it_has_places_for() {
    let document = corpus("benign/form-detection.pdf");
    let fields = found(&document, 0);
    assert_eq!(
        names(&fields),
        [
            "Name",
            "Phone",
            "姓名",
            "電話",
            "Address",
            "Yes",
            "No",
            "Item",
            "Amount",
            "Item_2",
            "Amount_2",
            "Comments",
            "Signature"
        ]
    );
    for field in &fields {
        let checkbox = matches!(field.name.as_str(), "Yes" | "No");
        assert_eq!(field.kind == NewFieldKind::Checkbox, checkbox, "{field:?}");
    }
    assert_eq!(fields[0].label, "Name:");
    // Page space: 792 minus the y of the file.
    close(&fields[0].rect, [110.0, 75.0, 300.0, 94.0]);
    close(&fields[4].rect, [131.0, 143.0, 539.0, 163.0]);
    close(&fields[5].rect, [72.0, 186.0, 82.0, 196.0]);
    close(&fields[11].rect, [73.0, 373.0, 539.0, 451.0]);
}

#[test]
fn a_turned_page_gives_the_same_as_an_upright_one() {
    let document = corpus("benign/form-detection.pdf");
    let fields = found(&document, 1);
    assert_eq!(names(&fields), ["Date", "City", "Agree"]);
    // The page is 792 by 612 as it is shown.
    close(&fields[0].rect, [110.0, 95.0, 300.0, 114.0]);
    close(&fields[1].rect, [111.0, 139.0, 409.0, 159.0]);
    close(&fields[2].rect, [72.0, 182.0, 82.0, 192.0]);
}

#[test]
fn a_place_with_a_field_is_left_out_and_its_name_is_not_used_again() {
    let mut document = corpus("benign/form-detection.pdf");
    let fields = found(&document, 2);
    // The field on the line of "Name:" is called Email.
    assert_eq!(names(&fields), ["Email_2"]);
    document.add_fields(2, &accepted(&fields)).unwrap();
    assert!(found(&document, 2).is_empty());
}

#[test]
fn plain_text_with_rules_frames_and_a_full_table_gives_nothing() {
    let document = corpus("benign/form-detection.pdf");
    assert_eq!(found(&document, 3), []);
    // Ordinary documents of the corpus, with their tables and lines.
    for name in [
        "benign/docx-paragraphs.pdf",
        "benign/single-page.pdf",
        "benign/contract-v1.pdf",
        "benign/outline-3-levels.pdf",
        "benign/image-only.pdf",
    ] {
        assert_eq!(found(&corpus(name), 0), [], "{name}");
    }
}

#[test]
fn accepted_fields_are_made_saved_and_not_suggested_again() {
    let mut document = corpus("benign/form-detection.pdf");
    for page in 0..2 {
        let fields = found(&document, page);
        document.add_fields(page, &accepted(&fields)).unwrap();
        assert_eq!(names_on(&document, page), names(&fields));
        assert!(found(&document, page).is_empty());
    }
    let mut saved = Vec::new();
    document.save_checked(&mut saved).unwrap();
    check_qpdf_bytes(&saved);
    let reopened = PdfDocument::open(&saved, None).unwrap();
    assert_eq!(names_on(&reopened, 0).len(), 13);
    assert_eq!(names_on(&reopened, 1), ["Date", "City", "Agree"]);
    let PageFieldProperties::Usable { fields } = reopened.page_field_properties(0).unwrap() else {
        panic!("not usable");
    };
    assert_eq!(fields[2].tooltip, "姓名：");
}

#[test]
fn one_field_that_cannot_be_made_means_none_is() {
    let mut document = corpus("benign/form-detection.pdf");
    let good = accepted(&found(&document, 0)[..2]);
    let refuse = |document: &mut PdfDocument, page: u32, change: &dyn Fn(&mut NewField)| {
        let mut fields = good.clone();
        change(&mut fields[1]);
        let error = document.add_fields(page, &fields).unwrap_err();
        assert!(
            matches!(
                error,
                EngineError::InvalidEdit(_) | EngineError::PageOutOfRange(_)
            ),
            "{error:?}"
        );
    };
    refuse(&mut document, 0, &|field| field.rect.x1 = 700.0);
    // The name the field on page three has.
    refuse(&mut document, 0, &|field| {
        field.properties.name = Some("Email".to_owned());
    });
    refuse(&mut document, 0, &|field| {
        field.properties.name = Some("Name".to_owned());
    });
    refuse(&mut document, 0, &|field| {
        field.field_kind = NewFieldKind::Signature;
    });
    refuse(&mut document, 4, &|_| {});
    assert!(document.add_fields(0, &[]).is_err());
    assert!(names_on(&document, 0).is_empty());
    document.add_fields(0, &good).unwrap();
    assert_eq!(names_on(&document, 0), ["Name", "Phone"]);
}

#[test]
fn documents_whose_form_cannot_be_edited_say_why() {
    assert_eq!(
        detect(&corpus("benign/signed.pdf"), 0),
        FieldDetection::Unusable(FormEditUnusable::Signed)
    );
    assert_eq!(
        detect(&corpus("malicious/xfa.pdf"), 0),
        FieldDetection::Unusable(FormEditUnusable::Xfa)
    );
    assert_eq!(
        detect(&corpus("malformed/form-fields-not-array.pdf"), 0),
        FieldDetection::Unusable(FormEditUnusable::Malformed)
    );
    assert!(matches!(
        corpus("benign/single-page.pdf").detect_form_fields(1),
        Err(EngineError::PageOutOfRange(1))
    ));
}

#[test]
fn a_page_beyond_the_limits_is_too_complex_and_the_next_one_still_works() {
    let document = corpus("malformed/form-detection-grid.pdf");
    let started = std::time::Instant::now();
    assert_eq!(detect(&document, 0), FieldDetection::TooComplex);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(names(&found(&document, 1)), ["Name"]);

    // One path with more points than are looked at, and more words than are.
    let zigzag: String = (0..25_000)
        .map(|n| format!("{} {} l ", n % 600, n % 700))
        .collect();
    assert_eq!(
        detect(&drawn(&format!("0 0 m {zigzag} S")), 0),
        FieldDetection::TooComplex
    );
    let words: String = (0..5_000)
        .map(|n| {
            format!(
                "1 0 0 1 {} {} Tm (a) Tj ",
                10 + 30 * (n % 20),
                780.0 - 3.0 * (n / 20) as f32
            )
        })
        .collect();
    assert_eq!(
        detect(&drawn(&format!("BT /F1 2 Tf {words} ET")), 0),
        FieldDetection::TooComplex
    );
}

#[test]
fn paint_that_is_not_seen_makes_no_field_and_fills_none() {
    let label = "BT /F1 12 Tf 72 700 Td (Name:) Tj ET ";
    let line = "110 698 m 300 698 l S";
    let count = |content: &str| found(&drawn(content), 0).len();
    assert_eq!(count(&format!("{label}{line}")), 1);
    // White on white, a thick bar, and a slanted line.
    assert_eq!(count(&format!("{label}1 G {line}")), 0);
    assert_eq!(count(&format!("{label}12 w {line}")), 0);
    assert_eq!(count(&format!("{label}110 698 m 300 704 l S")), 0);
    // A box with a pale background is empty, with a dark one or a cross it is not.
    let boxed = "110 690 190 24 re S";
    assert_eq!(count(&format!("0.95 g 110 690 190 24 re f {boxed}")), 1);
    assert_eq!(count(&format!("0.2 g 110 690 190 24 re f {boxed}")), 0);
    assert_eq!(
        count(&format!(
            "{boxed} 110 690 m 300 714 l S 110 714 m 300 690 l S"
        )),
        0
    );
}

/// Positions and sizes that are no numbers, or far outside the page, are no suggestions and no
/// crash.
#[test]
fn absurd_coordinates_give_nothing() {
    for content in [
        "1e30 0 0 1e30 0 0 cm 0 0 10 10 re S 0 0 m 1e30 1e30 l S",
        "0 0 0 0 0 0 cm 0 0 10 10 re S",
        "BT /F1 1e20 Tf 72 700 Td (Name:) Tj ET 110 698 m 1e25 698 l S",
        "-9999999 -9999999 99999999 99999999 re S",
    ] {
        if let FieldDetection::Found(fields) = detect(&drawn(content), 0) {
            assert_eq!(fields, [], "{content}");
        }
    }
    // A page of no size worth mentioning.
    let tiny = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1 1] >>".to_owned(),
    ]);
    assert_eq!(found(&PdfDocument::open(&tiny, None).unwrap(), 0), []);
}

/// What a pattern's tile or a mask draws is not at that place of the page; a picture is.
#[test]
fn tiles_and_masks_make_no_field_and_a_picture_fills_a_box() {
    let label = "BT /F1 12 Tf 72 700 Td (Name:) Tj ET ";
    let line = "110 698 m 300 698 l S";
    let boxed = "110 600 190 24 re S";
    let stream = |entries: &str, content: &str| {
        format!(
            "<< {entries} /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        )
    };
    let count = |content: &str| {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << \
             /Font << /F1 8 0 R >> \
             /Pattern << /P1 5 0 R >> /ExtGState << /Masked << /SMask << /S /Luminosity /G 6 0 R \
             >> >> >> /XObject << /Im1 7 0 R >> >> >>"
                .to_owned(),
            stream("", content),
            stream(
                "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 306 99] \
                 /XStep 306 /YStep 99 /Resources << >>",
                "110 8 m 300 8 l S",
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Group << /S /Transparency \
                 /CS /DeviceGray >> /Resources << >>",
                line,
            ),
            stream(
                "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray \
                 /BitsPerComponent 8",
                "x",
            ),
            SHARED_FONT.to_owned(),
        ]);
        found(&PdfDocument::open(&bytes, None).unwrap(), 0).len()
    };
    assert_eq!(count(&format!("{label}{line}")), 1);
    // A tile that is drawn more than once: a single one is part of the page.
    let low = "BT /F1 12 Tf 72 10 Td (Name:) Tj ET ";
    assert_eq!(count(&format!("{low} 110 8 m 300 8 l S")), 1);
    let pattern = "/Pattern cs /P1 scn 0 0 612 792 re f";
    assert_eq!(count(&format!("{low}{pattern}")), 0);
    let masked = "q /Masked gs 0.5 g 400 100 50 50 re f Q";
    assert_eq!(count(&format!("{label}{masked}")), 0);
    // Afterwards the page's own lines count again.
    assert_eq!(count(&format!("{label}{masked} {line}")), 1);
    assert_eq!(count(boxed), 1);
    assert_eq!(
        count(&format!("{boxed} q 20 0 0 20 120 602 cm /Im1 Do Q")),
        0
    );
}

#[test]
fn a_page_with_more_fields_than_are_listed_gets_no_suggestions() {
    let page = |fields: usize| {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{}] /Contents 5 0 R >>",
                "4 0 R ".repeat(fields)
            ),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /Rect [10 10 30 30] >>".to_owned(),
            "<< /Length 23 >>\nstream\n110 600 190 24 re S    \nendstream".to_owned(),
        ]);
        PdfDocument::open(&bytes, None)
            .unwrap()
            .detect_form_fields(0)
            .unwrap()
    };
    assert!(matches!(page(5_000), FieldDetection::Found(fields) if fields.len() == 1));
    assert_eq!(page(5_001), FieldDetection::TooComplex);
}
