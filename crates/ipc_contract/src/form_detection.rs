//! Suggesting form fields for a page, and adding the accepted ones in one step (B9-09, #929,
//! ADR 0030).
//!
//! The worker looks at the lines, boxes and words of one page and suggests fields; nothing is
//! written until the user accepts some of them, which the page sends back as one
//! [`Edit::AddFields`](crate::types::Edit::AddFields).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::limits::{MAX_DETECTED_FIELDS, MAX_FIELD_TOOLTIP_BYTES};
use crate::text::is_clean_display_text;
use crate::types::{FormEditUnusable, NewFieldKind, NewFieldProperties, Rect};
use crate::validate::{
    Validate, ValidationError, check_field_name, check_field_rect, check_new_field_properties,
};

/// A place on a page that looks like it is meant to be filled in (B9-09, #929).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DetectedField {
    /// Only `Text` or `Checkbox`.
    pub kind: NewFieldKind,
    /// Where the field would go (page space).
    pub rect: Rect,
    /// A field name (`/T`) made of the words next to it, or a default one: valid, and used by no
    /// other field of the document or suggestion.
    pub name: String,
    /// The words next to it, for the tooltip (`/TU`); empty when there are none.
    pub label: String,
}

/// What looking for form fields on one page came to (B9-09, #929).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum FieldDetection {
    /// The suggestions, from top to bottom and left to right; may be empty.
    Found(Vec<DetectedField>),
    /// The page has more lines, words or suggestions than are looked at.
    TooComplex,
    /// The document's form fields cannot be edited, as for `PageFieldProperties`.
    Unusable(FormEditUnusable),
}

/// One field of an [`Edit::AddFields`](crate::types::Edit::AddFields) (B9-09, #929).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct NewField {
    /// Only `Text` or `Checkbox`.
    pub field_kind: NewFieldKind,
    pub rect: Rect,
    /// `name` must be given; no default value (the fields start empty).
    pub properties: NewFieldProperties,
}

fn invalid(what: &'static str, reason: &'static str) -> ValidationError {
    ValidationError::Invalid { what, reason }
}

fn check_kind(kind: NewFieldKind) -> Result<(), ValidationError> {
    match kind {
        NewFieldKind::Text | NewFieldKind::Checkbox => Ok(()),
        _ => Err(invalid("form field kind", "not a text field or check box")),
    }
}

fn check_len(what: &'static str, len: usize) -> Result<(), ValidationError> {
    let max = MAX_DETECTED_FIELDS as usize;
    if len > max {
        return Err(ValidationError::TooMany { what, len, max });
    }
    Ok(())
}

impl Validate for FieldDetection {
    fn validate(&self) -> Result<(), ValidationError> {
        let Self::Found(fields) = self else {
            return Ok(());
        };
        check_len("detected form fields", fields.len())?;
        let mut names = HashSet::with_capacity(fields.len());
        for field in fields {
            check_kind(field.kind)?;
            check_field_rect(&field.rect)?;
            check_field_name(&field.name)?;
            if !names.insert(field.name.as_str()) {
                return Err(invalid("detected form fields", "a name appears twice"));
            }
            let max = MAX_FIELD_TOOLTIP_BYTES as usize;
            if field.label.len() > max {
                return Err(ValidationError::TooLong {
                    what: "detected field label",
                    len: field.label.len(),
                    max,
                });
            }
            if !is_clean_display_text(&field.label) {
                return Err(invalid("detected field label", "not clean display text"));
            }
        }
        Ok(())
    }
}

/// Checks the fields of an `AddFields` edit: at least one, at most `MAX_DETECTED_FIELDS`, only
/// text fields and check boxes, each as `AddField` checks it, named, and no name twice.
pub fn check_new_fields(fields: &[NewField]) -> Result<(), ValidationError> {
    if fields.is_empty() {
        return Err(invalid("new form fields", "empty"));
    }
    check_len("new form fields", fields.len())?;
    let mut names = HashSet::with_capacity(fields.len());
    for field in fields {
        check_kind(field.field_kind)?;
        check_field_rect(&field.rect)?;
        check_new_field_properties(field.field_kind, &field.properties)?;
        if field.properties.default_value.is_some() {
            return Err(invalid("new form fields", "a default value is not taken"));
        }
        let Some(name) = field.properties.name.as_deref() else {
            return Err(invalid("new form fields", "a field has no name"));
        };
        if !names.insert(name) {
            return Err(invalid("new form fields", "a name appears twice"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{decode, encode};
    use crate::types::Edit;
    use crate::worker::WorkerEdit;

    const RECT: Rect = Rect {
        x0: 72.0,
        y0: 100.0,
        x1: 200.0,
        y1: 120.0,
    };

    fn found(name: &str) -> DetectedField {
        DetectedField {
            kind: NewFieldKind::Text,
            rect: RECT,
            name: name.to_owned(),
            label: "姓名".to_owned(),
        }
    }

    fn new(name: &str) -> NewField {
        NewField {
            field_kind: NewFieldKind::Text,
            rect: RECT,
            properties: NewFieldProperties {
                name: Some(name.to_owned()),
                ..NewFieldProperties::default()
            },
        }
    }

    #[test]
    fn a_detection_with_anything_out_of_bounds_is_refused() {
        assert!(FieldDetection::Found(Vec::new()).validate().is_ok());
        assert!(FieldDetection::TooComplex.validate().is_ok());
        assert!(
            FieldDetection::Found(vec![found("a"), found("b")])
                .validate()
                .is_ok()
        );
        let refused = |change: fn(&mut DetectedField)| {
            let mut field = found("a");
            change(&mut field);
            FieldDetection::Found(vec![field]).validate().is_err()
        };
        assert!(refused(|f| f.kind = NewFieldKind::Signature));
        assert!(refused(|f| f.rect.x1 = f32::NAN));
        assert!(refused(|f| f.rect.x1 = f.rect.x0 + 2.0));
        assert!(refused(|f| f.name = "a.b".to_owned()));
        assert!(refused(|f| f.name = String::new()));
        assert!(refused(|f| f.label = "a\u{202E}b".to_owned()));
        assert!(refused(|f| f.label = "x".repeat(1_025)));
        assert!(
            FieldDetection::Found(vec![found("a"), found("a")])
                .validate()
                .is_err()
        );
        let many = (0..=MAX_DETECTED_FIELDS)
            .map(|n| found(&format!("f{n}")))
            .collect();
        assert!(FieldDetection::Found(many).validate().is_err());
    }

    #[test]
    fn new_fields_are_checked_as_one_field_is_and_against_each_other() {
        let edit = |fields: Vec<NewField>| Edit::AddFields { page: 0, fields }.validate();
        assert!(edit(vec![new("a"), new("b")]).is_ok());
        assert!(edit(Vec::new()).is_err());
        assert!(edit(vec![new("a"), new("a")]).is_err());
        assert!(edit(vec![new("a"), new("b.c")]).is_err());
        let refused = |change: fn(&mut NewField)| {
            let mut field = new("b");
            change(&mut field);
            edit(vec![new("a"), field]).is_err()
        };
        assert!(refused(|f| f.properties.name = None));
        assert!(refused(
            |f| f.properties.default_value = Some("x".to_owned())
        ));
        assert!(refused(|f| f.properties.checked = true));
        assert!(refused(|f| f.properties.border_width = 99.0));
        assert!(refused(|f| f.rect.y1 = f.rect.y0));
        for kind in [
            NewFieldKind::Radio,
            NewFieldKind::Combo,
            NewFieldKind::List,
            NewFieldKind::Signature,
        ] {
            let mut field = new("b");
            field.field_kind = kind;
            assert!(edit(vec![field]).is_err(), "{kind:?}");
        }
        let many = |count: u32| (0..count).map(|n| new(&format!("f{n}"))).collect();
        assert!(edit(many(MAX_DETECTED_FIELDS)).is_ok());
        assert!(edit(many(MAX_DETECTED_FIELDS + 1)).is_err());
    }

    /// The journal is JSON, the worker's messages are postcard; the largest edit is far below
    /// both of their limits.
    #[test]
    fn the_messages_survive_both_formats_and_the_largest_edit_is_small() {
        for detection in [
            FieldDetection::Found(vec![found("姓名")]),
            FieldDetection::TooComplex,
            FieldDetection::Unusable(FormEditUnusable::Signed),
        ] {
            let json = serde_json::to_string(&detection).unwrap();
            assert_eq!(
                serde_json::from_str::<FieldDetection>(&json).unwrap(),
                detection
            );
            let bytes = encode(&detection).unwrap();
            assert_eq!(decode::<FieldDetection>(&bytes).unwrap(), detection);
        }
        let fields: Vec<NewField> = (0..MAX_DETECTED_FIELDS)
            .map(|n| {
                let mut field = new(&format!("{n:0>256}"));
                field.properties.tooltip = Some("x".repeat(MAX_FIELD_TOOLTIP_BYTES as usize));
                field
            })
            .collect();
        let edit = Edit::AddFields { page: 0, fields };
        edit.validate().unwrap();
        let json = serde_json::to_string(&edit).unwrap();
        assert!(json.len() < 512 * 1024, "{}", json.len());
        assert_eq!(serde_json::from_str::<Edit>(&json).unwrap(), edit);
        let Edit::AddFields { page, fields } = edit else {
            unreachable!()
        };
        let edit = WorkerEdit::AddFields { page, fields };
        let bytes = encode(&edit).unwrap();
        assert_eq!(decode::<WorkerEdit>(&bytes).unwrap(), edit);
    }
}
