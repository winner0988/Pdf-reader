//! Importing form data into a document (B9-05, #905, ADR 0042): what is exported comes back the
//! same in every format, and what cannot be filled in is counted, never written. What the readers
//! of the files refuse is tested in `src/engine/form_data/tests.rs`.

#[allow(dead_code)]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::build_pdf;
use ipc_contract::form_data::{FormDataFormat, serialize};
use ipc_contract::limits::{MAX_FIELD_VALUE_BYTES, MAX_FORM_IMPORT_BYTES};
use ipc_contract::types::{FieldId, FormDataRefusalReason, FormDataSkipCounts};
use ipc_contract::validate::{Validate, check_prepared_form_data};
use ipc_contract::worker::{
    FieldWidget, ParsedFormData, ParsedFormDataOutcome, PreparedFieldValue, WorkerEdit,
    WorkerRequest, WorkerResponse,
};
use pdf_worker::engine::{EngineError, PdfDocument};
use worker_host::{HostConfig, WorkerHost};

const FORMATS: [FormDataFormat; 4] = [
    FormDataFormat::Fdf,
    FormDataFormat::Xfdf,
    FormDataFormat::Xml,
    FormDataFormat::Csv,
];

fn corpus_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn corpus(name: &str) -> Vec<u8> {
    std::fs::read(corpus_path(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn sample() -> PdfDocument {
    PdfDocument::from_bytes(&corpus("benign/form-data-export.pdf")).expect("open the sample")
}

fn values(document: &PdfDocument) -> BTreeMap<String, String> {
    let data = document.form_data_export().expect("form_data_export");
    data.fields
        .into_iter()
        .map(|field| (field.name, field.value))
        .collect()
}

fn parse(document: &PdfDocument, format: FormDataFormat, raw: &[u8]) -> ParsedFormData {
    let outcome = document
        .parse_form_data(format, raw)
        .expect("parse_form_data");
    outcome
        .validate()
        .expect("the outcome is within its limits");
    match outcome {
        ParsedFormDataOutcome::Parsed(parsed) => parsed,
        ParsedFormDataOutcome::Refused(reason) => panic!("refused: {reason:?}"),
    }
}

/// A CSV file with `fields`.
fn csv(fields: &[(&str, &str)]) -> Vec<u8> {
    let row = |cells: Vec<&str>| {
        let cells: Vec<_> = cells
            .iter()
            .map(|cell| format!("\"{}\"", cell.replace('"', "\"\"")))
            .collect();
        cells.join(",")
    };
    let (names, values) = fields.iter().copied().unzip();
    format!("{}\r\n{}\r\n", row(names), row(values)).into_bytes()
}

fn reopened(document: &PdfDocument) -> PdfDocument {
    let mut saved = Vec::new();
    document.save_checked(&mut saved).expect("save_checked");
    PdfDocument::from_bytes(&saved).expect("open the saved copy")
}

#[test]
fn every_format_brings_back_what_was_exported() {
    let original = sample();
    let before = values(&original);
    let exported = original.form_data_export().unwrap();
    assert_eq!(before.len(), 10);

    for format in FORMATS {
        let raw = serialize(&exported, r"C:\Users\someone\form-data-export.pdf", format);
        let mut document = sample();
        document.reset_form().expect("reset_form");
        assert!(
            values(&document)
                .iter()
                .all(|(_, v)| v.is_empty() || v == "Off")
        );

        let parsed = parse(&document, format, &raw);
        assert_eq!(parsed.fields.len(), before.len(), "{format:?}");
        assert_eq!(parsed.skipped, FormDataSkipCounts::default(), "{format:?}");
        assert_eq!(parsed.ignored, 0);
        assert_eq!(
            parsed.source_name.as_deref(),
            matches!(format, FormDataFormat::Fdf | FormDataFormat::Xfdf)
                .then_some("form-data-export.pdf"),
            "{format:?}"
        );
        // Reading the file changed nothing.
        assert!(
            values(&document)
                .iter()
                .all(|(_, v)| v.is_empty() || v == "Off")
        );

        document.import_form_data(&parsed.fields).expect("import");
        assert_eq!(values(&document), before, "{format:?}");
        assert_eq!(values(&reopened(&document)), before, "{format:?}");
    }
}

#[test]
fn a_cleared_form_comes_back_cleared() {
    let mut cleared = sample();
    cleared.reset_form().unwrap();
    let expected = values(&cleared);
    let exported = cleared.form_data_export().unwrap();
    for format in FORMATS {
        let mut document = sample();
        let parsed = parse(&document, format, &serialize(&exported, "a.pdf", format));
        assert_eq!(parsed.skipped, FormDataSkipCounts::default(), "{format:?}");
        document.import_form_data(&parsed.fields).expect("import");
        // Every radio button of the group is off, which no click can do.
        assert_eq!(values(&document), expected, "{format:?}");
    }
}

#[test]
fn files_of_other_programs_fill_in_the_form() {
    for (file, format, expected) in [
        (
            "form-data/fields.fdf",
            FormDataFormat::Fdf,
            &[
                ("name", "caf\u{E9} \u{2022} (one) (two)"),
                ("申請人.姓名", "陳小華"),
                ("申請人.1st addr/zip", "100"),
                ("agree", "Off"),
                ("size", "Large"),
                ("country", "JP"),
            ][..],
        ),
        (
            "form-data/annotations.xfdf",
            FormDataFormat::Xfdf,
            &[("name", "New name")],
        ),
        (
            "form-data/original-names.xml",
            FormDataFormat::Xml,
            &[
                ("name", "New name"),
                ("申請人.姓名", "陳小華"),
                ("申請人.1st addr/zip", "100"),
            ],
        ),
        (
            "form-data/unix-lines.csv",
            FormDataFormat::Csv,
            &[
                ("name", "New name"),
                ("country", "JP"),
                ("notes", "one\ntwo, \"three\""),
            ],
        ),
    ] {
        let mut document = sample();
        let mut after = values(&document);
        for (name, value) in expected {
            assert!(after.insert((*name).into(), (*value).into()).is_some());
        }
        let parsed = parse(&document, format, &corpus(file));
        assert_eq!(parsed.skipped.total(), 0, "{file}");
        assert_eq!(parsed.fields.len(), expected.len(), "{file}");
        document.import_form_data(&parsed.fields).expect("import");
        assert_eq!(values(&document), after, "{file}");
    }
}

#[test]
fn what_cannot_be_filled_in_is_counted_and_left_alone() {
    let mut document = sample();
    let before = values(&document);
    let raw = csv(&[
        ("name", "New name"),
        ("Name", "the case differs"),
        ("no such field", "x"),
        ("申請人", "a field without a widget of its own"),
        ("", "no name"),
        ("hidden_track", "x"),
        ("noview_track", "x"),
        ("secret_pw", "x"),
        ("push_btn", "x"),
        ("sig_field", "x"),
        ("申請人.姓名", "two\nlines"),
        ("agree", "yes"),
        ("size", "Huge"),
        ("country", "Taiwan"),
        ("fruit", "x"),
    ]);
    let parsed = parse(&document, FormDataFormat::Csv, &raw);
    assert_eq!(
        parsed.skipped,
        FormDataSkipCounts {
            unknown_field: 4,
            hidden: 2,
            read_only: 0,
            button: 1,
            signature: 1,
            password: 1,
            invalid_value: 5,
        }
    );
    assert_eq!(parsed.fields.len(), 1);
    document.import_form_data(&parsed.fields).expect("import");
    let mut after = before;
    after.insert("name".into(), "New name".into());
    assert_eq!(values(&document), after);

    let mut saved = Vec::new();
    document.save_checked(&mut saved).unwrap();
    for (secret, count) in [("TOP_SECRET_PW_905", 1), ("HIDDEN_SECRET_905", 1)] {
        let found = saved
            .windows(secret.len())
            .filter(|part| *part == secret.as_bytes())
            .count();
        assert_eq!(found, count, "{secret} is as it was");
    }
}

/// Two pages, with: `read` that is read-only; `short` of at most three characters; `both`, one
/// field with a widget on each page; and two radio groups called `twin`.
fn small_form() -> PdfDocument {
    form_with("5 0 R 6 0 R 8 0 R 11 0 R")
}

/// The small form with `annots` on its first page.
fn form_with(annots: &str) -> PdfDocument {
    let state = |on: &str| format!("/AP << /N << /{on} 20 0 R /Off 20 0 R >> >> /AS /Off");
    let widget = |page: u32, body: &str| {
        format!("<< /Type /Annot /Subtype /Widget /Rect [10 10 90 30] /F 4 /P {page} 0 R {body} >>")
    };
    let group = |kid: u32| format!("<< /FT /Btn /Ff 32768 /T (twin) /V /Off /Kids [{kid} 0 R] >>");
    PdfDocument::from_bytes(&build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R 7 0 R 10 0 R 12 0 R] \
         /DA (/Helv 11 Tf 0 g) >> >>"
            .to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [{annots}] >>"),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [9 0 R 13 0 R] >>".to_owned(),
        widget(3, "/FT /Tx /Ff 1 /T (read) /V (kept)"),
        widget(3, "/FT /Tx /MaxLen 3 /T (short) /V (abc)"),
        "<< /FT /Tx /T (both) /V (old) /Kids [8 0 R 9 0 R] >>".to_owned(),
        widget(3, "/Parent 7 0 R"),
        widget(4, "/Parent 7 0 R"),
        group(11),
        widget(3, &format!("/Parent 10 0 R {}", state("One"))),
        group(13),
        widget(4, &format!("/Parent 12 0 R {}", state("Two"))),
        "null".to_owned(),
        "null".to_owned(),
        "null".to_owned(),
        "null".to_owned(),
        "null".to_owned(),
        "null".to_owned(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 9 9] /Length 0 >>\nstream\n\nendstream"
            .to_owned(),
    ]))
    .expect("open the small form")
}

fn state_of(document: &PdfDocument, page: u32, group: u32) -> String {
    let fields = document.page_fields(page).unwrap();
    let field = fields
        .iter()
        .find(|field| field.group == FieldId(group))
        .expect("the group is on the page");
    field.value.clone()
}

#[test]
fn a_field_with_several_widgets_changes_as_one() {
    let mut document = small_form();
    let parsed = parse(
        &document,
        FormDataFormat::Csv,
        &csv(&[("read", "x"), ("short", "four"), ("both", "new")]),
    );
    assert_eq!(
        (parsed.skipped.read_only, parsed.skipped.invalid_value),
        (1, 1)
    );
    assert_eq!(parsed.skipped.total(), 2);
    assert_eq!(parsed.fields.len(), 1);
    assert_eq!(
        parsed.fields[0].widgets,
        [(0, 8), (1, 9)].map(|(page, field)| FieldWidget {
            page,
            field: FieldId(field),
        })
    );
    document.import_form_data(&parsed.fields).expect("import");
    for page in 0..2 {
        assert_eq!(state_of(&document, page, 7), "new");
    }
}

#[test]
fn a_widget_the_page_has_twice_is_filled_in_once() {
    let mut document = form_with("6 0 R 8 0 R 8 0 R 6 0 R 11 0 R 11 0 R");
    let parsed = parse(
        &document,
        FormDataFormat::Csv,
        &csv(&[("short", "new"), ("both", "new"), ("twin", "One")]),
    );
    assert_eq!(parsed.skipped.total(), 0);
    let widgets: Vec<_> = parsed.fields.iter().map(|f| f.widgets.len()).collect();
    assert_eq!(widgets, [1, 2, 2]);
    check_prepared_form_data(&parsed.fields).expect("the main process takes them");
    document.import_form_data(&parsed.fields).expect("import");
    assert_eq!(state_of(&document, 1, 7), "new");
    assert_eq!(state_of(&document, 0, 10), "One");
}

#[test]
fn of_two_groups_of_one_name_the_one_with_the_state_goes_on() {
    let mut document = small_form();
    for (value, on, off) in [("One", (0, 10), (1, 12)), ("Two", (1, 12), (0, 10))] {
        let parsed = parse(&document, FormDataFormat::Csv, &csv(&[("twin", value)]));
        assert_eq!(parsed.fields.len(), 1);
        assert_eq!(parsed.fields[0].widgets.len(), 2);
        document.import_form_data(&parsed.fields).expect("import");
        assert_eq!(state_of(&document, on.0, on.1), value);
        assert_eq!(state_of(&document, off.0, off.1), "Off");
    }
    let parsed = parse(&document, FormDataFormat::Csv, &csv(&[("twin", "Three")]));
    assert_eq!(parsed.skipped.invalid_value, 1);
}

#[test]
fn values_the_journal_could_not_keep_are_refused() {
    // One field, as long as a value may be, on many pages would do; many fields are simpler.
    let count = MAX_FORM_IMPORT_BYTES / MAX_FIELD_VALUE_BYTES as usize + 1;
    let first = 5;
    let kids: Vec<_> = (0..count).map(|i| format!("{} 0 R", first + i)).collect();
    let mut objects = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{}] /DA (/Helv 11 Tf 0 g) >> >>",
            kids.join(" ")
        ),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [{}] >>",
            kids.join(" ")
        ),
        "null".to_owned(),
    ];
    objects.extend((0..count).map(|i| {
        format!("<< /Type /Annot /Subtype /Widget /Rect [10 10 90 30] /F 4 /FT /Tx /T (f{i}) >>")
    }));
    let document = PdfDocument::from_bytes(&build_pdf(&objects)).expect("open");
    let names: Vec<_> = (0..count).map(|i| format!("f{i}")).collect();
    let value = "v".repeat(MAX_FIELD_VALUE_BYTES as usize);
    let all: Vec<_> = names.iter().map(|n| (n.as_str(), value.as_str())).collect();
    assert_eq!(
        document
            .parse_form_data(FormDataFormat::Csv, &csv(&all))
            .unwrap(),
        ParsedFormDataOutcome::Refused(FormDataRefusalReason::TooMuchData)
    );
    let parsed = parse(&document, FormDataFormat::Csv, &csv(&all[2..]));
    assert_eq!(parsed.fields.len(), count - 2);
    assert!(serde_json::to_vec(&parsed.fields).unwrap().len() <= MAX_FORM_IMPORT_BYTES);
}

#[test]
fn an_import_that_does_not_fit_the_document_changes_nothing() {
    let mut document = small_form();
    let field = |value: &str, widgets: &[(u32, u32)]| PreparedFieldValue {
        value: value.to_owned(),
        widgets: widgets
            .iter()
            .map(|&(page, field)| FieldWidget {
                page,
                field: FieldId(field),
            })
            .collect(),
    };
    let before = values(&document);
    let good = field("new", &[(0, 8), (1, 9)]);
    for bad in [
        vec![],
        vec![good.clone(), field("x", &[(0, 5)])],
        vec![good.clone(), field("four", &[(0, 6)])],
        vec![good.clone(), field("two\nlines", &[(0, 6)])],
        // On another page, on none, no field at all, and twice.
        vec![good.clone(), field("x", &[(1, 6)])],
        vec![good.clone(), field("x", &[(2, 6)])],
        vec![good.clone(), field("x", &[(0, 3)])],
        vec![good.clone(), field("x", &[(0, u32::MAX)])],
        vec![good.clone(), field("x", &[(1, 9)])],
        vec![good.clone(), field("x", &[])],
    ] {
        assert!(document.import_form_data(&bad).is_err(), "{bad:?}");
        assert_eq!(values(&document), before, "{bad:?}");
    }
    assert!(matches!(
        document.import_form_data(&[field("x", &[(2, 6)])]),
        Err(EngineError::PageOutOfRange(2))
    ));
    document.import_form_data(&[good]).expect("import");
    assert_eq!(values(&document)["both"], "new");

    // The password field of the sample, which is listed but never written.
    let mut document = sample();
    let password = document
        .page_fields(0)
        .unwrap()
        .into_iter()
        .find(|field| field.password)
        .expect("the sample has a password field");
    assert!(
        document
            .import_form_data(&[field("x", &[(0, password.id.0)])])
            .is_err()
    );
}

#[test]
fn the_sandboxed_worker_reads_a_file_and_fills_in_the_form() {
    let mut host = WorkerHost::new(
        PathBuf::from(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    );
    let (doc, _) = host
        .open(&corpus_path("benign/form-data-export.pdf"))
        .expect("open");
    let mut ask = |format, bytes| {
        let response = host
            .request(|request| WorkerRequest::ParseFormData {
                request,
                doc,
                format,
                bytes,
            })
            .expect("the worker answers");
        response.validate().expect("a valid response");
        match response {
            WorkerResponse::FormDataParsed { outcome, .. } => outcome,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        ask(FormDataFormat::Fdf, corpus("form-data/stream.fdf")),
        ParsedFormDataOutcome::Refused(FormDataRefusalReason::StreamForbidden)
    );
    let ParsedFormDataOutcome::Parsed(parsed) =
        ask(FormDataFormat::Fdf, corpus("form-data/active-content.fdf"))
    else {
        panic!("refused");
    };
    assert_eq!((parsed.fields.len(), parsed.ignored), (1, 5));

    let edited = host
        .request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::ImportFormData {
                fields: parsed.fields,
            },
        })
        .expect("edit");
    assert!(
        matches!(edited, WorkerResponse::Edited { .. }),
        "{edited:?}"
    );
    let WorkerResponse::FormDataExport { data, .. } = host
        .request(|request| WorkerRequest::FormDataExport { request, doc })
        .expect("export")
    else {
        panic!("no form data");
    };
    let name = data.fields.iter().find(|field| field.name == "name");
    assert_eq!(name.map(|field| field.value.as_str()), Some("New name"));
}
