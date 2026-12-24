//! Importing form data from an untrusted FDF, XFDF, XML or CSV file (B9-05, #905, ADR 0042).
//!
//! A reader for each format (`fdf`, `xml`, `csv`) gives the full names and values the file has.
//! Here they are matched with the fields of the document and checked as `set_field_value` checks
//! one, without changing the document; what cannot be filled in is counted by reason. The main
//! process keeps the result, and `import_form_data` fills it in as one edit, checked again.
//!
//! Only values are taken. Nothing is ever run, and no script is told of a change.

#![forbid(unsafe_code)]

mod csv;
mod fdf;
#[cfg(test)]
mod tests;
mod xml;

use std::collections::{BTreeMap, HashMap, HashSet};

use ipc_contract::form_data::FormDataFormat;
use ipc_contract::limits::{
    MAX_DISPLAY_NAME_BYTES, MAX_FIELD_VALUE_BYTES, MAX_FIELDS_PER_PAGE, MAX_FORM_DATA_BYTES,
    MAX_FORM_DATA_FIELDS, MAX_FORM_DATA_TOTAL_BYTES, MAX_FORM_IMPORT_BYTES,
    MAX_FORM_IMPORT_WIDGETS, MAX_TEXT_BYTES,
};
use ipc_contract::text::{clean_display_text, clean_field_text};
use ipc_contract::types::{
    FieldId, FieldKind, FormDataRefusalReason as Refusal, FormDataSkipCounts, FormField,
};
use ipc_contract::validate::check_prepared_form_data;
use ipc_contract::worker::{
    FieldWidget, ParsedFormData, ParsedFormDataOutcome, PreparedFieldValue,
};
use mupdf::pdf::{AnnotationFlags, PdfWidget, WidgetType};

use super::forms::{full_field_name, no_such_field, read_field, validate_field_edit};
use super::xfdf_import::json_string_bytes;
use super::{EngineError, PdfDocument};

/// One field of a file.
#[derive(Debug, PartialEq, Eq)]
struct FileField {
    /// Its full name, as the document's are made (`full_field_name`); `None` if it has none, or
    /// one no field of a document can have.
    name: Option<String>,
    /// `None` if it is nothing a field can be filled in with.
    value: Option<String>,
}

/// What a file says.
#[derive(Debug, PartialEq, Eq)]
struct FormDataFile {
    fields: Vec<FileField>,
    /// The file the data belongs to, as the file names it.
    source: Option<String>,
    /// Parts of an FDF file that are never read.
    ignored: u32,
}

/// The fields of a file as they are read, within the limits every format has.
#[derive(Debug, Default)]
struct Collector {
    fields: Vec<FileField>,
    names: HashSet<String>,
    /// The bytes of every name made and every value kept. Names count when they are made, for a
    /// long one can be the start of many.
    bytes: usize,
}

impl Collector {
    fn count(&mut self, bytes: usize) -> Result<(), Refusal> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_FORM_DATA_TOTAL_BYTES {
            return Err(Refusal::TooMuchData);
        }
        Ok(())
    }

    /// The full name of the field called `partial` in the field `parent` (`""`: in none), made of
    /// the parts `full_field_name` would make of it.
    fn name(&mut self, parent: &str, partial: &str) -> Result<Option<String>, Refusal> {
        let max = MAX_TEXT_BYTES as usize;
        let (partial, cut) = clean_field_text(partial, max, false);
        let mut name = String::with_capacity(parent.len() + partial.len() + 1);
        name.push_str(parent);
        for part in partial.split('.').filter(|part| !part.is_empty()) {
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(part);
        }
        self.count(name.len())?;
        Ok((!cut && name.len() <= max).then_some(name))
    }

    fn push(&mut self, name: Option<String>, value: Option<String>) -> Result<(), Refusal> {
        if self.fields.len() == MAX_FORM_DATA_FIELDS as usize {
            return Err(Refusal::TooManyFields);
        }
        let value = value.map(|value| one_line_end(&value));
        if let Some(value) = &value {
            if value.len() > MAX_FIELD_VALUE_BYTES as usize {
                return Err(Refusal::ValueTooLong);
            }
            self.count(value.len())?;
        }
        let name = name.filter(|name| !name.is_empty());
        if let Some(name) = &name
            && !self.names.insert(name.clone())
        {
            return Err(Refusal::DuplicateField);
        }
        self.fields.push(FileField { name, value });
        Ok(())
    }

    fn finish(self) -> Vec<FileField> {
        self.fields
    }
}

/// `text` with every line end as a line feed and tabs as spaces, as the app shows a value; what
/// else a value must not have is left for the check.
fn one_line_end(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', " ")
}

/// The text of a file that must be UTF-8, without its byte order mark.
fn utf8_text(raw: &[u8]) -> Result<&str, Refusal> {
    let raw =
        super::xfdf_import::strip_and_check_bom(raw).map_err(|_| Refusal::UnsupportedEncoding)?;
    std::str::from_utf8(raw).map_err(|_| Refusal::UnsupportedEncoding)
}

fn read_file(format: FormDataFormat, raw: &[u8]) -> Result<FormDataFile, Refusal> {
    if raw.len() > MAX_FORM_DATA_BYTES {
        return Err(Refusal::TooLargeFile);
    }
    match format {
        FormDataFormat::Fdf => fdf::read(raw),
        FormDataFormat::Xfdf => xml::read(raw, xml::Dialect::Xfdf),
        FormDataFormat::Xml => xml::read(raw, xml::Dialect::Data),
        FormDataFormat::Csv => csv::read(raw),
    }
}

/// The last part of a path or address, as plain text; `None` if nothing is left of it.
fn base_name(source: &str) -> Option<String> {
    let last = source.rsplit(['/', '\\']).next().unwrap_or(source);
    let name = clean_display_text(last, MAX_DISPLAY_NAME_BYTES as usize);
    (!name.is_empty()).then_some(name)
}

/// Why a field of the document is not filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Skip {
    Hidden,
    ReadOnly,
    Button,
    Signature,
    Password,
}

/// `widget` as the import sees it: a field to fill in, or why it is none. The flag says whether
/// the app lists it.
fn fillable(widget: &PdfWidget) -> (Result<FormField, Skip>, bool) {
    match widget.r#type() {
        Ok(WidgetType::Signature) => return (Err(Skip::Signature), false),
        Ok(WidgetType::Button) => return (Err(Skip::Button), false),
        _ => {}
    }
    match read_field(widget) {
        Ok(Some(field)) if field.password => (Err(Skip::Password), true),
        Ok(Some(field)) if field.read_only => (Err(Skip::ReadOnly), true),
        Ok(Some(field)) => (Ok(field), true),
        _ => {
            let hidden = widget.annotation().flags().is_ok_and(|flags| {
                flags.intersects(
                    AnnotationFlags::IS_HIDDEN
                        | AnnotationFlags::NO_VIEW
                        | AnnotationFlags::IS_INVISIBLE,
                )
            });
            let why = if hidden { Skip::Hidden } else { Skip::ReadOnly };
            (Err(why), false)
        }
    }
}

/// The widgets the document has for one field of the file.
#[derive(Debug, Default)]
struct Target {
    /// Why the first widget that cannot be filled in cannot.
    skip: Option<Skip>,
    widgets: Vec<FieldWidget>,
    /// Some widget cannot have the value.
    invalid: bool,
    /// Check boxes and radio buttons: one widget stands for each group, the one that has the
    /// value as its "on" state if there is one. Where it is in `widgets`.
    groups: HashMap<FieldId, usize>,
    /// Some check box or radio button has the state the value names.
    has_state: bool,
}

impl PdfDocument {
    /// Reads the untrusted form data file `raw` and checks its values against the fields of this
    /// document, which stays as it is (B9-05, #905, ADR 0042).
    pub fn parse_form_data(
        &self,
        format: FormDataFormat,
        raw: &[u8],
    ) -> Result<ParsedFormDataOutcome, EngineError> {
        let file = match read_file(format, raw) {
            Ok(file) => file,
            Err(reason) => return Ok(ParsedFormDataOutcome::Refused(reason)),
        };
        let Some(targets) = self.form_data_targets(&file.fields)? else {
            return Ok(ParsedFormDataOutcome::Refused(Refusal::TooMuchData));
        };

        let mut skipped = FormDataSkipCounts::default();
        let mut fields = Vec::new();
        let mut journal_bytes = 0usize;
        for (field, target) in file.fields.into_iter().zip(targets) {
            let count = if !target.widgets.is_empty() {
                let states_only = target.groups.len() == target.widgets.len();
                match field.value {
                    Some(value) if !target.invalid && (target.has_state || !states_only) => {
                        let field = PreparedFieldValue {
                            value,
                            widgets: target.widgets,
                        };
                        // The whole import is one entry of the crash-recovery journal.
                        journal_bytes = journal_bytes.saturating_add(journal_size(&field));
                        if journal_bytes > MAX_FORM_IMPORT_BYTES {
                            return Ok(ParsedFormDataOutcome::Refused(Refusal::TooMuchData));
                        }
                        fields.push(field);
                        continue;
                    }
                    _ => &mut skipped.invalid_value,
                }
            } else {
                match target.skip {
                    None => &mut skipped.unknown_field,
                    Some(Skip::Hidden) => &mut skipped.hidden,
                    Some(Skip::ReadOnly) => &mut skipped.read_only,
                    Some(Skip::Button) => &mut skipped.button,
                    Some(Skip::Signature) => &mut skipped.signature,
                    Some(Skip::Password) => &mut skipped.password,
                }
            };
            *count += 1;
        }
        Ok(ParsedFormDataOutcome::Parsed(ParsedFormData {
            fields,
            skipped,
            ignored: file.ignored,
            source_name: file.source.as_deref().and_then(base_name),
        }))
    }

    /// The widgets each of `fields` fills in, in the same order; `None` if there are more than
    /// one import may have.
    fn form_data_targets(&self, fields: &[FileField]) -> Result<Option<Vec<Target>>, EngineError> {
        let wanted: HashMap<&str, usize> = fields
            .iter()
            .enumerate()
            .filter_map(|(index, field)| Some((field.name.as_deref()?, index)))
            .collect();
        let mut targets: Vec<Target> = Vec::new();
        targets.resize_with(fields.len(), Target::default);
        if wanted.is_empty() {
            return Ok(Some(targets));
        }

        let mut found = 0usize;
        for page_index in 0..self.page_count()? {
            let page = self.pdf_page(page_index)?;
            // As many as the app lists of a page, and no more: the others cannot be filled in
            // there either.
            let mut listed = 0usize;
            // A page can name one widget twice, which is still one to fill in.
            let mut placed: HashSet<FieldId> = HashSet::new();
            for widget in page.widgets() {
                if listed == MAX_FIELDS_PER_PAGE as usize {
                    break;
                }
                let (field, is_listed) = fillable(&widget);
                listed += usize::from(is_listed);
                let object = widget.annotation().object();
                let Ok(Some(name)) = full_field_name(&object) else {
                    continue;
                };
                let Some(&index) = wanted.get(name.as_str()) else {
                    continue;
                };
                let target = &mut targets[index];
                let field = match field {
                    Ok(field) => field,
                    Err(why) => {
                        target.skip.get_or_insert(why);
                        continue;
                    }
                };
                let place = FieldWidget {
                    page: page_index,
                    field: field.id,
                };
                let value = fields[index].value.as_deref();
                if is_state(field.kind) {
                    let on = value.is_some() && field.on_value.as_deref() == value;
                    target.has_state |= on || value == Some("Off");
                    if let Some(&at) = target.groups.get(&field.group) {
                        if on {
                            target.widgets[at] = place;
                        }
                        continue;
                    }
                    target.groups.insert(field.group, target.widgets.len());
                } else if !placed.insert(field.id) {
                    continue;
                } else {
                    target.invalid |= value.is_none_or(|value| {
                        validate_field_edit(&object, &field, value, true).is_err()
                    });
                }
                target.widgets.push(place);
                found += 1;
                if found > MAX_FORM_IMPORT_WIDGETS as usize {
                    return Ok(None);
                }
            }
        }
        Ok(Some(targets))
    }

    /// Fills in the values of a form data import (B9-05, #905, ADR 0042). Each is checked again,
    /// as `set_field_value` checks one, before any field is changed.
    pub fn import_form_data(&mut self, fields: &[PreparedFieldValue]) -> Result<(), EngineError> {
        if fields.is_empty() || check_prepared_form_data(fields).is_err() {
            return Err(EngineError::InvalidEdit("invalid imported form data"));
        }
        let page_count = self.page_count()?;
        let mut wanted: BTreeMap<u32, HashMap<i32, &str>> = BTreeMap::new();
        for field in fields {
            for widget in &field.widgets {
                if widget.page >= page_count {
                    return Err(EngineError::PageOutOfRange(widget.page));
                }
                let number = i32::try_from(widget.field.0).map_err(|_| no_such_field())?;
                wanted
                    .entry(widget.page)
                    .or_default()
                    .insert(number, &field.value);
            }
        }

        let mut planned = Vec::with_capacity(wanted.len());
        for (page_index, values) in &wanted {
            let page = self.pdf_page(*page_index)?;
            let mut edits = HashMap::with_capacity(values.len());
            for widget in page.widgets() {
                if edits.len() == values.len() {
                    break;
                }
                let Ok(number) = widget.xref() else { continue };
                let Some(&value) = values.get(&number) else {
                    continue;
                };
                let field = read_field(&widget)?.ok_or_else(no_such_field)?;
                if field.read_only {
                    return Err(EngineError::InvalidEdit("the field cannot be changed"));
                }
                // Of several groups of one name, those without the state go off.
                let value = if is_state(field.kind) && field.on_value.as_deref() != Some(value) {
                    "Off"
                } else {
                    value
                };
                let object = widget.annotation().object();
                edits.insert(number, validate_field_edit(&object, &field, value, true)?);
            }
            if edits.len() != values.len() {
                return Err(no_such_field());
            }
            planned.push((*page_index, edits));
        }
        self.apply_field_edits(planned)
    }
}

/// At most how many bytes `field` takes as JSON.
fn journal_size(field: &PreparedFieldValue) -> usize {
    // `{"value":,"widgets":[]},` and `{"page":4294967295,"field":4294967295},`.
    24 + json_string_bytes(&field.value) + 40 * field.widgets.len()
}

/// Whether a field of this kind is on or off.
fn is_state(kind: FieldKind) -> bool {
    matches!(kind, FieldKind::Checkbox | FieldKind::Radio)
}
