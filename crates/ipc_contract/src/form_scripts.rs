//! Form scripts (B3-07, #238, ADR 0021): what the page, the main process and the worker say to
//! each other about the scripts of a document's form fields.
//!
//! Opening a document never runs one. The page asks what there is ([`FormScripts`]), asks the
//! user, and only then has them enabled for that one document; after that each thing the user does
//! in a field is one [`FieldEvent`]. The worker runs scripts on a copy of the document it keeps for
//! that alone, and what they did comes back as field values ([`ChangedField`]), which the main
//! process puts into the document as an ordinary edit. Nothing else a script does has any effect.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::limits::{
    MAX_CHANGED_FIELDS, MAX_CHANGED_FIELDS_BYTES, MAX_FIELD_VALUE_BYTES, MAX_PAGE_COUNT,
    MAX_SCRIPT_FIELDS,
};
use crate::types::{DocumentId, FieldId};
use crate::validate::{Validate, ValidationError, check_count, check_field_id, check_field_value};

/// Whether the scripts of a document's form can be run (ADR 0021).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FormScriptsState {
    /// No field has a script the app would run, even if the document has scripts of its own:
    /// there is nothing to ask the user, and enabling is refused.
    None,
    /// There are scripts, and none has run. They can be enabled once the user agrees.
    Off,
    /// The scripts are over the limits (more than `LIMITS.maxFormScriptBytes` together, or a form
    /// too large to look through, or a document too large to keep a second copy of): do not ask,
    /// say that they will not run. Enabling them is refused.
    TooLarge,
    /// The document's author does not allow filling in the form: enabling is refused.
    NotAllowed,
    /// The user agreed, and they run on what the user does in a field. They are off again when the
    /// tab is closed, or its worker died.
    On,
    /// They took too long or broke the worker (`FormScriptOutcome.stopped`): enabling them is
    /// refused in this tab until it is closed, also after its document was opened again. Do not
    /// ask, say that they were stopped.
    Stopped,
}

/// What `get_form_scripts` says of a document. Only the keystroke, format, validate and calculate
/// scripts of form fields count; no other script of a document is ever offered to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct FormScripts {
    pub state: FormScriptsState,
    /// The fields with such a script of their own (or of a field above them): `FormField.id`, on
    /// any page. Empty when `state` is `tooLarge`.
    pub fields: Vec<FieldId>,
    /// Some field is calculated from others: filling in a field that has no script of its own may
    /// change it.
    pub calculates: bool,
}

/// Arguments of `enable_form_scripts`. Call it only when the user has agreed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnableFormScriptsArgs {
    pub doc: DocumentId,
}

/// Something the user did in a form field, for its scripts to act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum FieldEvent {
    /// The user is about to replace the characters from `sel_start` up to `sel_end` of `value`
    /// (UTF-16 units, as in a text box) by `change` (empty: deletes them). Runs the keystroke
    /// script, which may refuse or change it. Never changes the document.
    #[serde(rename_all = "camelCase")]
    Keystroke {
        value: String,
        change: String,
        sel_start: u32,
        sel_end: u32,
    },
    /// The user is done with the field, which is to have `value` (as in `Edit.setFieldValue`).
    /// Runs the keystroke script for the whole value, the validate script, the calculations of the
    /// form in its order, and the format scripts of what changed.
    Commit { value: String },
}

/// Arguments of `run_field_event`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FieldEventArgs {
    pub doc: DocumentId,
    pub page: u32,
    pub field: FieldId,
    pub event: FieldEvent,
}

/// What the keystroke script made of a keystroke it accepted: put `change` in place of the
/// characters from `sel_start` up to `sel_end` of `value`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct KeystrokeResult {
    pub value: String,
    pub change: String,
    pub sel_start: u32,
    pub sel_end: u32,
}

/// The value a field got: what the user typed, or what a script gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangedField {
    pub page: u32,
    pub field: FieldId,
    /// As `FormField.value`.
    pub value: String,
    /// What the field shows for it, when its format script says something else (`40.00` for `40`).
    pub shown: Option<String>,
}

/// What a script asked the app to do outside the form. Nothing was done: only that it was asked
/// is reported, never its words or addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum BlockedScriptAction {
    /// Show a message (`app.alert`).
    Alert,
    /// Print the document.
    Print,
    /// Open an address.
    LaunchUrl,
    /// Send the document by mail.
    MailDocument,
    /// Send the form's data.
    SubmitForm,
    /// Use a menu command of the reader.
    MenuCommand,
}

/// Why the scripts were stopped, and the document's worker with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FormScriptsStop {
    /// They ran longer than `LIMITS.formScriptTimeoutMillis`.
    Timeout,
    /// The worker died, or answered with something it may not.
    WorkerFailed,
}

/// What came of `enable_form_scripts` and `run_field_event`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormScriptOutcome {
    /// The scripts ran. When `changed_fields` is not empty, those values are in the document now,
    /// together as one edit to undo, and its new state (with a new `DocumentId`) arrives on the
    /// open-events channel as after `apply_edit`.
    #[serde(rename_all = "camelCase")]
    Done {
        /// `false`: a script refused the keystroke or the value; nothing was changed.
        accepted: bool,
        /// For an accepted `keystroke` event.
        keystroke: Option<KeystrokeResult>,
        /// Includes the field the user filled in, if its value is new.
        changed_fields: Vec<ChangedField>,
        blocked_actions: Vec<BlockedScriptAction>,
    },
    /// The scripts took too long or broke the worker. The document is opened again with the edits
    /// it had, without what this event was to change, and its scripts cannot be enabled again in
    /// this tab ([`FormScriptsState::Stopped`]).
    Stopped { reason: FormScriptsStop },
    /// The scripts changed more than `LIMITS.maxChangedFields` fields, or more text than fits:
    /// nothing was changed. The scripts stay on.
    #[serde(rename_all = "camelCase")]
    TooManyChanges {
        blocked_actions: Vec<BlockedScriptAction>,
    },
    /// Nothing ran. For an event: the scripts are not on (never enabled, or the worker was started
    /// again since). For `enable_form_scripts`: they may not be enabled, as the state is `none` or
    /// `stopped`.
    NotEnabled,
}

/// The scripts of the form as the worker found them (`GetFormScripts`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FoundFormScripts {
    pub fields: Vec<FieldId>,
    pub calculates: bool,
    /// Over the limits; `fields` is empty then.
    pub too_large: bool,
}

/// [`FieldEvent`] as the worker takes it: postcard cannot carry a tagged enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkerFieldEvent {
    Keystroke {
        value: String,
        change: String,
        sel_start: u32,
        sel_end: u32,
    },
    Commit {
        value: String,
    },
}

impl From<FieldEvent> for WorkerFieldEvent {
    fn from(event: FieldEvent) -> Self {
        match event {
            FieldEvent::Keystroke {
                value,
                change,
                sel_start,
                sel_end,
            } => Self::Keystroke {
                value,
                change,
                sel_start,
                sel_end,
            },
            FieldEvent::Commit { value } => Self::Commit { value },
        }
    }
}

/// What the worker's scripts did (`EnableFormScripts`, `RunFieldEvent`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormScriptResult {
    pub accepted: bool,
    pub keystroke: Option<KeystrokeResult>,
    pub changed_fields: Vec<ChangedField>,
    pub blocked_actions: Vec<BlockedScriptAction>,
    /// More changed than may be reported; `changed_fields` is empty then.
    pub too_many_changes: bool,
}

/// Checks that a selection is in order and inside `value`, in UTF-16 units.
pub fn check_selection(value: &str, start: u32, end: u32) -> Result<(), ValidationError> {
    if start > end || end as usize > value.encode_utf16().count() {
        return Err(ValidationError::OutOfRange {
            what: "field selection",
        });
    }
    Ok(())
}

/// Checks the fields one edit changes together: at least one, within the limits, none twice.
pub fn check_changed_fields(changes: &[ChangedField]) -> Result<(), ValidationError> {
    if changes.is_empty() {
        return Err(ValidationError::Invalid {
            what: "changed fields",
            reason: "empty",
        });
    }
    check_count("changed fields", changes.len(), MAX_CHANGED_FIELDS)?;
    let mut seen = HashSet::with_capacity(changes.len());
    let mut bytes = 0usize;
    for change in changes {
        change.validate()?;
        if !seen.insert(change.field) {
            return Err(ValidationError::Invalid {
                what: "changed fields",
                reason: "a field appears twice",
            });
        }
        bytes = bytes.saturating_add(change.text_bytes());
    }
    if bytes > MAX_CHANGED_FIELDS_BYTES as usize {
        return Err(ValidationError::OutOfRange {
            what: "changed fields text",
        });
    }
    Ok(())
}

impl ChangedField {
    /// Its part of `MAX_CHANGED_FIELDS_BYTES`.
    pub fn text_bytes(&self) -> usize {
        self.value.len() + self.shown.as_ref().map_or(0, String::len)
    }
}

fn check_event_page(page: u32) -> Result<(), ValidationError> {
    if page >= MAX_PAGE_COUNT {
        return Err(ValidationError::OutOfRange { what: "field page" });
    }
    Ok(())
}

impl Validate for ChangedField {
    fn validate(&self) -> Result<(), ValidationError> {
        check_event_page(self.page)?;
        check_field_id(self.field)?;
        check_field_value(&self.value)?;
        self.shown.as_deref().map_or(Ok(()), check_field_value)
    }
}

impl Validate for KeystrokeResult {
    fn validate(&self) -> Result<(), ValidationError> {
        check_field_value(&self.value)?;
        check_field_value(&self.change)?;
        check_selection(&self.value, self.sel_start, self.sel_end)
    }
}

impl Validate for FieldEventArgs {
    fn validate(&self) -> Result<(), ValidationError> {
        check_event_page(self.page)?;
        check_field_id(self.field)?;
        match &self.event {
            FieldEvent::Keystroke {
                value,
                change,
                sel_start,
                sel_end,
            } => {
                check_field_value(value)?;
                check_field_value(change)?;
                check_selection(value, *sel_start, *sel_end)
            }
            FieldEvent::Commit { value } => check_field_value(value),
        }
    }
}

impl Validate for FoundFormScripts {
    fn validate(&self) -> Result<(), ValidationError> {
        check_count("fields with scripts", self.fields.len(), MAX_SCRIPT_FIELDS)?;
        if self.too_large && !self.fields.is_empty() {
            return Err(ValidationError::Invalid {
                what: "fields with scripts",
                reason: "listed although over the limits",
            });
        }
        let mut seen = HashSet::with_capacity(self.fields.len());
        for field in &self.fields {
            check_field_id(*field)?;
            if !seen.insert(*field) {
                return Err(ValidationError::Invalid {
                    what: "fields with scripts",
                    reason: "a field appears twice",
                });
            }
        }
        Ok(())
    }
}

impl Validate for FormScriptResult {
    fn validate(&self) -> Result<(), ValidationError> {
        let blocked: HashSet<_> = self.blocked_actions.iter().collect();
        if blocked.len() != self.blocked_actions.len() {
            return Err(ValidationError::Invalid {
                what: "blocked script actions",
                reason: "an action appears twice",
            });
        }
        if let Some(keystroke) = &self.keystroke {
            keystroke.validate()?;
        }
        if self.changed_fields.is_empty() {
            return Ok(());
        }
        // A refused value, a keystroke and too many changes leave the document as it is.
        if !self.accepted || self.keystroke.is_some() || self.too_many_changes {
            return Err(ValidationError::Invalid {
                what: "form script result",
                reason: "changes fields although it may not",
            });
        }
        check_changed_fields(&self.changed_fields)
    }
}

const _: () = assert!(MAX_CHANGED_FIELDS_BYTES >= 2 * MAX_FIELD_VALUE_BYTES);

#[cfg(test)]
mod tests {
    use super::*;

    fn change(field: u32, value: &str) -> ChangedField {
        ChangedField {
            page: 0,
            field: FieldId(field),
            value: value.to_owned(),
            shown: None,
        }
    }

    fn keystroke(value: &str, change: &str, sel_start: u32, sel_end: u32) -> FieldEventArgs {
        FieldEventArgs {
            doc: DocumentId(1),
            page: 0,
            field: FieldId(4),
            event: FieldEvent::Keystroke {
                value: value.to_owned(),
                change: change.to_owned(),
                sel_start,
                sel_end,
            },
        }
    }

    #[test]
    fn events_from_the_page_are_bounded() {
        assert!(keystroke("12", "3", 2, 2).validate().is_ok());
        // UTF-16 units, as the page counts them.
        assert!(keystroke("\u{1F600}", "", 0, 2).validate().is_ok());
        assert!(keystroke("\u{1F600}", "", 0, 3).validate().is_err());
        assert!(keystroke("12", "3", 2, 1).validate().is_err());
        assert!(keystroke("12", "\u{0}", 2, 2).validate().is_err());

        let commit = |page: u32, field: u32, value: String| FieldEventArgs {
            doc: DocumentId(1),
            page,
            field: FieldId(field),
            event: FieldEvent::Commit { value },
        };
        let longest = "a".repeat(MAX_FIELD_VALUE_BYTES as usize);
        assert!(commit(0, 4, longest.clone()).validate().is_ok());
        assert!(commit(0, 4, longest + "a").validate().is_err());
        assert!(commit(0, 0, String::new()).validate().is_err());
        assert!(commit(MAX_PAGE_COUNT, 4, String::new()).validate().is_err());
    }

    #[test]
    fn events_have_the_form_the_page_sends_and_nothing_more() {
        let args: FieldEventArgs = serde_json::from_value(serde_json::json!({
            "doc": 1, "page": 0, "field": 4,
            "event": { "kind": "keystroke", "value": "12", "change": "3", "selStart": 2, "selEnd": 2 },
        }))
        .unwrap();
        assert_eq!(args, keystroke("12", "3", 2, 2));
        assert!(
            serde_json::from_value::<FieldEventArgs>(serde_json::json!({
                "doc": 1, "page": 0, "field": 4,
                "event": { "kind": "commit", "value": "1", "script": "app.alert(1)" },
            }))
            .is_err()
        );
    }

    #[test]
    fn changes_are_bounded_and_name_a_field_once() {
        assert!(check_changed_fields(&[]).is_err());
        assert!(check_changed_fields(&[change(4, "1"), change(5, "2")]).is_ok());
        assert!(check_changed_fields(&[change(4, "1"), change(4, "2")]).is_err());
        let many = |count: u32| (1..=count).map(|id| change(id, "")).collect::<Vec<_>>();
        assert!(check_changed_fields(&many(MAX_CHANGED_FIELDS)).is_ok());
        assert!(check_changed_fields(&many(MAX_CHANGED_FIELDS + 1)).is_err());
        let long = "a".repeat(MAX_FIELD_VALUE_BYTES as usize);
        let fits = MAX_CHANGED_FIELDS_BYTES / MAX_FIELD_VALUE_BYTES;
        let full = (1..=fits).map(|id| change(id, &long)).collect::<Vec<_>>();
        assert!(check_changed_fields(&full).is_ok());
        let mut over = full;
        over.push(change(fits + 1, "a"));
        assert!(check_changed_fields(&over).is_err());
    }

    #[test]
    fn a_worker_cannot_change_fields_where_nothing_may_change() {
        let good = FormScriptResult {
            accepted: true,
            changed_fields: vec![change(4, "1")],
            blocked_actions: vec![BlockedScriptAction::Alert, BlockedScriptAction::Print],
            ..FormScriptResult::default()
        };
        assert!(good.validate().is_ok());
        let refused = FormScriptResult {
            accepted: false,
            ..good.clone()
        };
        assert!(refused.validate().is_err());
        let typing = FormScriptResult {
            keystroke: Some(KeystrokeResult {
                value: "1".to_owned(),
                change: "2".to_owned(),
                sel_start: 1,
                sel_end: 1,
            }),
            ..good.clone()
        };
        assert!(typing.validate().is_err());
        let too_many = FormScriptResult {
            too_many_changes: true,
            ..good.clone()
        };
        assert!(too_many.validate().is_err());
        let repeated = FormScriptResult {
            blocked_actions: vec![BlockedScriptAction::Alert; 2],
            ..good
        };
        assert!(repeated.validate().is_err());
    }

    #[test]
    fn found_scripts_are_checked() {
        let found = |fields: &[u32], too_large| FoundFormScripts {
            fields: fields.iter().copied().map(FieldId).collect(),
            calculates: false,
            too_large,
        };
        assert!(found(&[4, 5], false).validate().is_ok());
        assert!(found(&[4, 4], false).validate().is_err());
        assert!(found(&[0], false).validate().is_err());
        assert!(found(&[4], true).validate().is_err());
        assert!(found(&[], true).validate().is_ok());
    }

    #[test]
    fn the_worker_messages_survive_postcard() {
        let event = WorkerFieldEvent::from(keystroke("12", "3", 2, 2).event);
        let bytes = postcard::to_stdvec(&event).unwrap();
        assert_eq!(
            postcard::from_bytes::<WorkerFieldEvent>(&bytes).unwrap(),
            event
        );
        let result = FormScriptResult {
            accepted: true,
            changed_fields: vec![ChangedField {
                shown: Some("40.00".to_owned()),
                ..change(6, "40")
            }],
            ..FormScriptResult::default()
        };
        let bytes = postcard::to_stdvec(&result).unwrap();
        assert_eq!(
            postcard::from_bytes::<FormScriptResult>(&bytes).unwrap(),
            result
        );
    }
}
