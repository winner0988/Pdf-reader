//! Form scripts (B3-07, #238, ADR 0021): finding the scripts of a document's form fields, and
//! running them once the user agreed.
//!
//! No script ever runs in the open document: its JavaScript stays off, so drawing, editing and
//! saving it cannot start one. A [`FormScriptSession`] has a copy of its own, made when the user
//! agreed, and the only thing taken from it is what values the form fields came to have. The main
//! process puts those into the open document as an ordinary edit ([`PdfDocument::set_field_values`]).
//!
//! In the copy, only the keystroke (`K`), format (`F`), validate (`V`) and calculate (`C`) scripts
//! of fields reached from `/AcroForm /Fields` are started, by the binding's four functions for
//! them, and the document's own scripts once, when scripts are enabled: they define the functions
//! the others use. `/OpenAction`, other `/AA` events and buttons' `/A` have no caller here.
//!
//! A script that does not end is not stopped here: the main process stops the whole worker after
//! `FORM_SCRIPT_TIMEOUT_MILLIS`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ipc_contract::form_scripts::{
    BlockedScriptAction, ChangedField, FormScriptResult, FoundFormScripts, KeystrokeResult,
    WorkerFieldEvent, check_selection,
};
use ipc_contract::limits::{
    MAX_CHANGED_FIELDS, MAX_CHANGED_FIELDS_BYTES, MAX_FIELD_VALUE_BYTES, MAX_FORM_SCRIPT_BYTES,
    MAX_SCRIPT_FIELDS,
};
use ipc_contract::text::clean_field_text;
use ipc_contract::types::{FieldId, FieldKind};
use mupdf::Document;
use mupdf::pdf::{
    KeystrokeEvent, PdfDocEvent, PdfDocument as MuPdfDocument, PdfObject, PdfWriteOptions,
};

use super::forms::{MAX_FIELD_DEPTH, field_head, on_state, raw_options};
use super::{EngineError, PdfDocument, open_error};

/// Most field nodes (fields, groups of fields and widgets) looked through. A form with more has
/// its scripts treated as over the limits.
const MAX_FORM_NODES: usize = 50_000;

/// Most steps up from a field to the fields above it, over the whole form.
const MAX_PARENT_STEPS: usize = 500_000;

/// Most nodes of the name tree with the document's own scripts.
const MAX_NAME_TREE_NODES: usize = 10_000;

/// Most annotations looked through for the pages the widgets are on.
const MAX_PAGE_ANNOTATIONS: usize = 1_000_000;

/// Largest copy a session is made of: with the open document and its file, the worker holds three
/// of them.
pub const MAX_SCRIPT_COPY_BYTES: u64 = 128 * 1024 * 1024;

/// The events of a field that may run: keystroke, format, validate and calculate.
const EVENTS: [&str; 4] = ["K", "F", "V", "C"];
/// Where calculate is in [`EVENTS`].
const CALCULATE: usize = 3;

/// Which of [`EVENTS`] a field has a script for.
type Scripts = [bool; 4];

/// What looking through a form found.
#[derive(Default)]
struct FormScan {
    /// Every field node that is an object of its own, by object number.
    nodes: Vec<i32>,
    /// The widgets among them that the app fills in, with the scripts that apply to them.
    widgets: Vec<(i32, FieldKind, Scripts)>,
    /// Fields with a calculate script, in the form's calculation order, none twice.
    order: Vec<i32>,
    any_script: bool,
    too_large: bool,
}

/// Counts the bytes of scripts, each object once.
#[derive(Default)]
struct ScriptBytes {
    counted: HashSet<i32>,
    total: usize,
}

impl ScriptBytes {
    /// Whether the scripts are still within the limit with `script` (the value of `/JS`).
    fn add(&mut self, script: &PdfObject) -> Result<bool, EngineError> {
        let limit = MAX_FORM_SCRIPT_BYTES as usize;
        if script.is_indirect()? && !self.counted.insert(script.as_indirect()?) {
            return Ok(true);
        }
        let len = if script.is_stream()? {
            decoded_len(script, limit - self.total)?
        } else if script.is_string()? {
            script.as_bytes()?.len()
        } else {
            0
        };
        self.total = self.total.saturating_add(len);
        Ok(self.total <= limit)
    }
}

/// How long `stream` is once decoded; any number over `most` if it is longer than that.
///
/// The binding only decodes a stream whole: MuPDF gives up on one that grows out of proportion,
/// and what is over `most` before it is decoded is not. This is the one place to change when the
/// binding can stop at `most` bytes, which has to be before this is merged (#238).
fn decoded_len(stream: &PdfObject, most: usize) -> Result<usize, EngineError> {
    let raw = stream.read_raw_stream()?.len();
    if raw > most {
        return Ok(raw);
    }
    Ok(stream.read_stream()?.len())
}

/// Looks through the form of `doc`, from `/AcroForm /Fields` down, and up from each field as
/// MuPDF does to find a script. Nothing is run or changed.
fn scan_form(doc: &MuPdfDocument) -> Result<FormScan, EngineError> {
    let mut scan = FormScan::default();
    let catalog = doc.catalog()?;
    let Some(form) = catalog.get_dict("AcroForm")? else {
        return Ok(scan);
    };
    let too_large = |mut scan: FormScan| {
        scan.too_large = true;
        Ok(scan)
    };
    // MuPDF starts calculate scripts from this list only: one of a field that is not in it never
    // runs.
    let mut listed: Vec<i32> = Vec::new();
    if let Some(order) = form.get_dict("CO")?
        && order.is_array()?
    {
        if order.len()? > MAX_FORM_NODES {
            return too_large(scan);
        }
        for field in order.array_iter()?.flatten() {
            if field.is_indirect()? {
                listed.push(field.as_indirect()?);
            }
        }
    }
    let in_order: HashSet<i32> = listed.iter().copied().collect();
    let mut bytes = ScriptBytes::default();
    let mut own: HashMap<i32, Scripts> = HashMap::new();
    let mut parent_steps = 0usize;
    let mut seen: HashSet<i32> = HashSet::new();
    let mut looked_at = 0usize;
    let mut calculated: HashSet<i32> = HashSet::new();
    let mut stack: Vec<(PdfObject, usize)> = Vec::new();
    if let Some(fields) = form.get_dict("Fields")?
        && fields.is_array()?
    {
        if fields.len()? > MAX_FORM_NODES {
            return too_large(scan);
        }
        for field in fields.array_iter()?.flatten() {
            stack.push((field, 0));
        }
        stack.reverse();
    }
    while let Some((node, depth)) = stack.pop() {
        looked_at += 1;
        if looked_at > MAX_FORM_NODES || depth > MAX_FIELD_DEPTH {
            return too_large(scan);
        }
        let number = if node.is_indirect()? {
            node.as_indirect()?
        } else {
            0
        };
        if (number > 0 && !seen.insert(number)) || !node.is_dict()? {
            continue;
        }

        let mut scripts: Scripts = [false; 4];
        let mut is_listed = false;
        let mut above = node.try_clone()?;
        for _ in 0..=MAX_FIELD_DEPTH {
            parent_steps += 1;
            if parent_steps > MAX_PARENT_STEPS {
                return too_large(scan);
            }
            let above_number = if above.is_indirect()? {
                above.as_indirect()?
            } else {
                0
            };
            is_listed |= in_order.contains(&above_number);
            let found = match own.get(&above_number) {
                Some(found) if above_number > 0 => *found,
                _ => {
                    let Some(found) = own_scripts(&above, &mut bytes)? else {
                        return too_large(scan);
                    };
                    if above_number > 0 {
                        own.insert(above_number, found);
                    }
                    found
                }
            };
            for (has, found) in scripts.iter_mut().zip(found) {
                *has |= found;
            }
            match above.get_dict("Parent")? {
                Some(parent) if parent.is_dict()? => above = parent,
                _ => break,
            }
        }
        scan.any_script |= scripts.contains(&true);

        if number > 0 {
            scan.nodes.push(number);
            if scripts[CALCULATE] {
                calculated.insert(number);
            }
            let widget = node
                .get_dict("Subtype")?
                .map(|name| name.as_name())
                .transpose()?
                .is_some_and(|name| name == b"Widget");
            if widget && let Some(kind) = field_kind(&node)? {
                scripts[CALCULATE] &= is_listed;
                scan.widgets.push((number, kind, scripts));
            }
        }
        if let Some(kids) = node.get_dict("Kids")?
            && kids.is_array()?
        {
            if kids.len()?.saturating_add(stack.len()) > MAX_FORM_NODES {
                return too_large(scan);
            }
            let first = stack.len();
            for kid in kids.array_iter()?.flatten() {
                stack.push((kid, depth + 1));
            }
            stack[first..].reverse();
        }
    }

    // The document's own scripts run too, once scripts are enabled.
    if scan.any_script && !document_scripts_fit(&catalog, &mut bytes)? {
        return too_large(scan);
    }

    for number in listed {
        // Removed, so that a field is calculated once however often it is listed.
        if calculated.remove(&number) {
            scan.order.push(number);
        }
    }
    let with_scripts = scan
        .widgets
        .iter()
        .filter(|(_, _, scripts)| scripts.contains(&true))
        .count();
    if with_scripts > MAX_SCRIPT_FIELDS as usize {
        return too_large(scan);
    }
    Ok(scan)
}

/// The scripts in `node`'s own `/AA`; `None` once the scripts are over the limit.
fn own_scripts(node: &PdfObject, bytes: &mut ScriptBytes) -> Result<Option<Scripts>, EngineError> {
    let mut found: Scripts = [false; 4];
    let Some(actions) = node.get_dict("AA")? else {
        return Ok(Some(found));
    };
    if !actions.is_dict()? {
        return Ok(Some(found));
    }
    for (event, has) in EVENTS.into_iter().zip(&mut found) {
        if let Some(action) = actions.get_dict(event)?
            && action.is_dict()?
            && let Some(script) = action.get_dict("JS")?
        {
            *has = true;
            if !bytes.add(&script)? {
                return Ok(None);
            }
        }
    }
    Ok(Some(found))
}

/// Whether the document's own scripts (`/Names /JavaScript`) are within the limits, together with
/// what `bytes` has.
fn document_scripts_fit(catalog: &PdfObject, bytes: &mut ScriptBytes) -> Result<bool, EngineError> {
    let Some(names) = catalog.get_dict("Names")? else {
        return Ok(true);
    };
    let Some(tree) = names.get_dict("JavaScript")? else {
        return Ok(true);
    };
    let mut seen: HashSet<i32> = HashSet::new();
    let mut looked_at = 0usize;
    let mut stack = vec![(tree, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        looked_at += 1;
        if looked_at > MAX_NAME_TREE_NODES || depth > MAX_FIELD_DEPTH {
            return Ok(false);
        }
        if node.is_indirect()? && !seen.insert(node.as_indirect()?) {
            continue;
        }
        if let Some(scripts) = node.get_dict("Names")?
            && scripts.is_array()?
        {
            if scripts.len()? > 2 * MAX_NAME_TREE_NODES {
                return Ok(false);
            }
            for action in scripts.array_iter()?.flatten().skip(1).step_by(2) {
                if action.is_dict()?
                    && let Some(script) = action.get_dict("JS")?
                    && !bytes.add(&script)?
                {
                    return Ok(false);
                }
            }
        }
        if let Some(kids) = node.get_dict("Kids")?
            && kids.is_array()?
        {
            if kids.len()?.saturating_add(stack.len()) > MAX_NAME_TREE_NODES {
                return Ok(false);
            }
            for kid in kids.array_iter()?.flatten() {
                stack.push((kid, depth + 1));
            }
        }
    }
    Ok(true)
}

/// Bits of `/Ff` (ISO 32000-1, tables 221, 226, 228 and 230).
const MULTILINE: i32 = 1 << 12;
const PASSWORD: i32 = 1 << 13;
const RADIO: i32 = 1 << 15;
const PUSH_BUTTON: i32 = 1 << 16;
const COMBO: i32 = 1 << 17;
const EDITABLE: i32 = 1 << 18;

fn field_flags(field: &PdfObject) -> Result<i32, EngineError> {
    Ok(field
        .get_dict_inheritable("Ff")?
        .and_then(|flags| flags.as_int().ok())
        .unwrap_or(0))
}

/// What kind of field `field` is; `None` for one the app does not fill in.
fn field_kind(field: &PdfObject) -> Result<Option<FieldKind>, EngineError> {
    let Some(name) = field.get_dict_inheritable("FT")? else {
        return Ok(None);
    };
    if !name.is_name()? {
        return Ok(None);
    }
    let flags = field_flags(field)?;
    Ok(match name.as_name()?.as_slice() {
        b"Tx" => Some(FieldKind::Text),
        b"Ch" if flags & COMBO != 0 => Some(FieldKind::Combo),
        b"Ch" => Some(FieldKind::List),
        b"Btn" if flags & PUSH_BUTTON != 0 => None,
        b"Btn" if flags & RADIO != 0 => Some(FieldKind::Radio),
        b"Btn" => Some(FieldKind::Checkbox),
        _ => None,
    })
}

/// The value of a field node, as far as it can be put into the copy and read back.
#[derive(Debug, Clone, PartialEq)]
enum NodeValue {
    None,
    Text(String),
    Name(String),
    /// Several chosen options of a list.
    Texts(Vec<String>),
    /// Anything else stays as it is in the copy.
    Other,
}

impl NodeValue {
    fn of(node: &PdfObject) -> Result<Self, EngineError> {
        let Some(value) = node.get_dict("V")? else {
            return Ok(Self::None);
        };
        Ok(if value.is_null()? {
            Self::None
        } else if value.is_string()? {
            Self::Text(value.as_string()?)
        } else if value.is_name()? {
            String::from_utf8(value.as_name()?).map_or(Self::Other, Self::Name)
        } else if value.is_array()? && value.len()? <= MAX_FORM_NODES {
            let mut texts = Vec::new();
            for item in value.array_iter()? {
                match item {
                    Ok(item) if item.is_string()? => texts.push(item.as_string()?),
                    _ => return Ok(Self::Other),
                }
            }
            Self::Texts(texts)
        } else {
            Self::Other
        })
    }

    fn put(&self, doc: &MuPdfDocument, node: &mut PdfObject) -> Result<(), EngineError> {
        let value = match self {
            Self::None => {
                node.dict_delete("V")?;
                return Ok(());
            }
            Self::Text(text) => PdfObject::new_string(text)?,
            Self::Name(name) => PdfObject::new_name(name)?,
            Self::Texts(texts) => {
                let mut array = doc.new_array()?;
                for text in texts {
                    array.array_push(PdfObject::new_string(text)?)?;
                }
                array
            }
            Self::Other => return Ok(()),
        };
        node.dict_put("V", value)?;
        Ok(())
    }

    /// The value as text: a button's state, a field's words.
    fn text(&self) -> Option<&str> {
        match self {
            Self::None => Some(""),
            Self::Text(text) | Self::Name(text) => Some(text),
            Self::Texts(_) | Self::Other => None,
        }
    }
}

/// A widget of the copy that the app fills in, and where it is.
struct ScriptWidget {
    page: u32,
    number: i32,
    /// The field it belongs to: where the value is.
    head: i32,
    kind: FieldKind,
}

/// The copy of a document that its form scripts run in.
pub struct FormScriptSession {
    /// As in `PdfDocument`: no `PdfObject` of it is kept.
    copy: MuPdfDocument,
    /// The field nodes, by object number: the same in the copy as in the document.
    nodes: Vec<i32>,
    /// In the order of the pages and of the annotations on them.
    widgets: Vec<ScriptWidget>,
    order: Vec<i32>,
    /// What scripts asked for since the last event began, in order, none twice.
    blocked: Rc<RefCell<Vec<BlockedScriptAction>>>,
    enabled: bool,
}

/// What a script did instead of leaving the value alone.
enum Checked {
    Refused,
    Value(String),
}

impl PdfDocument {
    /// Which form fields have scripts that could be run (ADR 0021). Runs nothing.
    pub fn form_scripts(&self) -> Result<FoundFormScripts, EngineError> {
        let scan = scan_form(&self.doc)?;
        if scan.too_large {
            return Ok(FoundFormScripts {
                too_large: true,
                ..FoundFormScripts::default()
            });
        }
        Ok(FoundFormScripts {
            fields: scan
                .widgets
                .iter()
                .filter(|(_, _, scripts)| scripts.contains(&true))
                .filter_map(|(number, _, _)| field_id(*number))
                .collect(),
            calculates: !scan.order.is_empty(),
            too_large: false,
        })
    }

    /// Makes the copy the document's form scripts are to run in. Runs nothing. `TooComplex` when
    /// the scripts are over the limits, `OutputTooLarge` when the document is, `Damaged` when the
    /// copy would lack edits, pages or fields (#958).
    pub fn prepare_form_scripts(&self) -> Result<FormScriptSession, EngineError> {
        if !self.permissions().fill_forms {
            return Err(EngineError::NotAllowed("filling in the form"));
        }
        // No garbage collection: the objects keep their numbers, which say what field is which.
        let mut bytes = Vec::new();
        self.before_rewrite()?;
        self.write_open_unencrypted_at_most(
            &mut bytes,
            PdfWriteOptions::default(),
            MAX_SCRIPT_COPY_BYTES,
        )
        .map_err(|error| match error {
            EngineError::Write(_) => EngineError::OutputTooLarge,
            error => error,
        })?;
        let copy = Document::from_bytes(&bytes, "application/pdf").map_err(open_error)?;
        drop(bytes);
        let copy = MuPdfDocument::try_from(copy)?;
        let scan = scan_form(&copy)?;
        if scan.too_large {
            return Err(EngineError::TooComplex);
        }
        let widgets = place_widgets(&copy, &scan)?;
        Ok(FormScriptSession {
            copy,
            nodes: scan.nodes,
            widgets,
            order: scan.order,
            blocked: Rc::default(),
            enabled: false,
        })
    }
}

/// Finds the pages the widgets of `scan` are on.
fn place_widgets(doc: &MuPdfDocument, scan: &FormScan) -> Result<Vec<ScriptWidget>, EngineError> {
    let kinds: HashMap<i32, FieldKind> = scan
        .widgets
        .iter()
        .map(|(number, kind, _)| (*number, *kind))
        .collect();
    let mut placed = Vec::new();
    let mut seen: HashSet<i32> = HashSet::new();
    let mut looked_at = 0usize;
    for index in 0..doc.page_count()? {
        let Some(annotations) = doc.find_page(index)?.get_dict("Annots")? else {
            continue;
        };
        if !annotations.is_array()? {
            continue;
        }
        for annotation in annotations.array_iter()?.flatten() {
            looked_at += 1;
            if looked_at > MAX_PAGE_ANNOTATIONS {
                return Err(EngineError::TooComplex);
            }
            if !annotation.is_indirect()? {
                continue;
            }
            let number = annotation.as_indirect()?;
            let Some(kind) = kinds.get(&number) else {
                continue;
            };
            if !seen.insert(number) {
                continue;
            }
            let head = field_head(&annotation)?;
            placed.push(ScriptWidget {
                page: u32::try_from(index).unwrap_or(0),
                number,
                head: if head.is_indirect()? {
                    head.as_indirect()?
                } else {
                    number
                },
                kind: *kind,
            });
        }
    }
    Ok(placed)
}

fn field_id(number: i32) -> Option<FieldId> {
    u32::try_from(number)
        .ok()
        .filter(|&number| number > 0)
        .map(FieldId)
}

fn blocked_action(event: PdfDocEvent) -> BlockedScriptAction {
    match event {
        PdfDocEvent::Alert => BlockedScriptAction::Alert,
        PdfDocEvent::Print => BlockedScriptAction::Print,
        PdfDocEvent::LaunchUrl => BlockedScriptAction::LaunchUrl,
        PdfDocEvent::MailDoc => BlockedScriptAction::MailDocument,
        PdfDocEvent::Submit => BlockedScriptAction::SubmitForm,
        PdfDocEvent::ExecMenuItem => BlockedScriptAction::MenuCommand,
    }
}

impl FormScriptSession {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The user agreed: turns JavaScript on in the copy. MuPDF runs the document's own scripts at
    /// that moment. Then every calculated field is calculated once (ADR 0045), so that what was
    /// filled in before counts too. The values that come of both are returned like those of an
    /// event.
    pub fn enable(&mut self, live: &PdfDocument) -> Result<FormScriptResult, EngineError> {
        let before = self.take_values(live)?;
        let blocked = Rc::clone(&self.blocked);
        self.copy.set_doc_event_handler(move |event| {
            let action = blocked_action(event);
            let mut blocked = blocked.borrow_mut();
            if !blocked.contains(&action) {
                blocked.push(action);
            }
        })?;
        self.copy.enable_js()?;
        if !self.copy.is_js_supported()? {
            return Err(EngineError::InvalidEdit("scripts could not be enabled"));
        }
        self.enabled = true;
        self.calculate()?;
        self.changes(&before, None)
    }

    /// Runs the scripts for `event` in field `field` of page `page`. The document `live` is only
    /// read; what is to change in it is returned.
    pub fn run(
        &mut self,
        live: &PdfDocument,
        page: u32,
        field: FieldId,
        event: &WorkerFieldEvent,
    ) -> Result<FormScriptResult, EngineError> {
        if !self.enabled {
            return Err(EngineError::InvalidEdit("scripts are not enabled"));
        }
        match event {
            WorkerFieldEvent::Keystroke {
                value,
                change,
                sel_start,
                sel_end,
            } => {
                live.check_keystroke(page, field, value, change)?;
                check_selection(value, *sel_start, *sel_end)
                    .map_err(|_| EngineError::InvalidEdit("invalid selection"))?;
                self.keystroke(live, field, value, change, *sel_start, *sel_end)
            }
            WorkerFieldEvent::Commit { value } => {
                let stored = live.check_field_value_for(page, field, value)?;
                self.commit(live, page, field, value, &stored)
            }
        }
    }

    /// The object of field node `number`.
    fn node(&self, number: i32) -> Result<PdfObject, EngineError> {
        Ok(self.copy.new_indirect(number, 0)?)
    }

    /// The widget of the copy that is `field`; `None` for one outside the form's fields, which no
    /// script can know of.
    fn widget(&self, field: FieldId) -> Option<&ScriptWidget> {
        self.widgets
            .iter()
            .find(|widget| field_id(widget.number) == Some(field))
    }

    /// Brings the fields of the copy to the values of `live`, and returns those. What an earlier
    /// script left there is gone then.
    fn take_values(&mut self, live: &PdfDocument) -> Result<Vec<NodeValue>, EngineError> {
        self.blocked.borrow_mut().clear();
        let mut values = Vec::with_capacity(self.nodes.len());
        for &number in &self.nodes {
            let value = NodeValue::of(&live.doc.new_indirect(number, 0)?)?;
            let mut node = self.node(number)?;
            if NodeValue::of(&node)? != value {
                value.put(&self.copy, &mut node)?;
            }
            values.push(value);
        }
        Ok(values)
    }

    fn take_blocked(&self) -> Vec<BlockedScriptAction> {
        std::mem::take(&mut *self.blocked.borrow_mut())
    }

    fn keystroke(
        &mut self,
        live: &PdfDocument,
        field: FieldId,
        value: &str,
        change: &str,
        sel_start: u32,
        sel_end: u32,
    ) -> Result<FormScriptResult, EngineError> {
        let mut result = KeystrokeResult {
            value: value.to_owned(),
            change: change.to_owned(),
            sel_start,
            sel_end,
        };
        self.take_values(live)?;
        let Some(number) = self.widget(field).map(|widget| widget.number) else {
            return Ok(FormScriptResult {
                accepted: true,
                keystroke: Some(result),
                ..FormScriptResult::default()
            });
        };
        let object = self.node(number)?;
        let multiline = field_flags(&object)? & MULTILINE != 0;
        let selection = |at: u32| i32::try_from(at).unwrap_or(i32::MAX);
        // What else the script did to the copy is undone before the next event.
        let answer = self.copy.field_event_keystroke(
            &object,
            KeystrokeEvent {
                value,
                change,
                sel_start: selection(sel_start),
                sel_end: selection(sel_end),
                will_commit: false,
            },
        )?;
        let blocked_actions = self.take_blocked();
        if !answer.accepted {
            return Ok(FormScriptResult {
                blocked_actions,
                ..FormScriptResult::default()
            });
        }
        let clean =
            |text: String| clean_field_text(&text, MAX_FIELD_VALUE_BYTES as usize, multiline).0;
        if let Some(value) = answer.new_value {
            result.value = clean(value);
        }
        if let Some(change) = answer.new_change {
            result.change = clean(change);
        }
        let len = u32::try_from(result.value.encode_utf16().count()).unwrap_or(u32::MAX);
        result.sel_end = u32::try_from(answer.sel_end).unwrap_or(0).min(len);
        result.sel_start = u32::try_from(answer.sel_start)
            .unwrap_or(0)
            .min(result.sel_end);
        Ok(FormScriptResult {
            accepted: true,
            keystroke: Some(result),
            blocked_actions,
            ..FormScriptResult::default()
        })
    }

    /// Runs the keystroke script for a whole value and then the validate script.
    fn check_value(
        &mut self,
        object: &PdfObject,
        kind: FieldKind,
        value: String,
    ) -> Result<Checked, EngineError> {
        let multiline = field_flags(object)? & MULTILINE != 0;
        let clean =
            |text: String| clean_field_text(&text, MAX_FIELD_VALUE_BYTES as usize, multiline).0;
        let mut value = value;
        if matches!(kind, FieldKind::Text | FieldKind::Combo) {
            let answer = self.copy.field_event_keystroke(
                object,
                KeystrokeEvent {
                    value: &value,
                    change: "",
                    sel_start: -1,
                    sel_end: -1,
                    will_commit: true,
                },
            )?;
            if !answer.accepted {
                return Ok(Checked::Refused);
            }
            if let Some(changed) = answer.new_value {
                value = clean(changed);
            }
        }
        let answer = self.copy.field_event_validate(object, &value)?;
        if !answer.accepted {
            return Ok(Checked::Refused);
        }
        Ok(Checked::Value(answer.new_value.map_or(value, clean)))
    }

    fn commit(
        &mut self,
        live: &PdfDocument,
        page: u32,
        field: FieldId,
        value: &str,
        stored: &str,
    ) -> Result<FormScriptResult, EngineError> {
        let before = self.take_values(live)?;
        let Some((number, head, kind)) = self
            .widget(field)
            .map(|widget| (widget.number, widget.head, widget.kind))
        else {
            return Ok(FormScriptResult {
                accepted: true,
                changed_fields: vec![ChangedField {
                    page,
                    field,
                    value: value.to_owned(),
                    shown: None,
                }],
                ..FormScriptResult::default()
            });
        };
        let object = self.node(number)?;
        let new = match kind {
            FieldKind::Checkbox | FieldKind::Radio => NodeValue::Name(stored.to_owned()),
            FieldKind::Text | FieldKind::Combo | FieldKind::List => {
                match self.check_value(&object, kind, stored.to_owned())? {
                    Checked::Value(value) => NodeValue::Text(value),
                    Checked::Refused => {
                        return Ok(FormScriptResult {
                            blocked_actions: self.take_blocked(),
                            ..FormScriptResult::default()
                        });
                    }
                }
            }
        };
        // A script may have written to the field meanwhile: what was checked is what it gets.
        new.put(&self.copy, &mut self.node(head)?)?;
        self.calculate()?;
        self.changes(&before, Some((page, field, head)))
    }

    /// Runs each calculate script once, in the form's calculation order.
    fn calculate(&mut self) -> Result<(), EngineError> {
        for number in self.order.clone() {
            let field = self.node(number)?;
            self.copy.field_event_calculate(&field)?;
        }
        Ok(())
    }

    /// The values that differ from `before`, with what the fields show for them. `typed`: the
    /// field the user filled in; of a group of buttons, that button is named for a state it has.
    fn changes(
        &mut self,
        before: &[NodeValue],
        typed: Option<(u32, FieldId, i32)>,
    ) -> Result<FormScriptResult, EngineError> {
        let mut changed: HashMap<i32, String> = HashMap::new();
        for (&number, before) in self.nodes.iter().zip(before) {
            let now = NodeValue::of(&self.node(number)?)?;
            if now != *before
                && let Some(text) = now.text()
            {
                changed.insert(number, text.to_owned());
            }
        }
        let mut shown: HashMap<i32, Option<String>> = HashMap::new();
        let mut done_buttons: HashSet<i32> = HashSet::new();
        let mut fields: Vec<ChangedField> = Vec::new();
        let mut bytes = 0usize;
        let mut too_many_changes = false;
        for index in 0..self.widgets.len() {
            let ScriptWidget {
                page,
                number,
                head,
                kind,
            } = self.widgets[index];
            let Some(raw) = changed.get(&head) else {
                continue;
            };
            let Some(id) = field_id(number) else { continue };
            let object = self.node(number)?;
            let flags = field_flags(&object)?;
            let (value, shown) = match kind {
                FieldKind::Checkbox | FieldKind::Radio => {
                    if done_buttons.contains(&head) {
                        continue;
                    }
                    let Some((page, id, state)) = self.button_state_of(head, raw, typed)? else {
                        done_buttons.insert(head);
                        continue;
                    };
                    done_buttons.insert(head);
                    fields.push(ChangedField {
                        page,
                        field: id,
                        value: state,
                        shown: None,
                    });
                    bytes += fields.last().map_or(0, ChangedField::text_bytes);
                    continue;
                }
                FieldKind::Text => {
                    if flags & PASSWORD != 0 {
                        continue;
                    }
                    let multiline = flags & MULTILINE != 0;
                    let clean = |text: &str| {
                        clean_field_text(text, MAX_FIELD_VALUE_BYTES as usize, multiline).0
                    };
                    let value = clean(raw);
                    let shown = match shown.get(&head) {
                        Some(shown) => shown.clone(),
                        None => {
                            let formatted = self
                                .copy
                                .field_event_format(&object)?
                                .map(|text| clean(&text))
                                .filter(|text| *text != value);
                            shown.insert(head, formatted.clone());
                            formatted
                        }
                    };
                    (value, shown)
                }
                FieldKind::Combo | FieldKind::List => {
                    let value = clean_field_text(raw, MAX_FIELD_VALUE_BYTES as usize, false).0;
                    let free = kind == FieldKind::Combo && flags & EDITABLE != 0;
                    let known = value.is_empty()
                        || free
                        || raw_options(&object)?
                            .iter()
                            .any(|(_, option)| option.value == value);
                    if !known {
                        continue;
                    }
                    (value, None)
                }
            };
            let change = ChangedField {
                page,
                field: id,
                value,
                shown,
            };
            bytes += change.text_bytes();
            fields.push(change);
            if fields.len() > MAX_CHANGED_FIELDS as usize
                || bytes > MAX_CHANGED_FIELDS_BYTES as usize
            {
                too_many_changes = true;
                break;
            }
        }
        too_many_changes |=
            fields.len() > MAX_CHANGED_FIELDS as usize || bytes > MAX_CHANGED_FIELDS_BYTES as usize;
        if too_many_changes {
            fields.clear();
        }
        Ok(FormScriptResult {
            accepted: true,
            keystroke: None,
            changed_fields: fields,
            blocked_actions: self.take_blocked(),
            too_many_changes,
        })
    }

    /// The button of group `head` that is on when the group's value is `value`, else one of them
    /// to turn off. `None` for a value none of them has.
    fn button_state_of(
        &self,
        head: i32,
        value: &str,
        typed: Option<(u32, FieldId, i32)>,
    ) -> Result<Option<(u32, FieldId, String)>, EngineError> {
        let mut first = None;
        let mut on = None;
        for widget in self.widgets.iter().filter(|widget| widget.head == head) {
            let Some(id) = field_id(widget.number) else {
                continue;
            };
            first.get_or_insert((widget.page, id));
            if on_state(&self.node(widget.number)?)?.as_deref() == Some(value) {
                let is_typed = typed.is_some_and(|(_, field, _)| field == id);
                if on.is_none() || is_typed {
                    on = Some((widget.page, id, value.to_owned()));
                }
            }
        }
        if on.is_some() {
            return Ok(on);
        }
        if !matches!(value, "" | "Off") {
            return Ok(None);
        }
        let off = typed
            .filter(|(_, _, typed_head)| *typed_head == head)
            .map(|(page, field, _)| (page, field))
            .or(first);
        Ok(off.map(|(page, field)| (page, field, "Off".to_owned())))
    }
}
