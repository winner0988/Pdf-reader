//! Form scripts (B3-07, #238, ADR 0021): nothing runs before the user agreed, only the keystroke,
//! format, validate and calculate scripts of form fields run after that, and what they do reaches
//! the document only as field values.
#![cfg(windows)]

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{build_pdf, without_trailer_id};
use ipc_contract::form_scripts::{
    BlockedScriptAction, ChangedField, FormScriptResult, FoundFormScripts, WorkerFieldEvent,
};
use ipc_contract::limits::{
    MAX_CHANGED_FIELDS, MAX_CHANGED_FIELDS_BYTES, MAX_FIELD_VALUE_BYTES, MAX_FORM_SCRIPT_BYTES,
};
use ipc_contract::types::{DocumentId, FieldId, FormField, Rotation};
use ipc_contract::validate::Validate;
use ipc_contract::worker::{WorkerEdit, WorkerErrorCode, WorkerRequest, WorkerResponse};
use pdf_worker::engine::{EngineError, FormScriptSession, PdfDocument};
use worker_host::{HostConfig, HostError, WorkerHost};

fn corpus_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn open(bytes: &[u8]) -> PdfDocument {
    PdfDocument::from_bytes(bytes).expect("open")
}

fn open_corpus(name: &str) -> PdfDocument {
    open(&std::fs::read(corpus_file(name)).expect(name))
}

/// The document as saved, without the identifier that differs each time.
fn saved(doc: &PdfDocument) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save(&mut out).expect("save");
    match without_trailer_id(&out) {
        Ok(stripped) => stripped,
        Err(error) if error.contains("no /ID") => out,
        Err(error) => panic!("{error}"),
    }
}

/// A script as a PDF string.
fn pdf_string(script: &str) -> String {
    let escaped = script
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)");
    format!("({escaped})")
}

fn action(event: &str, script: &str) -> String {
    format!("/{event} << /S /JavaScript /JS {} >>", pdf_string(script))
}

/// Number of the first widget of [`form`]; the others follow it.
const FIRST: u32 = 5;

/// One page with a widget for each of `fields` (dictionary entries), and the form's calculation
/// order. `catalog`: more entries of the catalog; `page`: of the page.
fn form_objects(fields: &[String], order: &[u32], catalog: &str, page: &str) -> Vec<String> {
    let numbers = |numbers: &mut dyn Iterator<Item = u32>| {
        numbers
            .map(|number| format!("{number} 0 R"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let count = u32::try_from(fields.len()).unwrap();
    let all = numbers(&mut (FIRST..FIRST + count));
    let mut objects = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R {catalog} /AcroForm << /Fields [{all}] /CO [{}] \
             /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 4 0 R >> >> >> >>",
            numbers(&mut order.iter().copied())
        ),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{all}] {page} >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    for entries in fields {
        objects.push(format!(
            "<< /Type /Annot /Subtype /Widget /Rect [72 600 272 624] /F 4 /P 3 0 R {entries} >>"
        ));
    }
    objects
}

fn form_with(fields: &[String], order: &[u32], catalog: &str, page: &str) -> Vec<u8> {
    build_pdf(&form_objects(fields, order, catalog, page))
}

fn form(fields: &[String], order: &[u32]) -> Vec<u8> {
    form_with(fields, order, "", "")
}

fn text(name: &str, more: &str) -> String {
    format!("/FT /Tx /T ({name}) {more}")
}

fn enabled(doc: &PdfDocument) -> FormScriptSession {
    let mut session = doc.prepare_form_scripts().expect("prepare");
    let result = session.enable(doc).expect("enable");
    assert!(result.accepted && result.changed_fields.is_empty());
    session
}

/// As [`enabled`], for a form that calculates: what enabling gives goes into the document.
fn enabled_and_calculated(doc: &mut PdfDocument) -> FormScriptSession {
    let mut session = doc.prepare_form_scripts().expect("prepare");
    let result = session.enable(doc).expect("enable");
    result
        .validate()
        .expect("a result the main process accepts");
    assert!(result.accepted);
    doc.set_field_values(&result.changed_fields).expect("set");
    session
}

fn commit(
    session: &mut FormScriptSession,
    doc: &PdfDocument,
    field: u32,
    value: &str,
) -> FormScriptResult {
    let result = session
        .run(
            doc,
            0,
            FieldId(field),
            &WorkerFieldEvent::Commit {
                value: value.to_owned(),
            },
        )
        .expect("commit");
    result
        .validate()
        .expect("a result the main process accepts");
    result
}

fn typed(
    session: &mut FormScriptSession,
    doc: &PdfDocument,
    field: u32,
    value: &str,
    change: &str,
) -> FormScriptResult {
    let at = u32::try_from(value.encode_utf16().count()).unwrap();
    let result = session
        .run(
            doc,
            0,
            FieldId(field),
            &WorkerFieldEvent::Keystroke {
                value: value.to_owned(),
                change: change.to_owned(),
                sel_start: at,
                sel_end: at,
            },
        )
        .expect("keystroke");
    result
        .validate()
        .expect("a result the main process accepts");
    result
}

fn change(field: u32, value: &str, shown: Option<&str>) -> ChangedField {
    ChangedField {
        page: 0,
        field: FieldId(field),
        value: value.to_owned(),
        shown: shown.map(str::to_owned),
    }
}

fn field(doc: &PdfDocument, id: u32) -> FormField {
    doc.page_fields(0)
        .expect("fields")
        .into_iter()
        .find(|field| field.id == FieldId(id))
        .expect("the field")
}

/// The ids of the first number, the second and the total of a calculation form of the corpus.
fn calculation_fields(doc: &PdfDocument) -> [u32; 3] {
    let ids: Vec<u32> = doc
        .page_fields(0)
        .unwrap()
        .iter()
        .map(|field| field.id.0)
        .collect();
    ids.try_into().expect("three fields")
}

/// The words in the appearance stream of field `id` of a saved document.
fn drawn(doc: &PdfDocument, id: u32) -> String {
    let mut bytes = Vec::new();
    doc.save(&mut bytes).unwrap();
    let copy = mupdf::pdf::PdfDocument::from_bytes(&bytes).unwrap();
    let widget = copy.new_indirect(i32::try_from(id).unwrap(), 0).unwrap();
    let stream = widget
        .get_dict("AP")
        .unwrap()
        .expect("an appearance")
        .get_dict("N")
        .unwrap()
        .expect("a normal one")
        .read_stream()
        .unwrap();
    String::from_utf8_lossy(&stream).into_owned()
}

#[test]
fn finds_the_scripts_without_running_them() {
    let doc = open_corpus("benign/form-calculation.pdf");
    let [first, second, total] = calculation_fields(&doc);
    assert_eq!(
        doc.form_scripts().unwrap(),
        FoundFormScripts {
            fields: vec![FieldId(first), FieldId(second), FieldId(total)],
            calculates: true,
            too_large: false,
        }
    );
    // The fields the user types in have no script of their own; the form calculates all the same.
    let doc = open_corpus("benign/form-calculation-total-only.pdf");
    let [_, _, total] = calculation_fields(&doc);
    assert_eq!(
        doc.form_scripts().unwrap(),
        FoundFormScripts {
            fields: vec![FieldId(total)],
            calculates: true,
            too_large: false,
        }
    );
    for name in [
        "benign/form-fields.pdf",
        "benign/single-page.pdf",
        "malicious/submitform.pdf",
        "malicious/importdata.pdf",
        "malicious/js-document-level.pdf",
        "malicious/openaction-js.pdf",
        "malicious/page-aa.pdf",
    ] {
        assert_eq!(
            open_corpus(name).form_scripts().unwrap(),
            FoundFormScripts::default(),
            "{name}"
        );
    }
}

#[test]
fn scripts_of_other_events_are_not_offered() {
    let other = ["E", "X", "D", "U", "Fo", "Bl", "PO", "PC", "PV", "PI"]
        .map(|event| action(event, "app.alert(1)"))
        .join(" ");
    let doc = open(&form(
        &[
            text("other", &format!("/AA << {other} >>")),
            format!(
                "/FT /Btn /T (box) /A << /S /JavaScript /JS {} >>",
                pdf_string("app.alert(1)")
            ),
        ],
        &[FIRST],
    ));
    assert!(
        field(&doc, FIRST).has_script,
        "has_script keeps its meaning"
    );
    assert_eq!(doc.form_scripts().unwrap(), FoundFormScripts::default());
}

/// MuPDF calculates only the fields listed in `/CO` (ADR 0045).
#[test]
fn a_calculation_outside_the_calculation_order_does_not_count() {
    let calculated = |name: &str| {
        text(
            name,
            &format!("/AA << {} >>", action("C", "event.value = 'ran';")),
        )
    };
    let fields = [calculated("listed"), calculated("not"), text("typed", "")];
    let doc = open(&form(&fields, &[]));
    assert_eq!(doc.form_scripts().unwrap(), FoundFormScripts::default());
    // Listed, but without a script; and a field that is not there.
    let doc = open(&form(&fields, &[FIRST + 2, 99]));
    assert_eq!(doc.form_scripts().unwrap(), FoundFormScripts::default());

    let doc = open(&form(&fields, &[FIRST, FIRST]));
    assert_eq!(
        doc.form_scripts().unwrap(),
        FoundFormScripts {
            fields: vec![FieldId(FIRST)],
            calculates: true,
            too_large: false,
        }
    );
    let mut session = doc.prepare_form_scripts().unwrap();
    let result = session.enable(&doc).unwrap();
    assert_eq!(result.changed_fields, [change(FIRST, "ran", None)]);
    let result = commit(&mut session, &doc, FIRST + 2, "1");
    assert!(
        result
            .changed_fields
            .iter()
            .all(|change| change.field != FieldId(FIRST + 1))
    );
}

/// What was filled in before scripts were enabled reaches the total (ADR 0045).
#[test]
fn enabling_calculates_what_is_already_there() {
    let mut doc = open_corpus("benign/form-calculation-total-only.pdf");
    let [first, second, total] = calculation_fields(&doc);
    doc.set_field_value(0, FieldId(first), "2").unwrap();
    doc.set_field_value(0, FieldId(second), "3.5").unwrap();
    assert_eq!(field(&doc, total).value, "");
    let mut session = doc.prepare_form_scripts().unwrap();
    let result = session.enable(&doc).unwrap();
    assert_eq!(result.changed_fields, [change(total, "5.5", Some("5.50"))]);
}

#[test]
fn a_calculation_gives_the_total_and_what_fields_show() {
    for name in [
        "benign/form-calculation.pdf",
        "benign/form-calculation-total-only.pdf",
    ] {
        let mut doc = open_corpus(name);
        let [first, second, total] = calculation_fields(&doc);
        let mut session = enabled_and_calculated(&mut doc);
        assert_eq!(field(&doc, total).value, "0");
        let formats = name.ends_with("form-calculation.pdf");
        let shown = |text: &'static str| formats.then_some(text);

        let result = commit(&mut session, &doc, first, "12.5");
        assert!(result.accepted, "{name}");
        assert_eq!(
            result.changed_fields,
            [
                change(first, "12.5", shown("12.50")),
                change(total, "12.5", Some("12.50")),
            ],
            "{name}"
        );
        // Only an edit puts them into the document.
        assert_eq!(field(&doc, total).value, "0");
        doc.set_field_values(&result.changed_fields).unwrap();

        let result = commit(&mut session, &doc, second, "30");
        assert_eq!(
            result.changed_fields,
            [
                change(second, "30", shown("30.00")),
                change(total, "42.5", Some("42.50")),
            ],
            "{name}"
        );
        doc.set_field_values(&result.changed_fields).unwrap();
        let listed = field(&doc, total);
        assert_eq!(listed.value, "42.5");
        assert_eq!(listed.shown.as_deref(), Some("42.50"));
        assert!(listed.read_only);
        assert!(drawn(&doc, total).contains("42.50"), "{name}");
        assert_eq!(drawn(&doc, second).contains("30.00"), formats, "{name}");

        // The value stays the number; a plain edit afterwards shows that.
        doc.set_field_value(0, FieldId(first), "1").unwrap();
        assert_eq!(field(&doc, first).shown, None);
        assert!(!drawn(&doc, first).contains("12.5"));
        // Nothing new: nothing to change.
        let again = commit(&mut session, &doc, second, "30");
        assert_eq!(again.changed_fields, [change(total, "31", Some("31.00"))]);
    }
}

#[test]
fn a_refused_value_changes_nothing() {
    let mut doc = open_corpus("benign/form-calculation.pdf");
    let [first, _, _] = calculation_fields(&doc);
    let mut session = enabled_and_calculated(&mut doc);
    let before = saved(&doc);
    // AFNumber_Keystroke refuses letters, typed or as a whole value.
    for result in [
        typed(&mut session, &doc, first, "12", "x"),
        commit(&mut session, &doc, first, "twelve"),
    ] {
        assert!(!result.accepted);
        assert!(result.changed_fields.is_empty() && result.keystroke.is_none());
    }
    let good = typed(&mut session, &doc, first, "12", "3");
    assert!(good.accepted && good.changed_fields.is_empty());
    let keystroke = good.keystroke.expect("what to type");
    assert_eq!(
        (keystroke.value.as_str(), keystroke.change.as_str()),
        ("12", "3")
    );
    assert_eq!((keystroke.sel_start, keystroke.sel_end), (2, 2));
    assert_eq!(saved(&doc), before);

    // Refused by the validate script, after it wrote to another field.
    let doc = open(&form(
        &[
            text(
                "checked",
                &format!(
                    "/AA << {} >>",
                    action(
                        "V",
                        "getField('other').value = 'ran'; event.rc = event.value < 10;"
                    )
                ),
            ),
            text("other", "/V (before)"),
        ],
        &[],
    ));
    let before = saved(&doc);
    let mut session = enabled(&doc);
    let refused = commit(&mut session, &doc, FIRST, "11");
    assert!(!refused.accepted && refused.changed_fields.is_empty());
    assert_eq!(saved(&doc), before);
    // And the copy is back to the document's values before the next event.
    let accepted = commit(&mut session, &doc, FIRST + 1, "after");
    assert_eq!(accepted.changed_fields, [change(FIRST + 1, "after", None)]);
}

/// Every script that ADR 0021 never runs would leave its name in a field.
#[test]
fn only_the_four_events_of_fields_run() {
    let leaves = |mark: &str| format!("getField('log').value += ' {mark}';");
    let refused_events = ["E", "X", "D", "U", "Fo", "Bl", "PO", "PC", "PV", "PI"];
    let events = refused_events
        .into_iter()
        .chain(["K", "F", "V", "C"])
        .map(|event| action(event, &leaves(event)))
        .collect::<String>();
    let script = |mark: &str| format!("<< /S /JavaScript /JS {} >>", pdf_string(&leaves(mark)));
    let bytes = form_with(
        &[
            text("log", "/V (log)"),
            text("field", &format!("/AA << {events} >>")),
            format!("/FT /Btn /Ff 65536 /T (button) /A {}", script("A")),
        ],
        &[FIRST + 1],
        &format!(
            "/OpenAction {} /AA << {} >>",
            script("OpenAction"),
            ["WC", "WS", "DS", "WP", "DP"]
                .map(|event| action(event, &leaves(event)))
                .join(" ")
        ),
        &format!(
            "/AA << {} {} >>",
            action("O", &leaves("O")),
            action("C", &leaves("PageC"))
        ),
    );
    let mut doc = open(&bytes);
    let log = |doc: &PdfDocument| field(doc, FIRST).value;

    // Before the user agreed: nothing at all, whatever is done with the document.
    let original = saved(&doc);
    doc.page_fields(0).unwrap();
    doc.render(0, 1.0, 0).unwrap();
    doc.form_scripts().unwrap();
    let mut session = doc.prepare_form_scripts().unwrap();
    assert!(!session.enabled());
    assert!(matches!(
        session.run(
            &doc,
            0,
            FieldId(FIRST + 1),
            &WorkerFieldEvent::Commit { value: "1".into() }
        ),
        Err(EngineError::InvalidEdit(_))
    ));
    assert_eq!(saved(&doc), original);
    doc.set_field_value(0, FieldId(FIRST + 1), "0").unwrap();
    doc.render(0, 1.0, 0).unwrap();
    assert_eq!(log(&doc), "log");

    // Enabling runs only the calculation (ADR 0045).
    let started = session.enable(&doc).unwrap();
    let written = &started
        .changed_fields
        .iter()
        .find(|change| change.field == FieldId(FIRST))
        .expect("the log")
        .value;
    assert!(
        written.split(' ').skip(1).all(|event| event == "C"),
        "{written}"
    );
    let result = commit(&mut session, &doc, FIRST + 1, "1");
    let written = &result
        .changed_fields
        .iter()
        .find(|change| change.field == FieldId(FIRST))
        .expect("the log")
        .value;
    let ran: Vec<&str> = written.split(' ').skip(1).collect();
    for event in ["K", "V", "C"] {
        assert!(ran.contains(&event), "{written}");
    }
    // The format script runs too, last, when the values are already taken.
    assert!(
        ran.iter().all(|event| ["K", "V", "C", "F"].contains(event)),
        "{written}"
    );

    // The document itself never has scripts: drawing and saving it run none.
    doc.set_field_values(&result.changed_fields).unwrap();
    let kept = log(&doc);
    doc.render(0, 1.0, 0).unwrap();
    saved(&doc);
    assert_eq!(log(&doc), kept);
}

#[test]
fn the_documents_own_scripts_run_when_enabled_and_not_before() {
    let own = |script: &str| {
        format!(
            "/Names << /JavaScript << /Names [(own) << /S /JavaScript /JS {} >>] >> >>",
            pdf_string(script)
        )
    };
    let uses_it = text(
        "field",
        &format!(
            "/AA << {} >>",
            action("V", "event.value = twice(event.value);")
        ),
    );
    let mut doc = open(&form_with(
        &[uses_it.clone(), text("date", "/V (none)")],
        &[],
        &own(
            "function twice(n) { return n * 2; } getField('date').value = 'today'; app.alert('hi');",
        ),
        "",
    ));
    let before = saved(&doc);
    doc.render(0, 1.0, 0).unwrap();
    let mut session = doc.prepare_form_scripts().unwrap();
    assert_eq!(field(&doc, FIRST + 1).value, "none");
    let result = session.enable(&doc).unwrap();
    assert_eq!(result.changed_fields, [change(FIRST + 1, "today", None)]);
    assert_eq!(result.blocked_actions, [BlockedScriptAction::Alert]);
    // Returned, not written: the main process makes the edit.
    assert_eq!(saved(&doc), before);
    doc.set_field_values(&result.changed_fields).unwrap();
    let result = commit(&mut session, &doc, FIRST, "21");
    assert_eq!(result.changed_fields, [change(FIRST, "42", None)]);
    assert!(result.blocked_actions.is_empty());

    // One that fails halfway: what it did before stays its own; the document is untouched, and
    // the next event starts from the document's values.
    let doc = open(&form_with(
        &[uses_it, text("date", "/V (none)")],
        &[],
        &own("function twice(n) { return n * 2; } throw new Error('no');"),
        "",
    ));
    let before = saved(&doc);
    let mut session = doc.prepare_form_scripts().unwrap();
    let result = session.enable(&doc).unwrap();
    assert!(result.changed_fields.is_empty());
    assert_eq!(saved(&doc), before);
}

#[test]
fn a_script_that_fails_or_asks_for_more_changes_only_fields() {
    let asks = "app.alert('x'); app.alert('y'); this.print(); app.launchURL('https://a.invalid/');\
                this.mailDoc(false); app.execMenuItem('Quit');";
    let doc = open(&form(
        &[
            text("asks", &format!("/AA << {} >>", action("K", asks))),
            text(
                "fails",
                &format!(
                    "/AA << {} >>",
                    action("V", "getField('asks').value = 'half'; nothing.there();")
                ),
            ),
            // More than MuPDF's limit of steps: it ends the script, and the event goes on.
            text(
                "loops",
                &format!("/AA << {} >>", action("V", "while (true) {}")),
            ),
            // Scripts that start each other.
            text(
                "calls",
                &format!(
                    "/AA << {} >>",
                    action(
                        "C",
                        "getField('calls').value = event.value + 'x'; calculateNow();"
                    )
                ),
            ),
        ],
        &[],
    ));
    let before = saved(&doc);
    let mut session = enabled(&doc);
    let result = typed(&mut session, &doc, FIRST, "a", "b");
    assert_eq!(
        result.blocked_actions,
        [
            BlockedScriptAction::Alert,
            BlockedScriptAction::Print,
            BlockedScriptAction::LaunchUrl,
            BlockedScriptAction::MailDocument,
            BlockedScriptAction::MenuCommand,
        ]
    );
    // As in Acrobat, a script that fails refuses nothing.
    let result = commit(&mut session, &doc, FIRST + 1, "1");
    assert!(result.accepted);
    assert!(
        result
            .changed_fields
            .contains(&change(FIRST + 1, "1", None))
    );
    let result = commit(&mut session, &doc, FIRST + 2, "1");
    assert_eq!(result.changed_fields, [change(FIRST + 2, "1", None)]);
    assert_eq!(saved(&doc), before);
}

#[test]
fn scripts_that_start_each_other_end() {
    let doc = open(&form(
        &[
            text("typed", ""),
            text(
                "calls",
                &format!(
                    "/AA << {} {} >>",
                    action(
                        "C",
                        "getField('calls').value = event.value + 'x'; calculateNow();"
                    ),
                    action("V", "getField('calls').value = event.value + 'y';")
                ),
            ),
        ],
        &[FIRST + 1],
    ));
    let mut session = doc.prepare_form_scripts().unwrap();
    session.enable(&doc).unwrap();
    let result = commit(&mut session, &doc, FIRST, "1");
    assert!(result.changed_fields.contains(&change(FIRST, "1", None)));
}

#[test]
fn changes_over_the_limits_change_nothing() {
    let writes = |script: &str| text("typed", &format!("/AA << {} >>", action("V", script)));
    let count = MAX_CHANGED_FIELDS;
    let many = |count: u32| {
        let mut fields = vec![writes(
            "for (var i = 0; i < numbers; i++) getField('f' + i).value = 'x';"
                .replace("numbers", &count.to_string())
                .as_str(),
        )];
        fields.extend((0..count).map(|index| text(&format!("f{index}"), "")));
        form(&fields, &[])
    };
    // With the field the user filled in, one too many.
    let doc = open(&many(count));
    let before = saved(&doc);
    let mut session = enabled(&doc);
    let result = commit(&mut session, &doc, FIRST, "1");
    assert!(result.too_many_changes && result.changed_fields.is_empty());
    assert_eq!(saved(&doc), before);
    let doc = open(&many(count - 1));
    let mut session = enabled(&doc);
    let result = commit(&mut session, &doc, FIRST, "1");
    assert!(!result.too_many_changes);
    assert_eq!(result.changed_fields.len(), count as usize);

    // Few fields, too much text.
    let fields = MAX_CHANGED_FIELDS_BYTES / MAX_FIELD_VALUE_BYTES + 1;
    let script = format!(
        "var s = 'x'; while (s.length < {MAX_FIELD_VALUE_BYTES}) s += s;\
         for (var i = 0; i < {fields}; i++) getField('f' + i).value = s;"
    );
    let mut all = vec![writes(&script)];
    all.extend((0..fields).map(|index| text(&format!("f{index}"), "")));
    let doc = open(&form(&all, &[]));
    let mut session = enabled(&doc);
    let result = commit(&mut session, &doc, FIRST, "1");
    assert!(result.too_many_changes && result.changed_fields.is_empty());
}

#[test]
fn what_scripts_write_is_cleaned_and_cut() {
    let doc = open(&form(
        &[
            text(
                "typed",
                &format!(
                    "/AA << {} {} >>",
                    action(
                        "V",
                        "var long = '\\u6f22'; while (long.length < 20000) long += long;\
                         getField('long').value = long;\
                         getField('marks').value = 'a\\u202eb\\nc\\u0007d';"
                    ),
                    action(
                        "F",
                        "event.value = '\\u202e' + event.value + '\\n\\u200b!';"
                    )
                ),
            ),
            text("long", ""),
            text("marks", ""),
        ],
        &[],
    ));
    let mut session = enabled(&doc);
    let result = commit(&mut session, &doc, FIRST, "1");
    let value = |id: u32| {
        result
            .changed_fields
            .iter()
            .find(|change| change.field == FieldId(id))
            .unwrap()
            .clone()
    };
    assert_eq!(value(FIRST), change(FIRST, "1", Some("1 !")));
    let long = value(FIRST + 1).value;
    assert!(long.len() <= MAX_FIELD_VALUE_BYTES as usize && long.len() > 16_000);
    assert_eq!(value(FIRST + 2).value, "ab cd");
}

#[test]
fn buttons_lists_and_password_fields_take_only_what_they_can_have() {
    let states = "/AP << /N << /Yes 11 0 R /Off 11 0 R >> >> /AS /Off /V /Off";
    let set = |name: &str, value: &str| format!("getField('{name}').value = '{value}';");
    let script = [
        set("box", "Yes"),
        set("list", "b"),
        set("choice", "nothing like it"),
        set("free", "nothing like it"),
        set("secret", "x"),
    ]
    .concat();
    let mut objects = form_objects(
        &[
            text("typed", &format!("/AA << {} >>", action("V", &script))),
            format!("/FT /Btn /T (box) {states}"),
            "/FT /Ch /T (list) /Opt [(a) (b)] /V (a)".into(),
            "/FT /Ch /Ff 131072 /T (choice) /Opt [(a) (b)] /V (a)".into(),
            "/FT /Ch /Ff 393216 /T (free) /Opt [(a) (b)] /V (a)".into(),
            text("secret", "/Ff 8192"),
        ],
        &[],
        "",
        "",
    );
    objects.push(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 18 18] /Length 0 >>\nstream\n\nendstream"
            .into(),
    );
    let mut doc = open(&build_pdf(&objects));
    let mut session = enabled(&doc);
    let result = commit(&mut session, &doc, FIRST, "1");
    assert_eq!(
        result.changed_fields,
        [
            change(FIRST, "1", None),
            change(FIRST + 1, "Yes", None),
            change(FIRST + 2, "b", None),
            change(FIRST + 4, "nothing like it", None),
        ]
    );
    doc.set_field_values(&result.changed_fields).unwrap();
    assert_eq!(field(&doc, FIRST + 1).value, "Yes");
    assert_eq!(field(&doc, FIRST + 2).value, "b");

    // The user's own value is checked as ever.
    for (id, value) in [(FIRST + 1, "Maybe"), (FIRST + 3, "c"), (FIRST + 5, "x")] {
        assert!(matches!(
            session.run(
                &doc,
                0,
                FieldId(id),
                &WorkerFieldEvent::Commit {
                    value: value.into()
                }
            ),
            Err(EngineError::InvalidEdit(_))
        ));
    }
}

/// A field with a widget on each of two pages: both show what the format script says.
#[test]
fn every_widget_of_a_field_is_drawn_again() {
    let page = |annotation: u32| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{annotation} 0 R] >>"
        )
    };
    let widget = "<< /Type /Annot /Subtype /Widget /Rect [72 600 272 624] /F 4 /Parent 6 0 R >>";
    let mut doc = open(&build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] /DA (/Helv 11 Tf 0 g) \
         /DR << /Font << /Helv 5 0 R >> >> >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        page(7),
        page(8),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!(
            "<< /FT /Tx /T (sum) /Kids [7 0 R 8 0 R] /AA << {} >> >>",
            action("F", "event.value = event.value + ' km';")
        ),
        widget.into(),
        widget.into(),
    ]));
    let mut session = enabled(&doc);
    let result = commit(&mut session, &doc, 7, "5");
    let both = [
        change(7, "5", Some("5 km")),
        ChangedField {
            page: 1,
            ..change(8, "5", Some("5 km"))
        },
    ];
    assert_eq!(result.changed_fields, both);
    doc.set_field_values(&both).unwrap();
    for page in 0..2 {
        let listed = doc.page_fields(page).unwrap();
        assert_eq!(listed[0].value, "5");
        assert_eq!(listed[0].shown.as_deref(), Some("5 km"));
    }
    // An edit that makes MuPDF look through the pages again leaves them as they are.
    doc.add_note(0, ipc_contract::types::Point { x: 10.0, y: 10.0 }, "note")
        .unwrap();
    doc.render(1, 1.0, 0).unwrap();
    for id in [7, 8] {
        assert!(drawn(&doc, id).contains("5 km"), "widget {id}");
    }
}

#[test]
fn set_field_values_is_all_or_nothing() {
    let mut doc = open(&form(
        &[
            text("a", "/V (a)"),
            text("locked", "/Ff 1 /V (b)"),
            text("secret", "/Ff 8192"),
        ],
        &[],
    ));
    let before = saved(&doc);
    for bad in [
        change(FIRST + 2, "x", None),
        change(99, "x", None),
        change(FIRST + 1, "two\nlines", None),
        ChangedField {
            page: 9,
            ..change(FIRST + 1, "x", None)
        },
    ] {
        assert!(
            doc.set_field_values(&[change(FIRST, "new", None), bad])
                .is_err()
        );
        assert_eq!(saved(&doc), before);
    }
    doc.set_field_values(&[change(FIRST, "new", None), change(FIRST + 1, "total", None)])
        .unwrap();
    assert_eq!(field(&doc, FIRST + 1).value, "total");
}

#[test]
fn scripts_over_the_limits_are_never_enabled() {
    let refused = |bytes: &[u8]| {
        let doc = open(bytes);
        assert_eq!(
            doc.form_scripts().unwrap(),
            FoundFormScripts {
                too_large: true,
                ..FoundFormScripts::default()
            }
        );
        assert!(matches!(
            doc.prepare_form_scripts(),
            Err(EngineError::TooComplex)
        ));
    };
    let limit = MAX_FORM_SCRIPT_BYTES as usize;
    let half = format!("/AA << {} >>", action("V", &"/".repeat(limit / 2)));
    // Together exactly at the limit, then one byte over.
    let at = [text("a", &half), text("b", &half)];
    assert!(!open(&form(&at, &[])).form_scripts().unwrap().too_large);
    let over = text("c", &format!("/AA << {} >>", action("K", "1")));
    refused(&form(&[at[0].clone(), at[1].clone(), over], &[]));
    // The document's own scripts count too, once there is a field script.
    let own = format!(
        "/Names << /JavaScript << /Names [(own) << /JS {} >>] >> >>",
        pdf_string(&"/".repeat(limit))
    );
    let small = text("a", &format!("/AA << {} >>", action("V", "1")));
    refused(&form_with(&[small], &[], &own, ""));

    // A form that is too large to look through, though it names one field again and again.
    let mut objects = String::from_utf8(form(
        &[text("a", &format!("/AA << {} >>", action("V", "1")))],
        &[],
    ))
    .unwrap();
    objects = objects.replacen(
        "/Fields [5 0 R]",
        &format!("/Fields [{}]", "5 0 R ".repeat(50_001)),
        1,
    );
    refused(objects.as_bytes());
}

/// A script stream of `len` spaces, about a thousandth of that in the file: one Flate block with
/// a space and then "the same again, 258 times" as often as it takes.
fn packed_script(len: usize) -> String {
    assert_eq!(len % 258, 1);
    let mut bits: Vec<bool> = Vec::new();
    // Codes of RFC 1951, 3.2.6, highest bit first: the space, length 258, distance 1.
    let mut put = |code: u32, count: u32| {
        bits.extend((0..count).rev().map(|bit| code >> bit & 1 == 1));
    };
    // The last block, with the fixed codes.
    put(0b110, 3);
    put(0x30 + u32::from(b' '), 8);
    for _ in 0..len / 258 {
        put(0b1100_0101, 8);
        put(0, 5);
    }
    put(0, 7);
    let mut packed = vec![0x78, 0x01];
    packed.extend(bits.chunks(8).map(|bits| {
        bits.iter()
            .enumerate()
            .fold(0u8, |byte, (at, &bit)| byte | u8::from(bit) << at)
    }));
    let sum = u32::try_from(1 + 32 * len % 65_521).unwrap();
    let sums = (0..len).fold(0, |sums, at| (sums + 1 + 32 * (at + 1)) % 65_521);
    packed.extend((u32::try_from(sums).unwrap() << 16 | sum).to_be_bytes());
    let packed: String = packed.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "<< /Filter [/ASCIIHexDecode /FlateDecode] /Length {} >>\nstream\n{packed}>\nendstream",
        packed.len() + 1
    )
}

/// Fields that each have a script stream of their own, `len` bytes long once decoded.
fn form_with_streams(count: u32, len: usize) -> Vec<u8> {
    let fields: Vec<String> = (0..count)
        .map(|index| {
            let stream = FIRST + count + index;
            text(
                &format!("f{index}"),
                &format!("/AA << /V << /S /JavaScript /JS {stream} 0 R >> >>"),
            )
        })
        .collect();
    let mut objects = form_objects(&fields, &[], "", "");
    objects.extend((0..count).map(|_| packed_script(len)));
    build_pdf(&objects)
}

/// The limit counts what the scripts are once decoded, one alone or many together.
#[test]
fn packed_script_streams_count_as_what_they_decode_to() {
    let limit = MAX_FORM_SCRIPT_BYTES as usize;
    // The longest script under the limit that can be packed like this.
    let longest = (limit - 1) / 258 * 258 + 1;
    let quarter = (limit / 4 - 1) / 258 * 258 + 1;
    // What the scan is about: they do decode to that.
    let doc = mupdf::pdf::PdfDocument::from_bytes(&form_with_streams(1, longest)).unwrap();
    let stream = doc.new_indirect(6, 0).unwrap();
    assert_eq!(stream.read_stream().unwrap(), vec![b' '; longest]);
    let too_large = |bytes: &[u8]| {
        assert!(bytes.len() < limit / 4, "small in the file");
        let doc = open(bytes);
        let found = doc.form_scripts().unwrap();
        assert_eq!(found.fields.is_empty(), found.too_large);
        assert_eq!(
            matches!(doc.prepare_form_scripts(), Err(EngineError::TooComplex)),
            found.too_large
        );
        found.too_large
    };
    // One stream under the limit, just over it, and far over it.
    assert!(!too_large(&form_with_streams(1, longest)));
    assert!(too_large(&form_with_streams(1, longest + 258)));
    assert!(too_large(&form_with_streams(
        1,
        16 * 258 * (limit / 258) + 1
    )));
    // Each well under it, together under it and over it.
    assert!(!too_large(&form_with_streams(4, quarter)));
    assert!(too_large(&form_with_streams(5, quarter)));
}

/// Scripts for typing and showing, none that is calculated: the page asks only for that field
/// (ADR 0045), not for every field of the form.
#[test]
fn a_form_with_only_keystroke_and_format_scripts_does_not_calculate() {
    let doc = open_corpus("malicious/field-aa.pdf");
    let id = doc.page_fields(0).unwrap()[0].id;
    assert_eq!(
        doc.form_scripts().unwrap(),
        FoundFormScripts {
            fields: vec![id],
            calculates: false,
            too_large: false,
        }
    );
}

#[test]
fn malicious_samples_do_nothing_once_enabled() {
    let doc = open_corpus("malicious/field-aa.pdf");
    let before = saved(&doc);
    let id = doc.page_fields(0).unwrap()[0].id.0;
    let mut session = enabled(&doc);
    let result = typed(&mut session, &doc, id, "10", "0");
    assert!(result.accepted);
    assert_eq!(result.blocked_actions, [BlockedScriptAction::Alert]);
    let result = commit(&mut session, &doc, id, "100");
    assert_eq!(result.changed_fields, [change(id, "100", None)]);
    assert_eq!(result.blocked_actions, [BlockedScriptAction::Alert]);
    assert_eq!(saved(&doc), before);
}

/// JavaScript may only be enabled in the one place that does it in a copy, after the user agreed.
#[test]
fn only_the_script_session_enables_javascript() {
    fn look(folder: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                look(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                let production = source.split("#[cfg(test)]").next().unwrap();
                for line in production.lines() {
                    if ["enable_js(", "calculate_form(", "field_event_"]
                        .iter()
                        .any(|name| line.contains(name))
                    {
                        found.push(path.file_name().unwrap().to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    look(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(!found.is_empty());
    assert!(
        found.iter().all(|file| file == "form_scripts.rs"),
        "{found:?}"
    );
    let source = include_str!("../src/engine/form_scripts.rs");
    assert_eq!(source.matches("enable_js(").count(), 1);
    assert_eq!(source.matches("calculate_form(").count(), 0);
}

// Through the sandboxed worker, as the app does it.

fn host() -> WorkerHost {
    WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    )
}

fn enable(host: &mut WorkerHost, doc: DocumentId) -> Result<FormScriptResult, HostError> {
    let prepared = host.request(|request| WorkerRequest::PrepareFormScripts { request, doc })?;
    assert!(matches!(
        prepared,
        WorkerResponse::FormScriptsPrepared { .. }
    ));
    match host.request_scripts(|request| WorkerRequest::EnableFormScripts { request, doc })? {
        WorkerResponse::FormScriptsRan { result, .. } => Ok(result),
        other => panic!("{other:?}"),
    }
}

fn commit_in(
    host: &mut WorkerHost,
    doc: DocumentId,
    field: u32,
    value: &str,
) -> Result<FormScriptResult, HostError> {
    match host.request_scripts(|request| WorkerRequest::RunFieldEvent {
        request,
        doc,
        page: 0,
        field: FieldId(field),
        event: WorkerFieldEvent::Commit {
            value: value.to_owned(),
        },
    })? {
        WorkerResponse::FormScriptsRan { result, .. } => Ok(result),
        other => panic!("{other:?}"),
    }
}

fn fields_in(host: &mut WorkerHost, doc: DocumentId) -> Vec<FormField> {
    match host
        .request(|request| WorkerRequest::GetPageFields {
            request,
            doc,
            page_index: 0,
        })
        .unwrap()
    {
        WorkerResponse::PageFields { fields, .. } => fields,
        other => panic!("{other:?}"),
    }
}

fn is_refused(result: Result<FormScriptResult, HostError>) -> bool {
    matches!(
        result,
        Err(HostError::Worker(error)) if error.code == WorkerErrorCode::InvalidRequest
    )
}

#[test]
fn a_script_without_end_is_stopped_with_the_worker() {
    let mut host = host();
    let (doc, _) = host
        .open(&corpus_file("malicious/form-script-runaway.pdf"))
        .unwrap();
    let before = fields_in(&mut host, doc);
    let first = before[0].id.0;
    // Opening, listing and drawing it runs nothing.
    host.request(|request| WorkerRequest::Render {
        request,
        doc,
        page_index: 0,
        scale: 1.0,
        rotation: Rotation::None,
    })
    .unwrap();
    // Enabling calculates once (ADR 0045), under the same limit as an event.
    let started = Instant::now();
    let result = enable(&mut host, doc);
    assert!(matches!(result, Err(HostError::Timeout)), "{result:?}");
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(1_900) && took < Duration::from_secs(20),
        "{took:?}"
    );
    // The next document gets a new worker, in which nothing was enabled.
    let (doc, _) = host
        .open(&corpus_file("malicious/form-script-runaway.pdf"))
        .unwrap();
    assert!(is_refused(commit_in(&mut host, doc, first, "1")));
}

#[test]
fn a_changed_document_needs_its_scripts_enabled_again() {
    let mut host = host();
    let (doc, _) = host
        .open(&corpus_file("benign/form-calculation.pdf"))
        .unwrap();
    let first = fields_in(&mut host, doc)[0].id.0;
    assert!(is_refused(commit_in(&mut host, doc, first, "1")));
    enable(&mut host, doc).unwrap();
    let edit = |host: &mut WorkerHost, edit: &WorkerEdit| {
        host.request(|request| WorkerRequest::Edit {
            request,
            doc,
            edit: edit.clone(),
        })
    };
    // Values are brought into the copy; any other change needs a new one.
    let result = commit_in(&mut host, doc, first, "1").unwrap();
    let values = WorkerEdit::SetFieldValues {
        changes: result.changed_fields,
    };
    // Making the copy wrote the document, so it is opened again before it changes (#1017). The
    // copy stays, with what its scripts keep between events.
    assert!(matches!(
        edit(&mut host, &values),
        Err(HostError::Worker(error)) if error.code == WorkerErrorCode::ReopenFirst
    ));
    host.request(|request| WorkerRequest::Reopen {
        request,
        doc,
        edits: Vec::new(),
        password: None,
    })
    .unwrap();
    edit(&mut host, &values).unwrap();
    assert!(commit_in(&mut host, doc, first, "2").unwrap().accepted);
    let turn = WorkerEdit::RotatePages {
        pages: vec![0],
        degrees: 90,
    };
    edit(&mut host, &turn).unwrap();
    assert!(is_refused(commit_in(&mut host, doc, first, "3")));
    enable(&mut host, doc).unwrap();
    assert!(commit_in(&mut host, doc, first, "3").unwrap().accepted);
    host.request(|request| WorkerRequest::Revert {
        request,
        doc,
        edits: Vec::new(),
        password: None,
    })
    .unwrap();
    assert!(is_refused(commit_in(&mut host, doc, first, "4")));
}

#[test]
fn an_encrypted_document_stays_encrypted() {
    // Making the copy writes the document without its encryption: the document keeps it.
    let path = corpus_file("benign/form-calculation.pdf");
    let doc = open(&std::fs::read(path).unwrap());
    let mut encrypted = Vec::new();
    doc.encrypted_copy(
        Some("open"),
        "owner",
        ipc_contract::types::Restrictions::default(),
        &mut encrypted,
    )
    .unwrap();
    let mut doc = PdfDocument::open(&encrypted, Some("open")).unwrap();
    let [first, _, total] = calculation_fields(&doc);
    let mut session = enabled_and_calculated(&mut doc);
    let result = commit(&mut session, &doc, first, "2");
    assert_eq!(result.changed_fields[1].field, FieldId(total));
    let mut out = Vec::new();
    doc.save(&mut out).unwrap();
    assert!(matches!(
        PdfDocument::from_bytes(&out),
        Err(EngineError::Encrypted)
    ));
    assert!(PdfDocument::open(&out, Some("open")).is_ok());
}
