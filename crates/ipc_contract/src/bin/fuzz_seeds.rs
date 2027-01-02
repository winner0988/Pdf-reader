//! Writes one frame payload per kind of IPC message, as the starting corpus of the
//! `worker_messages` fuzz target (QA-03, docs/security/fuzzing.md). Not shipped.
//!
//! Usage: `fuzz_seeds <directory>`

use std::path::PathBuf;

use ipc_contract::form_data::FormDataFormat;
use ipc_contract::form_detection::{DetectedField, FieldDetection, NewField};
use ipc_contract::form_scripts::{
    BlockedScriptAction, ChangedField, FormScriptResult, FoundFormScripts, KeystrokeResult,
    WorkerFieldEvent,
};
use ipc_contract::frame::encode;
use ipc_contract::types::{
    AccessibilityCheckId, AccessibilityCheckItem, AccessibilityReport, AccessibilityStatus,
    AnnotationId, AnnotationKind, AnnotationSummary, AnnotationSummaryItem, AnnotationSummaryKind,
    AttachmentId, AttachmentSource, BatesMark, BlockedAction, BookmarkId, Certification,
    CreateKind, DocumentFontEntry, DocumentFonts, DocumentId, DocumentPermissions,
    EditableFormField, EditableLine, EditableLineFont, EditableLinesPage, EditableLinesUnusable,
    EmptySignatureField, FieldBorderStyle, FieldColor, FieldColorValue, FieldFont, FieldId,
    FieldKind, FieldMaxLen, FieldMaxLenValue, FieldOption, FieldPropertiesPatch,
    FieldTextColorValue, FindPersonalDataQuery, FindingKind, FontRefusal, FormDataRefusalReason,
    FormDataSkipCounts, FormEditUnusable, FormField, HeaderFooterMarks, HighlightColor,
    HighlightMark, ImageQuality, InkColor, InkWidth, LayerEntry, LayerEntryKind, LayersResult,
    LinkId, LinkTarget, NewFieldKind, NewFieldProperties, OutlineItem, OutlineResult,
    PageAnnotation, PageCorner, PageFieldProperties, PageLink, PageMarkPages, PageMarkPosition,
    PageMarks, PageNumberFormat, PageNumberMark, PageSize, PageText, Password, PdfDate,
    PersonalDataCategory, PersonalDataMatch, PersonalDataMatches, PictureView, Point, Quad,
    RasterRegion, RecognisedWord, RecognisedWordsPage, RecognisedWordsUnusable, Rect,
    RedactionCheck, RedactionSummary, RequestId, Restrictions, Rgb, Rotation, SanitizeOptions,
    SanitizeReport, SearchHit, SecurityFinding, SecurityReport, Shape, SignatureFieldProblem,
    SignatureInfo, SignatureReport, SignatureStatus, StampName, SymbolKind, TextAlign, TextBoxInfo,
    TextBoxStyle, TextLine, TextMarkKind, UnverifiableReason, Watermark, WatermarkContent,
    WatermarkPages, WatermarkPlace, XfdfRefusalReason, XfdfSkipCounts,
};
use ipc_contract::worker::{
    CreateSource, EditableLineCheck, ExistingFieldSignature, FieldWidget, FileHandle, FontData,
    InsertedTextBox, ModelGlyph, NewSignature, OcrFinished, OcrOutcome, OcrPageState,
    OpenedDocument, PageBlock, PageBlockSource, PageNumberParts, ParsedFormData,
    ParsedFormDataOutcome, ParsedXfdf, ParsedXfdfAnnotation, ParsedXfdfOutcome, PasswordKey,
    PreparedFieldValue, PreparedTextBoxModel, PreparedXfdfAnnotation, Raster, SignatureTarget,
    SigningTime, SourceTextBox, TextBoxModel, VisibleSignature, WorkerAttachment,
    WorkerDocumentProperties, WorkerEdit, WorkerError, WorkerErrorCode, WorkerPageMarks,
    WorkerRequest, WorkerResponse, WorkerWatermark,
};

/// The words of a text box, as a worker would prepare them (a small one).
fn text_box_model() -> TextBoxModel {
    TextBoxModel {
        text: "Hello 你好".to_owned(),
        font: "Arial".to_owned(),
        face: 0,
        view_only: false,
        base: "ABCDEF+Arial".to_owned(),
        ascent: 905,
        descent: -212,
        cap_height: 716,
        step: 1_150,
        bbox: [-665, -325, 2_000, 1_006],
        glyphs: "Helo 你好"
            .chars()
            .zip(1u16..)
            .map(|(ch, cid)| ModelGlyph {
                ch,
                cid,
                advance: 600,
            })
            .collect(),
        subset: vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    }
}

/// The start of a stamp picture: the signature and a header chunk of 64 x 32 pixels.
fn stamp_png() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[0, 0, 0, 13]);
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&[0, 0, 0, 64, 0, 0, 0, 32, 8, 6, 0, 0, 0]);
    png.extend_from_slice(&[0; 4]);
    png
}

fn write_language_data_seeds(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    const LSTM: [usize; 6] = [17, 18, 19, 20, 21, 22];
    fn data(count: usize, present: &[usize], size: usize) -> Vec<u8> {
        let table_end = 4 + 8 * count;
        let mut out = i32::try_from(count).unwrap().to_le_bytes().to_vec();
        let mut at = table_end;
        for index in 0..count {
            let offset: i64 = if present.contains(&index) {
                let here = at;
                at += size;
                i64::try_from(here).unwrap()
            } else {
                -1
            };
            out.extend_from_slice(&offset.to_le_bytes());
        }
        out.resize(at, 7);
        out
    }

    let seeds = [
        ("lstm-24-10.traineddata", data(24, &LSTM, 10)),
        (
            "lstm-24-empty.traineddata",
            data(24, &[0, 17, 21, 22, 23], 0),
        ),
        ("lstm-23-min.traineddata", data(23, &[17, 21, 22], 3)),
        ("lstm-64-max.traineddata", data(64, &LSTM, 16)),
    ];
    for (name, bytes) in &seeds {
        std::fs::write(dir.join(name), bytes)?;
    }
    println!(
        "wrote {} language_data seeds to {}",
        seeds.len(),
        dir.display()
    );
    Ok(())
}

fn write_xfdf_import_seeds(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let seeds: &[(&str, &str)] = &[
        (
            "all-11-kinds.xfdf",
            r##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/" xml:space="preserve">
<annots>
<highlight page="0" rect="72,700,200,720" color="#FFEB00" coords="72,720,200,720,72,700,200,700"/>
<underline page="0" rect="72,680,200,695" color="#73BFFF" coords="72,695,200,695,72,680,200,680"/>
<strikeout page="0" rect="72,660,200,675" color="#8CE659" coords="72,675,200,675,72,660,200,660"/>
<squiggly page="0" rect="72,640,200,655" color="#FF8CBF" coords="72,655,200,655,72,640,200,640"/>
<text page="0" rect="50,600,70,620"><contents>Note text</contents></text>
<ink page="0" rect="100,500,200,550" color="#D91A1A" width="2.5"><inklist><gesture>100,500;150,530;200,550</gesture></inklist></ink>
<stamp page="0" rect="100,400,250,440" icon="Approved"/>
<freetext page="0" rect="100,300,300,360" justification="centered"><defaultappearance>/Helvetica 14 Tf 0 0 0 rg</defaultappearance><defaultstyle>font-family: "Arial"; font-size: 14pt; color: #112233</defaultstyle><contents>Box text</contents></freetext>
<square page="0" rect="100,200,200,260" color="#000000" width="1"/>
<circle page="0" rect="220,200,320,260" color="#1A9933" width="5"/>
<line page="0" rect="100,100,220,140" start="100,100" end="220,140" head="None" tail="OpenArrow" color="#1A4DD9" width="2.5"/>
</annots>
<f href="single-page.pdf"/>
</xfdf>
"##,
        ),
        (
            "richtext-and-skips.xfdf",
            r##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
<annots>
<text page="0" rect="50,500,70,520"><contents-richtext><body xmlns="http://www.w3.org/1999/xhtml"><p>Line 1</p><p>Line 2<br/>Line 3</p></body></contents-richtext></text>
<text page="0" rect="50,450,70,470" inreplyto="parent"><contents>Reply</contents></text>
<polygon page="0" rect="10,10,50,50"><vertices>10,10;50,10;30,50</vertices></polygon>
<stamp page="0" rect="100,100,200,140" icon="Sold"/>
<text page="99" rect="10,10,30,30"><contents>Out of range</contents></text>
</annots>
</xfdf>
"##,
        ),
        (
            "doctype-rejected.xfdf",
            r#"<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE xfdf [<!ENTITY a "x">]><xfdf><annots/></xfdf>"#,
        ),
    ];
    for (name, content) in seeds {
        std::fs::write(dir.join(name), content.as_bytes())?;
    }
    println!(
        "wrote {} xfdf_import seeds to {}",
        seeds.len(),
        dir.display()
    );
    Ok(())
}

/// Scripts for the form of the `field_events` target, after its 16 bytes that choose what happens
/// (B3-07, #238). The first byte is odd: the rest is a script.
fn write_field_events_seeds(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let seeds: &[(&str, &str)] = &[
        (
            "sum",
            "AFSimple_Calculate('SUM', new Array('a', 'b')); AFNumber_Format(2, 0, 0, 0, '', false);",
        ),
        ("number", "AFNumber_Keystroke(2, 0, 0, 0, '', false);"),
        ("range", "AFRange_Validate(true, 0, true, 100);"),
        (
            "date",
            "AFDate_FormatEx('yyyy-mm-dd'); AFTime_Format(0); AFPercent_Format(2, 0);",
        ),
        ("special", "AFSpecial_Keystroke(2); AFSpecial_Format(1);"),
        (
            "other-field",
            "var f = this.getField('b'); f.value = event.value + f.value; event.rc = event.willCommit;",
        ),
        (
            "refused",
            "event.change = event.change.toUpperCase(); if (event.value > 10) event.rc = false;",
        ),
        (
            "asks",
            "app.alert('x'); this.print(); app.launchURL('https:'); this.mailDoc(); app.execMenuItem('Quit');",
        ),
        (
            "everything",
            "this.resetForm(); this.calculateNow(); util.printf('%d', 1); util.printd('yyyy', new Date());",
        ),
    ];
    for (index, (name, script)) in seeds.iter().enumerate() {
        let mut seed = [0u8; 16];
        seed[0] = 1;
        // Three events, each a field and a value; an odd value is typed, an even one is final.
        for (at, byte) in seed[1..7].iter_mut().enumerate() {
            *byte = u8::try_from(index + at * 3)?;
        }
        let mut seed = seed.to_vec();
        seed.extend_from_slice(script.as_bytes());
        std::fs::write(dir.join(name), seed)?;
    }
    println!(
        "wrote {} field_events seeds to {}",
        seeds.len(),
        dir.display()
    );
    Ok(())
}

/// The values of a form data import (B9-05, #905): one field with a widget on each of two pages.
fn prepared_form_data() -> Vec<PreparedFieldValue> {
    vec![PreparedFieldValue {
        value: "Jane".to_owned(),
        widgets: [(0, 8), (1, 9)]
            .map(|(page, field)| FieldWidget {
                page,
                field: FieldId(field),
            })
            .to_vec(),
    }]
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("usage: fuzz_seeds <directory> [target]")?,
    );
    std::fs::create_dir_all(&dir)?;

    let target = std::env::args().nth(2).unwrap_or_else(|| {
        if dir.file_name().and_then(|n| n.to_str()) == Some("language_data") {
            "language_data".to_string()
        } else {
            "worker_messages".to_string()
        }
    });

    if target == "language_data" {
        return write_language_data_seeds(&dir);
    }
    if target == "xfdf_import" {
        return write_xfdf_import_seeds(&dir);
    }
    if target == "field_events" {
        return write_field_events_seeds(&dir);
    }
    let (request, doc) = (RequestId(7), DocumentId(1));
    let page = PageSize {
        width_pt: 612.0,
        height_pt: 792.0,
    };
    let point = |x: f32, y: f32| Point { x, y };
    let targets = [
        LinkTarget::Page {
            page_index: 1,
            x: Some(72.0),
            y: None,
        },
        LinkTarget::Uri {
            uri: "https://example.invalid/\u{202E}fdp.exe".to_owned(),
        },
        LinkTarget::Blocked {
            action: BlockedAction::NetworkShare,
            target: Some("\\\\share.example.invalid\\x".to_owned()),
        },
    ];

    let responses = [
        WorkerResponse::hello(),
        WorkerResponse::Opened {
            request,
            document: OpenedDocument {
                pages: vec![page; 3],
                has_outline: true,
                has_form: true,
                security: SecurityReport {
                    findings: vec![SecurityFinding {
                        kind: FindingKind::JavaScript,
                        count: 2,
                    }],
                    scan_complete: false,
                    remote_addresses: vec!["https://img.example.invalid/beacon.png".to_owned()],
                },
                permissions: DocumentPermissions {
                    copy: false,
                    print: true,
                    print_high_quality: false,
                    modify: false,
                    assemble: true,
                    annotate: false,
                    fill_forms: true,
                },
                encrypted: true,
                signed: true,
                identifier: Some([0x5a; 16]),
                page_labels: Some(vec!["i".to_owned(), "ii".to_owned(), "1".to_owned()]),
                hidden_layer_count: 1,
                hidden_layers_truncated: false,
            },
        },
        WorkerResponse::Rendered {
            request,
            raster: Raster {
                width: 2,
                height: 2,
                pixels: vec![255; 16],
            },
        },
        WorkerResponse::Outline {
            request,
            outline: OutlineResult {
                items: targets
                    .iter()
                    .enumerate()
                    .map(|(depth, target)| OutlineItem {
                        id: BookmarkId(depth as u32 + 1),
                        title: format!("Chapter {depth}"),
                        depth: depth as u16,
                        target: Some(target.clone()),
                    })
                    .collect(),
                truncated: true,
            },
        },
        WorkerResponse::EmptySignatureFields {
            request,
            fields: vec![
                EmptySignatureField {
                    field: 12,
                    name: "Section1.Approval".to_owned(),
                    page_index: 0,
                    visible: true,
                    problem: None,
                },
                EmptySignatureField {
                    field: 15,
                    name: "LockedSig".to_owned(),
                    page_index: 1,
                    visible: false,
                    problem: Some(SignatureFieldProblem::FieldLock),
                },
            ],
        },
        WorkerResponse::Layers {
            request,
            layers: LayersResult {
                entries: vec![
                    LayerEntry {
                        index: 0,
                        name: "Group".to_owned(),
                        depth: 0,
                        kind: LayerEntryKind::Label,
                        visible: false,
                        locked: true,
                    },
                    LayerEntry {
                        index: 1,
                        name: "Visible Layer".to_owned(),
                        depth: 1,
                        kind: LayerEntryKind::Checkbox,
                        visible: true,
                        locked: false,
                    },
                    LayerEntry {
                        index: 2,
                        name: "Radio Option A".to_owned(),
                        depth: 1,
                        kind: LayerEntryKind::Radiobox,
                        visible: false,
                        locked: false,
                    },
                ],
                truncated: false,
                unlisted_hidden_count: 1,
                scan_truncated: false,
            },
        },
        WorkerResponse::RedactionSummary {
            request,
            summary: RedactionSummary {
                marks: 3,
                pages: 2,
                annotations: 1,
                fields: 1,
            },
        },
        WorkerResponse::AccessibilityReport {
            request,
            report: AccessibilityReport {
                items: vec![
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::Tagged,
                        status: AccessibilityStatus::Pass,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::Title,
                        status: AccessibilityStatus::Pass,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::Language,
                        status: AccessibilityStatus::Pass,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::ExtractableText,
                        status: AccessibilityStatus::Fail,
                        count: 1,
                        pages: vec![0],
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::FigureAltText,
                        status: AccessibilityStatus::NotApplicable,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::Bookmarks,
                        status: AccessibilityStatus::NotApplicable,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::Permissions,
                        status: AccessibilityStatus::Pass,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::FormFieldDescriptions,
                        status: AccessibilityStatus::NotApplicable,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::TabOrder,
                        status: AccessibilityStatus::NotApplicable,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                    AccessibilityCheckItem {
                        id: AccessibilityCheckId::TableHeaders,
                        status: AccessibilityStatus::Unchecked,
                        count: 0,
                        pages: Vec::new(),
                        pages_truncated: false,
                    },
                ],
            },
        },
        WorkerResponse::PersonalDataMatches {
            request,
            matches: PersonalDataMatches {
                matches: vec![PersonalDataMatch {
                    category: PersonalDataCategory::TaiwanId,
                    page: 0,
                    rects: vec![Rect {
                        x0: 72.0,
                        y0: 100.0,
                        x1: 160.0,
                        y1: 114.0,
                    }],
                    preview: "A12****789".to_owned(),
                }],
                has_more: true,
            },
        },
        WorkerResponse::Signatures {
            request,
            report: SignatureReport {
                signatures: vec![
                    SignatureInfo {
                        status: SignatureStatus::ChangedAfterSigning,
                        signer_trusted: true,
                        reason: None,
                        field_name: Some("Signature1".to_owned()),
                        signer: Some("Jane Public".to_owned()),
                        claimed_time: Some("2026-09-24 12:00:00 UTC+08:00".to_owned()),
                        certification: Some(Certification::NoChanges),
                    },
                    SignatureInfo {
                        status: SignatureStatus::Unverifiable,
                        signer_trusted: false,
                        reason: Some(UnverifiableReason::UnsupportedFormat),
                        field_name: None,
                        signer: None,
                        claimed_time: None,
                        certification: None,
                    },
                ],
                truncated: true,
                has_doc_mdp: true,
            },
        },
        WorkerResponse::FormScripts {
            request,
            found: FoundFormScripts {
                fields: vec![FieldId(6), FieldId(8)],
                calculates: true,
                too_large: false,
            },
        },
        WorkerResponse::FormScriptsPrepared { request },
        WorkerResponse::FormScriptsRan {
            request,
            result: FormScriptResult {
                accepted: true,
                keystroke: None,
                changed_fields: vec![ChangedField {
                    page: 0,
                    field: FieldId(8),
                    value: "42.5".to_owned(),
                    shown: Some("42.50".to_owned()),
                }],
                blocked_actions: vec![BlockedScriptAction::Alert, BlockedScriptAction::Print],
                too_many_changes: false,
            },
        },
        WorkerResponse::FormScriptsRan {
            request,
            result: FormScriptResult {
                accepted: true,
                keystroke: Some(KeystrokeResult {
                    value: "12".to_owned(),
                    change: "5".to_owned(),
                    sel_start: 2,
                    sel_end: 2,
                }),
                ..FormScriptResult::default()
            },
        },
        WorkerResponse::EmptySignatureFields {
            request,
            fields: vec![
                EmptySignatureField {
                    field: 12,
                    name: "Section1.Approval".to_owned(),
                    page_index: 0,
                    visible: true,
                    problem: None,
                },
                EmptySignatureField {
                    field: 15,
                    name: "LockedSig".to_owned(),
                    page_index: 1,
                    visible: false,
                    problem: Some(SignatureFieldProblem::FieldLock),
                },
            ],
        },
        WorkerResponse::PageFields {
            request,
            page_index: 0,
            fields: vec![
                FormField {
                    id: FieldId(6),
                    group: FieldId(6),
                    kind: FieldKind::Text,
                    rect: Rect {
                        x0: 72.0,
                        y0: 100.0,
                        x1: 300.0,
                        y1: 124.0,
                    },
                    label: Some("Your name".to_owned()),
                    value: "Jane\nPublic".to_owned(),
                    on_value: None,
                    options: vec![],
                    read_only: false,
                    required: true,
                    multiline: true,
                    password: false,
                    editable: false,
                    multi_select: false,
                    max_len: Some(40),
                    has_script: true,
                    shown: None,
                },
                FormField {
                    id: FieldId(22),
                    group: FieldId(22),
                    kind: FieldKind::Combo,
                    rect: Rect {
                        x0: 72.0,
                        y0: 200.0,
                        x1: 300.0,
                        y1: 224.0,
                    },
                    label: None,
                    value: "TW".to_owned(),
                    on_value: None,
                    options: vec![
                        FieldOption {
                            value: "TW".to_owned(),
                            label: "臺灣".to_owned(),
                        },
                        FieldOption {
                            value: "JP".to_owned(),
                            label: "Japan".to_owned(),
                        },
                    ],
                    read_only: false,
                    required: false,
                    multiline: false,
                    password: false,
                    editable: true,
                    multi_select: false,
                    max_len: None,
                    has_script: false,
                    shown: None,
                },
            ],
        },
        WorkerResponse::PageFieldProperties {
            request,
            page_index: 0,
            result: PageFieldProperties::Usable {
                fields: vec![EditableFormField {
                    id: FieldId(6),
                    group: FieldId(6),
                    widget_count: 1,
                    kind: NewFieldKind::Text,
                    rect: Rect {
                        x0: 72.0,
                        y0: 100.0,
                        x1: 300.0,
                        y1: 124.0,
                    },
                    has_script: false,
                    password: false,
                    name: "FullName".to_owned(),
                    ancestor_prefix: String::new(),
                    tooltip: "姓名".to_owned(),
                    read_only: false,
                    required: true,
                    print: true,
                    hidden: false,
                    border_color: FieldColorValue::Rgb(Rgb { r: 0, g: 0, b: 0 }),
                    background_color: FieldColorValue::Transparent,
                    border_width: Some(1.0),
                    border_style: Some(FieldBorderStyle::Solid),
                    font: Some(FieldFont::Helvetica),
                    font_size: Some(12.0),
                    text_color: FieldTextColorValue::Rgb(Rgb { r: 0, g: 0, b: 0 }),
                    default_value: "王小明".to_owned(),
                    multiline: false,
                    max_len: FieldMaxLenValue::Limit(40),
                    comb: false,
                    align: Some(TextAlign::Left),
                    do_not_scroll: false,
                    do_not_spell_check: false,
                    export_value: None,
                    checked: false,
                    options: Vec::new(),
                    editable: false,
                }],
            },
        },
        WorkerResponse::PageFieldProperties {
            request,
            page_index: 0,
            result: PageFieldProperties::Unusable {
                reason: FormEditUnusable::Xfa,
            },
        },
        WorkerResponse::FieldDetection {
            request,
            page_index: 0,
            result: FieldDetection::Found(vec![DetectedField {
                kind: NewFieldKind::Checkbox,
                rect: Rect {
                    x0: 72.0,
                    y0: 100.0,
                    x1: 82.0,
                    y1: 110.0,
                },
                name: "同意".to_owned(),
                label: "同意。".to_owned(),
            }]),
        },
        WorkerResponse::PageAnnotations {
            request,
            page_index: 0,
            annotations: vec![
                PageAnnotation {
                    id: AnnotationId(12),
                    kind: AnnotationKind::Highlight,
                    rect: Rect {
                        x0: 72.0,
                        y0: 80.0,
                        x1: 300.0,
                        y1: 102.0,
                    },
                    color: Some(HighlightColor::Yellow),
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
                },
                PageAnnotation {
                    id: AnnotationId(13),
                    kind: AnnotationKind::Note,
                    rect: Rect {
                        x0: 400.0,
                        y0: 80.0,
                        x1: 420.0,
                        y1: 100.0,
                    },
                    color: None,
                    text: Some("第一行\nsecond line".to_owned()),
                    picture: None,
                    symbol: None,
                    symbol_color: None,
                    line_ends: None,
                    shape_color: None,
                    shape_width: None,
                    vertices: None,
                    shape_cloudy: false,
                    callout: None,
                    author: Some("Alice".to_owned()),
                    date: None,
                    replies: Vec::new(),
                },
                PageAnnotation {
                    id: AnnotationId(14),
                    kind: AnnotationKind::Stamp,
                    rect: Rect {
                        x0: 100.0,
                        y0: 200.0,
                        x1: 196.0,
                        y1: 296.0,
                    },
                    color: None,
                    text: None,
                    picture: Some(PictureView {
                        angle: 15.0,
                        width: 128.0,
                        height: 64.0,
                    }),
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
                },
                PageAnnotation {
                    id: AnnotationId(15),
                    kind: AnnotationKind::Arrow,
                    rect: Rect {
                        x0: 100.0,
                        y0: 200.0,
                        x1: 300.0,
                        y1: 200.0,
                    },
                    color: None,
                    text: None,
                    picture: None,
                    symbol: None,
                    symbol_color: None,
                    line_ends: Some(ipc_contract::types::LineEnds {
                        from: Point { x: 100.0, y: 200.0 },
                        to: Point { x: 300.0, y: 200.0 },
                    }),
                    shape_color: Some(InkColor::Red),
                    shape_width: Some(InkWidth::Medium),
                    vertices: None,
                    shape_cloudy: false,
                    callout: None,
                    author: None,
                    date: None,
                    replies: Vec::new(),
                },
                PageAnnotation {
                    id: AnnotationId(16),
                    kind: AnnotationKind::Symbol,
                    rect: Rect {
                        x0: 120.0,
                        y0: 220.0,
                        x1: 136.0,
                        y1: 236.0,
                    },
                    color: None,
                    text: None,
                    picture: None,
                    symbol: Some(SymbolKind::Check),
                    symbol_color: Some(InkColor::Blue),
                    line_ends: None,
                    shape_color: None,
                    shape_width: None,
                    vertices: None,
                    shape_cloudy: false,
                    callout: None,
                    author: None,
                    date: None,
                    replies: Vec::new(),
                },
            ],
        },
        WorkerResponse::PageLinks {
            request,
            page_index: 0,
            links: targets
                .iter()
                .enumerate()
                .map(|(index, target)| PageLink {
                    id: LinkId {
                        page_index: 0,
                        index: index as u32,
                    },
                    rect: Rect {
                        x0: 72.0,
                        y0: 80.0,
                        x1: 300.0,
                        y1: 102.0,
                    },
                    target: target.clone(),
                })
                .collect(),
        },
        WorkerResponse::PageText {
            request,
            page_index: 0,
            text: PageText {
                lines: vec![TextLine {
                    text: "Hello 中文".to_owned(),
                    quad: Quad {
                        ul: point(72.0, 80.0),
                        ur: point(129.0, 80.0),
                        ll: point(72.0, 94.0),
                        lr: point(129.0, 94.0),
                    },
                    edges: vec![0.0, 7.0, 13.0, 16.0, 19.0, 26.0, 29.0, 43.0, 57.0],
                }],
                truncated: false,
                recognised: true,
            },
        },
        WorkerResponse::PageSearched {
            request,
            page_index: 0,
            hits: vec![SearchHit {
                quads: vec![Quad {
                    ul: point(72.0, 80.0),
                    ur: point(120.0, 80.0),
                    ll: point(72.0, 94.0),
                    lr: point(120.0, 94.0),
                }],
            }],
            has_text: true,
        },
        WorkerResponse::Png {
            request,
            png: b"\x89PNG\r\n\x1a\nIHDR".to_vec(),
        },
        WorkerResponse::Jpeg {
            request,
            jpeg: b"\xFF\xD8\xFF\xE0JFIF".to_vec(),
        },
        WorkerResponse::StampImage {
            request,
            png: stamp_png(),
            width: 64,
            height: 32,
        },
        WorkerResponse::Edited {
            request,
            pages: vec![
                PageSize {
                    width_pt: 792.0,
                    height_pt: 612.0,
                },
                page,
            ],
            page_labels: None,
        },
        WorkerResponse::Rebased { request },
        WorkerResponse::OcrLoaded { request },
        WorkerResponse::OcrChecked {
            request,
            state: OcrPageState::Queued,
        },
        WorkerResponse::OcrPolled {
            request,
            finished: vec![
                OcrFinished {
                    doc,
                    page_index: 3,
                    outcome: OcrOutcome::Recognised { chars: 1800 },
                },
                OcrFinished {
                    doc,
                    page_index: 4,
                    outcome: OcrOutcome::TimedOut,
                },
                OcrFinished {
                    doc,
                    page_index: 5,
                    outcome: OcrOutcome::Failed,
                },
            ],
            waiting: 2,
        },
        WorkerResponse::OcrStopped { request },
        WorkerResponse::Source {
            request,
            bytes: b"%PDF-1.7\n%%EOF\n".to_vec(),
            pages: 3,
            security: SecurityReport {
                findings: vec![SecurityFinding {
                    kind: FindingKind::JavaScript,
                    count: 2,
                }],
                scan_complete: true,
                remote_addresses: Vec::new(),
            },
            has_layers: true,
            text_boxes: Vec::new(),
        },
        WorkerResponse::Source {
            request,
            bytes: b"%PDF-1.7\n%%EOF\n".to_vec(),
            pages: 1,
            security: SecurityReport::default(),
            has_layers: false,
            text_boxes: vec![SourceTextBox {
                page: 0,
                rect: Rect {
                    x0: 50.0,
                    y0: 50.0,
                    x1: 200.0,
                    y1: 100.0,
                },
                text: "Hello 你好".to_owned(),
                font_family: "Arial".to_owned(),
                style: TextBoxStyle {
                    size: 14.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    align: TextAlign::Left,
                },
                callout: None,
            }],
        },
        WorkerResponse::Saved {
            request,
            bytes: 4096,
            incremental: true,
            redaction: None,
        },
        WorkerResponse::Saved {
            request,
            bytes: 8192,
            incremental: false,
            redaction: Some(RedactionCheck {
                places: 2,
                alt_text_places: 1,
                alt_text_unchecked: false,
            }),
        },
        WorkerResponse::Compressed {
            request,
            bytes: 2048,
            before: 4096,
            images: 7,
            changed: 5,
            partial: false,
        },
        WorkerResponse::ExifCleaned {
            request,
            bytes: 4096,
            pictures: 3,
            cleaned: 2,
        },
        WorkerResponse::Sanitized {
            request,
            bytes: 4096,
            report: SanitizeReport {
                actions: 1,
                links: 1,
                attachments: 1,
                form_scripts: 0,
                xfa: 0,
                rich_media: 0,
                hidden_data: 2,
                annotations: 1,
            },
        },
        WorkerResponse::Created {
            request,
            bytes: 8192,
            pages: 3,
        },
        WorkerResponse::AnnotationSummary {
            request,
            summary: AnnotationSummary {
                items: vec![AnnotationSummaryItem {
                    id: AnnotationId(1),
                    page_index: 0,
                    kind: AnnotationSummaryKind::Highlight,
                    rect: Rect {
                        x0: 72.0,
                        y0: 72.0,
                        x1: 200.0,
                        y1: 90.0,
                    },
                    text: "Privacy".to_owned(),
                    author: None,
                    date: None,
                    replies: Vec::new(),
                }],
                truncated: false,
            },
        },
        WorkerResponse::Attachments {
            request,
            attachments: vec![WorkerAttachment {
                id: AttachmentId(1),
                name: "notes.txt".to_owned(),
                size: Some(1024),
                description: Some("Meeting notes".to_owned()),
                source: AttachmentSource::Document,
            }],
        },
        WorkerResponse::AttachmentWritten {
            request,
            bytes: 1024,
        },
        WorkerResponse::DocumentProperties {
            request,
            properties: WorkerDocumentProperties {
                format: Some("PDF 1.7".to_owned()),
                title: Some("Sample Title".to_owned()),
                author: Some("Author".to_owned()),
                subject: Some("Subject".to_owned()),
                keywords: Some("Keywords".to_owned()),
                creator: Some("Creator".to_owned()),
                producer: Some("Producer".to_owned()),
                creation_date: Some(PdfDate {
                    year: 2026,
                    month: 1,
                    day: 1,
                    hour: 0,
                    minute: 0,
                    second: 0,
                    tz_offset_minutes: Some(480),
                }),
                mod_date: None,
                has_xmp: true,
                encryption_method: None,
                signatures_count: 0,
                signatures_truncated: false,
                attachment_count: 0,
            },
        },
        WorkerResponse::DocumentFonts {
            request,
            fonts: DocumentFonts {
                fonts: vec![DocumentFontEntry {
                    name: "Helvetica".to_owned(),
                    subtype: "Type 1".to_owned(),
                    embedded: false,
                }],
                complete: true,
            },
        },
        WorkerResponse::RecognisedWords {
            request,
            page_index: 0,
            result: RecognisedWordsPage::Usable {
                words: vec![RecognisedWord {
                    id: 0,
                    text: "Hel1o".to_owned(),
                    rect: Rect {
                        x0: 72.0,
                        y0: 100.0,
                        x1: 120.0,
                        y1: 118.0,
                    },
                    quad: Quad {
                        ul: Point { x: 72.0, y: 100.0 },
                        ur: Point { x: 120.0, y: 100.0 },
                        ll: Point { x: 72.0, y: 118.0 },
                        lr: Point { x: 120.0, y: 118.0 },
                    },
                }],
            },
        },
        WorkerResponse::RecognisedWords {
            request,
            page_index: 1,
            result: RecognisedWordsPage::Unusable {
                reason: RecognisedWordsUnusable::NoTextLayer,
            },
        },
        WorkerResponse::EditableLines {
            request,
            page_index: 0,
            result: EditableLinesPage::Usable {
                lines: vec![
                    EditableLine {
                        id: 0,
                        text: "Hello World".to_owned(),
                        rect: Rect {
                            x0: 72.0,
                            y0: 79.1,
                            x1: 135.4,
                            y1: 95.6,
                        },
                        quad: Quad {
                            ul: Point { x: 72.0, y: 79.1 },
                            ur: Point { x: 135.4, y: 79.1 },
                            ll: Point { x: 72.0, y: 95.6 },
                            lr: Point { x: 135.4, y: 95.6 },
                        },
                        size: 12.0,
                        color: Rgb { r: 255, g: 0, b: 0 },
                        font: EditableLineFont {
                            name: "Helvetica".to_owned(),
                            bold: false,
                            italic: false,
                            serif: false,
                            monospaced: false,
                        },
                        room: 540.0,
                        scanned: false,
                        refusal: None,
                    },
                    EditableLine {
                        id: 1,
                        text: "Invoice 2026".to_owned(),
                        rect: Rect {
                            x0: 72.0,
                            y0: 98.0,
                            x1: 185.0,
                            y1: 116.0,
                        },
                        quad: Quad {
                            ul: Point { x: 72.0, y: 98.0 },
                            ur: Point { x: 185.0, y: 98.0 },
                            ll: Point { x: 72.0, y: 116.0 },
                            lr: Point { x: 185.0, y: 116.0 },
                        },
                        size: 16.0,
                        color: Rgb { r: 0, g: 0, b: 0 },
                        font: EditableLineFont {
                            name: String::new(),
                            bold: false,
                            italic: false,
                            serif: false,
                            monospaced: false,
                        },
                        room: 540.0,
                        scanned: true,
                        refusal: None,
                    },
                ],
                memory_ocr: false,
            },
        },
        WorkerResponse::EditableLines {
            request,
            page_index: 1,
            result: EditableLinesPage::Usable {
                lines: vec![EditableLine {
                    id: 0,
                    text: "PRIVACY FIRST".to_owned(),
                    rect: Rect {
                        x0: 72.0,
                        y0: 98.0,
                        x1: 220.0,
                        y1: 118.0,
                    },
                    quad: Quad {
                        ul: Point { x: 72.0, y: 98.0 },
                        ur: Point { x: 220.0, y: 98.0 },
                        ll: Point { x: 72.0, y: 118.0 },
                        lr: Point { x: 220.0, y: 118.0 },
                    },
                    size: 16.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    font: EditableLineFont {
                        name: String::new(),
                        bold: false,
                        italic: false,
                        serif: false,
                        monospaced: false,
                    },
                    room: 540.0,
                    scanned: true,
                    refusal: None,
                }],
                memory_ocr: true,
            },
        },
        WorkerResponse::EditableLines {
            request,
            page_index: 2,
            result: EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::Signed,
            },
        },
        WorkerResponse::EditableLines {
            request,
            page_index: 3,
            result: EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::OcrWaiting,
            },
        },
        WorkerResponse::EditableLines {
            request,
            page_index: 4,
            result: EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::OcrFailed,
            },
        },
        WorkerResponse::EditableLines {
            request,
            page_index: 5,
            result: EditableLinesPage::Unusable {
                reason: EditableLinesUnusable::OcrTimedOut,
            },
        },
        WorkerResponse::OcrPageText {
            request,
            page_index: 0,
            text: None,
        },
        WorkerResponse::OcrPageText {
            request,
            page_index: 1,
            text: Some(PageText {
                lines: vec![TextLine {
                    text: "Hi".to_owned(),
                    quad: Quad {
                        ul: Point { x: 72.0, y: 100.0 },
                        ur: Point { x: 92.0, y: 100.0 },
                        ll: Point { x: 72.0, y: 116.0 },
                        lr: Point { x: 92.0, y: 116.0 },
                    },
                    edges: vec![0.0, 12.0, 20.0],
                }],
                truncated: false,
                recognised: true,
            }),
        },
        WorkerResponse::EditableLineChecked {
            request,
            check: EditableLineCheck {
                original: true,
                font: EditableLineFont {
                    name: "Helvetica".to_owned(),
                    bold: false,
                    italic: false,
                    serif: false,
                    monospaced: false,
                },
                size: 12.0,
                width: Some(63.4),
            },
        },
        WorkerResponse::Error {
            request: Some(request),
            error: WorkerError {
                code: WorkerErrorCode::Corrupted,
                detail: "broken xref".to_owned(),
                password_key: None,
            },
        },
        WorkerResponse::Error {
            request: Some(request),
            error: WorkerError {
                code: WorkerErrorCode::Encrypted,
                detail: "the document needs a password".to_owned(),
                password_key: Some(PasswordKey([0x5a; 32])),
            },
        },
        WorkerResponse::TextBoxPrepared {
            request,
            model: text_box_model(),
        },
        WorkerResponse::TextBoxesPrepared {
            request,
            models: vec![
                PreparedTextBoxModel::Prepared(text_box_model()),
                PreparedTextBoxModel::Refused,
                PreparedTextBoxModel::Deferred,
            ],
        },
        WorkerResponse::TextBox {
            request,
            info: TextBoxInfo {
                text: "Hello 你好".to_owned(),
                font: "Arial".to_owned(),
                style: TextBoxStyle {
                    size: 12.0,
                    color: Rgb {
                        r: 26,
                        g: 51,
                        b: 153,
                    },
                    align: TextAlign::Left,
                },
                view_only: false,
                overflow: true,
                line_step: 1_150,
            },
        },
        WorkerResponse::Error {
            request: Some(request),
            error: WorkerError {
                code: WorkerErrorCode::Font(FontRefusal::Variable),
                detail: "the font cannot be used".to_owned(),
                password_key: None,
            },
        },
        WorkerResponse::Error {
            request: Some(request),
            error: WorkerError {
                code: WorkerErrorCode::UnsupportedText,
                detail: "a script that a text box cannot set".to_owned(),
                password_key: None,
            },
        },
        WorkerResponse::Error {
            request: Some(request),
            error: WorkerError {
                code: WorkerErrorCode::PictureNotCleaned,
                detail: "a picture's metadata cannot be taken out of it".to_owned(),
                password_key: None,
            },
        },
        WorkerResponse::SignaturePrepared {
            request,
            bytes: 2 * u64::from(ipc_contract::limits::SIGNATURE_RESERVE_BYTES) + 1_002,
            contents_start: 500,
            contents_end: 500 + 2 * u64::from(ipc_contract::limits::SIGNATURE_RESERVE_BYTES) + 2,
        },
        WorkerResponse::XfdfParsed {
            request,
            outcome: ParsedXfdfOutcome::Parsed(ParsedXfdf {
                items: vec![
                    ParsedXfdfAnnotation::Note {
                        page: 0,
                        at: point(72.0, 100.0),
                        text: "Imported note".to_owned(),
                    },
                    ParsedXfdfAnnotation::TextBox {
                        page: 0,
                        rect: Rect {
                            x0: 72.0,
                            y0: 120.0,
                            x1: 240.0,
                            y1: 180.0,
                        },
                        text: "Imported box".to_owned(),
                        font_family: Some("Arial".to_owned()),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                        style_adjusted: false,
                    },
                ],
                style_adjusted: 0,
                skipped: XfdfSkipCounts {
                    unsupported_kind: 1,
                    ..XfdfSkipCounts::default()
                },
                source_name: Some("sample.pdf".to_owned()),
            }),
        },
        WorkerResponse::XfdfParsed {
            request,
            outcome: ParsedXfdfOutcome::Refused(XfdfRefusalReason::DocTypeForbidden),
        },
        WorkerResponse::FormDataParsed {
            request,
            outcome: ParsedFormDataOutcome::Parsed(ParsedFormData {
                fields: prepared_form_data(),
                skipped: FormDataSkipCounts {
                    unknown_field: 1,
                    ..FormDataSkipCounts::default()
                },
                ignored: 2,
                source_name: Some("sample.pdf".to_owned()),
            }),
        },
        WorkerResponse::FormDataParsed {
            request,
            outcome: ParsedFormDataOutcome::Refused(FormDataRefusalReason::StreamForbidden),
        },
        WorkerResponse::PageBlocks {
            request,
            page_index: 0,
            source: PageBlockSource::Text,
            blocks: vec![
                PageBlock::Text {
                    bounds: Rect {
                        x0: 72.0,
                        y0: 72.0,
                        x1: 300.0,
                        y1: 96.0,
                    },
                    text: "# Title *em* [x](y) 標題".to_owned(),
                    lines: 1,
                    size: 24.0,
                    size_chars: 18,
                    bold: true,
                },
                PageBlock::Image {
                    bounds: Rect {
                        x0: 72.0,
                        y0: 120.0,
                        x1: 300.0,
                        y1: 300.0,
                    },
                },
            ],
            truncated: false,
        },
        WorkerResponse::PageBlocks {
            request,
            page_index: 1,
            source: PageBlockSource::Recognised,
            blocks: vec![PageBlock::Text {
                bounds: Rect {
                    x0: 50.0,
                    y0: 150.0,
                    x1: 290.0,
                    y1: 200.0,
                },
                text: "PRIVACY FIRST <b>".to_owned(),
                lines: 2,
                size: 24.5,
                size_chars: 15,
                bold: false,
            }],
            truncated: false,
        },
        WorkerResponse::PageBlocks {
            request,
            page_index: 2,
            source: PageBlockSource::Scan,
            blocks: Vec::new(),
            truncated: false,
        },
    ];
    let requests = [
        WorkerRequest::Open {
            request,
            doc,
            file: FileHandle(0x1f4),
            password: None,
        },
        WorkerRequest::Open {
            request,
            doc,
            file: FileHandle(0x1f4),
            password: Some(Password::new("user".to_owned())),
        },
        WorkerRequest::Render {
            request,
            doc,
            page_index: 0,
            scale: 1.5,
            rotation: Rotation::Cw90,
        },
        WorkerRequest::RenderRegion {
            request,
            doc,
            page_index: 0,
            scale: 16.0,
            rotation: Rotation::Cw90,
            region: RasterRegion {
                x: 4000,
                y: 2000,
                width: 2400,
                height: 1600,
            },
            without_annotations: false,
        },
        WorkerRequest::RenderRegion {
            request,
            doc,
            page_index: 0,
            scale: 2.0,
            rotation: Rotation::None,
            region: RasterRegion {
                x: 100,
                y: 200,
                width: 300,
                height: 80,
            },
            without_annotations: true,
        },
        WorkerRequest::RenderPng {
            request,
            doc,
            page_index: 0,
            scale: 150.0 / 72.0,
        },
        WorkerRequest::RenderJpeg {
            request,
            doc,
            page_index: 0,
            scale: 300.0 / 72.0,
        },
        WorkerRequest::GetOutline { request, doc },
        WorkerRequest::GetLayers { request, doc },
        WorkerRequest::ToggleLayer {
            request,
            doc,
            index: 1,
        },
        WorkerRequest::GetPageLinks {
            request,
            doc,
            page_index: 2,
        },
        WorkerRequest::GetPageText {
            request,
            doc,
            page_index: 1,
        },
        WorkerRequest::OcrLoad {
            request,
            language: "eng".to_owned(),
            data: vec![24, 0, 0, 0, 255, 255, 255, 255],
        },
        WorkerRequest::OcrPage {
            request,
            doc,
            page_index: 3,
            max_millis: 60_000,
        },
        WorkerRequest::OcrPoll { request },
        WorkerRequest::OcrStop { request },
        WorkerRequest::GetPageAnnotations {
            request,
            doc,
            page_index: 1,
        },
        WorkerRequest::GetFormScripts { request, doc },
        WorkerRequest::PrepareFormScripts { request, doc },
        WorkerRequest::EnableFormScripts { request, doc },
        WorkerRequest::RunFieldEvent {
            request,
            doc,
            page: 0,
            field: FieldId(6),
            event: WorkerFieldEvent::Keystroke {
                value: "12".to_owned(),
                change: "5".to_owned(),
                sel_start: 2,
                sel_end: 2,
            },
        },
        WorkerRequest::RunFieldEvent {
            request,
            doc,
            page: 0,
            field: FieldId(6),
            event: WorkerFieldEvent::Commit {
                value: "12.5".to_owned(),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetFieldValues {
                changes: vec![ChangedField {
                    page: 0,
                    field: FieldId(6),
                    value: "12.5".to_owned(),
                    shown: Some("12.50".to_owned()),
                }],
            },
        },
        WorkerRequest::GetPageFields {
            request,
            doc,
            page_index: 0,
        },
        WorkerRequest::GetPageFieldProperties {
            request,
            doc,
            page_index: 0,
        },
        WorkerRequest::DetectFormFields {
            request,
            doc,
            page_index: 0,
        },
        WorkerRequest::VerifySignatures { request, doc },
        WorkerRequest::ListEmptySignatureFields { request, doc },
        WorkerRequest::FindPersonalData {
            request,
            doc,
            query: FindPersonalDataQuery {
                categories: vec![
                    PersonalDataCategory::TaiwanId,
                    PersonalDataCategory::CreditCard,
                    PersonalDataCategory::Keyword,
                ],
                keyword: Some("needle 中文".to_owned()),
            },
        },
        WorkerRequest::SearchPage {
            request,
            doc,
            page_index: 0,
            query: "needle 中文".to_owned(),
            case_sensitive: false,
            max_hits: 100,
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::RotatePages {
                pages: vec![0, 2],
                degrees: 90,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::DeletePages { pages: vec![3, 1] },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::MovePages {
                pages: vec![4],
                before: 0,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::InsertBlankPage { at: 1, like: 0 },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddHighlight {
                mark_kind: TextMarkKind::Highlight,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![Quad {
                        ul: Point { x: 72.0, y: 80.0 },
                        ur: Point { x: 300.0, y: 80.0 },
                        ll: Point { x: 72.0, y: 102.0 },
                        lr: Point { x: 300.0, y: 102.0 },
                    }],
                }],
                color: HighlightColor::Green,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddHighlight {
                mark_kind: TextMarkKind::Underline,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![Quad {
                        ul: Point { x: 72.0, y: 110.0 },
                        ur: Point { x: 300.0, y: 110.0 },
                        ll: Point { x: 72.0, y: 125.0 },
                        lr: Point { x: 300.0, y: 125.0 },
                    }],
                }],
                color: HighlightColor::Blue,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddHighlight {
                mark_kind: TextMarkKind::StrikeOut,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![Quad {
                        ul: Point { x: 72.0, y: 130.0 },
                        ur: Point { x: 300.0, y: 130.0 },
                        ll: Point { x: 72.0, y: 145.0 },
                        lr: Point { x: 300.0, y: 145.0 },
                    }],
                }],
                color: HighlightColor::Pink,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddHighlight {
                mark_kind: TextMarkKind::Squiggly,
                marks: vec![HighlightMark {
                    page: 0,
                    quads: vec![Quad {
                        ul: Point { x: 72.0, y: 150.0 },
                        ur: Point { x: 300.0, y: 150.0 },
                        ll: Point { x: 72.0, y: 165.0 },
                        lr: Point { x: 300.0, y: 165.0 },
                    }],
                }],
                color: HighlightColor::Yellow,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddNote {
                page: 1,
                at: Point { x: 100.0, y: 120.0 },
                text: "附註".to_owned(),
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddReply {
                page: 1,
                in_reply_to: AnnotationId(13),
                text: "回覆".to_owned(),
                author: Some("Alice".to_owned()),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::DeleteAnnotation {
                page: 0,
                annotation: AnnotationId(12),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetHighlightColor {
                page: 0,
                annotation: AnnotationId(12),
                color: HighlightColor::Pink,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetNoteText {
                page: 1,
                annotation: AnnotationId(13),
                text: "改過的附註".to_owned(),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetFieldValue {
                page: 0,
                field: FieldId(6),
                value: "Jane Q. Public".to_owned(),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::FlattenForm,
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::ResetForm,
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddRedaction {
                page: 0,
                rect: Rect {
                    x0: 60.0,
                    y0: 120.0,
                    x1: 330.0,
                    y1: 150.0,
                },
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddRedactionGroup {
                page: 0,
                rects: vec![
                    Rect {
                        x0: 60.0,
                        y0: 120.0,
                        x1: 330.0,
                        y1: 150.0,
                    },
                    Rect {
                        x0: 60.0,
                        y0: 160.0,
                        x1: 330.0,
                        y1: 190.0,
                    },
                ],
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::ApplyRedactions,
        },
        WorkerRequest::SummariseRedactions { request, doc },
        WorkerRequest::CheckAccessibility { request, doc },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddInk {
                page: 0,
                strokes: vec![
                    vec![
                        Point { x: 100.0, y: 100.0 },
                        Point { x: 140.0, y: 120.0 },
                        Point { x: 180.0, y: 100.0 },
                    ],
                    vec![Point { x: 200.0, y: 200.0 }],
                ],
                color: InkColor::Red,
                width: InkWidth::Medium,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddStamp {
                page: 0,
                rect: Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 262.0,
                    y1: 122.0,
                },
                stamp: StampName::Approved,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddSymbol {
                page: 0,
                rect: Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 88.0,
                    y1: 88.0,
                },
                symbol: SymbolKind::Check,
                color: InkColor::Blue,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetAnnotationRect {
                page: 0,
                annotation: AnnotationId(14),
                rect: Rect {
                    x0: 100.0,
                    y0: 100.0,
                    x1: 300.0,
                    y1: 160.0,
                },
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetPictureAngle {
                page: 0,
                annotation: AnnotationId(14),
                degrees: -37.5,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddShape {
                page: 0,
                shape: Shape::Rectangle {
                    rect: Rect {
                        x0: 50.0,
                        y0: 50.0,
                        x1: 200.0,
                        y1: 150.0,
                    },
                    cloudy: false,
                },
                color: InkColor::Blue,
                width: InkWidth::Thin,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddShape {
                page: 0,
                shape: Shape::Ellipse {
                    rect: Rect {
                        x0: 60.0,
                        y0: 60.0,
                        x1: 180.0,
                        y1: 180.0,
                    },
                },
                color: InkColor::Green,
                width: InkWidth::Medium,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddShape {
                page: 0,
                shape: Shape::Line {
                    from: Point { x: 72.0, y: 72.0 },
                    to: Point { x: 288.0, y: 144.0 },
                    arrow: false,
                },
                color: InkColor::Black,
                width: InkWidth::Thick,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddShape {
                page: 0,
                shape: Shape::Line {
                    from: Point { x: 100.0, y: 200.0 },
                    to: Point { x: 300.0, y: 200.0 },
                    arrow: true,
                },
                color: InkColor::Red,
                width: InkWidth::Medium,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetLineEnds {
                page: 0,
                annotation: AnnotationId(15),
                from: Point { x: 80.0, y: 80.0 },
                to: Point { x: 250.0, y: 160.0 },
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetShapeStyle {
                page: 0,
                annotation: AnnotationId(15),
                color: InkColor::Blue,
                width: InkWidth::Thick,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddShape {
                page: 0,
                shape: Shape::Polygon {
                    vertices: vec![
                        Point { x: 80.0, y: 80.0 },
                        Point { x: 180.0, y: 80.0 },
                        Point { x: 130.0, y: 160.0 },
                    ],
                    cloudy: true,
                },
                color: InkColor::Red,
                width: InkWidth::Medium,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddShape {
                page: 0,
                shape: Shape::PolyLine {
                    vertices: vec![
                        Point { x: 80.0, y: 200.0 },
                        Point { x: 160.0, y: 200.0 },
                        Point { x: 200.0, y: 260.0 },
                    ],
                },
                color: InkColor::Green,
                width: InkWidth::Thin,
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetShapeVertices {
                page: 0,
                annotation: AnnotationId(15),
                vertices: vec![Point { x: 90.0, y: 90.0 }, Point { x: 190.0, y: 140.0 }],
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetShapeCloudy {
                page: 0,
                annotation: AnnotationId(15),
                cloudy: true,
            },
        },
        WorkerRequest::Reopen {
            request,
            doc,
            edits: vec![WorkerEdit::RotatePages {
                pages: vec![0],
                degrees: 90,
            }],
            password: None,
        },
        WorkerRequest::Revert {
            request,
            doc,
            edits: vec![
                WorkerEdit::DeletePages { pages: vec![0] },
                WorkerEdit::MovePages {
                    pages: vec![1],
                    before: 0,
                },
            ],
            password: Some(Password::new("user".to_owned())),
        },
        WorkerRequest::Rebase {
            request,
            doc,
            file: FileHandle(0x2b0),
        },
        WorkerRequest::WriteIdentifier {
            request,
            doc,
            file: FileHandle(0x2b4),
            identifier: Some([0xa5; 16]),
            password: Some(Password::new("owner".to_owned())),
        },
        WorkerRequest::WriteIdentifier {
            request,
            doc,
            file: FileHandle(0x2b8),
            identifier: None,
            password: None,
        },
        WorkerRequest::PrepareSource {
            request,
            file: FileHandle(0x2c0),
            password: Some(Password::new("user".to_owned())),
        },
        WorkerRequest::PrepareStampImage {
            request,
            file: FileHandle(0x2b8),
        },
        WorkerRequest::PrepareSignature {
            request,
            doc,
            file: FileHandle(0x2bc),
            signature: NewSignature {
                signer: "王小明 Test Signer".to_owned(),
                reason: Some("同意本文件".to_owned()),
                time: SigningTime {
                    year: 2026,
                    month: 11,
                    day: 28,
                    hour: 12,
                    minute: 0,
                    second: 0,
                    utc_offset_minutes: 480,
                },
                target: SignatureTarget::Corner(VisibleSignature {
                    page_index: 0,
                    corner: PageCorner::BottomRight,
                    lines: vec![
                        "數位簽署：王小明 Test Signer".to_owned(),
                        "日期：2026-11-28 12:00 UTC+08:00".to_owned(),
                    ],
                    picture: None,
                }),
                certify: None,
            },
        },
        WorkerRequest::PrepareSignature {
            request,
            doc,
            file: FileHandle(0x2bd),
            signature: NewSignature {
                signer: "王小明 Test Signer".to_owned(),
                reason: None,
                time: SigningTime {
                    year: 2026,
                    month: 11,
                    day: 28,
                    hour: 12,
                    minute: 0,
                    second: 0,
                    utc_offset_minutes: 480,
                },
                target: SignatureTarget::Corner(VisibleSignature {
                    page_index: 0,
                    corner: PageCorner::TopLeft,
                    lines: vec!["數位簽署：王小明 Test Signer".to_owned()],
                    picture: Some(stamp_png()),
                }),
                certify: None,
            },
        },
        WorkerRequest::PrepareSignature {
            request,
            doc,
            file: FileHandle(0x2be),
            signature: NewSignature {
                signer: "王小明 Test Signer".to_owned(),
                reason: Some("認證本文件".to_owned()),
                time: SigningTime {
                    year: 2026,
                    month: 12,
                    day: 22,
                    hour: 12,
                    minute: 0,
                    second: 0,
                    utc_offset_minutes: 480,
                },
                target: SignatureTarget::Invisible,
                certify: Some(Certification::FillForms),
            },
        },
        WorkerRequest::PrepareSignature {
            request,
            doc,
            file: FileHandle(0x2be),
            signature: NewSignature {
                signer: "王小明 Test Signer".to_owned(),
                reason: Some("簽在既有欄位".to_owned()),
                time: SigningTime {
                    year: 2026,
                    month: 12,
                    day: 22,
                    hour: 12,
                    minute: 0,
                    second: 0,
                    utc_offset_minutes: 480,
                },
                target: SignatureTarget::ExistingField(ExistingFieldSignature {
                    field: 12,
                    lines: vec!["數位簽署：王小明 Test Signer".to_owned()],
                    picture: Some(stamp_png()),
                }),
                certify: Some(Certification::FillFormsAndAnnotate),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::InsertPages {
                at: 1,
                source: b"%PDF-1.7\n%%EOF\n".to_vec(),
                text_boxes: Vec::new(),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::InsertPages {
                at: 1,
                source: b"%PDF-1.7\n%%EOF\n".to_vec(),
                text_boxes: vec![InsertedTextBox {
                    page: 0,
                    rect: Rect {
                        x0: 50.0,
                        y0: 50.0,
                        x1: 200.0,
                        y1: 100.0,
                    },
                    model: text_box_model(),
                    style: TextBoxStyle {
                        size: 14.0,
                        color: Rgb { r: 0, g: 0, b: 0 },
                        align: TextAlign::Left,
                    },
                    callout: None,
                }],
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddImageStamp {
                page: 0,
                rect: Rect {
                    x0: 100.0,
                    y0: 100.0,
                    x1: 228.0,
                    y1: 164.0,
                },
                png: stamp_png(),
                author: None,
            },
        },
        WorkerRequest::GetTextBox {
            request,
            doc,
            page_index: 0,
            annotation: AnnotationId(12),
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetTextBox {
                page: 0,
                annotation: AnnotationId(12),
                model: Some(text_box_model()),
                style: TextBoxStyle {
                    size: 18.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    align: TextAlign::Right,
                },
                rect: Some(Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 372.0,
                    y1: 150.0,
                }),
            },
        },
        WorkerRequest::PrepareTextBox {
            request,
            font: FontData {
                bytes: vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                face: 0,
                name: "Arial".to_owned(),
            },
            text: "Hello 你好".to_owned(),
        },
        WorkerRequest::PrepareTextBoxes {
            request,
            font: FontData {
                bytes: vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                face: 0,
                name: "Arial".to_owned(),
            },
            texts: vec!["Hello 你好".to_owned(), "Second line".to_owned()],
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::PlaceTextBox {
                page: 0,
                rect: Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 372.0,
                    y1: 132.0,
                },
                model: text_box_model(),
                style: TextBoxStyle {
                    size: 12.0,
                    color: Rgb {
                        r: 26,
                        g: 51,
                        b: 153,
                    },
                    align: TextAlign::Center,
                },
                callout: Some(ipc_contract::types::CalloutLine {
                    points: vec![
                        Point { x: 20.0, y: 120.0 },
                        Point { x: 50.0, y: 100.0 },
                        Point { x: 72.0, y: 100.0 },
                    ],
                    arrow: true,
                }),
                author: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetTextBoxCallout {
                page: 0,
                annotation: AnnotationId(12),
                callout: Some(ipc_contract::types::CalloutLine {
                    points: vec![Point { x: 20.0, y: 120.0 }, Point { x: 72.0, y: 100.0 }],
                    arrow: false,
                }),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddBookmark {
                parent: None,
                index: 0,
                title: "Chapter 1".to_owned(),
                page: 0,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::RenameBookmark {
                id: BookmarkId(12),
                title: "Section 1.1".to_owned(),
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::DeleteBookmark { id: BookmarkId(12) },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::MoveBookmark {
                id: BookmarkId(12),
                parent: Some(BookmarkId(10)),
                index: 1,
            },
        },
        WorkerRequest::SavePages {
            request,
            doc,
            pages: vec![0, 2, 3],
            file: FileHandle(0x2b8),
        },
        WorkerRequest::Save {
            request,
            doc,
            file: FileHandle(0x2a8),
        },
        WorkerRequest::PrivacyCopy {
            request,
            doc,
            file: FileHandle(0x2ac),
            id: [0x5a; 16],
        },
        WorkerRequest::EncryptedCopy {
            request,
            doc,
            file: FileHandle(0x2b0),
            open_password: Some(Password::new("open sesame".to_owned())),
            owner_password: Password::new("0123456789abcdef0123456789abcdef".to_owned()),
            restrictions: Restrictions {
                print: false,
                copy: true,
                modify: true,
            },
        },
        WorkerRequest::DecryptedCopy {
            request,
            doc,
            file: FileHandle(0x2b4),
            password: Password::new("permissions".to_owned()),
        },
        WorkerRequest::CompressedCopy {
            request,
            doc,
            file: FileHandle(0x1f8),
            quality: ImageQuality::Medium,
            max_side: Some(2_000),
        },
        WorkerRequest::CompressedCopy {
            request,
            doc,
            file: FileHandle(0x1f8),
            quality: ImageQuality::Low,
            max_side: None,
        },
        WorkerRequest::ExifCleanCopy {
            request,
            doc,
            file: FileHandle(0x1f8),
        },
        WorkerRequest::SanitizedCopy {
            request,
            doc,
            file: FileHandle(0x2b8),
            id: [0x5b; 16],
            options: SanitizeOptions::default(),
        },
        WorkerRequest::WatermarkCopy {
            request,
            doc,
            file: FileHandle(0x2b4),
            watermark: WorkerWatermark::from(Watermark {
                content: WatermarkContent::Text {
                    text: "機密 Confidential".to_owned(),
                    size: 48.0,
                    color: Rgb { r: 200, g: 0, b: 0 },
                },
                opacity: 30,
                diagonal: true,
                place: WatermarkPlace::Center,
                pages: WatermarkPages::All,
            }),
            picture: None,
        },
        WorkerRequest::WatermarkCopy {
            request,
            doc,
            file: FileHandle(0x2b8),
            watermark: WorkerWatermark::from(Watermark {
                content: WatermarkContent::Picture { width_pt: 120.0 },
                opacity: 100,
                diagonal: false,
                place: WatermarkPlace::Bottom,
                pages: WatermarkPages::First,
            }),
            picture: Some(stamp_png()),
        },
        WorkerRequest::PageMarksCopy {
            request,
            doc,
            file: FileHandle(0x2bc),
            marks: WorkerPageMarks::from_page_marks(
                PageMarks {
                    page_number: Some(PageNumberMark {
                        format: PageNumberFormat::PageOfTotal,
                        start: 1,
                        position: PageMarkPosition::BottomCenter,
                    }),
                    bates: None,
                    header_footer: Some(HeaderFooterMarks {
                        header_left: Some("CONFIDENTIAL".to_owned()),
                        header_center: None,
                        header_right: Some("DRAFT".to_owned()),
                        footer_left: None,
                        footer_center: None,
                        footer_right: None,
                    }),
                    font_size: 10.0,
                    color: Rgb {
                        r: 50,
                        g: 50,
                        b: 50,
                    },
                    margin_pt: 36.0,
                    pages: PageMarkPages::All,
                },
                PageNumberParts {
                    page_before: "Page ",
                    page_after: "",
                    total_before: "Page ",
                    total_middle: " of ",
                    total_after: "",
                },
            ),
        },
        WorkerRequest::PageMarksCopy {
            request,
            doc,
            file: FileHandle(0x2c0),
            marks: WorkerPageMarks::from_page_marks(
                PageMarks {
                    page_number: None,
                    bates: Some(BatesMark {
                        prefix: "ABC-".to_owned(),
                        digits: 6,
                        start: 1,
                        position: PageMarkPosition::BottomRight,
                    }),
                    header_footer: None,
                    font_size: 12.0,
                    color: Rgb { r: 0, g: 0, b: 0 },
                    margin_pt: 24.0,
                    pages: PageMarkPages::Custom { pages: vec![0, 1] },
                },
                PageNumberParts {
                    page_before: "Page ",
                    page_after: "",
                    total_before: "Page ",
                    total_middle: " of ",
                    total_after: "",
                },
            ),
        },
        WorkerRequest::ExportDocx {
            request,
            doc,
            pages: vec![0, 2, 1],
            file: FileHandle(0x1f8),
            keep_layout: true,
        },
        WorkerRequest::ExportDocx {
            request,
            doc,
            pages: vec![0, 2, 1],
            file: FileHandle(0x1f8),
            keep_layout: false,
        },
        WorkerRequest::CreatePdf {
            request,
            sources: vec![
                CreateSource {
                    file: FileHandle(0x1f4),
                    kind: CreateKind::Image,
                },
                CreateSource {
                    file: FileHandle(0x1f8),
                    kind: CreateKind::Image,
                },
            ],
            file: FileHandle(0x1fc),
        },
        WorkerRequest::GetAttachments { request, doc },
        WorkerRequest::WriteAttachment {
            request,
            doc,
            attachment: AttachmentId(1),
            file: FileHandle(0x2d0),
        },
        WorkerRequest::Cancel { target: request },
        WorkerRequest::Close { doc },
        WorkerRequest::AnnotationSummary { request, doc },
        WorkerRequest::GetDocumentProperties { request, doc },
        WorkerRequest::GetDocumentFonts { request, doc },
        WorkerRequest::GetRecognisedWords {
            request,
            doc,
            page_index: 0,
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::CorrectRecognisedText {
                page: 0,
                word: 0,
                expected: "Hel1o".to_owned(),
                text: "Hello".to_owned(),
            },
        },
        WorkerRequest::GetEditableLines {
            request,
            doc,
            page_index: 0,
        },
        WorkerRequest::CheckEditableLine {
            request,
            doc,
            page_index: 0,
            line: 0,
            expected: "Hello World".to_owned(),
            text: "Hello Earth".to_owned(),
        },
        WorkerRequest::GetOcrPageText {
            request,
            doc,
            page_index: 0,
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Hello World".to_owned(),
                text: "Hello Earth".to_owned(),
                model: None,
                ocr_lines: None,
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::EditTextLine {
                page: 0,
                line: 0,
                expected: "Hi".to_owned(),
                text: "Yo".to_owned(),
                model: None,
                ocr_lines: Some(vec![TextLine {
                    text: "Hi".to_owned(),
                    quad: Quad {
                        ul: Point { x: 72.0, y: 100.0 },
                        ur: Point { x: 92.0, y: 100.0 },
                        ll: Point { x: 72.0, y: 116.0 },
                        lr: Point { x: 92.0, y: 116.0 },
                    },
                    edges: vec![0.0, 12.0, 20.0],
                }]),
            },
        },
        WorkerRequest::ParseXfdf {
            request,
            doc,
            bytes: b"<xfdf><annots/></xfdf>".to_vec(),
        },
        WorkerRequest::ParseFormData {
            request,
            doc,
            format: FormDataFormat::Csv,
            bytes: b"name\r\nJane\r\n".to_vec(),
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::ImportFormData {
                fields: prepared_form_data(),
            },
        },
        WorkerRequest::GetPageBlocks {
            request,
            doc,
            page_index: 0,
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::ImportAnnotations {
                items: vec![
                    PreparedXfdfAnnotation::Note {
                        page: 0,
                        at: point(72.0, 100.0),
                        text: "Imported note".to_owned(),
                    },
                    PreparedXfdfAnnotation::TextBox {
                        page: 0,
                        rect: Rect {
                            x0: 72.0,
                            y0: 120.0,
                            x1: 240.0,
                            y1: 180.0,
                        },
                        model: text_box_model(),
                        style: TextBoxStyle {
                            size: 12.0,
                            color: Rgb { r: 0, g: 0, b: 0 },
                            align: TextAlign::Left,
                        },
                    },
                ],
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddField {
                page: 0,
                field_kind: NewFieldKind::Text,
                rect: Rect {
                    x0: 72.0,
                    y0: 100.0,
                    x1: 240.0,
                    y1: 124.0,
                },
                properties: NewFieldProperties {
                    name: Some("FullName".to_owned()),
                    tooltip: Some("Enter full name".to_owned()),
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
                    default_value: Some("Alice".to_owned()),
                    max_len: Some(64),
                    ..NewFieldProperties::default()
                },
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::UpdateField {
                field: FieldId(10),
                properties: FieldPropertiesPatch {
                    tooltip: Some("Updated tooltip".to_owned()),
                    border_color: Some(FieldColor::Transparent),
                    max_len: Some(FieldMaxLen::Unlimited),
                    ..FieldPropertiesPatch::default()
                },
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::MoveField {
                field: FieldId(10),
                rect: Rect {
                    x0: 80.0,
                    y0: 110.0,
                    x1: 260.0,
                    y1: 136.0,
                },
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::DeleteField { field: FieldId(10) },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::SetTabOrder {
                page: 0,
                fields: vec![FieldId(10), FieldId(11)],
            },
        },
        WorkerRequest::Edit {
            request,
            doc,
            edit: WorkerEdit::AddFields {
                page: 0,
                fields: vec![NewField {
                    field_kind: NewFieldKind::Text,
                    rect: Rect {
                        x0: 72.0,
                        y0: 100.0,
                        x1: 240.0,
                        y1: 124.0,
                    },
                    properties: NewFieldProperties {
                        name: Some("Name".to_owned()),
                        ..NewFieldProperties::default()
                    },
                }],
            },
        },
        WorkerRequest::Shutdown,
    ];

    let mut written = 0;
    for (index, response) in responses.iter().enumerate() {
        std::fs::write(dir.join(format!("response-{index}")), encode(response)?)?;
        written += 1;
    }
    for (index, request) in requests.iter().enumerate() {
        std::fs::write(dir.join(format!("request-{index}")), encode(request)?)?;
        written += 1;
    }
    println!("wrote {written} seeds to {}", dir.display());
    Ok(())
}
