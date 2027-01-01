//! Integration tests for creating, modifying, moving, deleting form fields and reordering Tab
//! order in the worker (B7-05, #687, ADR 0030).

#[allow(dead_code)]
mod common;

use std::collections::HashSet;
use std::path::PathBuf;

use common::{build_pdf, check_qpdf_bytes, one_page, without_trailer_id};
use ipc_contract::limits::MAX_FIELD_OPTIONS;
use ipc_contract::types::{
    EditableFormField, FieldBorderStyle, FieldColor, FieldColorValue, FieldFont, FieldId,
    FieldKind, FieldMaxLenValue, FieldOption, FieldPropertiesPatch, FieldTextColorValue,
    FormEditUnusable, NewFieldKind, NewFieldProperties, PageFieldProperties, Rect, Rgb, TextAlign,
};
use ipc_contract::validate::Validate;
use mupdf::pdf::{PdfDocument as MuPdf, PdfObject};
use pdf_worker::engine::{EngineError, PdfDocument};

fn corpus_bytes(rel: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(rel);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read corpus {rel}: {e}"))
}

/// The saved bytes without the trailer `/ID`, which changes with every save; a save that wrote
/// no `/ID` is compared as it is.
fn bytes_without_id(bytes: &[u8]) -> Vec<u8> {
    match without_trailer_id(bytes) {
        Ok(stripped) => stripped,
        Err(err) if err.contains("no /ID") => bytes.to_vec(),
        Err(err) => panic!("cannot strip the trailer /ID: {err}"),
    }
}

fn save_pdf(doc: &PdfDocument) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_checked(&mut out).expect("save_checked");
    out
}

/// Walks every object `1..=count_objects()` in a saved PDF and checks:
/// 1. None of the forbidden keys (`/A`, `/AA`, `/JS`, `/JavaScript`, `/CO`, `/XFA`,
///    `/NeedAppearances`, `/RV`, `/DS`) appear anywhere (unless `allow_keys` explicitly exempts
///    preserved keys from an input file).
/// 2. Every `/Subtype /Widget` annotation has `/AP /N`.
/// 3. Every `/FT /Sig` widget has no `/V`, `/Lock`, or `/SV`.
fn audit_written_pdf(bytes: &[u8], allow_keys: &[&str]) {
    check_qpdf_bytes(bytes);

    let mu = MuPdf::from_bytes(bytes).expect("reopen written PDF in MuPDF");
    let count = mu.count_objects().expect("count_objects");
    let mut visited = HashSet::new();
    for i in 1..=count {
        if let Ok(Some(obj)) = mu.xref_object(i as i32) {
            audit_object(&obj, allow_keys, &mut visited);
        }
    }

    // Verify every widget on every page has `/AP /N`.
    let page_count = mu.page_count().expect("page_count");
    for p in 0..page_count {
        let page_obj = mu.find_page(p).expect("find_page");
        let Some(annots) = page_obj.get_dict("Annots").expect("Annots") else {
            continue;
        };
        if !annots.is_array().unwrap_or(false) {
            continue;
        }
        for idx in 0..annots.len().unwrap_or(0) {
            let Some(annot) = annots.get_array(idx as i32).expect("annot") else {
                continue;
            };
            let is_widget = annot
                .get_dict("Subtype")
                .ok()
                .flatten()
                .and_then(|s| s.as_name().ok())
                .is_some_and(|n| n == b"Widget");
            if is_widget {
                let has_ap_n = annot
                    .get_dict("AP")
                    .ok()
                    .flatten()
                    .and_then(|ap| ap.get_dict("N").ok().flatten())
                    .is_some();
                assert!(has_ap_n, "widget on page {p} index {idx} must have /AP /N");
            }
        }
    }
}

fn audit_object(obj: &PdfObject, allow_keys: &[&str], visited: &mut HashSet<i32>) {
    if obj.is_indirect().unwrap_or(false)
        && let Ok(indir) = obj.as_indirect()
        && indir > 0
        && !visited.insert(indir)
    {
        return;
    }
    if obj.is_dict().unwrap_or(false) {
        let len = obj.dict_len().unwrap_or(0);
        for idx in 0..len {
            if let Ok(Some(k)) = obj.get_dict_key(idx as i32)
                && let Ok(name) = k.as_name()
            {
                let key_str = String::from_utf8_lossy(&name);
                let forbidden = [
                    "A",
                    "AA",
                    "JS",
                    "JavaScript",
                    "CO",
                    "XFA",
                    "NeedAppearances",
                    "RV",
                    "DS",
                ];
                if forbidden.contains(&key_str.as_ref()) && !allow_keys.contains(&key_str.as_ref())
                {
                    panic!("forbidden key /{key_str} found in written PDF");
                }
                if key_str == "FT"
                    && let Ok(Some(val)) = obj.get_dict_val(idx as i32)
                    && val.as_name().ok().as_deref() == Some(b"Sig")
                {
                    assert!(
                        obj.get_dict("V").ok().flatten().is_none(),
                        "signature field must not have /V"
                    );
                    assert!(
                        obj.get_dict("Lock").ok().flatten().is_none(),
                        "signature field must not have /Lock"
                    );
                    assert!(
                        obj.get_dict("SV").ok().flatten().is_none(),
                        "signature field must not have /SV"
                    );
                }
            }
            if let Ok(Some(v)) = obj.get_dict_val(idx as i32) {
                audit_object(&v, allow_keys, visited);
            }
        }
    } else if obj.is_array().unwrap_or(false) {
        let len = obj.len().unwrap_or(0);
        for idx in 0..len {
            if let Ok(Some(item)) = obj.get_array(idx as i32) {
                audit_object(&item, allow_keys, visited);
            }
        }
    }
}

fn assert_no_zapf_encoding(bytes: &[u8]) {
    let mu = MuPdf::from_bytes(bytes).expect("reopen PDF");
    let count = mu.count_objects().expect("count_objects");
    let mut saw_zapf = false;
    for i in 1..=count {
        let Ok(Some(obj)) = mu.xref_object(i as i32) else {
            continue;
        };
        if !obj.is_dict().unwrap_or(false) {
            continue;
        }
        let is_zapf = obj
            .get_dict("BaseFont")
            .ok()
            .flatten()
            .and_then(|bf| bf.as_name().ok())
            .is_some_and(|n| n == b"ZapfDingbats");
        if is_zapf {
            saw_zapf = true;
            assert!(
                obj.get_dict("Encoding").ok().flatten().is_none(),
                "ZapfDingbats font object {i} must not carry /Encoding"
            );
        }
    }
    assert!(
        saw_zapf,
        "expected at least one ZapfDingbats font object for checkbox/radio appearances"
    );
}

fn signature_ap_stream_and_has_fonts(bytes: &[u8], sig_xref: i32) -> (Vec<u8>, bool) {
    let mu = MuPdf::from_bytes(bytes).expect("reopen PDF");
    let widget = mu
        .xref_object(sig_xref)
        .expect("xref_object")
        .expect("signature widget");
    let ap_n = widget
        .get_dict("AP")
        .expect("AP")
        .expect("AP dict")
        .get_dict("N")
        .expect("N")
        .expect("AP /N stream");
    let has_font_resource = ap_n
        .get_dict("Resources")
        .ok()
        .flatten()
        .and_then(|r| r.get_dict("Font").ok().flatten())
        .is_some();
    let stream = ap_n.read_stream().expect("read signature AP /N stream");
    (stream, has_font_resource)
}

fn page_annots_xrefs(bytes: &[u8], page: i32) -> Vec<i32> {
    let mu = MuPdf::from_bytes(bytes).expect("reopen PDF");
    let page_obj = mu.find_page(page).expect("find_page");
    let Some(annots) = page_obj.get_dict("Annots").expect("Annots") else {
        return Vec::new();
    };
    (0..annots.len().expect("len"))
        .map(|i| {
            annots
                .get_array(i as i32)
                .expect("item")
                .expect("item")
                .as_indirect()
                .expect("indirect")
        })
        .collect()
}

/// Every line of the text layer of `page`, joined with newlines.
fn joined_page_text(doc: &PdfDocument, page: u32) -> String {
    doc.page_text(page, 100_000)
        .expect("page_text")
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn page_tabs_name(bytes: &[u8], page: i32) -> Option<String> {
    let mu = MuPdf::from_bytes(bytes).expect("reopen PDF");
    let page_obj = mu.find_page(page).expect("find_page");
    page_obj
        .get_dict("Tabs")
        .expect("Tabs")
        .and_then(|t| t.as_name().ok())
        .map(|n| String::from_utf8_lossy(&n).into_owned())
}

// ============================================================================
// 1. All 6 field kinds: create, save, reopen, fill, flatten, audit
// ============================================================================

#[test]
fn create_all_six_field_kinds_fill_save_reopen_and_flatten() {
    let mut doc = PdfDocument::from_bytes(&one_page("")).expect("open blank");

    // 1. Text field (with Traditional Chinese + ASCII space to exercise #868 pipeline)
    let text_id = doc
        .add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 60.0,
                x1: 280.0,
                y1: 86.0,
            },
            &NewFieldProperties {
                name: Some("FullName".into()),
                tooltip: Some("姓名".into()),
                required: true,
                border_color: Some(Rgb { r: 0, g: 0, b: 0 }),
                background_color: Some(Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                }),
                border_width: 1.0,
                border_style: FieldBorderStyle::Solid,
                font: FieldFont::Helvetica,
                font_size: 12.0,
                default_value: Some("王小明 Test".into()),
                max_len: Some(40),
                align: TextAlign::Left,
                ..NewFieldProperties::default()
            },
        )
        .expect("add text field");

    // 2. Comb text field
    let comb_id = doc
        .add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 100.0,
                x1: 220.0,
                y1: 124.0,
            },
            &NewFieldProperties {
                name: Some("Code".into()),
                tooltip: Some("代碼".into()),
                max_len: Some(6),
                comb: true,
                default_value: Some("123456".into()),
                ..NewFieldProperties::default()
            },
        )
        .expect("add comb field");

    // 3. Checkbox with custom export value
    let check_id = doc
        .add_field(
            0,
            NewFieldKind::Checkbox,
            Rect {
                x0: 72.0,
                y0: 140.0,
                x1: 92.0,
                y1: 160.0,
            },
            &NewFieldProperties {
                name: Some("Agree".into()),
                tooltip: Some("同意條款".into()),
                export_value: Some("Accepted".into()),
                checked: true,
                ..NewFieldProperties::default()
            },
        )
        .expect("add checkbox");

    // 4. Radio group (two buttons in one group)
    let radio1_id = doc
        .add_field(
            0,
            NewFieldKind::Radio,
            Rect {
                x0: 72.0,
                y0: 180.0,
                x1: 92.0,
                y1: 200.0,
            },
            &NewFieldProperties {
                name: Some("Plan".into()),
                tooltip: Some("方案".into()),
                export_value: Some("Basic".into()),
                checked: true,
                ..NewFieldProperties::default()
            },
        )
        .expect("add radio 1");
    let radio2_id = doc
        .add_field(
            0,
            NewFieldKind::Radio,
            Rect {
                x0: 112.0,
                y0: 180.0,
                x1: 132.0,
                y1: 200.0,
            },
            &NewFieldProperties {
                radio_group: Some(radio1_id),
                export_value: Some("Pro".into()),
                checked: false,
                ..NewFieldProperties::default()
            },
        )
        .expect("add radio 2");

    // 5. Combo box (editable)
    let combo_id = doc
        .add_field(
            0,
            NewFieldKind::Combo,
            Rect {
                x0: 72.0,
                y0: 220.0,
                x1: 240.0,
                y1: 246.0,
            },
            &NewFieldProperties {
                name: Some("City".into()),
                tooltip: Some("城市".into()),
                editable: true,
                options: vec![
                    FieldOption {
                        value: "TPE".into(),
                        label: "台北".into(),
                    },
                    FieldOption {
                        value: "KHH".into(),
                        label: "高雄".into(),
                    },
                ],
                default_value: Some("TPE".into()),
                ..NewFieldProperties::default()
            },
        )
        .expect("add combo");

    // 6. List box (exercises #868 selection highlight)
    let list_id = doc
        .add_field(
            0,
            NewFieldKind::List,
            Rect {
                x0: 72.0,
                y0: 260.0,
                x1: 240.0,
                y1: 330.0,
            },
            &NewFieldProperties {
                name: Some("Dept".into()),
                tooltip: Some("部門".into()),
                options: vec![
                    FieldOption {
                        value: "ENG".into(),
                        label: "工程部".into(),
                    },
                    FieldOption {
                        value: "OPS".into(),
                        label: "營運部".into(),
                    },
                ],
                default_value: Some("OPS".into()),
                ..NewFieldProperties::default()
            },
        )
        .expect("add list");

    // 7. Blank signature field
    let sig_id = doc
        .add_field(
            0,
            NewFieldKind::Signature,
            Rect {
                x0: 72.0,
                y0: 350.0,
                x1: 260.0,
                y1: 410.0,
            },
            &NewFieldProperties {
                name: Some("SignHere".into()),
                tooltip: Some("簽名欄".into()),
                border_color: Some(Rgb {
                    r: 30,
                    g: 60,
                    b: 140,
                }),
                background_color: Some(Rgb {
                    r: 245,
                    g: 248,
                    b: 255,
                }),
                border_width: 1.5,
                border_style: FieldBorderStyle::Solid,
                ..NewFieldProperties::default()
            },
        )
        .expect("add signature");

    let saved = save_pdf(&doc);
    audit_written_pdf(&saved, &[]);
    assert_no_zapf_encoding(&saved);

    // Owner decision 4: `/AcroForm` must be an indirect object with `/DR` and `/DA`.
    {
        let mu = MuPdf::from_bytes(&saved).expect("reopen mu");
        let af = mu
            .catalog()
            .expect("catalog")
            .get_dict("AcroForm")
            .expect("AcroForm")
            .expect("AcroForm present");
        assert!(
            af.is_indirect().expect("is_indirect"),
            "/AcroForm must be indirect"
        );
        assert!(
            af.get_dict("DR").expect("DR").is_some(),
            "/AcroForm must have /DR"
        );
        assert!(
            af.get_dict("DA").expect("DA").is_some(),
            "/AcroForm must have /DA"
        );

        // Text field with Traditional Chinese must not leave `/Lang` behind and must use Adobe-CNS1.
        let txt_w = mu
            .xref_object(text_id.0 as i32)
            .expect("text obj")
            .expect("some");
        assert!(txt_w.get_dict("Lang").expect("Lang").is_none());
        let txt_ap = txt_w
            .get_dict("AP")
            .unwrap()
            .unwrap()
            .get_dict("N")
            .unwrap()
            .unwrap();
        let txt_stream = String::from_utf8_lossy(&txt_ap.read_stream().unwrap()).into_owned();
        assert!(
            txt_stream.contains("Ming"),
            "expected Adobe-CNS1 /Ming in text AP: {txt_stream}"
        );

        // List box appearance must include selection highlight rectangle (#868).
        let list_w = mu
            .xref_object(list_id.0 as i32)
            .expect("list obj")
            .expect("some");
        let list_ap = list_w
            .get_dict("AP")
            .unwrap()
            .unwrap()
            .get_dict("N")
            .unwrap()
            .unwrap();
        let list_stream = String::from_utf8_lossy(&list_ap.read_stream().unwrap()).into_owned();
        assert!(
            list_stream.contains("re\nf\n"),
            "expected selection highlight fill in listbox AP: {list_stream}"
        );
    }

    // Reopen and verify every fillable field is listed with exact kind, label, rect, flags, value.
    let mut reopened = PdfDocument::from_bytes(&saved).expect("reopen");
    let listed = reopened.page_fields(0).expect("page_fields");
    // Signature fields are not fillable so `page_fields` lists the 7 fillable widgets.
    assert_eq!(listed.len(), 7);
    assert!(listed.iter().all(|f| f.id != sig_id));

    let f_text = listed.iter().find(|f| f.id == text_id).expect("text field");
    assert_eq!(f_text.kind, FieldKind::Text);
    assert_eq!(f_text.label.as_deref(), Some("姓名"));
    assert_eq!(f_text.value, "王小明 Test");
    assert!(f_text.required);
    assert_eq!(f_text.max_len, Some(40));

    let f_comb = listed.iter().find(|f| f.id == comb_id).expect("comb field");
    assert_eq!(f_comb.value, "123456");
    assert_eq!(f_comb.max_len, Some(6));

    let f_check = listed.iter().find(|f| f.id == check_id).expect("checkbox");
    assert_eq!(f_check.kind, FieldKind::Checkbox);
    assert_eq!(f_check.on_value.as_deref(), Some("Accepted"));
    assert_eq!(f_check.value, "Accepted");

    let f_r1 = listed.iter().find(|f| f.id == radio1_id).expect("radio1");
    let f_r2 = listed.iter().find(|f| f.id == radio2_id).expect("radio2");
    assert_eq!(f_r1.kind, FieldKind::Radio);
    assert_eq!(f_r2.kind, FieldKind::Radio);
    assert_eq!(f_r1.group, f_r2.group);
    assert_eq!(f_r1.on_value.as_deref(), Some("Basic"));
    assert_eq!(f_r2.on_value.as_deref(), Some("Pro"));
    assert_eq!(f_r1.value, "Basic");
    assert_eq!(f_r2.value, "Off");

    let f_combo = listed.iter().find(|f| f.id == combo_id).expect("combo");
    assert_eq!(f_combo.kind, FieldKind::Combo);
    assert!(f_combo.editable);
    assert_eq!(f_combo.value, "TPE");
    assert_eq!(f_combo.options.len(), 2);

    let f_list = listed.iter().find(|f| f.id == list_id).expect("list");
    assert_eq!(f_list.kind, FieldKind::List);
    assert_eq!(f_list.value, "OPS");

    // Fill every fillable field, save, reopen, verify values persist.
    reopened
        .set_field_value(0, text_id, "林美玲 Updated")
        .expect("fill text");
    reopened
        .set_field_value(0, check_id, "Off")
        .expect("uncheck");
    reopened
        .set_field_value(0, radio2_id, "Pro")
        .expect("pick radio 2");
    reopened
        .set_field_value(0, combo_id, "KHH")
        .expect("pick combo");
    reopened
        .set_field_value(0, list_id, "ENG")
        .expect("pick list");

    let filled_bytes = save_pdf(&reopened);
    audit_written_pdf(&filled_bytes, &[]);

    let mut after_fill = PdfDocument::from_bytes(&filled_bytes).expect("reopen filled");
    let listed2 = after_fill.page_fields(0).expect("page_fields after fill");
    assert_eq!(
        listed2.iter().find(|f| f.id == text_id).unwrap().value,
        "林美玲 Updated"
    );
    assert_eq!(
        listed2.iter().find(|f| f.id == check_id).unwrap().value,
        "Off"
    );
    assert_eq!(
        listed2.iter().find(|f| f.id == radio1_id).unwrap().value,
        "Off"
    );
    assert_eq!(
        listed2.iter().find(|f| f.id == radio2_id).unwrap().value,
        "Pro"
    );
    assert_eq!(
        listed2.iter().find(|f| f.id == combo_id).unwrap().value,
        "KHH"
    );
    assert_eq!(
        listed2.iter().find(|f| f.id == list_id).unwrap().value,
        "ENG"
    );

    // Flatten and verify filled values are in page text and no form widgets remain.
    after_fill.flatten_form().expect("flatten");
    let flattened_bytes = save_pdf(&after_fill);
    audit_written_pdf(&flattened_bytes, &[]);

    let flat_doc = PdfDocument::from_bytes(&flattened_bytes).expect("reopen flattened");
    assert!(flat_doc.page_fields(0).expect("fields").is_empty());
    let text = joined_page_text(&flat_doc, 0);
    assert!(
        text.contains("林美玲") && text.contains("Updated"),
        "expected filled text in flattened page text: {text}"
    );
    let compact_text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        compact_text.contains("123456"),
        "expected comb text in flattened page text: {text}"
    );
    assert!(
        text.contains("KHH") || text.contains("高雄"),
        "expected combo value in flattened page text: {text}"
    );
    assert!(
        text.contains("工程部"),
        "expected list display label in flattened page text: {text}"
    );
}

// ============================================================================
// 2. Owner Decision 1: Blank signature field border-only appearance
// ============================================================================

#[test]
fn blank_signature_field_has_border_only_appearance_without_fonts_and_survives_edits_save_and_flatten()
 {
    let mut doc = PdfDocument::from_bytes(&one_page("")).expect("open blank");

    // A) Signature field with neither border nor background -> empty appearance stream, no fonts.
    let empty_sig = doc
        .add_field(
            0,
            NewFieldKind::Signature,
            Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 220.0,
                y1: 120.0,
            },
            &NewFieldProperties {
                name: Some("EmptySig".into()),
                border_color: None,
                background_color: None,
                border_width: 0.0,
                ..NewFieldProperties::default()
            },
        )
        .expect("add empty signature");

    // B) Signature field with border & background -> drawn without fonts or arrow.
    let styled_sig = doc
        .add_field(
            0,
            NewFieldKind::Signature,
            Rect {
                x0: 72.0,
                y0: 150.0,
                x1: 260.0,
                y1: 210.0,
            },
            &NewFieldProperties {
                name: Some("StyledSig".into()),
                border_color: Some(Rgb {
                    r: 20,
                    g: 80,
                    b: 160,
                }),
                background_color: Some(Rgb {
                    r: 240,
                    g: 245,
                    b: 255,
                }),
                border_width: 2.0,
                border_style: FieldBorderStyle::Dashed,
                ..NewFieldProperties::default()
            },
        )
        .expect("add styled signature");

    let saved1 = save_pdf(&doc);
    audit_written_pdf(&saved1, &[]);

    let (empty_stream, empty_has_font) =
        signature_ap_stream_and_has_fonts(&saved1, empty_sig.0 as i32);
    assert!(
        empty_stream.is_empty(),
        "empty signature AP should be empty"
    );
    assert!(!empty_has_font, "empty signature AP must not use fonts");

    let (styled_stream, styled_has_font) =
        signature_ap_stream_and_has_fonts(&saved1, styled_sig.0 as i32);
    assert!(!styled_stream.is_empty());
    assert!(!styled_has_font, "styled signature AP must not use fonts");
    let styled_text = String::from_utf8_lossy(&styled_stream);
    assert!(
        styled_text.contains("[3] 0 d"),
        "expected dashed border in {styled_text}"
    );
    assert!(
        !styled_text.contains("BT"),
        "signature AP must not draw text"
    );

    // Update signature border style/color -> redrawn without fonts.
    doc.update_field(
        styled_sig,
        &FieldPropertiesPatch {
            border_color: Some(FieldColor::Rgb(Rgb { r: 180, g: 0, b: 0 })),
            border_style: Some(FieldBorderStyle::Underline),
            border_width: Some(1.5),
            ..FieldPropertiesPatch::default()
        },
    )
    .expect("update signature border");
    let saved_updated = save_pdf(&doc);
    let (updated_stream, updated_has_font) =
        signature_ap_stream_and_has_fonts(&saved_updated, styled_sig.0 as i32);
    assert!(!updated_has_font);
    let updated_text = String::from_utf8_lossy(&updated_stream);
    assert!(
        updated_text.contains(" l\nS\n"),
        "expected underline stroke in {updated_text}"
    );

    // Add and fill another field on the same page, save, reopen -> MuPDF must NOT replace our
    // signature appearance with its arrow tag.
    let other_text = doc
        .add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 240.0,
                x1: 240.0,
                y1: 266.0,
            },
            &NewFieldProperties {
                name: Some("OtherField".into()),
                default_value: Some("Hello".into()),
                ..NewFieldProperties::default()
            },
        )
        .expect("add other field");
    doc.set_field_value(0, other_text, "Changed")
        .expect("fill other field");

    let saved_after_other = save_pdf(&doc);
    audit_written_pdf(&saved_after_other, &[]);
    let (after_other_stream, after_other_has_font) =
        signature_ap_stream_and_has_fonts(&saved_after_other, styled_sig.0 as i32);
    assert_eq!(
        after_other_stream, updated_stream,
        "editing another field and saving must not replace signature AP with MuPDF's arrow"
    );
    assert!(!after_other_has_font);

    // Flatten and verify no arrow text / font was baked from the signature field, and `qpdf` passes.
    let mut for_flatten = PdfDocument::from_bytes(&saved_after_other).expect("reopen");
    for_flatten.flatten_form().expect("flatten");
    let flattened = save_pdf(&for_flatten);
    audit_written_pdf(&flattened, &[]);
    let flat_reopened = PdfDocument::from_bytes(&flattened).expect("reopen flat");
    let flat_text = joined_page_text(&flat_reopened, 0);
    assert_eq!(flat_text.trim(), "Changed");
}

// ============================================================================
// 3. Owner Decision 2: Tab order & `/Tabs` rules
// ============================================================================

#[test]
fn set_tab_order_reorders_widgets_keeps_other_annots_and_follows_tabs_rules() {
    // 4-page PDF:
    // - Page 0: no /Tabs
    // - Page 1: /Tabs /R
    // - Page 2: /Tabs /C
    // - Page 3: /Tabs /S
    let pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [7 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Tabs /R >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Tabs /C >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Tabs /S >>".into(),
        "<< /Type /Annot /Subtype /Text /Rect [400 700 420 720] /Contents (Sticky note) /P 3 0 R >>"
            .into(),
    ]);
    let mut doc = PdfDocument::from_bytes(&pdf).expect("open 4-page");

    let add_pair = |doc: &mut PdfDocument, page: u32, prefix: &str| -> (FieldId, FieldId) {
        let a = doc
            .add_field(
                page,
                NewFieldKind::Text,
                Rect {
                    x0: 72.0,
                    y0: 100.0,
                    x1: 200.0,
                    y1: 124.0,
                },
                &NewFieldProperties {
                    name: Some(format!("{prefix}_A")),
                    ..NewFieldProperties::default()
                },
            )
            .expect("add A");
        let b = doc
            .add_field(
                page,
                NewFieldKind::Text,
                Rect {
                    x0: 72.0,
                    y0: 150.0,
                    x1: 200.0,
                    y1: 174.0,
                },
                &NewFieldProperties {
                    name: Some(format!("{prefix}_B")),
                    ..NewFieldProperties::default()
                },
            )
            .expect("add B");
        (a, b)
    };

    let (p0_a, p0_b) = add_pair(&mut doc, 0, "P0");
    let (p1_a, p1_b) = add_pair(&mut doc, 1, "P1");
    let (p2_a, p2_b) = add_pair(&mut doc, 2, "P2");
    let (p3_a, p3_b) = add_pair(&mut doc, 3, "P3");

    let before_p0_annots = page_annots_xrefs(&save_pdf(&doc), 0);
    // Non-widget note (object 7) is at index 0.
    assert_eq!(before_p0_annots[0], 7);
    assert_eq!(before_p0_annots[1], p0_a.0 as i32);
    assert_eq!(before_p0_annots[2], p0_b.0 as i32);

    // Reorder pages 0, 1, 3 (leave page 2 untouched first to verify untouched pages keep `/Tabs`).
    doc.set_tab_order(0, &[p0_b, p0_a]).expect("reorder p0");
    doc.set_tab_order(1, &[p1_b, p1_a]).expect("reorder p1");
    doc.set_tab_order(3, &[p3_b, p3_a]).expect("reorder p3");

    let saved1 = save_pdf(&doc);
    audit_written_pdf(&saved1, &[]);

    // Page 0: note stayed at index 0; widgets swapped; no /Tabs written.
    let after_p0_annots = page_annots_xrefs(&saved1, 0);
    assert_eq!(after_p0_annots, vec![7, p0_b.0 as i32, p0_a.0 as i32]);
    assert_eq!(page_tabs_name(&saved1, 0), None);
    // Page 1: /Tabs /R removed.
    assert_eq!(page_tabs_name(&saved1, 1), None);
    // Page 2: untouched, still /Tabs /C.
    assert_eq!(page_tabs_name(&saved1, 2).as_deref(), Some("C"));
    // Page 3: /Tabs /S kept unchanged.
    assert_eq!(page_tabs_name(&saved1, 3).as_deref(), Some("S"));

    // Now reorder page 2 -> /Tabs /C removed.
    doc.set_tab_order(2, &[p2_b, p2_a]).expect("reorder p2");
    let saved2 = save_pdf(&doc);
    audit_written_pdf(&saved2, &[]);
    assert_eq!(page_tabs_name(&saved2, 2), None);
    assert_eq!(page_tabs_name(&saved2, 3).as_deref(), Some("S"));

    // Reopen and verify `page_fields` follows the new Tab order.
    let reopened = PdfDocument::from_bytes(&saved2).expect("reopen");
    let p0_ids: Vec<FieldId> = reopened
        .page_fields(0)
        .expect("p0 fields")
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(p0_ids, vec![p0_b, p0_a]);
}

// ============================================================================
// 4. Owner Decision 4: Existing /AcroForm missing /DR and /DA gets filled in
// ============================================================================

#[test]
fn existing_acroform_missing_dr_and_da_gets_populated() {
    let pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm 4 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>".into(),
        "<< /Fields [] >>".into(),
    ]);
    let mut doc = PdfDocument::from_bytes(&pdf).expect("open");
    doc.add_field(
        0,
        NewFieldKind::Text,
        Rect {
            x0: 72.0,
            y0: 72.0,
            x1: 200.0,
            y1: 96.0,
        },
        &NewFieldProperties {
            font: FieldFont::Courier,
            default_value: Some("Hi".into()),
            ..NewFieldProperties::default()
        },
    )
    .expect("add field");

    let saved = save_pdf(&doc);
    audit_written_pdf(&saved, &[]);
    let mu = MuPdf::from_bytes(&saved).expect("reopen");
    let af = mu.catalog().unwrap().get_dict("AcroForm").unwrap().unwrap();
    assert!(af.get_dict("DA").unwrap().is_some());
    let dr_fonts = af
        .get_dict("DR")
        .unwrap()
        .unwrap()
        .get_dict("Font")
        .unwrap()
        .unwrap();
    assert!(dr_fonts.get_dict("Cour").unwrap().is_some());
}

// ============================================================================
// 5. Default field names (smallest unused number) & ZapfDingbats after update/move
// ============================================================================

#[test]
fn default_field_names_pick_smallest_unused_and_zapf_encoding_stays_stripped_after_update_and_move()
{
    let mut doc = PdfDocument::from_bytes(&one_page("")).expect("open");
    let t1 = doc
        .add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 180.0,
                y1: 96.0,
            },
            &NewFieldProperties::default(),
        )
        .expect("t1");
    let t2 = doc
        .add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 110.0,
                x1: 180.0,
                y1: 134.0,
            },
            &NewFieldProperties::default(),
        )
        .expect("t2");
    let c1 = doc
        .add_field(
            0,
            NewFieldKind::Checkbox,
            Rect {
                x0: 72.0,
                y0: 150.0,
                x1: 92.0,
                y1: 170.0,
            },
            &NewFieldProperties::default(),
        )
        .expect("c1");

    let fields = doc.page_fields(0).expect("fields");
    assert_eq!(
        fields.iter().find(|f| f.id == t1).unwrap().label.as_deref(),
        Some("Text1")
    );
    assert_eq!(
        fields.iter().find(|f| f.id == t2).unwrap().label.as_deref(),
        Some("Text2")
    );
    assert_eq!(
        fields.iter().find(|f| f.id == c1).unwrap().label.as_deref(),
        Some("Check1")
    );

    // Delete Text1; next default text field must reuse Text1.
    doc.delete_field(t1).expect("delete t1");
    let t1_again = doc
        .add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 180.0,
                y1: 96.0,
            },
            &NewFieldProperties::default(),
        )
        .expect("t1 again");
    let fields2 = doc.page_fields(0).expect("fields2");
    assert_eq!(
        fields2
            .iter()
            .find(|f| f.id == t1_again)
            .unwrap()
            .label
            .as_deref(),
        Some("Text1")
    );

    // Update & move checkbox -> ZapfDingbats still has no /Encoding.
    doc.update_field(
        c1,
        &FieldPropertiesPatch {
            border_color: Some(FieldColor::Rgb(Rgb { r: 0, g: 100, b: 0 })),
            export_value: Some("Checked".into()),
            checked: Some(true),
            ..FieldPropertiesPatch::default()
        },
    )
    .expect("update checkbox");
    doc.move_field(
        c1,
        Rect {
            x0: 100.0,
            y0: 150.0,
            x1: 124.0,
            y1: 174.0,
        },
    )
    .expect("move checkbox");

    let saved = save_pdf(&doc);
    audit_written_pdf(&saved, &[]);
    assert_no_zapf_encoding(&saved);
}

// ============================================================================
// 6. Multi-widget field: field-level vs widget-level updates & partial/full delete
// ============================================================================

#[test]
fn multi_widget_field_separates_field_and_widget_edits_and_deletes_field_only_on_last_widget() {
    // One text field (object 4) with two widgets on page 0 (objects 5 and 6).
    let pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 7 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [5 0 R 6 0 R] >>".into(),
        "<< /FT /Tx /T (SharedName) /TU (Old tip) /V (Initial) /Kids [5 0 R 6 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /Parent 4 0 R /Rect [72 680 220 704] /F 4 /P 3 0 R /MK << /BC [0 0 0] >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /Parent 4 0 R /Rect [72 640 220 664] /F 4 /P 3 0 R /MK << /BC [0 0 0] >> >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ]);
    let mut doc = PdfDocument::from_bytes(&pdf).expect("open multi-widget");

    // Field-level update on widget 5 (tooltip, default_value, read_only) updates BOTH widgets.
    doc.update_field(
        FieldId(5),
        &FieldPropertiesPatch {
            tooltip: Some("Shared tip".into()),
            default_value: Some("Updated both".into()),
            read_only: Some(true),
            // Widget-level update (border color) updates ONLY widget 5.
            border_color: Some(FieldColor::Rgb(Rgb { r: 255, g: 0, b: 0 })),
            ..FieldPropertiesPatch::default()
        },
    )
    .expect("update widget 5");

    let saved1 = save_pdf(&doc);
    audit_written_pdf(&saved1, &[]);
    let reopened1 = PdfDocument::from_bytes(&saved1).expect("reopen1");
    let listed1 = reopened1.page_fields(0).expect("listed1");
    assert_eq!(listed1.len(), 2);
    for f in &listed1 {
        assert_eq!(f.label.as_deref(), Some("Shared tip"));
        assert_eq!(f.value, "Updated both");
        assert!(f.read_only);
    }

    // Verify widget 5 has red border `[1 0 0]` while widget 6 still has `[0 0 0]`.
    {
        let mu = MuPdf::from_bytes(&saved1).expect("mu1");
        let w5_bc = mu
            .xref_object(5)
            .unwrap()
            .unwrap()
            .get_dict("MK")
            .unwrap()
            .unwrap()
            .get_dict("BC")
            .unwrap()
            .unwrap();
        let w6_bc = mu
            .xref_object(6)
            .unwrap()
            .unwrap()
            .get_dict("MK")
            .unwrap()
            .unwrap()
            .get_dict("BC")
            .unwrap()
            .unwrap();
        assert!((w5_bc.get_array(0).unwrap().unwrap().as_float().unwrap() - 1.0).abs() < 0.01);
        assert!(
            w6_bc
                .get_array(0)
                .unwrap()
                .unwrap()
                .as_float()
                .unwrap()
                .abs()
                < 0.01
        );
    }

    // Delete widget 5 -> parent field (4) and widget 6 remain intact!
    doc.delete_field(FieldId(5)).expect("delete widget 5");
    let saved2 = save_pdf(&doc);
    audit_written_pdf(&saved2, &[]);
    let reopened2 = PdfDocument::from_bytes(&saved2).expect("reopen2");
    let listed2 = reopened2.page_fields(0).expect("listed2");
    assert_eq!(listed2.len(), 1);
    assert_eq!(listed2[0].id, FieldId(6));
    assert_eq!(listed2[0].value, "Updated both");

    // Delete last widget (6) -> parent field (4) is also removed from /AcroForm /Fields!
    doc.delete_field(FieldId(6)).expect("delete widget 6");
    let saved3 = save_pdf(&doc);
    audit_written_pdf(&saved3, &[]);
    let mu3 = MuPdf::from_bytes(&saved3).expect("mu3");
    let fields_arr = mu3
        .catalog()
        .unwrap()
        .get_dict("AcroForm")
        .unwrap()
        .unwrap()
        .get_dict("Fields")
        .unwrap()
        .unwrap();
    assert_eq!(fields_arr.len().unwrap(), 0);
}

// ============================================================================
// 7. Existing /A & /AA preserved; untouched attrs kept; /CO cleaned on delete
// ============================================================================

#[test]
fn existing_scripts_and_attributes_are_preserved_and_deleted_field_is_removed_from_co() {
    let pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm 4 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [5 0 R 6 0 R] >>".into(),
        "<< /Fields [5 0 R 6 0 R] /CO [5 0 R 6 0 R] /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 7 0 R >> >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (CalcA) /V (10) /Rect [72 680 200 704] /F 4 /P 3 0 R /AA << /C << /S /JavaScript /JS (event.value = 1;) >> >> /CustomKeep (stay) >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (CalcB) /V (20) /Rect [72 640 200 664] /F 4 /P 3 0 R /AP << /N 8 0 R >> >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /XObject /Subtype /Form /FormType 1 /BBox [0 0 128 24] /Length 0 >>\nstream\n\nendstream".into(),
    ]);
    let mut doc = PdfDocument::from_bytes(&pdf).expect("open scripted");

    // Update CalcA's tooltip: its existing `/AA` and `/CustomKeep` must survive untouched.
    doc.update_field(
        FieldId(5),
        &FieldPropertiesPatch {
            tooltip: Some("Kept script".into()),
            ..FieldPropertiesPatch::default()
        },
    )
    .expect("update CalcA");

    let saved1 = save_pdf(&doc);
    audit_written_pdf(&saved1, &["AA", "JS", "CO"]);
    {
        let mu = MuPdf::from_bytes(&saved1).expect("mu1");
        let w5 = mu.xref_object(5).unwrap().unwrap();
        assert_eq!(
            w5.get_dict("TU").unwrap().unwrap().as_string().unwrap(),
            "Kept script"
        );
        assert!(
            w5.get_dict("AA").unwrap().is_some(),
            "existing /AA must be preserved"
        );
        assert_eq!(
            w5.get_dict("CustomKeep")
                .unwrap()
                .unwrap()
                .as_string()
                .unwrap(),
            "stay"
        );
    }

    // Delete CalcA -> removed from `/CO` (only CalcB left in `/CO`).
    doc.delete_field(FieldId(5)).expect("delete CalcA");
    let saved2 = save_pdf(&doc);
    audit_written_pdf(&saved2, &["CO"]);
    {
        let mu = MuPdf::from_bytes(&saved2).expect("mu2");
        let co = mu
            .catalog()
            .unwrap()
            .get_dict("AcroForm")
            .unwrap()
            .unwrap()
            .get_dict("CO")
            .unwrap()
            .expect("/CO still has CalcB");
        assert_eq!(co.len().unwrap(), 1);
        assert_eq!(co.get_array(0).unwrap().unwrap().as_indirect().unwrap(), 6);
    }

    // Delete CalcB -> `/CO` is completely removed (no empty or dangling `/CO`).
    doc.delete_field(FieldId(6)).expect("delete CalcB");
    let saved3 = save_pdf(&doc);
    audit_written_pdf(&saved3, &[]);
}

// ============================================================================
// 8. Refusals leave document unchanged (comparing bytes without trailer /ID)
// ============================================================================

#[test]
fn invalid_edits_signed_and_xfa_documents_are_refused_without_modifying_document() {
    let mut doc = PdfDocument::from_bytes(&one_page("")).expect("open");
    let existing = doc
        .add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 200.0,
                y1: 96.0,
            },
            &NewFieldProperties {
                name: Some("UniqueName".into()),
                ..NewFieldProperties::default()
            },
        )
        .expect("add initial");
    let baseline = bytes_without_id(&save_pdf(&doc));

    // 1. Duplicate name
    assert!(
        doc.add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 120.0,
                x1: 200.0,
                y1: 144.0,
            },
            &NewFieldProperties {
                name: Some("UniqueName".into()),
                ..NewFieldProperties::default()
            },
        )
        .is_err()
    );

    // 2. Dotted name
    assert!(
        doc.add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 120.0,
                x1: 200.0,
                y1: 144.0,
            },
            &NewFieldProperties {
                name: Some("parent.child".into()),
                ..NewFieldProperties::default()
            },
        )
        .is_err()
    );

    // 3. Rect outside page bounds
    assert!(
        doc.add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 500.0,
                y0: 72.0,
                x1: 700.0,
                y1: 96.0,
            },
            &NewFieldProperties::default(),
        )
        .is_err()
    );

    // 4. Too many options (> MAX_FIELD_OPTIONS)
    let too_many: Vec<FieldOption> = (0..=MAX_FIELD_OPTIONS)
        .map(|i| FieldOption {
            value: format!("v{i}"),
            label: format!("l{i}"),
        })
        .collect();
    assert!(
        doc.add_field(
            0,
            NewFieldKind::Combo,
            Rect {
                x0: 72.0,
                y0: 120.0,
                x1: 200.0,
                y1: 144.0,
            },
            &NewFieldProperties {
                options: too_many,
                ..NewFieldProperties::default()
            },
        )
        .is_err()
    );

    // 5. Comb without max_len
    assert!(
        doc.add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 120.0,
                x1: 200.0,
                y1: 144.0,
            },
            &NewFieldProperties {
                comb: true,
                max_len: None,
                ..NewFieldProperties::default()
            },
        )
        .is_err()
    );

    // 6. Move outside page bounds
    assert!(
        doc.move_field(
            existing,
            Rect {
                x0: 500.0,
                y0: 72.0,
                x1: 700.0,
                y1: 96.0,
            },
        )
        .is_err()
    );

    let after = bytes_without_id(&save_pdf(&doc));
    assert_eq!(
        baseline, after,
        "refused edits must leave document bytes unchanged"
    );

    // 7. Signed document refused
    let signed_bytes = corpus_bytes("benign/signed.pdf");
    let mut signed = PdfDocument::from_bytes(&signed_bytes).expect("open signed");
    // Written by another one: a signed document is opened again before it is written once more.
    let signed_before = bytes_without_id(&save_pdf(
        &PdfDocument::from_bytes(&signed_bytes).expect("open signed"),
    ));
    assert!(
        signed
            .add_field(
                0,
                NewFieldKind::Text,
                Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 200.0,
                    y1: 96.0,
                },
                &NewFieldProperties::default(),
            )
            .is_err()
    );
    let signed_after = bytes_without_id(&save_pdf(&signed));
    assert_eq!(
        signed_before, signed_after,
        "refused edit on signed doc must not modify document"
    );

    // 8. XFA document refused
    let xfa_bytes = corpus_bytes("malicious/xfa.pdf");
    let mut xfa = PdfDocument::from_bytes(&xfa_bytes).expect("open xfa");
    let xfa_before = bytes_without_id(&save_pdf(&xfa));
    assert!(
        xfa.add_field(
            0,
            NewFieldKind::Text,
            Rect {
                x0: 72.0,
                y0: 72.0,
                x1: 200.0,
                y1: 96.0,
            },
            &NewFieldProperties::default(),
        )
        .is_err()
    );
    let xfa_after = bytes_without_id(&save_pdf(&xfa));
    assert_eq!(
        xfa_before, xfa_after,
        "refused edit on XFA must not modify document"
    );
}

// ============================================================================
// 9. Malformed AcroForm corpus samples handled safely without panic/hang
// ============================================================================

#[test]
fn malformed_acroform_corpus_samples_are_handled_safely() {
    let rect = Rect {
        x0: 72.0,
        y0: 72.0,
        x1: 200.0,
        y1: 96.0,
    };

    // 1. /Kids and /Parent cycle -> rejected cleanly (TooComplex)
    let mut cycle = PdfDocument::from_bytes(&corpus_bytes("malformed/form-kids-parent-cycle.pdf"))
        .expect("open cycle");
    assert!(matches!(
        cycle.add_field(0, NewFieldKind::Text, rect, &NewFieldProperties::default()),
        Err(EngineError::TooComplex | EngineError::InvalidEdit(_))
    ));

    // 2. /Fields is not an array -> rejected cleanly
    let mut bad_fields =
        PdfDocument::from_bytes(&corpus_bytes("malformed/form-fields-not-array.pdf"))
            .expect("open bad fields");
    assert!(matches!(
        bad_fields.add_field(0, NewFieldKind::Text, rect, &NewFieldProperties::default()),
        Err(EngineError::InvalidEdit(_))
    ));

    // 3. Orphan widget (in /Annots, missing from /Fields) -> deleting or updating does not panic
    let mut orphan = PdfDocument::from_bytes(&corpus_bytes("malformed/form-orphan-widget.pdf"))
        .expect("open orphan");
    let orphan_fields = orphan.page_fields(0).expect("list orphan");
    for f in orphan_fields {
        let _ = orphan.update_field(
            f.id,
            &FieldPropertiesPatch {
                tooltip: Some("Safe".into()),
                ..FieldPropertiesPatch::default()
            },
        );
        let _ = orphan.delete_field(f.id);
    }

    // 4. Dotted and duplicate names -> adding duplicate name is rejected
    let mut dup = PdfDocument::from_bytes(&corpus_bytes(
        "malformed/form-dotted-and-duplicate-names.pdf",
    ))
    .expect("open dup");
    assert!(
        dup.add_field(
            0,
            NewFieldKind::Text,
            rect,
            &NewFieldProperties {
                name: Some("DuplicateName".into()),
                ..NewFieldProperties::default()
            },
        )
        .is_err()
    );
}

// ============================================================================
// Read-only `page_field_properties` query tests (B7-05, #687 UI PR)
// ============================================================================

#[test]
fn page_field_properties_round_trips_every_property_of_every_field_kind() {
    let mut doc = PdfDocument::from_bytes(&one_page("")).expect("open blank");

    let text_rect = Rect {
        x0: 50.0,
        y0: 50.0,
        x1: 260.0,
        y1: 80.0,
    };
    let text_id = doc
        .add_field(
            0,
            NewFieldKind::Text,
            text_rect,
            &NewFieldProperties {
                name: Some("EmpCode".into()),
                tooltip: Some("員工編號".into()),
                read_only: true,
                required: true,
                print: false,
                hidden: true,
                border_color: Some(Rgb {
                    r: 10,
                    g: 20,
                    b: 30,
                }),
                background_color: Some(Rgb {
                    r: 240,
                    g: 245,
                    b: 250,
                }),
                border_width: 2.5,
                border_style: FieldBorderStyle::Dashed,
                font: FieldFont::Times,
                font_size: 14.0,
                text_color: Rgb {
                    r: 12,
                    g: 34,
                    b: 56,
                },
                default_value: Some("AB12".into()),
                multiline: false,
                max_len: Some(6),
                comb: true,
                align: TextAlign::Center,
                do_not_scroll: true,
                do_not_spell_check: true,
                ..NewFieldProperties::default()
            },
        )
        .expect("add text");

    let multi_rect = Rect {
        x0: 50.0,
        y0: 90.0,
        x1: 260.0,
        y1: 150.0,
    };
    let multi_id = doc
        .add_field(
            0,
            NewFieldKind::Text,
            multi_rect,
            &NewFieldProperties {
                name: Some("Notes".into()),
                tooltip: Some("備註".into()),
                border_width: 0.0,
                border_style: FieldBorderStyle::Underline,
                font: FieldFont::Courier,
                font_size: 0.0,
                text_color: Rgb { r: 0, g: 0, b: 0 },
                default_value: Some("第一行\n第二行".into()),
                multiline: true,
                align: TextAlign::Right,
                ..NewFieldProperties::default()
            },
        )
        .expect("add multiline text");

    let check_rect = Rect {
        x0: 50.0,
        y0: 165.0,
        x1: 70.0,
        y1: 185.0,
    };
    let check_id = doc
        .add_field(
            0,
            NewFieldKind::Checkbox,
            check_rect,
            &NewFieldProperties {
                name: Some("Agree".into()),
                tooltip: Some("我同意".into()),
                required: true,
                border_color: Some(Rgb { r: 5, g: 6, b: 7 }),
                background_color: Some(Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                }),
                border_width: 1.5,
                border_style: FieldBorderStyle::Inset,
                font: FieldFont::Helvetica,
                font_size: 11.0,
                text_color: Rgb { r: 8, g: 9, b: 10 },
                export_value: Some("Agreed".into()),
                checked: true,
                ..NewFieldProperties::default()
            },
        )
        .expect("add checkbox");

    let radio1_rect = Rect {
        x0: 50.0,
        y0: 200.0,
        x1: 70.0,
        y1: 220.0,
    };
    let radio1_id = doc
        .add_field(
            0,
            NewFieldKind::Radio,
            radio1_rect,
            &NewFieldProperties {
                name: Some("Plan".into()),
                tooltip: Some("方案".into()),
                required: true,
                border_color: Some(Rgb {
                    r: 30,
                    g: 40,
                    b: 50,
                }),
                border_width: 1.0,
                border_style: FieldBorderStyle::Beveled,
                font: FieldFont::Helvetica,
                font_size: 10.0,
                text_color: Rgb { r: 0, g: 0, b: 0 },
                export_value: Some("Basic".into()),
                checked: false,
                ..NewFieldProperties::default()
            },
        )
        .expect("add radio 1");

    let radio2_rect = Rect {
        x0: 90.0,
        y0: 200.0,
        x1: 110.0,
        y1: 220.0,
    };
    let radio2_id = doc
        .add_field(
            0,
            NewFieldKind::Radio,
            radio2_rect,
            &NewFieldProperties {
                radio_group: Some(radio1_id),
                export_value: Some("Pro".into()),
                checked: true,
                ..NewFieldProperties::default()
            },
        )
        .expect("add radio 2");

    let combo_rect = Rect {
        x0: 50.0,
        y0: 240.0,
        x1: 220.0,
        y1: 266.0,
    };
    let combo_opts = vec![
        FieldOption {
            value: "TW".into(),
            label: "臺灣".into(),
        },
        FieldOption {
            value: "JP".into(),
            label: "日本".into(),
        },
    ];
    let combo_id = doc
        .add_field(
            0,
            NewFieldKind::Combo,
            combo_rect,
            &NewFieldProperties {
                name: Some("Country".into()),
                tooltip: Some("國家".into()),
                border_color: Some(Rgb {
                    r: 60,
                    g: 70,
                    b: 80,
                }),
                background_color: Some(Rgb {
                    r: 250,
                    g: 250,
                    b: 250,
                }),
                border_width: 1.0,
                border_style: FieldBorderStyle::Solid,
                font: FieldFont::Times,
                font_size: 12.0,
                text_color: Rgb {
                    r: 20,
                    g: 30,
                    b: 40,
                },
                options: combo_opts.clone(),
                editable: true,
                default_value: Some("TW".into()),
                ..NewFieldProperties::default()
            },
        )
        .expect("add combo");

    let list_rect = Rect {
        x0: 50.0,
        y0: 280.0,
        x1: 220.0,
        y1: 360.0,
    };
    let list_opts = vec![
        FieldOption {
            value: "a".into(),
            label: "蘋果".into(),
        },
        FieldOption {
            value: "b".into(),
            label: "香蕉".into(),
        },
    ];
    let list_id = doc
        .add_field(
            0,
            NewFieldKind::List,
            list_rect,
            &NewFieldProperties {
                name: Some("Fruit".into()),
                tooltip: Some("水果".into()),
                border_color: Some(Rgb { r: 1, g: 2, b: 3 }),
                border_width: 2.0,
                border_style: FieldBorderStyle::Solid,
                font: FieldFont::Courier,
                font_size: 10.5,
                text_color: Rgb {
                    r: 15,
                    g: 25,
                    b: 35,
                },
                options: list_opts.clone(),
                default_value: Some("b".into()),
                ..NewFieldProperties::default()
            },
        )
        .expect("add list");

    let sig_rect = Rect {
        x0: 50.0,
        y0: 380.0,
        x1: 240.0,
        y1: 430.0,
    };
    let sig_id = doc
        .add_field(
            0,
            NewFieldKind::Signature,
            sig_rect,
            &NewFieldProperties {
                name: Some("Signer".into()),
                tooltip: Some("簽名欄".into()),
                read_only: false,
                required: true,
                print: true,
                hidden: false,
                border_color: Some(Rgb {
                    r: 80,
                    g: 90,
                    b: 100,
                }),
                background_color: Some(Rgb {
                    r: 245,
                    g: 245,
                    b: 245,
                }),
                border_width: 1.0,
                border_style: FieldBorderStyle::Dashed,
                ..NewFieldProperties::default()
            },
        )
        .expect("add signature");

    // Save before querying so we can assert read-only invariance.
    let before_bytes = bytes_without_id(&save_pdf(&doc));
    let result = doc.page_field_properties(0).expect("page_field_properties");
    result.validate().expect("validate page_field_properties");
    let after_bytes = bytes_without_id(&save_pdf(&doc));
    assert_eq!(
        before_bytes, after_bytes,
        "read-only page_field_properties must not modify the document"
    );

    // `page_fields` still excludes hidden fields (EmpCode) and signature fields (Signer).
    let fillable = doc.page_fields(0).expect("page_fields");
    assert!(!fillable.iter().any(|f| f.id == text_id));
    assert!(!fillable.iter().any(|f| f.id == sig_id));

    let PageFieldProperties::Usable { fields } = result else {
        panic!("expected Usable, got {result:?}");
    };
    assert_eq!(fields.len(), 8);

    // 1. Text (hidden, comb, every property checked)
    let f_text = &fields[0];
    assert_eq!(
        *f_text,
        EditableFormField {
            id: text_id,
            group: text_id,
            widget_count: 1,
            kind: NewFieldKind::Text,
            rect: text_rect,
            has_script: false,
            password: false,
            name: "EmpCode".into(),
            ancestor_prefix: String::new(),
            tooltip: "員工編號".into(),
            read_only: true,
            required: true,
            print: false,
            hidden: true,
            border_color: FieldColorValue::Rgb(Rgb {
                r: 10,
                g: 20,
                b: 30,
            }),
            background_color: FieldColorValue::Rgb(Rgb {
                r: 240,
                g: 245,
                b: 250,
            }),
            border_width: Some(2.5),
            border_style: Some(FieldBorderStyle::Dashed),
            font: Some(FieldFont::Times),
            font_size: Some(14.0),
            text_color: FieldTextColorValue::Rgb(Rgb {
                r: 12,
                g: 34,
                b: 56,
            }),
            default_value: "AB12".into(),
            multiline: false,
            max_len: FieldMaxLenValue::Limit(6),
            comb: true,
            align: Some(TextAlign::Center),
            do_not_scroll: true,
            do_not_spell_check: true,
            export_value: None,
            checked: false,
            options: Vec::new(),
            editable: false,
        }
    );

    // 2. Multiline Text (auto font size 0, transparent colors)
    let f_multi = &fields[1];
    assert_eq!(
        *f_multi,
        EditableFormField {
            id: multi_id,
            group: multi_id,
            widget_count: 1,
            kind: NewFieldKind::Text,
            rect: multi_rect,
            has_script: false,
            password: false,
            name: "Notes".into(),
            ancestor_prefix: String::new(),
            tooltip: "備註".into(),
            read_only: false,
            required: false,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Transparent,
            background_color: FieldColorValue::Transparent,
            border_width: Some(0.0),
            border_style: Some(FieldBorderStyle::Underline),
            font: Some(FieldFont::Courier),
            font_size: Some(0.0),
            text_color: FieldTextColorValue::Rgb(Rgb { r: 0, g: 0, b: 0 }),
            default_value: "第一行\n第二行".into(),
            multiline: true,
            max_len: FieldMaxLenValue::Unlimited,
            comb: false,
            align: Some(TextAlign::Right),
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: None,
            checked: false,
            options: Vec::new(),
            editable: false,
        }
    );

    // 3. Checkbox
    let f_check = &fields[2];
    assert_eq!(
        *f_check,
        EditableFormField {
            id: check_id,
            group: check_id,
            widget_count: 1,
            kind: NewFieldKind::Checkbox,
            rect: check_rect,
            has_script: false,
            password: false,
            name: "Agree".into(),
            ancestor_prefix: String::new(),
            tooltip: "我同意".into(),
            read_only: false,
            required: true,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Rgb(Rgb { r: 5, g: 6, b: 7 }),
            background_color: FieldColorValue::Rgb(Rgb {
                r: 255,
                g: 255,
                b: 255,
            }),
            border_width: Some(1.5),
            border_style: Some(FieldBorderStyle::Inset),
            font: Some(FieldFont::Helvetica),
            font_size: Some(11.0),
            text_color: FieldTextColorValue::Rgb(Rgb { r: 8, g: 9, b: 10 }),
            default_value: String::new(),
            multiline: false,
            max_len: FieldMaxLenValue::Unlimited,
            comb: false,
            align: None,
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: Some("Agreed".into()),
            checked: true,
            options: Vec::new(),
            editable: false,
        }
    );

    // 4 & 5. Radio buttons sharing group and widget_count = 2
    let f_r1 = &fields[3];
    let f_r2 = &fields[4];
    assert_eq!(f_r1.id, radio1_id);
    assert_eq!(f_r2.id, radio2_id);
    assert_eq!(f_r1.group, f_r2.group);
    assert_ne!(f_r1.group, radio1_id);
    assert_eq!(
        *f_r1,
        EditableFormField {
            id: radio1_id,
            group: f_r1.group,
            widget_count: 2,
            kind: NewFieldKind::Radio,
            rect: radio1_rect,
            has_script: false,
            password: false,
            name: "Plan".into(),
            ancestor_prefix: String::new(),
            tooltip: "方案".into(),
            read_only: false,
            required: true,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Rgb(Rgb {
                r: 30,
                g: 40,
                b: 50,
            }),
            background_color: FieldColorValue::Transparent,
            border_width: Some(1.0),
            border_style: Some(FieldBorderStyle::Beveled),
            font: Some(FieldFont::Helvetica),
            font_size: Some(10.0),
            text_color: FieldTextColorValue::Rgb(Rgb { r: 0, g: 0, b: 0 }),
            default_value: String::new(),
            multiline: false,
            max_len: FieldMaxLenValue::Unlimited,
            comb: false,
            align: None,
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: Some("Basic".into()),
            checked: false,
            options: Vec::new(),
            editable: false,
        }
    );
    assert_eq!(
        *f_r2,
        EditableFormField {
            id: radio2_id,
            group: f_r1.group,
            widget_count: 2,
            kind: NewFieldKind::Radio,
            rect: radio2_rect,
            has_script: false,
            password: false,
            name: "Plan".into(),
            ancestor_prefix: String::new(),
            tooltip: "方案".into(),
            read_only: false,
            required: true,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Transparent,
            background_color: FieldColorValue::Transparent,
            border_width: Some(1.0),
            border_style: Some(FieldBorderStyle::Solid),
            font: Some(FieldFont::Helvetica),
            font_size: Some(12.0),
            text_color: FieldTextColorValue::Rgb(Rgb { r: 0, g: 0, b: 0 }),
            default_value: String::new(),
            multiline: false,
            max_len: FieldMaxLenValue::Unlimited,
            comb: false,
            align: None,
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: Some("Pro".into()),
            checked: true,
            options: Vec::new(),
            editable: false,
        }
    );

    // 6. Combo box
    let f_combo = &fields[5];
    assert_eq!(
        *f_combo,
        EditableFormField {
            id: combo_id,
            group: combo_id,
            widget_count: 1,
            kind: NewFieldKind::Combo,
            rect: combo_rect,
            has_script: false,
            password: false,
            name: "Country".into(),
            ancestor_prefix: String::new(),
            tooltip: "國家".into(),
            read_only: false,
            required: false,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Rgb(Rgb {
                r: 60,
                g: 70,
                b: 80,
            }),
            background_color: FieldColorValue::Rgb(Rgb {
                r: 250,
                g: 250,
                b: 250,
            }),
            border_width: Some(1.0),
            border_style: Some(FieldBorderStyle::Solid),
            font: Some(FieldFont::Times),
            font_size: Some(12.0),
            text_color: FieldTextColorValue::Rgb(Rgb {
                r: 20,
                g: 30,
                b: 40,
            }),
            default_value: "TW".into(),
            multiline: false,
            max_len: FieldMaxLenValue::Unlimited,
            comb: false,
            align: None,
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: None,
            checked: false,
            options: combo_opts,
            editable: true,
        }
    );

    // 7. List box
    let f_list = &fields[6];
    assert_eq!(
        *f_list,
        EditableFormField {
            id: list_id,
            group: list_id,
            widget_count: 1,
            kind: NewFieldKind::List,
            rect: list_rect,
            has_script: false,
            password: false,
            name: "Fruit".into(),
            ancestor_prefix: String::new(),
            tooltip: "水果".into(),
            read_only: false,
            required: false,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Rgb(Rgb { r: 1, g: 2, b: 3 }),
            background_color: FieldColorValue::Transparent,
            border_width: Some(2.0),
            border_style: Some(FieldBorderStyle::Solid),
            font: Some(FieldFont::Courier),
            font_size: Some(10.5),
            text_color: FieldTextColorValue::Rgb(Rgb {
                r: 15,
                g: 25,
                b: 35,
            }),
            default_value: "b".into(),
            multiline: false,
            max_len: FieldMaxLenValue::Unlimited,
            comb: false,
            align: None,
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: None,
            checked: false,
            options: list_opts,
            editable: false,
        }
    );

    // 8. Signature field (no fonts)
    let f_sig = &fields[7];
    assert_eq!(
        *f_sig,
        EditableFormField {
            id: sig_id,
            group: sig_id,
            widget_count: 1,
            kind: NewFieldKind::Signature,
            rect: sig_rect,
            has_script: false,
            password: false,
            name: "Signer".into(),
            ancestor_prefix: String::new(),
            tooltip: "簽名欄".into(),
            read_only: false,
            required: true,
            print: true,
            hidden: false,
            border_color: FieldColorValue::Rgb(Rgb {
                r: 80,
                g: 90,
                b: 100,
            }),
            background_color: FieldColorValue::Rgb(Rgb {
                r: 245,
                g: 245,
                b: 245,
            }),
            border_width: Some(1.0),
            border_style: Some(FieldBorderStyle::Dashed),
            font: None,
            font_size: None,
            text_color: FieldTextColorValue::Other,
            default_value: String::new(),
            multiline: false,
            max_len: FieldMaxLenValue::Unlimited,
            comb: false,
            align: None,
            do_not_scroll: false,
            do_not_spell_check: false,
            export_value: None,
            checked: false,
            options: Vec::new(),
            editable: false,
        }
    );
}

#[test]
fn page_field_properties_reports_other_for_unrecognized_values_and_handles_existing_and_malformed_forms()
 {
    // 1. Unrecognized values (custom font, out-of-range size, CMYK colors, unknown border style,
    //    out-of-range border width, out-of-range MaxLen, unknown /Q) -> Other / None.
    let exotic_pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm 4 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [5 0 R] >>".to_owned(),
        "<< /Fields [5 0 R] >>".to_owned(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (Exotic) /Rect [50 650 250 680] /F 6 \
            /MK << /BC [0 1 1 0] /BG [1 0 0 0] >> \
            /BS << /W 25 /S /X >> \
            /DA (/MyCustomFont 2 Tf 0 1 0 0 k) \
            /MaxLen 99999 /Q 9 /P 3 0 R >>"
            .to_owned(),
    ]);
    let exotic = PdfDocument::from_bytes(&exotic_pdf).expect("open exotic");
    let before = bytes_without_id(&save_pdf(&exotic));
    let res = exotic.page_field_properties(0).expect("query exotic");
    res.validate().expect("validate exotic");
    assert_eq!(before, bytes_without_id(&save_pdf(&exotic)));
    let PageFieldProperties::Usable { fields } = res else {
        panic!("expected Usable for exotic PDF");
    };
    assert_eq!(fields.len(), 1);
    let f = &fields[0];
    assert_eq!(f.name, "Exotic");
    assert!(f.hidden);
    assert!(f.print);
    assert_eq!(f.border_color, FieldColorValue::Other);
    assert_eq!(f.background_color, FieldColorValue::Other);
    assert_eq!(f.border_width, None);
    assert_eq!(f.border_style, None);
    assert_eq!(f.font, None);
    assert_eq!(f.font_size, None);
    assert_eq!(f.text_color, FieldTextColorValue::Other);
    assert_eq!(f.max_len, FieldMaxLenValue::Other);
    assert_eq!(f.align, None);

    // 2. Existing benign form-fields.pdf and malicious/field-aa.pdf (has_script = true)
    let existing =
        PdfDocument::from_bytes(&corpus_bytes("benign/form-fields.pdf")).expect("open form-fields");
    let before = bytes_without_id(&save_pdf(&existing));
    let res = existing.page_field_properties(0).expect("query existing");
    res.validate().expect("validate existing");
    assert_eq!(before, bytes_without_id(&save_pdf(&existing)));
    let PageFieldProperties::Usable { fields } = res else {
        panic!("expected Usable for benign/form-fields.pdf");
    };
    assert!(!fields.is_empty());

    let scripted =
        PdfDocument::from_bytes(&corpus_bytes("malicious/field-aa.pdf")).expect("open field-aa");
    let PageFieldProperties::Usable { fields } =
        scripted.page_field_properties(0).expect("query field-aa")
    else {
        panic!("expected Usable for field-aa.pdf");
    };
    assert!(fields.iter().any(|f| f.has_script));

    // 3. XFA document -> Unusable(Xfa)
    let xfa_pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [] /XFA (xfa) >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
    ]);
    let xfa_doc = PdfDocument::from_bytes(&xfa_pdf).expect("open xfa");
    assert_eq!(
        xfa_doc.page_field_properties(0).expect("query xfa"),
        PageFieldProperties::Unusable {
            reason: FormEditUnusable::Xfa
        }
    );

    // 4. Signed document -> Unusable(Signed)
    let signed_pdf = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /SigFlags 1 /Fields [] >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
    ]);
    let signed_doc = PdfDocument::from_bytes(&signed_pdf).expect("open signed");
    assert_eq!(
        signed_doc.page_field_properties(0).expect("query signed"),
        PageFieldProperties::Unusable {
            reason: FormEditUnusable::Signed
        }
    );

    // 5. All four malformed form corpus samples: safe, valid, and read-only invariant.
    for sample in [
        "malformed/form-kids-parent-cycle.pdf",
        "malformed/form-fields-not-array.pdf",
        "malformed/form-orphan-widget.pdf",
        "malformed/form-dotted-and-duplicate-names.pdf",
    ] {
        let doc = PdfDocument::from_bytes(&corpus_bytes(sample)).expect(sample);
        let before = bytes_without_id(&save_pdf(&doc));
        let res = doc.page_field_properties(0).expect(sample);
        res.validate().expect(sample);
        let after = bytes_without_id(&save_pdf(&doc));
        assert_eq!(
            before, after,
            "querying {sample} must not modify saved bytes"
        );
        if matches!(
            sample,
            "malformed/form-kids-parent-cycle.pdf" | "malformed/form-fields-not-array.pdf"
        ) {
            assert_eq!(
                res,
                PageFieldProperties::Unusable {
                    reason: FormEditUnusable::Malformed
                },
                "{sample} should be reported Malformed"
            );
        }
    }
}
