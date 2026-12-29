//! Worker integration and second-reader tests for form data export (B9-05, #905, ADR 0042).
//!
//! Verifies:
//! - Worker `form_data_export()` lists every app-visible non-password field with its fully
//!   qualified name, kind, and current value (including unsaved edits).
//! - Password, hidden, NoView, push-button, and signature fields are excluded.
//! - Every serialized format round-trips through an independent second reader:
//!   - FDF via MuPDF (`PdfDocument::from_bytes` reading `/Root -> /FDF -> /Fields`)
//!   - XFDF via `quick-xml`
//!   - XML (Acrobat "Export Data") via `quick-xml` (handling `xfdf:original`)
//!   - CSV via an RFC 4180 parser (checking UTF-8 BOM, headers, single value row)

use std::collections::BTreeMap;
use std::path::Path;

use ipc_contract::form_data::{to_csv, to_fdf, to_xfdf, to_xml};
use ipc_contract::types::FieldKind;
use ipc_contract::validate::Validate;
use ipc_contract::worker::{ExportedFormData, ExportedFormField};
use mupdf::pdf::PdfObject;
use pdf_worker::engine::PdfDocument;
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};

fn corpus_bytes(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn open_corpus(name: &str) -> PdfDocument {
    PdfDocument::from_bytes(&corpus_bytes(name)).expect("open corpus pdf")
}

/// Reads an FDF file back using MuPDF and extracts `/F` and all leaf `(full_name, value)` pairs
/// from `/Root -> /FDF -> /Fields`.
fn read_fdf_with_mupdf(bytes: &[u8]) -> (Option<String>, BTreeMap<String, String>) {
    let doc = mupdf::pdf::PdfDocument::from_bytes(bytes).expect("MuPDF must open FDF");
    let root = doc.catalog().expect("FDF /Root");
    let fdf = root
        .get_dict("FDF")
        .expect("get /FDF")
        .expect("/FDF dictionary");
    let file_ref = fdf
        .get_dict("F")
        .expect("get /F")
        .map(|f| f.as_string().expect("/F string"));
    assert!(
        fdf.get_dict("ID").expect("get /ID").is_none(),
        "FDF must not contain /ID"
    );
    assert!(
        fdf.get_dict("JavaScript")
            .expect("get /JavaScript")
            .is_none(),
        "FDF must not contain /JavaScript"
    );

    let fields = fdf
        .get_dict("Fields")
        .expect("get /Fields")
        .expect("/Fields array");
    let mut map = BTreeMap::new();
    collect_fdf_fields(&fields, None, &mut map);
    (file_ref, map)
}

fn collect_fdf_fields(array: &PdfObject, prefix: Option<&str>, out: &mut BTreeMap<String, String>) {
    let len = array.len().expect("array len");
    for i in 0..len {
        let dict = array
            .get_array(i as i32)
            .expect("get array")
            .expect("field dict");
        let partial = dict
            .get_dict("T")
            .expect("get /T")
            .expect("/T")
            .as_string()
            .expect("/T string");
        let full = match prefix {
            Some(p) => format!("{p}.{partial}"),
            None => partial,
        };
        if let Some(v) = dict.get_dict("V").expect("get /V") {
            let value = if v.is_name().expect("is_name") {
                String::from_utf8(v.as_name().expect("as_name")).expect("UTF-8 PDF name")
            } else {
                v.as_string().expect("as_string")
            };
            assert!(
                out.insert(full.clone(), value).is_none(),
                "duplicate FDF field {full}"
            );
        }
        if let Some(kids) = dict.get_dict("Kids").expect("get /Kids") {
            collect_fdf_fields(&kids, Some(&full), out);
        }
    }
}

/// Reads an XFDF file back using `quick-xml`, returning `(<f href>, map of full_name -> value)`.
fn read_xfdf_with_quick_xml(bytes: &[u8]) -> (Option<String>, BTreeMap<String, String>) {
    let xml = std::str::from_utf8(bytes).expect("XFDF UTF-8");
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut in_value = false;
    let mut current_value = String::new();
    let mut href = None;
    let mut map = BTreeMap::new();

    loop {
        match reader.read_event_into(&mut buf).expect("valid XFDF XML") {
            Event::Start(e) => {
                let tag = e.name();
                match tag.as_ref() {
                    "field" => {
                        let name_attr = e
                            .attributes()
                            .filter_map(Result::ok)
                            .find(|a| a.key.as_ref() == "name")
                            .expect("field must have name attribute");
                        let name = name_attr
                            .normalized_value(XmlVersion::Explicit1_0)
                            .expect("unescape name");
                        stack.push(name.into_owned());
                    }
                    "value" => {
                        in_value = true;
                        current_value.clear();
                    }
                    "ids" | "annots" => {
                        panic!("unexpected element <{}> in form XFDF", tag.as_ref())
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                let tag = e.name();
                if tag.as_ref() == "f" {
                    let attr = e
                        .attributes()
                        .filter_map(Result::ok)
                        .find(|a| a.key.as_ref() == "href")
                        .expect("<f> must have href");
                    href = Some(
                        attr.normalized_value(XmlVersion::Explicit1_0)
                            .expect("unescape href")
                            .into_owned(),
                    );
                } else if tag.as_ref() == "value" {
                    let full = stack.join(".");
                    assert!(map.insert(full, String::new()).is_none());
                }
            }
            Event::Text(t) => {
                if in_value {
                    current_value.push_str(&t.xml_content(XmlVersion::Explicit1_0));
                }
            }
            Event::GeneralRef(r) => {
                if in_value {
                    let resolved = r.resolve_char_ref().expect("char ref");
                    if let Some(ch) = resolved {
                        current_value.push(ch);
                    } else {
                        let decoded = match r.as_ref() {
                            "amp" => '&',
                            "lt" => '<',
                            "gt" => '>',
                            "quot" => '"',
                            "apos" => '\'',
                            other => panic!("unexpected entity {other:?}"),
                        };
                        current_value.push(decoded);
                    }
                }
            }
            Event::End(e) => {
                let tag = e.name();
                match tag.as_ref() {
                    "value" => {
                        in_value = false;
                        let full = stack.join(".");
                        assert!(
                            map.insert(full.clone(), std::mem::take(&mut current_value))
                                .is_none(),
                            "duplicate XFDF field {full}"
                        );
                    }
                    "field" => {
                        stack.pop();
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    (href, map)
}

/// Reads Acrobat "Export Data" XML back using `quick-xml`, using `xfdf:original` when present.
fn read_xml_with_quick_xml(bytes: &[u8]) -> BTreeMap<String, String> {
    let xml = std::str::from_utf8(bytes).expect("XML UTF-8");
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut stack: Vec<(String, bool, String)> = Vec::new(); // (segment, has_child, text)
    let mut in_fields = false;
    let mut map = BTreeMap::new();

    loop {
        match reader.read_event_into(&mut buf).expect("valid XML") {
            Event::Start(e) => {
                let tag = e.name().as_ref().to_owned();
                if !in_fields {
                    assert_eq!(tag, "fields", "root element must be <fields>");
                    in_fields = true;
                } else {
                    if let Some(parent) = stack.last_mut() {
                        parent.1 = true;
                    }
                    let original = e
                        .attributes()
                        .filter_map(Result::ok)
                        .find(|a| a.key.as_ref() == "xfdf:original")
                        .map(|a| {
                            a.normalized_value(XmlVersion::Explicit1_0)
                                .expect("unescape original")
                                .into_owned()
                        });
                    let seg = original.unwrap_or(tag);
                    stack.push((seg, false, String::new()));
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.2.push_str(&t.xml_content(XmlVersion::Explicit1_0));
                }
            }
            Event::GeneralRef(r) => {
                if let Some(top) = stack.last_mut() {
                    if let Some(ch) = r.resolve_char_ref().expect("char ref") {
                        top.2.push(ch);
                    } else {
                        let decoded = match r.as_ref() {
                            "amp" => '&',
                            "lt" => '<',
                            "gt" => '>',
                            "quot" => '"',
                            "apos" => '\'',
                            other => panic!("unexpected entity {other:?}"),
                        };
                        top.2.push(decoded);
                    }
                }
            }
            Event::End(e) => {
                let tag = e.name();
                if tag.as_ref() == "fields" && stack.is_empty() {
                    in_fields = false;
                } else if let Some((_, has_child, text)) = stack.last() {
                    let has_child = *has_child;
                    let text = text.clone();
                    let full: String = stack
                        .iter()
                        .map(|(s, _, _)| s.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    stack.pop();
                    if !has_child {
                        assert!(
                            map.insert(full.clone(), text).is_none(),
                            "duplicate XML field {full}"
                        );
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

/// Strict RFC 4180 CSV reader verifying UTF-8 BOM and two rows (names, values).
fn read_csv_rfc4180(bytes: &[u8]) -> BTreeMap<String, String> {
    let text = std::str::from_utf8(bytes).expect("CSV UTF-8");
    let text = text.strip_prefix('\u{FEFF}').expect("CSV UTF-8 BOM");
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        let cell = if chars.peek() == Some(&'"') {
            chars.next();
            let mut val = String::new();
            loop {
                match chars.next().expect("unterminated quoted CSV cell") {
                    '"' if chars.peek() == Some(&'"') => {
                        chars.next();
                        val.push('"');
                    }
                    '"' => break,
                    c => val.push(c),
                }
            }
            val
        } else {
            let mut val = String::new();
            while let Some(&c) = chars.peek() {
                if matches!(c, ',' | '\r' | '\n') {
                    break;
                }
                val.push(c);
                chars.next();
            }
            val
        };
        row.push(cell);
        match chars.peek() {
            Some(&',') => {
                chars.next();
            }
            Some(&'\r') => {
                chars.next();
                assert_eq!(chars.next(), Some('\n'), "CSV must use CRLF");
                rows.push(std::mem::take(&mut row));
            }
            None => {
                rows.push(std::mem::take(&mut row));
                break;
            }
            other => panic!("unexpected CSV separator {other:?}"),
        }
    }
    assert_eq!(rows.len(), 2, "CSV must have header row and one value row");
    assert_eq!(rows[0].len(), rows[1].len(), "CSV column count mismatch");
    let mut map = BTreeMap::new();
    for (k, v) in rows[0].iter().zip(rows[1].iter()) {
        assert!(map.insert(k.clone(), v.clone()).is_none());
    }
    map
}

#[test]
fn exports_corpus_form_data_excludes_sensitive_fields_and_roundtrips_all_four_readers() {
    let doc = open_corpus("benign/form-data-export.pdf");
    let data = doc.form_data_export().expect("form_data_export");
    data.validate().expect("exported form data must validate");
    assert!(!data.truncated);

    let expected: BTreeMap<String, String> = BTreeMap::from([
        ("name".to_owned(), "林小明 <\"A\" & 'B'> )\\".to_owned()),
        ("notes".to_owned(), "第一行\n第二行, \"quoted\"".to_owned()),
        ("agree".to_owned(), "Yes".to_owned()),
        ("special_box".to_owned(), "Option #1 (A/B)".to_owned()),
        ("size".to_owned(), "Medium".to_owned()),
        ("country".to_owned(), "TW".to_owned()),
        ("fruit".to_owned(), "code_banana".to_owned()),
        ("申請人.姓名".to_owned(), "王大明".to_owned()),
        ("申請人.1st addr/zip".to_owned(), "100 臺北市".to_owned()),
        ("xml<tag>&\"1".to_owned(), "safe".to_owned()),
    ]);

    let actual: BTreeMap<String, String> = data
        .fields
        .iter()
        .map(|f| (f.name.clone(), f.value.clone()))
        .collect();
    assert_eq!(actual, expected);

    // Verify kinds are accurate so FDF knows which values are PDF Names vs text strings.
    let kind_of = |name: &str| {
        data.fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.kind)
            .expect("field present")
    };
    assert_eq!(kind_of("name"), FieldKind::Text);
    assert_eq!(kind_of("notes"), FieldKind::Text);
    assert_eq!(kind_of("agree"), FieldKind::Checkbox);
    assert_eq!(kind_of("special_box"), FieldKind::Checkbox);
    assert_eq!(kind_of("size"), FieldKind::Radio);
    assert_eq!(kind_of("country"), FieldKind::Combo);
    assert_eq!(kind_of("fruit"), FieldKind::List);

    let raw_path = r"C:\Users\SecretUser\Private\申請表.pdf";
    let fdf = to_fdf(&data, raw_path);
    let xfdf = to_xfdf(&data, raw_path);
    let xml = to_xml(&data);
    let csv = to_csv(&data);

    // Excluded field names and secrets must never appear in any output format.
    for (fmt, bytes) in [("FDF", &fdf), ("XFDF", &xfdf), ("XML", &xml), ("CSV", &csv)] {
        let text = String::from_utf8_lossy(bytes);
        for forbidden in [
            "secret_pw",
            "TOP_SECRET_PW_905",
            "hidden_track",
            "HIDDEN_SECRET_905",
            "noview_track",
            "NOVIEW_SECRET_905",
            "push_btn",
            "sig_field",
            "SecretUser",
            "Private",
            "/ID",
            "<ids",
        ] {
            assert!(
                !text.contains(forbidden),
                "{fmt} must not contain {forbidden:?}"
            );
        }
    }

    // Second reader 1: MuPDF reads FDF back.
    let (fdf_file, fdf_map) = read_fdf_with_mupdf(&fdf);
    assert_eq!(fdf_file.as_deref(), Some("申請表.pdf"));
    assert_eq!(fdf_map, expected);

    // Second reader 2: quick-xml reads XFDF back.
    let (xfdf_file, xfdf_map) = read_xfdf_with_quick_xml(&xfdf);
    assert_eq!(xfdf_file.as_deref(), Some("申請表.pdf"));
    assert_eq!(xfdf_map, expected);

    // Second reader 3: quick-xml reads Acrobat XML back.
    let xml_map = read_xml_with_quick_xml(&xml);
    assert_eq!(xml_map, expected);

    // Second reader 4: RFC 4180 parser reads CSV back.
    let csv_map = read_csv_rfc4180(&csv);
    assert_eq!(csv_map, expected);
}

#[test]
fn exports_current_unsaved_edits_including_radio_checkbox_and_choice_export_values() {
    let mut doc = open_corpus("benign/form-fields.pdf");
    let fields = doc.page_fields(0).expect("page_fields");
    let id_of = |label: &str| {
        fields
            .iter()
            .find(|f| f.label.as_deref() == Some(label))
            .map(|f| f.id)
            .unwrap_or_else(|| panic!("field {label:?} not found"))
    };
    let radio_large = fields
        .iter()
        .find(|f| f.kind == FieldKind::Radio && f.on_value.as_deref() == Some("Large"))
        .expect("Large radio button")
        .id;

    // Make unsaved edits (do not save the document).
    doc.set_field_value(0, id_of("Your name"), "林 小明")
        .expect("fill name");
    doc.set_field_value(0, id_of("Notes"), "line one\nline two")
        .expect("fill notes");
    doc.set_field_value(0, id_of("I agree"), "Yes")
        .expect("check agree");
    doc.set_field_value(0, radio_large, "Large")
        .expect("select Large");
    doc.set_field_value(0, id_of("Country"), "JP")
        .expect("select JP");
    doc.set_field_value(0, id_of("Fruit"), "cherry")
        .expect("select cherry");

    let exported = doc.form_data_export().expect("form_data_export");
    exported.validate().expect("valid");
    assert!(!exported.truncated);

    let map: BTreeMap<String, String> = exported
        .fields
        .iter()
        .map(|f| (f.name.clone(), f.value.clone()))
        .collect();
    assert_eq!(map.get("name").map(String::as_str), Some("林 小明"));
    assert_eq!(
        map.get("notes").map(String::as_str),
        Some("line one\nline two")
    );
    assert_eq!(map.get("agree").map(String::as_str), Some("Yes"));
    assert_eq!(map.get("size").map(String::as_str), Some("Large"));
    // Export value ("JP"), not display label ("Japan").
    assert_eq!(map.get("country").map(String::as_str), Some("JP"));
    assert_eq!(map.get("fruit").map(String::as_str), Some("cherry"));

    // Verify FDF & XFDF round-trip with the unsaved values.
    let (_, fdf_map) = read_fdf_with_mupdf(&to_fdf(&exported, "form-fields.pdf"));
    let (_, xfdf_map) = read_xfdf_with_quick_xml(&to_xfdf(&exported, "form-fields.pdf"));
    assert_eq!(fdf_map, map);
    assert_eq!(xfdf_map, map);
}

#[test]
fn document_without_form_or_with_only_excluded_fields_exports_empty() {
    let no_form = open_corpus("benign/single-page.pdf");
    let data = no_form.form_data_export().expect("form_data_export");
    assert_eq!(
        data,
        ExportedFormData {
            fields: Vec::new(),
            truncated: false,
            several_choices: 0,
        }
    );

    // Signed document has only a signature field (/FT /Sig) -> empty export.
    let signed = open_corpus("benign/signed.pdf");
    let signed_data = signed.form_data_export().expect("form_data_export");
    assert!(signed_data.fields.is_empty());
    assert!(!signed_data.truncated);

    // Form with only a push button -> empty export.
    let btn_only = open_corpus("malicious/submitform.pdf");
    let btn_data = btn_only.form_data_export().expect("form_data_export");
    assert!(btn_data.fields.is_empty());
    assert!(!btn_data.truncated);

    // Unused import check helper: ensure ExportedFormField compiles cleanly.
    let _ = ExportedFormField {
        name: "a".to_owned(),
        kind: FieldKind::Text,
        value: String::new(),
    };
}

/// A PDF file of these objects, numbered from 1; the first one is the catalog.
fn pdf_of(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// None of the formats is written with several values for one field: such a list is left out and
/// counted, never written as if nothing were chosen.
#[test]
fn a_list_with_several_choices_is_counted_and_never_exported_as_empty() {
    let list = |name: &str, value: &str| {
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 2097152 /T ({name}) /Rect [10 10 120 90] /F 4 /Opt [[(a) (Alpha)] [(b) (Beta)] [(c) (Gamma)]] {value} >>"
        )
    };
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 11 0 R 12 0 R] >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 10 0 R 11 0 R 12 0 R] >>".to_owned(),
        list("two", "/V [(a) (c)]"),
        list("one_in_array", "/V [(b)]"),
        list("one", "/V (b)"),
        list("none", ""),
        list("empty_array", "/V []"),
        // The value is on the parent.
        "<< /FT /Ch /Ff 2097152 /T (group) /V [(a) (b)] /Kids [10 0 R] >>".to_owned(),
        "<< /Type /Annot /Subtype /Widget /Parent 9 0 R /T (below) /Rect [10 100 120 190] /F 4 /Opt [(a) (b)] >>".to_owned(),
        // One name twice: written once, and not counted as left out.
        list("twice", "/V [(a) (b)]"),
        list("twice", "/V (a)"),
    ];
    let doc = PdfDocument::from_bytes(&pdf_of(&objs)).expect("open pdf");
    let exported = doc.form_data_export().expect("form_data_export");
    exported.validate().expect("valid");
    assert!(!exported.truncated);
    assert_eq!(exported.several_choices, 2);
    let values: Vec<(&str, &str)> = exported
        .fields
        .iter()
        .map(|field| (field.name.as_str(), field.value.as_str()))
        .collect();
    assert_eq!(
        values,
        [
            ("one_in_array", "b"),
            ("one", "b"),
            ("none", ""),
            ("empty_array", ""),
            ("twice", "a"),
        ]
    );
}

#[test]
fn truncates_overlong_values_and_excludes_inherited_password_fields() {
    use ipc_contract::limits::MAX_FIELD_VALUE_BYTES;

    let overlong = "x".repeat(MAX_FIELD_VALUE_BYTES as usize + 128);
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 6 0 R] >>".to_owned(),
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (huge) /V ({overlong}) /Rect [50 700 260 724] /F 4 >>"
        ),
        // Parent sets password flag (bit 14 = 8192), child inherits it.
        "<< /FT /Tx /Ff 8192 /T (auth) /Kids [6 0 R] >>".to_owned(),
        "<< /Type /Annot /Subtype /Widget /Parent 5 0 R /T (pin) /V (9999) /Rect [50 660 260 684] /F 4 >>"
            .to_owned(),
    ];
    let doc = PdfDocument::from_bytes(&pdf_of(&objs)).expect("open pdf");
    let exported = doc.form_data_export().expect("form_data_export");
    exported.validate().expect("truncated export must validate");
    assert!(exported.truncated);
    assert_eq!(exported.fields.len(), 1);
    assert_eq!(exported.fields[0].name, "huge");
    assert_eq!(
        exported.fields[0].value.len(),
        MAX_FIELD_VALUE_BYTES as usize
    );
}
