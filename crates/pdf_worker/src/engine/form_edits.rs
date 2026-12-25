//! Creating, modifying, moving, deleting form fields and reordering Tab order (B7-05, #687,
//! ADR 0030).
//!
//! Security invariants:
//! - Refuses signed documents and documents with `/AcroForm /XFA` without modifying anything.
//! - Never writes `/A`, `/AA`, `/JS`, `/JavaScript`, `/CO`, `/XFA`, `/NeedAppearances`, `/RV`,
//!   `/DS`, signature `/Lock`, signature `/SV`, or blank signature `/V`.
//! - Preserves existing `/A`, `/AA` and any untouched attributes on existing fields; removes a
//!   deleted field from `/CO` when its last widget is removed.
//! - Builds `/DA` solely from typed values (`FieldFont`, finite size, `Rgb`); user text is always
//!   written as PDF string objects after cleaning (`clean_field_text` / `clean_display_text`).
//! - Uses only safe Rust (`mupdf` bindings); no `unsafe` FFI.

use std::collections::{HashMap, HashSet};

use ipc_contract::limits::{
    MAX_FIELD_BORDER_WIDTH_PT, MAX_FIELD_FONT_SIZE_PT, MAX_FIELD_MAX_LEN, MAX_FIELD_NAME_BYTES,
    MAX_FIELD_OPTIONS, MAX_FIELD_TOOLTIP_BYTES, MAX_FIELD_VALUE_BYTES, MAX_FIELDS_PER_PAGE,
    MAX_PAGE_COUNT, MAX_PAGE_SIDE_PT, MAX_TEXT_BYTES, MIN_FIELD_BORDER_WIDTH_PT,
    MIN_FIELD_FONT_SIZE_PT,
};
use ipc_contract::text::{clean_display_text, clean_field_text};
use ipc_contract::types::{
    EditableFormField, FieldBorderStyle, FieldColor, FieldColorValue, FieldFont, FieldId,
    FieldMaxLen, FieldMaxLenValue, FieldOption, FieldPropertiesPatch, FieldTextColorValue,
    FormEditUnusable, NewFieldKind, NewFieldProperties, PageFieldProperties, Rect, Rgb, TextAlign,
};
use ipc_contract::validate::{
    check_field_id, check_field_properties_patch, check_field_rect, check_new_field_properties,
};
use mupdf::color::AnnotationColor;
use mupdf::pdf::{AnnotationFlags, PdfAnnotationType, PdfObject, PdfWidget};
use mupdf::{Buffer, Font, SimpleFontEncoding};

use super::annotations::binding_rect;
use super::forms::{
    MAX_FIELD_DEPTH, MAX_GROUP_WIDGETS, button_state, has_script, on_state, push_pdf_num,
    raw_options, return_language, set_button_state,
};
use super::{EngineError, PdfDocument};

// ISO 32000-1 Table 228 bit masks (1-based bit N -> 1 << (N - 1)).
const FF_READ_ONLY: i32 = 1 << 0;
const FF_REQUIRED: i32 = 1 << 1;
const FF_MULTILINE: i32 = 1 << 12;
const FF_PASSWORD: i32 = 1 << 13;
const FF_NO_TOGGLE_TO_OFF: i32 = 1 << 14;
const FF_RADIO: i32 = 1 << 15;
const FF_PUSH_BUTTON: i32 = 1 << 16;
const FF_COMBO: i32 = 1 << 17;
const FF_EDIT: i32 = 1 << 18;
const FF_DO_NOT_SPELL_CHECK: i32 = 1 << 22;
const FF_DO_NOT_SCROLL: i32 = 1 << 23;
const FF_COMB: i32 = 1 << 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditableKind {
    Text,
    Checkbox,
    Radio,
    Combo,
    List,
    Signature,
}

impl PdfDocument {
    /// Lists editable form field widgets on `page_index` together with their current properties
    /// (including hidden fields and unsigned signature fields), or explains why the document's
    /// form fields cannot be edited (B7-05, #687, ADR 0030). Strictly read-only.
    pub fn page_field_properties(
        &self,
        page_index: u32,
    ) -> Result<PageFieldProperties, EngineError> {
        let page_count = self.page_count()?;
        if page_index >= page_count {
            return Err(EngineError::PageOutOfRange(page_index));
        }
        if self.is_signed() {
            return Ok(PageFieldProperties::Unusable {
                reason: FormEditUnusable::Signed,
            });
        }
        if self.has_xfa()? {
            return Ok(PageFieldProperties::Unusable {
                reason: FormEditUnusable::Xfa,
            });
        }
        if let Some(acroform) = self.doc.catalog()?.get_dict("AcroForm")? {
            if !acroform.is_null()? && !acroform.is_dict()? {
                return Ok(PageFieldProperties::Unusable {
                    reason: FormEditUnusable::Malformed,
                });
            }
            if acroform.is_dict()?
                && let Some(fields) = acroform.get_dict("Fields")?
                && !fields.is_null()?
                && !fields.is_array()?
            {
                return Ok(PageFieldProperties::Unusable {
                    reason: FormEditUnusable::Malformed,
                });
            }
        }
        if collect_existing_full_names(&self.doc).is_err() {
            return Ok(PageFieldProperties::Unusable {
                reason: FormEditUnusable::Malformed,
            });
        }

        let page = self.pdf_page(page_index)?;
        let mut fields = Vec::new();
        let mut seen = HashSet::new();
        for widget in page.widgets() {
            if fields.len() == MAX_FIELDS_PER_PAGE as usize {
                break;
            }
            if let Ok(Some(field)) = read_editable_field(&self.doc, &widget)
                && seen.insert(field.id)
            {
                fields.push(field);
            }
        }
        Ok(PageFieldProperties::Usable { fields })
    }

    /// Creates a new form field widget on `page_index` over `rect` with `properties`
    /// (B7-05, #687, ADR 0030). Returns the newly created widget's `FieldId`.
    pub fn add_field(
        &mut self,
        page_index: u32,
        field_kind: NewFieldKind,
        rect: Rect,
        properties: &NewFieldProperties,
    ) -> Result<FieldId, EngineError> {
        self.add_field_among(page_index, field_kind, rect, properties, None)
    }

    /// `add_field`, or one of many: what `adding` holds is then not looked up again for each, or
    /// adding them would take the time of the whole page and form for every one (B9-09, #929).
    pub(super) fn add_field_among(
        &mut self,
        page_index: u32,
        field_kind: NewFieldKind,
        rect: Rect,
        properties: &NewFieldProperties,
        mut adding: Option<&mut AddingFields>,
    ) -> Result<FieldId, EngineError> {
        if adding.is_none() {
            self.ensure_form_editable()?;
        }
        check_field_rect(&rect).map_err(|_| EngineError::InvalidEdit("invalid field rectangle"))?;
        check_new_field_properties(field_kind, properties)
            .map_err(|_| EngineError::InvalidEdit("invalid field properties"))?;

        let page_count = self.page_count()?;
        if page_index >= page_count {
            return Err(EngineError::PageOutOfRange(page_index));
        }
        let mut own_page = match adding {
            Some(_) => None,
            None => Some(self.pdf_page(page_index)?),
        };
        let collected;
        let (page, existing_names) = match (adding.as_deref_mut(), own_page.as_mut()) {
            (Some(adding), _) => (&mut adding.page, &adding.names),
            (None, Some(page)) => {
                check_page_has_room(&self.doc, page_index, 1)?;
                // Validate existing field tree (acyclic, `/Fields` is array) and collect all full names.
                collected = collect_existing_full_names(&self.doc)?.all_names;
                (page, &collected)
            }
            (None, None) => return Err(EngineError::PageOutOfRange(page_index)),
        };
        check_rect_in_page(page, rect)?;

        // Pre-validate radio group target or new field name BEFORE mutating `self.doc`.
        let radio_parent_xref = if field_kind == NewFieldKind::Radio
            && let Some(group_id) = properties.radio_group
        {
            Some(self.resolve_existing_radio_group(group_id)?)
        } else {
            None
        };

        let resolved_name = if radio_parent_xref.is_none() {
            let name = match &properties.name {
                Some(raw) => {
                    let cleaned = clean_field_text(raw, MAX_FIELD_NAME_BYTES as usize, false).0;
                    if cleaned.trim().is_empty() || cleaned.contains('.') {
                        return Err(EngineError::InvalidEdit("invalid field name"));
                    }
                    if existing_names.contains(&cleaned) {
                        return Err(EngineError::InvalidEdit("duplicate form field name"));
                    }
                    cleaned
                }
                None => next_default_field_name(field_kind, existing_names),
            };
            Some(name)
        } else {
            None
        };

        let cleaned_tooltip = properties
            .tooltip
            .as_deref()
            .map(|t| clean_display_text(t, MAX_FIELD_TOOLTIP_BYTES as usize))
            .filter(|t| !t.is_empty());

        let cleaned_default_value = properties.default_value.as_deref().map(|v| {
            clean_field_text(
                v,
                MAX_FIELD_VALUE_BYTES as usize,
                field_kind == NewFieldKind::Text && properties.multiline,
            )
            .0
        });

        let cleaned_options: Vec<FieldOption> = properties
            .options
            .iter()
            .map(|o| FieldOption {
                value: clean_field_text(&o.value, MAX_TEXT_BYTES as usize, false).0,
                label: clean_field_text(&o.label, MAX_TEXT_BYTES as usize, false).0,
            })
            .collect();

        // Re-check default_value against cleaned options for Combo/List.
        if matches!(field_kind, NewFieldKind::Combo | NewFieldKind::List)
            && let Some(val) = cleaned_default_value.as_deref()
            && !val.is_empty()
            && !properties.editable
            && !cleaned_options.iter().any(|o| o.value == val)
        {
            return Err(EngineError::InvalidEdit(
                "default value is not one of the field's options",
            ));
        }

        // Pre-resolve export value for Checkbox / Radio.
        let resolved_export_value = match field_kind {
            NewFieldKind::Checkbox => {
                let raw = properties.export_value.as_deref().unwrap_or("Yes");
                let cleaned = clean_field_text(raw, MAX_FIELD_NAME_BYTES as usize, false).0;
                if cleaned.trim().is_empty() || cleaned == "Off" {
                    return Err(EngineError::InvalidEdit("invalid export value"));
                }
                Some(cleaned)
            }
            NewFieldKind::Radio => {
                let used = if let Some(parent_xref) = radio_parent_xref {
                    collect_radio_group_on_states(&self.doc, parent_xref)?
                } else {
                    HashSet::new()
                };
                let val = match properties.export_value.as_deref() {
                    Some(raw) => {
                        let cleaned = clean_field_text(raw, MAX_FIELD_NAME_BYTES as usize, false).0;
                        if cleaned.trim().is_empty() || cleaned == "Off" {
                            return Err(EngineError::InvalidEdit("invalid export value"));
                        }
                        cleaned
                    }
                    None => next_default_radio_export(&used),
                };
                Some(val)
            }
            _ => None,
        };

        // --- All validation passed; safe to mutate `self.doc` ---
        let needed_font = (field_kind != NewFieldKind::Signature).then_some(properties.font);
        let acroform = ensure_acroform(&mut self.doc, needed_font)?;
        let mut fields_arr = acroform
            .get_dict("Fields")?
            .ok_or(EngineError::InvalidEdit("missing AcroForm /Fields"))?;

        let page_ref = self.doc.find_page(
            i32::try_from(page_index).map_err(|_| EngineError::PageOutOfRange(page_index))?,
        )?;

        let mut annot = page.create_annotation(PdfAnnotationType::Widget)?;
        let widget_xref = annot.xref()?;
        let widget_id =
            FieldId(u32::try_from(widget_xref).map_err(|_| {
                EngineError::InvalidEdit("unexpected negative widget object number")
            })?);
        let mut widget_obj = annot.object();
        if widget_obj.get_dict("P")?.is_none() {
            widget_obj.dict_put("P", page_ref)?;
        }

        let da_string = (field_kind != NewFieldKind::Signature)
            .then(|| format_da(properties.font, properties.font_size, properties.text_color));
        apply_new_widget_style(
            &mut self.doc,
            &mut annot,
            &mut widget_obj,
            rect,
            properties,
            da_string.as_deref(),
        )?;

        match field_kind {
            NewFieldKind::Text => {
                let name = resolved_name.as_deref().unwrap_or("Text1");
                widget_obj.dict_put("FT", PdfObject::new_name("Tx")?)?;
                widget_obj.dict_put("T", PdfObject::new_string(name)?)?;
                if let Some(tip) = &cleaned_tooltip {
                    widget_obj.dict_put("TU", PdfObject::new_string(tip)?)?;
                }
                let mut ff = 0i32;
                if properties.read_only {
                    ff |= FF_READ_ONLY;
                }
                if properties.required {
                    ff |= FF_REQUIRED;
                }
                if properties.multiline {
                    ff |= FF_MULTILINE;
                }
                if properties.comb {
                    ff |= FF_COMB;
                }
                if properties.do_not_scroll {
                    ff |= FF_DO_NOT_SCROLL;
                }
                if properties.do_not_spell_check {
                    ff |= FF_DO_NOT_SPELL_CHECK;
                }
                if ff != 0 {
                    widget_obj.dict_put("Ff", PdfObject::new_int(ff)?)?;
                }
                if let Some(max_len) = properties.max_len {
                    widget_obj.dict_put("MaxLen", PdfObject::new_int(max_len as i32)?)?;
                }
                let q = align_to_quadding(properties.align);
                if q != 0 {
                    widget_obj.dict_put("Q", PdfObject::new_int(q)?)?;
                }
                let val = cleaned_default_value.as_deref().unwrap_or("");
                if !val.is_empty() {
                    widget_obj.dict_put("V", PdfObject::new_string(val)?)?;
                    widget_obj.dict_put("DV", PdfObject::new_string(val)?)?;
                }
                fields_arr.array_push(self.doc.new_indirect(widget_xref, 0)?)?;
                drop(annot);
                drop(own_page.take());
                match adding {
                    Some(adding) => adding
                        .unfinished
                        .push((widget_xref, NewLook::Text(val.to_owned()))),
                    None => self.refresh_text_or_choice_widget(page_index, widget_xref, val)?,
                }
            }
            NewFieldKind::Checkbox => {
                let name = resolved_name.as_deref().unwrap_or("Check1");
                let export = resolved_export_value.as_deref().unwrap_or("Yes");
                widget_obj.dict_put("FT", PdfObject::new_name("Btn")?)?;
                widget_obj.dict_put("T", PdfObject::new_string(name)?)?;
                if let Some(tip) = &cleaned_tooltip {
                    widget_obj.dict_put("TU", PdfObject::new_string(tip)?)?;
                }
                let mut ff = 0i32;
                if properties.read_only {
                    ff |= FF_READ_ONLY;
                }
                if properties.required {
                    ff |= FF_REQUIRED;
                }
                if ff != 0 {
                    widget_obj.dict_put("Ff", PdfObject::new_int(ff)?)?;
                }
                // Set `/AS` to export value BEFORE calling `widget.update()` so MuPDF names the
                // ON appearance state `export` instead of falling back to `/Yes` (ADR 0030).
                widget_obj.dict_put("AS", PdfObject::new_name(export)?)?;
                let state = if properties.checked { export } else { "Off" };
                widget_obj.dict_put("V", PdfObject::new_name(state)?)?;
                widget_obj.dict_put("DV", PdfObject::new_name(state)?)?;
                fields_arr.array_push(self.doc.new_indirect(widget_xref, 0)?)?;
                drop(annot);
                drop(own_page.take());
                match adding {
                    Some(adding) => adding
                        .unfinished
                        .push((widget_xref, NewLook::Button(state.to_owned()))),
                    None => self.refresh_button_widget(page_index, widget_xref, export, state)?,
                }
            }
            NewFieldKind::Radio => {
                let export = resolved_export_value.as_deref().unwrap_or("Choice1");
                widget_obj.dict_put("AS", PdfObject::new_name(export)?)?;
                let widget_ref = self.doc.new_indirect(widget_xref, 0)?;

                if let Some(parent_xref) = radio_parent_xref {
                    let parent_ref = self.doc.new_indirect(parent_xref, 0)?;
                    let parent_obj = self
                        .doc
                        .xref_object(parent_xref)?
                        .ok_or(EngineError::InvalidEdit("radio group disappeared"))?;
                    let mut kids = parent_obj
                        .get_dict("Kids")?
                        .ok_or(EngineError::InvalidEdit("radio group missing /Kids"))?;
                    kids.array_push(widget_ref)?;
                    widget_obj.dict_put("Parent", parent_ref)?;
                    drop(annot);
                    drop(own_page.take());
                    let final_as = if properties.checked { export } else { "Off" };
                    self.refresh_button_widget(page_index, widget_xref, export, final_as)?;
                    if properties.checked {
                        let mut p = self
                            .doc
                            .xref_object(parent_xref)?
                            .ok_or(EngineError::InvalidEdit("radio group disappeared"))?;
                        p.dict_put("V", PdfObject::new_name(export)?)?;
                        p.dict_put("DV", PdfObject::new_name(export)?)?;
                        let w = self.doc.new_indirect(widget_xref, 0)?;
                        set_button_state(&w, export)?;
                    }
                } else {
                    let name = resolved_name.as_deref().unwrap_or("Radio1");
                    let mut parent = self.doc.new_dict()?;
                    parent.dict_put("FT", PdfObject::new_name("Btn")?)?;
                    let mut ff = FF_RADIO | FF_NO_TOGGLE_TO_OFF;
                    if properties.read_only {
                        ff |= FF_READ_ONLY;
                    }
                    if properties.required {
                        ff |= FF_REQUIRED;
                    }
                    parent.dict_put("Ff", PdfObject::new_int(ff)?)?;
                    parent.dict_put("T", PdfObject::new_string(name)?)?;
                    if let Some(tip) = &cleaned_tooltip {
                        parent.dict_put("TU", PdfObject::new_string(tip)?)?;
                    }
                    let state = if properties.checked { export } else { "Off" };
                    parent.dict_put("V", PdfObject::new_name(state)?)?;
                    parent.dict_put("DV", PdfObject::new_name(state)?)?;
                    let mut kids = self.doc.new_array()?;
                    kids.array_push(widget_ref)?;
                    parent.dict_put("Kids", kids)?;

                    let parent_ref = self.doc.add_object(&parent)?;
                    widget_obj.dict_put("Parent", parent_ref.try_clone()?)?;
                    fields_arr.array_push(parent_ref)?;
                    drop(annot);
                    drop(own_page.take());
                    self.refresh_button_widget(page_index, widget_xref, export, state)?;
                }
            }
            NewFieldKind::Combo => {
                let name = resolved_name.as_deref().unwrap_or("Choice1");
                widget_obj.dict_put("FT", PdfObject::new_name("Ch")?)?;
                widget_obj.dict_put("T", PdfObject::new_string(name)?)?;
                if let Some(tip) = &cleaned_tooltip {
                    widget_obj.dict_put("TU", PdfObject::new_string(tip)?)?;
                }
                let mut ff = FF_COMBO;
                if properties.editable {
                    ff |= FF_EDIT;
                }
                if properties.read_only {
                    ff |= FF_READ_ONLY;
                }
                if properties.required {
                    ff |= FF_REQUIRED;
                }
                widget_obj.dict_put("Ff", PdfObject::new_int(ff)?)?;
                let opt_arr = build_opt_array(&mut self.doc, &cleaned_options)?;
                widget_obj.dict_put("Opt", opt_arr)?;
                let val = cleaned_default_value.as_deref().unwrap_or("");
                if !val.is_empty() {
                    widget_obj.dict_put("V", PdfObject::new_string(val)?)?;
                    widget_obj.dict_put("DV", PdfObject::new_string(val)?)?;
                }
                fields_arr.array_push(self.doc.new_indirect(widget_xref, 0)?)?;
                drop(annot);
                drop(own_page.take());
                self.refresh_text_or_choice_widget(page_index, widget_xref, val)?;
            }
            NewFieldKind::List => {
                let name = resolved_name.as_deref().unwrap_or("List1");
                widget_obj.dict_put("FT", PdfObject::new_name("Ch")?)?;
                widget_obj.dict_put("T", PdfObject::new_string(name)?)?;
                if let Some(tip) = &cleaned_tooltip {
                    widget_obj.dict_put("TU", PdfObject::new_string(tip)?)?;
                }
                let mut ff = 0i32;
                if properties.read_only {
                    ff |= FF_READ_ONLY;
                }
                if properties.required {
                    ff |= FF_REQUIRED;
                }
                if ff != 0 {
                    widget_obj.dict_put("Ff", PdfObject::new_int(ff)?)?;
                }
                let opt_arr = build_opt_array(&mut self.doc, &cleaned_options)?;
                widget_obj.dict_put("Opt", opt_arr)?;
                let val = cleaned_default_value.as_deref().unwrap_or("");
                if !val.is_empty() {
                    widget_obj.dict_put("V", PdfObject::new_string(val)?)?;
                    widget_obj.dict_put("DV", PdfObject::new_string(val)?)?;
                }
                fields_arr.array_push(self.doc.new_indirect(widget_xref, 0)?)?;
                drop(annot);
                drop(own_page.take());
                self.refresh_text_or_choice_widget(page_index, widget_xref, val)?;
            }
            NewFieldKind::Signature => {
                let name = resolved_name.as_deref().unwrap_or("Signature1");
                widget_obj.dict_put("FT", PdfObject::new_name("Sig")?)?;
                widget_obj.dict_put("T", PdfObject::new_string(name)?)?;
                if let Some(tip) = &cleaned_tooltip {
                    widget_obj.dict_put("TU", PdfObject::new_string(tip)?)?;
                }
                let mut ff = 0i32;
                if properties.read_only {
                    ff |= FF_READ_ONLY;
                }
                if properties.required {
                    ff |= FF_REQUIRED;
                }
                if ff != 0 {
                    widget_obj.dict_put("Ff", PdfObject::new_int(ff)?)?;
                }
                // Never write `/V`, `/DV`, `/Lock`, `/SV`, or `/DA`; draw border-only appearance
                // directly without MuPDF's arrow or any fonts (owner 2026-12-14 decision).
                widget_obj.dict_delete("Lock")?;
                widget_obj.dict_delete("SV")?;
                widget_obj.dict_delete("V")?;
                widget_obj.dict_delete("DA")?;
                write_signature_appearance(&mut self.doc, &mut widget_obj)?;
                fields_arr.array_push(self.doc.new_indirect(widget_xref, 0)?)?;
                drop(annot);
                drop(own_page.take());
            }
        }

        Ok(widget_id)
    }

    /// Updates selected properties of form field widget `field_id` (B7-05, #687, ADR 0030).
    /// Field-level properties update the field and all its widgets; widget-level properties
    /// update only `field_id`; untouched properties and existing `/A`/`/AA` are preserved.
    pub fn update_field(
        &mut self,
        field_id: FieldId,
        properties: &FieldPropertiesPatch,
    ) -> Result<(), EngineError> {
        self.ensure_form_editable()?;
        check_field_id(field_id).map_err(|_| EngineError::InvalidEdit("invalid field id"))?;
        check_field_properties_patch(properties)
            .map_err(|_| EngineError::InvalidEdit("invalid field properties"))?;

        let (page_index, mut widget_obj, widget_xref) = self.find_widget_page(field_id)?;
        let (mut head, head_xref, ancestor_prefix) = resolve_field_head_strict(&widget_obj)?;

        let kind = classify_editable_kind(&widget_obj)?;
        let existing_ff = read_inheritable_int(&widget_obj, "Ff")?.unwrap_or(0);
        let is_password = kind == EditableKind::Text && (existing_ff & FF_PASSWORD != 0);

        // Validate kind-specific properties BEFORE mutating anything.
        if kind != EditableKind::Text
            && (properties.multiline.is_some()
                || properties.max_len.is_some()
                || properties.comb.is_some()
                || properties.align.is_some()
                || properties.do_not_scroll.is_some()
                || properties.do_not_spell_check.is_some())
        {
            return Err(EngineError::InvalidEdit(
                "text property is not valid for this field kind",
            ));
        }
        if kind != EditableKind::Combo && properties.editable.is_some() {
            return Err(EngineError::InvalidEdit(
                "editable property is only valid for combo fields",
            ));
        }
        if !matches!(kind, EditableKind::Combo | EditableKind::List) && properties.options.is_some()
        {
            return Err(EngineError::InvalidEdit(
                "options are only valid for combo or list fields",
            ));
        }
        if !matches!(kind, EditableKind::Checkbox | EditableKind::Radio)
            && (properties.export_value.is_some() || properties.checked.is_some())
        {
            return Err(EngineError::InvalidEdit(
                "button properties are only valid for checkbox or radio fields",
            ));
        }
        if properties.default_value.is_some()
            && (!matches!(
                kind,
                EditableKind::Text | EditableKind::Combo | EditableKind::List
            ) || is_password)
        {
            return Err(EngineError::InvalidEdit(
                "default value cannot be set on this field kind",
            ));
        }
        if kind == EditableKind::Signature
            && (properties.font.is_some()
                || properties.font_size.is_some()
                || properties.text_color.is_some())
        {
            return Err(EngineError::InvalidEdit(
                "signature fields do not use fonts",
            ));
        }

        // Validate effective Text constraints after applying patch.
        let eff_multiline = if kind == EditableKind::Text {
            properties
                .multiline
                .unwrap_or(existing_ff & FF_MULTILINE != 0)
        } else {
            false
        };
        if kind == EditableKind::Text {
            let eff_comb = properties.comb.unwrap_or(existing_ff & FF_COMB != 0);
            let existing_max_len = read_inheritable_int(&widget_obj, "MaxLen")?
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            let eff_max_len = match properties.max_len {
                Some(FieldMaxLen::Unlimited) => None,
                Some(FieldMaxLen::Limit(n)) => Some(n),
                None => existing_max_len,
            };
            if eff_comb && (eff_max_len.is_none() || eff_multiline) {
                return Err(EngineError::InvalidEdit(
                    "comb text field requires maxLen and single-line mode",
                ));
            }
            if let Some(raw_val) = &properties.default_value {
                let cleaned =
                    clean_field_text(raw_val, MAX_FIELD_VALUE_BYTES as usize, eff_multiline).0;
                if !eff_multiline && cleaned.contains('\n') {
                    return Err(EngineError::InvalidEdit(
                        "single-line text field cannot contain line breaks",
                    ));
                }
                if let Some(max_len) = eff_max_len
                    && cleaned.chars().count() > max_len as usize
                {
                    return Err(EngineError::InvalidEdit(
                        "default value exceeds field maxLen",
                    ));
                }
            }
        }

        // Validate effective Combo / List constraints.
        let cleaned_options: Option<Vec<FieldOption>> = properties.options.as_ref().map(|opts| {
            opts.iter()
                .map(|o| FieldOption {
                    value: clean_field_text(&o.value, MAX_TEXT_BYTES as usize, false).0,
                    label: clean_field_text(&o.label, MAX_TEXT_BYTES as usize, false).0,
                })
                .collect()
        });
        if matches!(kind, EditableKind::Combo | EditableKind::List)
            && let Some(raw_val) = &properties.default_value
        {
            let cleaned = clean_field_text(raw_val, MAX_FIELD_VALUE_BYTES as usize, false).0;
            if cleaned.contains('\n') {
                return Err(EngineError::InvalidEdit(
                    "choice field value cannot contain line breaks",
                ));
            }
            let eff_editable = kind == EditableKind::Combo
                && properties.editable.unwrap_or(existing_ff & FF_EDIT != 0);
            if !cleaned.is_empty() && !eff_editable {
                let has_opt = match &cleaned_options {
                    Some(opts) => opts.iter().any(|o| o.value == cleaned),
                    None => raw_options(&widget_obj)?
                        .into_iter()
                        .any(|(_, o)| o.value == cleaned),
                };
                if !has_opt {
                    return Err(EngineError::InvalidEdit(
                        "default value is not one of the field's options",
                    ));
                }
            }
        }

        // Validate rename against existing full names across the document.
        let cleaned_name = if let Some(raw_name) = &properties.name {
            let cleaned = clean_field_text(raw_name, MAX_FIELD_NAME_BYTES as usize, false).0;
            if cleaned.trim().is_empty() || cleaned.contains('.') {
                return Err(EngineError::InvalidEdit("invalid field name"));
            }
            let new_full = if ancestor_prefix.is_empty() {
                cleaned.clone()
            } else {
                format!("{ancestor_prefix}.{cleaned}")
            };
            let existing = collect_existing_full_names(&self.doc)?;
            let own_old_full = existing.by_xref.get(&head_xref).cloned();
            if own_old_full.as_deref() != Some(new_full.as_str())
                && existing.all_names.contains(&new_full)
            {
                return Err(EngineError::InvalidEdit("duplicate form field name"));
            }
            Some(cleaned)
        } else {
            None
        };

        // Validate button export_value.
        let cleaned_export = if let Some(raw_exp) = &properties.export_value {
            let cleaned = clean_field_text(raw_exp, MAX_FIELD_NAME_BYTES as usize, false).0;
            if cleaned.trim().is_empty() || cleaned == "Off" {
                return Err(EngineError::InvalidEdit("invalid export value"));
            }
            Some(cleaned)
        } else {
            None
        };

        // Validate field hierarchy under `head` is acyclic before mutating.
        let group_widget_xrefs = collect_head_widget_xrefs(&head, widget_xref)?;

        // --- All validation passed; apply mutations ---

        // 1. Field-level mutations on `head`.
        let mut field_visual_changed = false;
        if let Some(name) = cleaned_name {
            head.dict_put("T", PdfObject::new_string(&name)?)?;
        }
        if let Some(raw_tip) = &properties.tooltip {
            let cleaned = clean_display_text(raw_tip, MAX_FIELD_TOOLTIP_BYTES as usize);
            if cleaned.is_empty() {
                head.dict_delete("TU")?;
            } else {
                head.dict_put("TU", PdfObject::new_string(&cleaned)?)?;
            }
        }

        let ff_updates: &[(Option<bool>, i32, bool)] = &[
            (properties.read_only, FF_READ_ONLY, false),
            (properties.required, FF_REQUIRED, false),
            (properties.multiline, FF_MULTILINE, true),
            (properties.comb, FF_COMB, true),
            (properties.do_not_scroll, FF_DO_NOT_SCROLL, true),
            (properties.do_not_spell_check, FF_DO_NOT_SPELL_CHECK, false),
            (properties.editable, FF_EDIT, true),
        ];
        if ff_updates.iter().any(|(opt, _, _)| opt.is_some()) {
            let mut ff = head
                .get_dict("Ff")?
                .and_then(|v| v.as_int().ok())
                .unwrap_or(existing_ff);
            for &(opt, mask, affects_visual) in ff_updates {
                if let Some(on) = opt {
                    if on {
                        ff |= mask;
                    } else {
                        ff &= !mask;
                    }
                    if affects_visual {
                        field_visual_changed = true;
                    }
                }
            }
            head.dict_put("Ff", PdfObject::new_int(ff)?)?;
            // Sync any kid that overrides `/Ff` locally so it does not shadow the field-level edit.
            for &kid_xref in &group_widget_xrefs {
                if kid_xref != head_xref
                    && let Some(mut kid) = self.doc.xref_object(kid_xref)?
                    && let Some(kid_ff_obj) = kid.get_dict("Ff")?
                    && let Ok(mut kid_ff) = kid_ff_obj.as_int()
                {
                    for &(opt, mask, _) in ff_updates {
                        if let Some(on) = opt {
                            if on {
                                kid_ff |= mask;
                            } else {
                                kid_ff &= !mask;
                            }
                        }
                    }
                    kid.dict_put("Ff", PdfObject::new_int(kid_ff)?)?;
                }
            }
        }

        if let Some(max_len) = properties.max_len {
            match max_len {
                FieldMaxLen::Unlimited => {
                    head.dict_delete("MaxLen")?;
                    for &kid_xref in &group_widget_xrefs {
                        if kid_xref != head_xref
                            && let Some(mut kid) = self.doc.xref_object(kid_xref)?
                        {
                            kid.dict_delete("MaxLen")?;
                        }
                    }
                }
                FieldMaxLen::Limit(n) => {
                    head.dict_put("MaxLen", PdfObject::new_int(n as i32)?)?;
                }
            }
            field_visual_changed = true;
        }

        if let Some(align) = properties.align {
            head.dict_put("Q", PdfObject::new_int(align_to_quadding(align))?)?;
            field_visual_changed = true;
        }

        if let Some(opts) = &cleaned_options {
            let opt_arr = build_opt_array(&mut self.doc, opts)?;
            head.dict_put("Opt", opt_arr)?;
            field_visual_changed = true;
        }

        let updated_text_value = if let Some(raw_val) = &properties.default_value {
            let cleaned =
                clean_field_text(raw_val, MAX_FIELD_VALUE_BYTES as usize, eff_multiline).0;
            if cleaned.is_empty() {
                head.dict_put("V", PdfObject::new_string("")?)?;
                head.dict_delete("DV")?;
            } else {
                head.dict_put("V", PdfObject::new_string(&cleaned)?)?;
                head.dict_put("DV", PdfObject::new_string(&cleaned)?)?;
            }
            for &kid_xref in &group_widget_xrefs {
                if kid_xref != head_xref
                    && let Some(mut kid) = self.doc.xref_object(kid_xref)?
                {
                    kid.dict_delete("V")?;
                }
            }
            field_visual_changed = true;
            Some(cleaned)
        } else {
            None
        };

        // 2. Widget-level mutations on `widget_obj` only.
        let mut widget_visual_changed = false;
        if properties.print.is_some() || properties.hidden.is_some() {
            let mut flags = widget_obj
                .get_dict("F")?
                .and_then(|v| v.as_int().ok())
                .unwrap_or(0);
            if let Some(print) = properties.print {
                if print {
                    flags |= AnnotationFlags::IS_PRINT.bits();
                } else {
                    flags &= !AnnotationFlags::IS_PRINT.bits();
                }
            }
            if let Some(hidden) = properties.hidden {
                if hidden {
                    flags |= AnnotationFlags::IS_HIDDEN.bits();
                } else {
                    flags &= !AnnotationFlags::IS_HIDDEN.bits();
                }
            }
            widget_obj.dict_put("F", PdfObject::new_int(flags)?)?;
        }

        if properties.border_color.is_some() || properties.background_color.is_some() {
            let mut mk = match widget_obj.get_dict("MK")? {
                Some(existing) if existing.is_dict()? => existing,
                _ => {
                    let dict = self.doc.new_dict()?;
                    widget_obj.dict_put("MK", dict.try_clone()?)?;
                    dict
                }
            };
            if let Some(bc) = properties.border_color {
                match bc {
                    FieldColor::Transparent => mk.dict_delete("BC")?,
                    FieldColor::Rgb(rgb) => mk.dict_put("BC", rgb_array(&mut self.doc, rgb)?)?,
                }
            }
            if let Some(bg) = properties.background_color {
                match bg {
                    FieldColor::Transparent => mk.dict_delete("BG")?,
                    FieldColor::Rgb(rgb) => mk.dict_put("BG", rgb_array(&mut self.doc, rgb)?)?,
                }
            }
            widget_visual_changed = true;
        }

        if properties.border_width.is_some() || properties.border_style.is_some() {
            let mut bs = match widget_obj.get_dict("BS")? {
                Some(existing) if existing.is_dict()? => existing,
                _ => {
                    let dict = self.doc.new_dict()?;
                    widget_obj.dict_put("BS", dict.try_clone()?)?;
                    dict
                }
            };
            if let Some(width) = properties.border_width {
                bs.dict_put("W", PdfObject::new_real(width)?)?;
            }
            if let Some(style) = properties.border_style {
                bs.dict_put("S", PdfObject::new_name(border_style_name(style))?)?;
                if style == FieldBorderStyle::Dashed && bs.get_dict("D")?.is_none() {
                    let mut dash = self.doc.new_array_with_capacity(1)?;
                    dash.array_push(PdfObject::new_int(3)?)?;
                    bs.dict_put("D", dash)?;
                }
            }
            widget_visual_changed = true;
        }

        if properties.font.is_some()
            || properties.font_size.is_some()
            || properties.text_color.is_some()
        {
            let (cur_font, cur_size, cur_color) = self.read_existing_da(page_index, widget_xref)?;
            let next_font = properties.font.unwrap_or(cur_font);
            let next_size = properties.font_size.unwrap_or(cur_size);
            let next_color = properties.text_color.unwrap_or(cur_color);
            let _ = ensure_acroform(&mut self.doc, Some(next_font))?;
            let da = format_da(next_font, next_size, next_color);
            widget_obj.dict_put("DA", PdfObject::new_string(&da)?)?;
            widget_visual_changed = true;
        }

        // 3. Re-synthesize appearances.
        match kind {
            EditableKind::Signature => {
                if widget_visual_changed || !has_normal_appearance(&widget_obj)? {
                    write_signature_appearance(&mut self.doc, &mut widget_obj)?;
                }
            }
            EditableKind::Text | EditableKind::Combo | EditableKind::List => {
                if field_visual_changed {
                    let targets = self.locate_widgets_on_pages(&group_widget_xrefs)?;
                    for (p, xref) in targets {
                        let val = match &updated_text_value {
                            Some(v) => v.clone(),
                            None => self.read_widget_value(p, xref)?,
                        };
                        self.refresh_text_or_choice_widget(p, xref, &val)?;
                    }
                } else if widget_visual_changed || !has_normal_appearance(&widget_obj)? {
                    let val = self.read_widget_value(page_index, widget_xref)?;
                    self.refresh_text_or_choice_widget(page_index, widget_xref, &val)?;
                }
            }
            EditableKind::Checkbox | EditableKind::Radio => {
                let old_on = on_state(&widget_obj)?;
                let old_as = button_state(&widget_obj)?;
                let was_on = old_on.as_deref().is_some_and(|on| on == old_as);
                let mut current_on = old_on.clone().unwrap_or_else(|| "Yes".to_owned());

                if let Some(new_export) = cleaned_export {
                    current_on = new_export.clone();
                    let next_as = if was_on { new_export.as_str() } else { "Off" };
                    widget_obj.dict_delete("AP")?;
                    self.refresh_button_widget(page_index, widget_xref, &new_export, next_as)?;
                    if was_on && properties.checked.is_none() {
                        head.dict_put("V", PdfObject::new_name(&new_export)?)?;
                        head.dict_put("DV", PdfObject::new_name(&new_export)?)?;
                    }
                } else if widget_visual_changed || !has_normal_appearance(&widget_obj)? {
                    widget_obj.dict_delete("AP")?;
                    self.refresh_button_widget(page_index, widget_xref, &current_on, &old_as)?;
                }

                if let Some(want_checked) = properties.checked {
                    match kind {
                        EditableKind::Checkbox => {
                            let target = if want_checked {
                                current_on.as_str()
                            } else {
                                "Off"
                            };
                            head.dict_put("V", PdfObject::new_name(target)?)?;
                            head.dict_put("DV", PdfObject::new_name(target)?)?;
                            set_button_state(&widget_obj, target)?;
                        }
                        EditableKind::Radio => {
                            if want_checked {
                                head.dict_put("V", PdfObject::new_name(&current_on)?)?;
                                head.dict_put("DV", PdfObject::new_name(&current_on)?)?;
                                set_button_state(&widget_obj, &current_on)?;
                            } else if button_state(&widget_obj)? == current_on {
                                head.dict_put("V", PdfObject::new_name("Off")?)?;
                                head.dict_put("DV", PdfObject::new_name("Off")?)?;
                                set_button_state(&widget_obj, "Off")?;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(())
    }

    /// Moves or resizes form field widget `field_id` to `rect` on its page (B7-05, #687, ADR 0030).
    pub fn move_field(&mut self, field_id: FieldId, rect: Rect) -> Result<(), EngineError> {
        self.ensure_form_editable()?;
        check_field_id(field_id).map_err(|_| EngineError::InvalidEdit("invalid field id"))?;
        check_field_rect(&rect).map_err(|_| EngineError::InvalidEdit("invalid field rectangle"))?;

        let (page_index, mut widget_obj, widget_xref) = self.find_widget_page(field_id)?;
        let kind = classify_editable_kind(&widget_obj)?;
        let page = self.pdf_page(page_index)?;
        check_rect_in_page(&page, rect)?;

        let mut annot = page
            .widgets()
            .find(|w| w.xref().is_ok_and(|x| x == widget_xref))
            .map(PdfWidget::into_annotation)
            .ok_or(EngineError::InvalidEdit("no such form field on the page"))?;
        annot.set_rect(binding_rect(rect))?;
        drop(annot);
        drop(page);

        match kind {
            EditableKind::Signature => {
                write_signature_appearance(&mut self.doc, &mut widget_obj)?;
            }
            EditableKind::Text | EditableKind::Combo | EditableKind::List => {
                let val = self.read_widget_value(page_index, widget_xref)?;
                self.refresh_text_or_choice_widget(page_index, widget_xref, &val)?;
            }
            EditableKind::Checkbox | EditableKind::Radio => {
                let cur_as = button_state(&widget_obj)?;
                let on_name = on_state(&widget_obj)?.unwrap_or_else(|| "Yes".to_owned());
                widget_obj.dict_delete("AP")?;
                self.refresh_button_widget(page_index, widget_xref, &on_name, &cur_as)?;
            }
        }

        Ok(())
    }

    /// Deletes form field widget `field_id`. Removes only that widget from `/Annots` and its
    /// parent's `/Kids`; removes the underlying field from `/AcroForm /Fields` and `/AcroForm /CO`
    /// only when the last widget of the field is deleted (B7-05, #687, ADR 0030).
    pub fn delete_field(&mut self, field_id: FieldId) -> Result<(), EngineError> {
        self.ensure_form_editable()?;
        check_field_id(field_id).map_err(|_| EngineError::InvalidEdit("invalid field id"))?;

        let (page_index, widget_obj, widget_xref) = self.find_widget_page(field_id)?;
        // Reject cyclic `/Parent` chains before mutating anything.
        let _ = resolve_field_head_strict(&widget_obj)?;
        let deleted_on_state = on_state(&widget_obj)?;

        // 1. Remove widget from its page's `/Annots`.
        let mut page_obj = self.doc.find_page(
            i32::try_from(page_index).map_err(|_| EngineError::PageOutOfRange(page_index))?,
        )?;
        if let Some(mut annots) = page_obj.get_dict("Annots")?
            && annots.is_array()?
        {
            remove_indirect_from_array(&mut annots, widget_xref)?;
            if annots.len()? == 0 {
                page_obj.dict_delete("Annots")?;
            }
        }

        // 2. Remove from parent `/Kids` (walking up only when `/Kids` becomes empty) or from
        //    `/AcroForm /Fields`, and remove deleted field(s) from `/AcroForm /CO`.
        let mut removed = HashSet::new();
        removed.insert(widget_xref);

        let mut child_xref = widget_xref;
        let mut current_obj = widget_obj;
        let mut visited_parents = HashSet::new();
        visited_parents.insert(widget_xref);

        let mut reached_root = true;
        for _ in 0..MAX_FIELD_DEPTH {
            let Some(mut parent) = current_obj.get_dict("Parent")? else {
                break;
            };
            if !parent.is_dict()? {
                break;
            }
            let parent_xref = if parent.is_indirect()? {
                parent.as_indirect()?
            } else {
                0
            };
            if parent_xref > 0 && !visited_parents.insert(parent_xref) {
                return Err(EngineError::TooComplex);
            }
            if let Some(mut kids) = parent.get_dict("Kids")?
                && kids.is_array()?
            {
                remove_indirect_from_array(&mut kids, child_xref)?;
                if kids.len()? > 0 {
                    // Other widgets remain in this field: keep the parent field alive.
                    // If a radio button whose state was selected was deleted, clear `/V` to `/Off`.
                    if let Some(on) = &deleted_on_state
                        && let Some(v) = parent.get_dict("V")?
                        && v.is_name()?
                        && v.as_name()?.as_slice() == on.as_bytes()
                    {
                        parent.dict_put("V", PdfObject::new_name("Off")?)?;
                    }
                    reached_root = false;
                    break;
                }
            }
            // Parent has no remaining kids: delete parent too and keep walking up.
            if parent_xref > 0 {
                removed.insert(parent_xref);
                child_xref = parent_xref;
            }
            current_obj = parent;
        }

        if let Some(mut acroform) = self.doc.catalog()?.get_dict("AcroForm")?
            && acroform.is_dict()?
        {
            if reached_root
                && let Some(mut fields) = acroform.get_dict("Fields")?
                && fields.is_array()?
            {
                remove_indirect_from_array(&mut fields, child_xref)?;
            }
            if let Some(mut co) = acroform.get_dict("CO")?
                && co.is_array()?
            {
                for &xref in &removed {
                    remove_indirect_from_array(&mut co, xref)?;
                }
                if co.len()? == 0 {
                    acroform.dict_delete("CO")?;
                }
            }
        }

        // 3. Clear any lingering references to removed objects elsewhere in the PDF.
        crate::unlink::unlink(&self.doc, &removed)?;
        Ok(())
    }

    /// Reorders form field widgets on `page_index` in `/Annots` to match `fields` while leaving
    /// non-widget annotations at their exact positions (B7-05, #687, ADR 0030).
    ///
    /// `/Tabs` rules (owner 2026-12-14 decision):
    /// - Absent -> do not write `/Tabs`.
    /// - `/R` or `/C` -> delete `/Tabs` (do not write PDF 2.0 `/A` or `/W`).
    /// - `/S` (or any other value) -> leave unchanged.
    pub fn set_tab_order(
        &mut self,
        page_index: u32,
        fields: &[FieldId],
    ) -> Result<(), EngineError> {
        self.ensure_form_editable()?;
        if fields.is_empty() || fields.len() > MAX_FIELDS_PER_PAGE as usize {
            return Err(EngineError::InvalidEdit("invalid tab order field list"));
        }
        let mut seen = HashSet::with_capacity(fields.len());
        for &id in fields {
            check_field_id(id).map_err(|_| EngineError::InvalidEdit("invalid field id"))?;
            if !seen.insert(id) {
                return Err(EngineError::InvalidEdit("duplicate field in tab order"));
            }
        }

        let page_count = self.page_count()?;
        if page_index >= page_count {
            return Err(EngineError::PageOutOfRange(page_index));
        }
        let mut page_obj = self.doc.find_page(
            i32::try_from(page_index).map_err(|_| EngineError::PageOutOfRange(page_index))?,
        )?;
        let Some(mut annots) = page_obj.get_dict("Annots")? else {
            return Err(EngineError::InvalidEdit("page has no annotations"));
        };
        if !annots.is_array()? {
            return Err(EngineError::InvalidEdit("page /Annots is not an array"));
        }
        let annot_len = annots.len()?;
        if annot_len > MAX_GROUP_WIDGETS {
            return Err(EngineError::TooComplex);
        }

        // Map every widget xref in `/Annots` to its array index and indirect ref.
        let mut widget_slots: HashMap<i32, (usize, PdfObject)> = HashMap::new();
        for idx in 0..annot_len {
            let Some(item) = annots.get_array(idx as i32)? else {
                continue;
            };
            if !item.is_indirect()? || !is_widget_dict(&item)? {
                continue;
            }
            let xref = item.as_indirect()?;
            widget_slots.entry(xref).or_insert((idx, item));
        }

        // Verify every requested field is a widget on this page before mutating anything.
        let mut requested_slots: Vec<usize> = Vec::with_capacity(fields.len());
        let mut requested_refs: Vec<PdfObject> = Vec::with_capacity(fields.len());
        for &id in fields {
            let xref = i32::try_from(id.0)
                .map_err(|_| EngineError::InvalidEdit("no such field on the page"))?;
            let Some((slot, obj_ref)) = widget_slots.get(&xref) else {
                return Err(EngineError::InvalidEdit("no such field on the page"));
            };
            requested_slots.push(*slot);
            requested_refs.push(obj_ref.try_clone()?);
        }

        // Permute only the slots occupied by the requested widgets; non-widget annotations and
        // any unmentioned widgets stay at their original indices.
        requested_slots.sort_unstable();
        for (slot, obj_ref) in requested_slots.into_iter().zip(requested_refs) {
            annots.array_put(slot as i32, obj_ref)?;
        }

        // Update `/Tabs` per owner 2026-12-14 decision.
        if let Some(tabs) = page_obj.get_dict("Tabs")?
            && tabs.is_name()?
        {
            let name = tabs.as_name()?;
            if name == b"R" || name == b"C" {
                page_obj.dict_delete("Tabs")?;
            }
        }

        Ok(())
    }

    // ------------------------------------------------------------------------
    // Internal helpers on PdfDocument
    // ------------------------------------------------------------------------

    pub(super) fn ensure_form_editable(&self) -> Result<(), EngineError> {
        #[cfg(test)]
        count_walk();
        if self.is_signed() {
            return Err(EngineError::InvalidEdit(
                "cannot edit form fields in a signed document",
            ));
        }
        if self.has_xfa()? {
            return Err(EngineError::InvalidEdit(
                "cannot edit form fields in an XFA document",
            ));
        }
        if let Some(acroform) = self.doc.catalog()?.get_dict("AcroForm")? {
            if !acroform.is_null()? && !acroform.is_dict()? {
                return Err(EngineError::InvalidEdit("malformed AcroForm"));
            }
            if acroform.is_dict()?
                && let Some(fields) = acroform.get_dict("Fields")?
                && !fields.is_null()?
                && !fields.is_array()?
            {
                return Err(EngineError::InvalidEdit("AcroForm /Fields is not an array"));
            }
        }
        Ok(())
    }

    fn has_xfa(&self) -> Result<bool, EngineError> {
        let Some(acroform) = self.doc.catalog()?.get_dict("AcroForm")? else {
            return Ok(false);
        };
        if !acroform.is_dict()? {
            return Ok(false);
        }
        Ok(acroform
            .get_dict("XFA")?
            .is_some_and(|xfa| !xfa.is_null().unwrap_or(true)))
    }

    /// Resolves `group_id` (either a radio parent field or one of its widgets) to the indirect
    /// xref number of the radio group parent dictionary in `/AcroForm /Fields`.
    fn resolve_existing_radio_group(&self, group_id: FieldId) -> Result<i32, EngineError> {
        let raw_xref = i32::try_from(group_id.0)
            .map_err(|_| EngineError::InvalidEdit("no such radio group"))?;
        let resolved = self
            .doc
            .xref_object(raw_xref)?
            .ok_or(EngineError::InvalidEdit("no such radio group"))?;
        if !resolved.is_dict()? {
            return Err(EngineError::InvalidEdit("no such radio group"));
        }
        // Keep an indirect reference so `resolve_field_head_strict` knows `raw_xref` and
        // `try_clone()` never detaches a copy from the document's xref table.
        let obj = self.doc.new_indirect(raw_xref, 0)?;
        let (head, head_xref, _) = resolve_field_head_strict(&obj)?;
        if head_xref <= 0 {
            return Err(EngineError::InvalidEdit("radio group must be indirect"));
        }
        let is_btn = read_inheritable_name(&head, "FT")?.as_deref() == Some(b"Btn");
        let ff = read_inheritable_int(&head, "Ff")?.unwrap_or(0);
        if !is_btn || (ff & FF_RADIO == 0) || (ff & FF_PUSH_BUTTON != 0) {
            return Err(EngineError::InvalidEdit(
                "target field is not a radio group",
            ));
        }
        let Some(kids) = head.get_dict("Kids")? else {
            return Err(EngineError::InvalidEdit("radio group has no /Kids array"));
        };
        if !kids.is_array()? {
            return Err(EngineError::InvalidEdit(
                "radio group /Kids is not an array",
            ));
        }
        if kids.len()? >= MAX_FIELDS_PER_PAGE as usize {
            return Err(EngineError::InvalidEdit(
                "radio group has reached the maximum number of buttons",
            ));
        }
        // Verify `head_xref` is actually reachable from `/AcroForm /Fields`.
        let existing = collect_existing_full_names(&self.doc)?;
        if !existing.by_xref.contains_key(&head_xref) {
            return Err(EngineError::InvalidEdit(
                "radio group is not in AcroForm /Fields",
            ));
        }
        Ok(head_xref)
    }

    /// Finds the 0-based page index, widget dictionary, and xref number for `field_id`.
    /// Verifies the widget is actually listed in that page's `/Annots`.
    fn find_widget_page(&self, field_id: FieldId) -> Result<(u32, PdfObject, i32), EngineError> {
        let wanted = i32::try_from(field_id.0)
            .map_err(|_| EngineError::InvalidEdit("no such form field"))?;
        if wanted <= 0 {
            return Err(EngineError::InvalidEdit("no such form field"));
        }
        let Some(resolved) = self.doc.xref_object(wanted)? else {
            return Err(EngineError::InvalidEdit("no such form field"));
        };
        if !is_widget_dict(&resolved)? {
            return Err(EngineError::InvalidEdit(
                "object is not a form field widget",
            ));
        }
        // Return an indirect reference so `try_clone()` and `resolve_field_head_strict` always
        // reference and mutate the real xref object in `self.doc` (never a detached dict copy).
        let obj = self.doc.new_indirect(wanted, 0)?;

        let page_count = self.page_count()?;
        // Fast path: check the page referenced by `/P` first.
        if let Some(p_ref) = obj.get_dict("P")?
            && p_ref.is_indirect()?
            && let Ok(p_xref) = p_ref.as_indirect()
        {
            for idx in 0..page_count {
                if let Ok(page_obj) = self.doc.find_page(idx as i32)
                    && page_obj.is_indirect().unwrap_or(false)
                    && page_obj.as_indirect().ok() == Some(p_xref)
                    && page_annots_contains(&page_obj, wanted)?
                {
                    return Ok((idx, obj, wanted));
                }
            }
        }

        // Fallback: scan pages' `/Annots` arrays.
        for idx in 0..page_count {
            if let Ok(page_obj) = self.doc.find_page(idx as i32)
                && page_annots_contains(&page_obj, wanted)?
            {
                return Ok((idx, obj, wanted));
            }
        }
        Err(EngineError::InvalidEdit("no such form field on any page"))
    }

    /// Finds `(page_index, xref)` in deterministic order for each widget xref in `xrefs`.
    fn locate_widgets_on_pages(&self, xrefs: &[i32]) -> Result<Vec<(u32, i32)>, EngineError> {
        let wanted: HashSet<i32> = xrefs.iter().copied().collect();
        let page_count = self.page_count()?;
        let mut found = Vec::new();
        for idx in 0..page_count {
            let Ok(page_obj) = self.doc.find_page(idx as i32) else {
                continue;
            };
            let Some(annots) = page_obj.get_dict("Annots")? else {
                continue;
            };
            if !annots.is_array()? {
                continue;
            }
            for i in 0..annots.len()?.min(MAX_GROUP_WIDGETS) {
                if let Some(item) = annots.get_array(i as i32)?
                    && item.is_indirect()?
                    && let Ok(xref) = item.as_indirect()
                    && wanted.contains(&xref)
                {
                    found.push((idx, xref));
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        Ok(found)
    }

    fn read_widget_value(&self, page_index: u32, xref: i32) -> Result<String, EngineError> {
        let page = self.pdf_page(page_index)?;
        let Some(widget) = page.widgets().find(|w| w.xref().is_ok_and(|x| x == xref)) else {
            return Ok(String::new());
        };
        Ok(widget.value()?.unwrap_or_default())
    }

    fn read_existing_da(
        &self,
        page_index: u32,
        xref: i32,
    ) -> Result<(FieldFont, f32, Rgb), EngineError> {
        let page = self.pdf_page(page_index)?;
        if let Some(widget) = page.widgets().find(|w| w.xref().is_ok_and(|x| x == xref))
            && let Ok(Some(da)) = widget.annotation().default_appearance()
        {
            let font = match da.font_name.as_str() {
                "TiRo" | "Times-Roman" => FieldFont::Times,
                "Cour" | "Courier" => FieldFont::Courier,
                _ => FieldFont::Helvetica,
            };
            let size =
                if da.size.is_finite() && (da.size == 0.0 || (4.0..=144.0).contains(&da.size)) {
                    da.size
                } else {
                    12.0
                };
            let color = match da.color {
                Some(AnnotationColor::Gray(g)) => {
                    let b = float_to_u8(g);
                    Rgb { r: b, g: b, b }
                }
                Some(AnnotationColor::Rgb { red, green, blue }) => Rgb {
                    r: float_to_u8(red),
                    g: float_to_u8(green),
                    b: float_to_u8(blue),
                },
                Some(AnnotationColor::Cmyk {
                    cyan,
                    magenta,
                    yellow,
                    key,
                }) => Rgb {
                    r: float_to_u8((1.0 - cyan) * (1.0 - key)),
                    g: float_to_u8((1.0 - magenta) * (1.0 - key)),
                    b: float_to_u8((1.0 - yellow) * (1.0 - key)),
                },
                None => Rgb { r: 0, g: 0, b: 0 },
            };
            return Ok((font, size, color));
        }
        Ok((FieldFont::Helvetica, 12.0, Rgb { r: 0, g: 0, b: 0 }))
    }

    /// Calls the shared #865 appearance synthesis pipeline on widget `xref` on `page_index`.
    fn refresh_text_or_choice_widget(
        &mut self,
        page_index: u32,
        xref: i32,
        value: &str,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(page_index)?;
        let Some(widget) = page.widgets().find(|w| w.xref().is_ok_and(|x| x == xref)) else {
            return Err(EngineError::InvalidEdit("no such form field on the page"));
        };
        // Reloading the page resets MuPDF's in-memory `annot->changed` flag; touch `/F` with its
        // current value so `widget.update()` synthesizes `/AP /N` unconditionally.
        let mut annot = widget.into_annotation();
        let flags = annot.flags()?;
        annot.set_flags(flags)?;
        drop(annot);
        let Some(mut widget) = page.widgets().find(|w| w.xref().is_ok_and(|x| x == xref)) else {
            return Err(EngineError::InvalidEdit("no such form field on the page"));
        };
        self.update_text_or_choice_appearance(&mut widget, value)
    }

    /// Gives the fields made with `adding` their appearances, all in one pass: whichever widget
    /// asks for it, MuPDF goes through every annotation of the page, and tries again those that
    /// have no appearance.
    pub(super) fn finish_adding(&mut self, adding: AddingFields) -> Result<(), EngineError> {
        let mut looks: HashMap<i32, NewLook> = adding.unfinished.into_iter().collect();
        let mut widgets = Vec::with_capacity(looks.len());
        for widget in adding.page.widgets() {
            if let Some(look) = looks.remove(&widget.xref()?) {
                widgets.push((widget, look));
            }
        }
        if !looks.is_empty() {
            return Err(EngineError::InvalidEdit("no such form field on the page"));
        }
        let mut lent = Vec::new();
        for (widget, look) in &widgets {
            if matches!(look, NewLook::Text(_)) {
                lent.push(self.lend_language(&widget.annotation().object())?);
            }
        }
        // A button has the name of its state when it is on in `/AS` until then.
        let Some((first, _)) = widgets.first_mut() else {
            return Ok(());
        };
        #[cfg(test)]
        count_walk();
        first.update()?;
        for lent in lent {
            return_language(lent)?;
        }
        for (widget, look) in &widgets {
            match look {
                NewLook::Text(value) => self.postprocess_appearance(widget, value)?,
                NewLook::Button(state) => {
                    let mut obj = widget.annotation().object();
                    strip_zapf_dingbats_encoding(&self.doc, &obj)?;
                    obj.dict_put("AS", PdfObject::new_name(state)?)?;
                }
            }
        }
        Ok(())
    }

    /// Synthesizes `/AP /N` for a checkbox or radio button with `on_state` as the ON state name,
    /// strips `/Encoding` from ZapfDingbats (owner 2026-12-15 decision), and sets `/AS` to
    /// `final_as`.
    fn refresh_button_widget(
        &mut self,
        page_index: u32,
        xref: i32,
        on_state_name: &str,
        final_as: &str,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(page_index)?;
        let Some(widget) = page.widgets().find(|w| w.xref().is_ok_and(|x| x == xref)) else {
            return Err(EngineError::InvalidEdit("no such form field on the page"));
        };
        let mut annot = widget.into_annotation();
        let mut obj = annot.object();
        obj.dict_put("AS", PdfObject::new_name(on_state_name)?)?;
        let flags = annot.flags()?;
        annot.set_flags(flags)?;
        annot.update()?;
        strip_zapf_dingbats_encoding(&self.doc, &obj)?;
        obj.dict_put("AS", PdfObject::new_name(final_as)?)?;
        Ok(())
    }
}

// ============================================================================
// Pure helpers
// ============================================================================

/// What adding several fields to one page looks up once: the page, which stays loaded with the
/// fields made so far, and the names the document had before. The caller has checked that the
/// page has room for all of them, and that their names differ.
pub(super) struct AddingFields {
    pub(super) page: mupdf::pdf::PdfPage,
    pub(super) names: HashSet<String>,
    /// The fields made so far, for [`PdfDocument::finish_adding`].
    pub(super) unfinished: Vec<(i32, NewLook)>,
}

/// What a new field still needs for its appearance: its value, or the state it is left in.
pub(super) enum NewLook {
    Text(String),
    Button(String),
}

#[cfg(test)]
thread_local! {
    /// How often a page was loaded, its widgets counted or their appearances updated, and the
    /// form walked for its names or signatures: what takes time in proportion to what a document
    /// already has.
    pub(super) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn count_walk() {
    WALKS.with(|walks| walks.set(walks.get() + 1));
}

/// Refuses if the page would have more than [`MAX_FIELDS_PER_PAGE`] with `more` fields.
pub(super) fn check_page_has_room(
    doc: &mupdf::pdf::PdfDocument,
    page_index: u32,
    more: usize,
) -> Result<(), EngineError> {
    if count_page_widgets(doc, page_index)? + more > MAX_FIELDS_PER_PAGE as usize {
        return Err(EngineError::InvalidEdit(
            "page has reached the maximum number of form fields",
        ));
    }
    Ok(())
}

pub(super) struct ExistingFieldNames {
    pub(super) all_names: HashSet<String>,
    by_xref: HashMap<i32, String>,
}

/// Walks `/AcroForm /Fields` and `/Kids` with cycle and node-count protection.
pub(super) fn collect_existing_full_names(
    doc: &mupdf::pdf::PdfDocument,
) -> Result<ExistingFieldNames, EngineError> {
    #[cfg(test)]
    count_walk();
    let mut out = ExistingFieldNames {
        all_names: HashSet::new(),
        by_xref: HashMap::new(),
    };
    let Some(acroform) = doc.catalog()?.get_dict("AcroForm")? else {
        return Ok(out);
    };
    if acroform.is_null()? {
        return Ok(out);
    }
    if !acroform.is_dict()? {
        return Err(EngineError::InvalidEdit("malformed AcroForm"));
    }
    let Some(fields) = acroform.get_dict("Fields")? else {
        return Ok(out);
    };
    if fields.is_null()? {
        return Ok(out);
    }
    if !fields.is_array()? {
        return Err(EngineError::InvalidEdit("AcroForm /Fields is not an array"));
    }

    let mut budget = MAX_GROUP_WIDGETS;
    let mut active = HashSet::new();
    walk_fields_array(&fields, "", 0, &mut budget, &mut active, &mut out)?;
    Ok(out)
}

fn walk_fields_array(
    arr: &PdfObject,
    prefix: &str,
    depth: usize,
    budget: &mut usize,
    active: &mut HashSet<i32>,
    out: &mut ExistingFieldNames,
) -> Result<(), EngineError> {
    if depth > MAX_FIELD_DEPTH {
        return Err(EngineError::TooComplex);
    }
    for i in 0..arr.len()? {
        if *budget == 0 {
            return Err(EngineError::TooComplex);
        }
        *budget -= 1;
        let Some(node) = arr.get_array(i as i32)? else {
            continue;
        };
        if !node.is_dict()? {
            continue;
        }
        let xref = if node.is_indirect()? {
            node.as_indirect()?
        } else {
            0
        };
        if xref > 0 && !active.insert(xref) {
            return Err(EngineError::TooComplex);
        }
        let partial = node
            .get_dict("T")?
            .and_then(|t| t.as_string().ok())
            .filter(|s| !s.is_empty());
        let full = match (prefix, &partial) {
            ("", Some(t)) => t.clone(),
            (p, Some(t)) => format!("{p}.{t}"),
            (p, None) => p.to_owned(),
        };
        if partial.is_some() {
            out.all_names.insert(full.clone());
            if xref > 0 {
                out.by_xref.insert(xref, full.clone());
            }
        }
        if let Some(kids) = node.get_dict("Kids")?
            && kids.is_array()?
        {
            walk_fields_array(&kids, &full, depth + 1, budget, active, out)?;
        }
        if xref > 0 {
            active.remove(&xref);
        }
    }
    Ok(())
}

/// Ensures `/AcroForm` exists as an **indirect** dictionary with `/Fields`, `/DR`, and `/DA`
/// (owner 2026-12-14 decision). Existing `/AcroForm` gets `/DR` and `/DA` filled in only if
/// missing (plus the requested Base-14 font in `/DR /Font` if missing).
fn ensure_acroform(
    doc: &mut mupdf::pdf::PdfDocument,
    needed_font: Option<FieldFont>,
) -> Result<PdfObject, EngineError> {
    let mut catalog = doc.catalog()?;
    let existing = catalog.get_dict("AcroForm")?;
    let mut acroform = match existing {
        Some(af) if !af.is_null()? => {
            if !af.is_dict()? {
                return Err(EngineError::InvalidEdit("malformed AcroForm"));
            }
            af
        }
        _ => {
            let mut af = doc.new_dict()?;
            af.dict_put("Fields", doc.new_array()?)?;
            af.dict_put("DA", PdfObject::new_string("/Helv 12 Tf 0 g")?)?;
            let dr = build_default_dr(doc)?;
            af.dict_put("DR", dr)?;
            let af_ref = doc.add_object(&af)?;
            catalog.dict_put("AcroForm", af_ref.try_clone()?)?;
            return Ok(af_ref);
        }
    };

    match acroform.get_dict("Fields")? {
        Some(f) if !f.is_null()? => {
            if !f.is_array()? {
                return Err(EngineError::InvalidEdit("AcroForm /Fields is not an array"));
            }
        }
        _ => {
            acroform.dict_put("Fields", doc.new_array()?)?;
        }
    }

    if acroform.get_dict("DA")?.is_none() {
        acroform.dict_put("DA", PdfObject::new_string("/Helv 12 Tf 0 g")?)?;
    }

    match acroform.get_dict("DR")? {
        Some(mut dr) if dr.is_dict()? => match dr.get_dict("Font")? {
            Some(mut fonts) if fonts.is_dict()? => {
                if let Some(font) = needed_font {
                    let (short, base14) = font_short_and_base14(font);
                    if fonts.get_dict(short)?.is_none() {
                        let f = Font::new(base14)?;
                        let f_obj = doc.add_simple_font(&f, SimpleFontEncoding::Latin)?;
                        fonts.dict_put(short, f_obj)?;
                    }
                }
            }
            _ => {
                let fonts = build_default_font_dict(doc)?;
                dr.dict_put("Font", fonts)?;
            }
        },
        _ => {
            let dr = build_default_dr(doc)?;
            acroform.dict_put("DR", dr)?;
        }
    }

    Ok(acroform)
}

fn build_default_dr(doc: &mut mupdf::pdf::PdfDocument) -> Result<PdfObject, EngineError> {
    let mut dr = doc.new_dict()?;
    let fonts = build_default_font_dict(doc)?;
    dr.dict_put("Font", fonts)?;
    Ok(dr)
}

fn build_default_font_dict(doc: &mut mupdf::pdf::PdfDocument) -> Result<PdfObject, EngineError> {
    let mut fonts = doc.new_dict()?;
    for font in [FieldFont::Helvetica, FieldFont::Times, FieldFont::Courier] {
        let (short, base14) = font_short_and_base14(font);
        let f = Font::new(base14)?;
        let f_obj = doc.add_simple_font(&f, SimpleFontEncoding::Latin)?;
        fonts.dict_put(short, f_obj)?;
    }
    Ok(fonts)
}

fn font_short_and_base14(font: FieldFont) -> (&'static str, &'static str) {
    match font {
        FieldFont::Helvetica => ("Helv", "Helvetica"),
        FieldFont::Times => ("TiRo", "Times-Roman"),
        FieldFont::Courier => ("Cour", "Courier"),
    }
}

fn next_default_field_name(kind: NewFieldKind, existing: &HashSet<String>) -> String {
    let prefix = match kind {
        NewFieldKind::Text => "Text",
        NewFieldKind::Checkbox => "Check",
        NewFieldKind::Radio => "Radio",
        NewFieldKind::Combo => "Choice",
        NewFieldKind::List => "List",
        NewFieldKind::Signature => "Signature",
    };
    for n in 1u32.. {
        let candidate = format!("{prefix}{n}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    format!("{prefix}1")
}

fn next_default_radio_export(used: &HashSet<String>) -> String {
    for n in 1u32.. {
        let candidate = format!("Choice{n}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    "Choice1".to_owned()
}

fn collect_radio_group_on_states(
    doc: &mupdf::pdf::PdfDocument,
    parent_xref: i32,
) -> Result<HashSet<String>, EngineError> {
    let mut out = HashSet::new();
    let Some(parent) = doc.xref_object(parent_xref)? else {
        return Ok(out);
    };
    if let Some(kids) = parent.get_dict("Kids")?
        && kids.is_array()?
    {
        for i in 0..kids.len()?.min(MAX_FIELDS_PER_PAGE as usize) {
            if let Some(kid) = kids.get_array(i as i32)?
                && let Some(on) = on_state(&kid)?
            {
                out.insert(on);
            }
        }
    }
    Ok(out)
}

fn format_da(font: FieldFont, size: f32, color: Rgb) -> String {
    let (short, _) = font_short_and_base14(font);
    let mut out = Vec::with_capacity(32);
    out.push(b'/');
    out.extend_from_slice(short.as_bytes());
    out.push(b' ');
    push_pdf_num(&mut out, size);
    out.extend_from_slice(b" Tf ");
    if color.r == 0 && color.g == 0 && color.b == 0 {
        out.extend_from_slice(b"0 g");
    } else {
        push_pdf_num(&mut out, f32::from(color.r) / 255.0);
        out.push(b' ');
        push_pdf_num(&mut out, f32::from(color.g) / 255.0);
        out.push(b' ');
        push_pdf_num(&mut out, f32::from(color.b) / 255.0);
        out.extend_from_slice(b" rg");
    }
    String::from_utf8(out).unwrap_or_else(|_| "/Helv 12 Tf 0 g".to_owned())
}

fn align_to_quadding(align: TextAlign) -> i32 {
    match align {
        TextAlign::Left => 0,
        TextAlign::Center => 1,
        TextAlign::Right => 2,
    }
}

fn border_style_name(style: FieldBorderStyle) -> &'static str {
    match style {
        FieldBorderStyle::Solid => "S",
        FieldBorderStyle::Dashed => "D",
        FieldBorderStyle::Beveled => "B",
        FieldBorderStyle::Inset => "I",
        FieldBorderStyle::Underline => "U",
    }
}

fn rgb_array(doc: &mut mupdf::pdf::PdfDocument, rgb: Rgb) -> Result<PdfObject, EngineError> {
    let mut arr = doc.new_array_with_capacity(3)?;
    arr.array_push(PdfObject::new_real(f32::from(rgb.r) / 255.0)?)?;
    arr.array_push(PdfObject::new_real(f32::from(rgb.g) / 255.0)?)?;
    arr.array_push(PdfObject::new_real(f32::from(rgb.b) / 255.0)?)?;
    Ok(arr)
}

fn build_opt_array(
    doc: &mut mupdf::pdf::PdfDocument,
    options: &[FieldOption],
) -> Result<PdfObject, EngineError> {
    let mut arr = doc.new_array_with_capacity(options.len() as i32)?;
    for opt in options {
        if opt.value == opt.label {
            arr.array_push(PdfObject::new_string(&opt.value)?)?;
        } else {
            let mut pair = doc.new_array_with_capacity(2)?;
            pair.array_push(PdfObject::new_string(&opt.value)?)?;
            pair.array_push(PdfObject::new_string(&opt.label)?)?;
            arr.array_push(pair)?;
        }
    }
    Ok(arr)
}

fn apply_new_widget_style(
    doc: &mut mupdf::pdf::PdfDocument,
    annot: &mut mupdf::pdf::PdfAnnotation,
    widget_obj: &mut PdfObject,
    rect: Rect,
    properties: &NewFieldProperties,
    da: Option<&str>,
) -> Result<(), EngineError> {
    annot.set_rect(binding_rect(rect))?;
    let mut flags = AnnotationFlags::empty();
    if properties.print {
        flags |= AnnotationFlags::IS_PRINT;
    }
    if properties.hidden {
        flags |= AnnotationFlags::IS_HIDDEN;
    }
    annot.set_flags(flags)?;

    if properties.border_color.is_some() || properties.background_color.is_some() {
        let mut mk = doc.new_dict()?;
        if let Some(bc) = properties.border_color {
            mk.dict_put("BC", rgb_array(doc, bc)?)?;
        }
        if let Some(bg) = properties.background_color {
            mk.dict_put("BG", rgb_array(doc, bg)?)?;
        }
        widget_obj.dict_put("MK", mk)?;
    }

    let mut bs = doc.new_dict()?;
    bs.dict_put("W", PdfObject::new_real(properties.border_width)?)?;
    bs.dict_put(
        "S",
        PdfObject::new_name(border_style_name(properties.border_style))?,
    )?;
    if properties.border_style == FieldBorderStyle::Dashed {
        let mut dash = doc.new_array_with_capacity(1)?;
        dash.array_push(PdfObject::new_int(3)?)?;
        bs.dict_put("D", dash)?;
    }
    widget_obj.dict_put("BS", bs)?;

    if let Some(da_str) = da {
        widget_obj.dict_put("DA", PdfObject::new_string(da_str)?)?;
    }
    Ok(())
}

/// Removes `/Encoding` from any `/BaseFont /ZapfDingbats` font dictionary in the widget's
/// `/AP /N` resources (and `/AcroForm /DR /Font`), fixing Edge rendering checkmarks as ⊠
/// (owner 2026-12-15 decision). Pure safe Rust via `PdfObject`.
fn strip_zapf_dingbats_encoding(
    doc: &mupdf::pdf::PdfDocument,
    widget: &PdfObject,
) -> Result<(), EngineError> {
    if let Some(ap) = widget.get_dict("AP")?
        && let Some(ap_n) = ap.get_dict("N")?
    {
        if ap_n.is_stream()? {
            strip_zapf_from_form_resources(&ap_n)?;
        } else if ap_n.is_dict()? {
            for i in 0..ap_n.dict_len()? {
                if let Some(state_stream) = ap_n.get_dict_val(i as i32)? {
                    strip_zapf_from_form_resources(&state_stream)?;
                }
            }
        }
    }
    if let Some(acroform) = doc.catalog()?.get_dict("AcroForm")?
        && acroform.is_dict()?
        && let Some(dr) = acroform.get_dict("DR")?
        && dr.is_dict()?
        && let Some(fonts) = dr.get_dict("Font")?
        && fonts.is_dict()?
    {
        strip_zapf_from_font_dict(&fonts)?;
    }
    Ok(())
}

fn strip_zapf_from_form_resources(form: &PdfObject) -> Result<(), EngineError> {
    if let Some(res) = form.get_dict("Resources")?
        && res.is_dict()?
        && let Some(fonts) = res.get_dict("Font")?
        && fonts.is_dict()?
    {
        strip_zapf_from_font_dict(&fonts)?;
    }
    Ok(())
}

fn strip_zapf_from_font_dict(fonts: &PdfObject) -> Result<(), EngineError> {
    for i in 0..fonts.dict_len()? {
        if let Some(mut font) = fonts.get_dict_val(i as i32)?
            && font.is_dict()?
            && font
                .get_dict("BaseFont")?
                .and_then(|bf| bf.as_name().ok())
                .is_some_and(|name| name == b"ZapfDingbats")
        {
            font.dict_delete("Encoding")?;
        }
    }
    Ok(())
}

/// Draws a border/background-only Form XObject `/AP /N` for an unsigned signature field
/// (owner 2026-12-14 decision): no MuPDF arrow, no fonts, empty stream when neither background
/// nor border is configured.
fn write_signature_appearance(
    doc: &mut mupdf::pdf::PdfDocument,
    widget_obj: &mut PdfObject,
) -> Result<(), EngineError> {
    let (width, height) = read_pdf_rect_size(widget_obj)?;

    let mk = widget_obj.get_dict("MK")?;
    let bg = mk
        .as_ref()
        .and_then(|d| d.get_dict("BG").ok().flatten())
        .and_then(|arr| read_pdf_color(&arr));
    let bc = mk
        .as_ref()
        .and_then(|d| d.get_dict("BC").ok().flatten())
        .and_then(|arr| read_pdf_color(&arr));

    let bs = widget_obj.get_dict("BS")?;
    let border_width = bs
        .as_ref()
        .and_then(|d| d.get_dict("W").ok().flatten())
        .and_then(|w| w.as_float().ok())
        .filter(|w| w.is_finite() && *w >= 0.0)
        .unwrap_or(1.0);
    let border_style = bs
        .as_ref()
        .and_then(|d| d.get_dict("S").ok().flatten())
        .and_then(|s| s.as_name().ok())
        .unwrap_or_else(|| b"S".to_vec());
    let dash_array: Vec<f32> = bs
        .as_ref()
        .and_then(|d| d.get_dict("D").ok().flatten())
        .filter(|d| d.is_array().unwrap_or(false))
        .map(|d| {
            let len = d.len().unwrap_or(0).min(16);
            (0..len)
                .filter_map(|i| d.get_array(i as i32).ok().flatten()?.as_float().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
                .collect()
        })
        .unwrap_or_default();

    let mut content = Vec::new();
    if width > 0.0 && height > 0.0 {
        if let Some(bg_color) = &bg {
            content.extend_from_slice(b"q\n");
            push_color_op(&mut content, bg_color, false);
            content.extend_from_slice(b"0 0 ");
            push_pdf_num(&mut content, width);
            content.push(b' ');
            push_pdf_num(&mut content, height);
            content.extend_from_slice(b" re\nf\nQ\n");
        }
        if let Some(bc_color) = &bc
            && border_width > 0.0
        {
            content.extend_from_slice(b"q\n");
            push_pdf_num(&mut content, border_width);
            content.extend_from_slice(b" w\n");
            push_color_op(&mut content, bc_color, true);

            let half = border_width / 2.0;
            match border_style.as_slice() {
                b"U" => {
                    content.extend_from_slice(b"0 ");
                    push_pdf_num(&mut content, half);
                    content.extend_from_slice(b" m\n");
                    push_pdf_num(&mut content, width);
                    content.push(b' ');
                    push_pdf_num(&mut content, half);
                    content.extend_from_slice(b" l\nS\n");
                }
                b"D" => {
                    content.push(b'[');
                    if dash_array.is_empty() {
                        content.push(b'3');
                    } else {
                        for (i, &v) in dash_array.iter().enumerate() {
                            if i > 0 {
                                content.push(b' ');
                            }
                            push_pdf_num(&mut content, v);
                        }
                    }
                    content.extend_from_slice(b"] 0 d\n");
                    push_stroked_inset_rect(&mut content, width, height, border_width);
                }
                b"B" | b"I" => {
                    push_stroked_inset_rect(&mut content, width, height, border_width);
                    // Draw subtle inner 3D bevel highlight/shadow when box is large enough.
                    let inset = border_width;
                    if width > inset * 4.0 && height > inset * 4.0 {
                        let (top_left, bottom_right) = if border_style.as_slice() == b"B" {
                            (0.9_f32, 0.4_f32)
                        } else {
                            (0.4_f32, 0.9_f32)
                        };
                        let w2 = inset * 2.0;
                        // Top + left bevel
                        push_pdf_num(&mut content, top_left);
                        content.extend_from_slice(b" g\n");
                        push_bevel_poly(
                            &mut content,
                            &[
                                (inset, inset),
                                (inset, height - inset),
                                (width - inset, height - inset),
                                (width - w2, height - w2),
                                (w2, height - w2),
                                (w2, w2),
                            ],
                        );
                        // Bottom + right bevel
                        push_pdf_num(&mut content, bottom_right);
                        content.extend_from_slice(b" g\n");
                        push_bevel_poly(
                            &mut content,
                            &[
                                (width - inset, height - inset),
                                (width - inset, inset),
                                (inset, inset),
                                (w2, w2),
                                (width - w2, w2),
                                (width - w2, height - w2),
                            ],
                        );
                    }
                }
                _ => {
                    push_stroked_inset_rect(&mut content, width, height, border_width);
                }
            }
            content.extend_from_slice(b"Q\n");
        }
    }

    let mut form_dict = doc.new_dict()?;
    form_dict.dict_put("Type", PdfObject::new_name("XObject")?)?;
    form_dict.dict_put("Subtype", PdfObject::new_name("Form")?)?;
    form_dict.dict_put("FormType", PdfObject::new_int(1)?)?;
    let mut bbox = doc.new_array_with_capacity(4)?;
    bbox.array_push(PdfObject::new_real(0.0)?)?;
    bbox.array_push(PdfObject::new_real(0.0)?)?;
    bbox.array_push(PdfObject::new_real(width)?)?;
    bbox.array_push(PdfObject::new_real(height)?)?;
    form_dict.dict_put("BBox", bbox)?;

    let buf = Buffer::from_bytes(&content)?;
    let stream = doc.add_stream(&buf, Some(&form_dict), false)?;
    let mut ap = doc.new_dict()?;
    ap.dict_put("N", stream)?;
    widget_obj.dict_put("AP", ap)?;
    Ok(())
}

fn push_stroked_inset_rect(out: &mut Vec<u8>, width: f32, height: f32, border_width: f32) {
    let half = border_width / 2.0;
    let rw = (width - border_width).max(0.0);
    let rh = (height - border_width).max(0.0);
    push_pdf_num(out, half);
    out.push(b' ');
    push_pdf_num(out, half);
    out.push(b' ');
    push_pdf_num(out, rw);
    out.push(b' ');
    push_pdf_num(out, rh);
    out.extend_from_slice(b" re\nS\n");
}

fn push_bevel_poly(out: &mut Vec<u8>, pts: &[(f32, f32)]) {
    for (idx, &(x, y)) in pts.iter().enumerate() {
        push_pdf_num(out, x);
        out.push(b' ');
        push_pdf_num(out, y);
        out.extend_from_slice(if idx == 0 { b" m\n" } else { b" l\n" });
    }
    out.extend_from_slice(b"f\n");
}

enum PdfColorValue {
    Gray(f32),
    Rgb(f32, f32, f32),
    Cmyk(f32, f32, f32, f32),
}

fn read_pdf_color(arr: &PdfObject) -> Option<PdfColorValue> {
    if !arr.is_array().ok()? {
        return None;
    }
    let vals: Vec<f32> = (0..arr.len().ok()?.min(4))
        .filter_map(|i| arr.get_array(i as i32).ok().flatten()?.as_float().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0))
        .collect();
    match vals.as_slice() {
        [g] => Some(PdfColorValue::Gray(*g)),
        [r, g, b] => Some(PdfColorValue::Rgb(*r, *g, *b)),
        [c, m, y, k] => Some(PdfColorValue::Cmyk(*c, *m, *y, *k)),
        _ => None,
    }
}

fn push_color_op(out: &mut Vec<u8>, color: &PdfColorValue, stroke: bool) {
    match *color {
        PdfColorValue::Gray(g) => {
            push_pdf_num(out, g);
            out.extend_from_slice(if stroke { b" G\n" } else { b" g\n" });
        }
        PdfColorValue::Rgb(r, g, b) => {
            push_pdf_num(out, r);
            out.push(b' ');
            push_pdf_num(out, g);
            out.push(b' ');
            push_pdf_num(out, b);
            out.extend_from_slice(if stroke { b" RG\n" } else { b" rg\n" });
        }
        PdfColorValue::Cmyk(c, m, y, k) => {
            push_pdf_num(out, c);
            out.push(b' ');
            push_pdf_num(out, m);
            out.push(b' ');
            push_pdf_num(out, y);
            out.push(b' ');
            push_pdf_num(out, k);
            out.extend_from_slice(if stroke { b" K\n" } else { b" k\n" });
        }
    }
}

fn read_pdf_rect_size(widget_obj: &PdfObject) -> Result<(f32, f32), EngineError> {
    let Some(rect) = widget_obj.get_dict("Rect")? else {
        return Ok((0.0, 0.0));
    };
    if !rect.is_array()? || rect.len()? < 4 {
        return Ok((0.0, 0.0));
    }
    let x0 = rect
        .get_array(0)?
        .and_then(|v| v.as_float().ok())
        .unwrap_or(0.0);
    let y0 = rect
        .get_array(1)?
        .and_then(|v| v.as_float().ok())
        .unwrap_or(0.0);
    let x1 = rect
        .get_array(2)?
        .and_then(|v| v.as_float().ok())
        .unwrap_or(0.0);
    let y1 = rect
        .get_array(3)?
        .and_then(|v| v.as_float().ok())
        .unwrap_or(0.0);
    let w = (x1 - x0).abs();
    let h = (y1 - y0).abs();
    if !w.is_finite() || !h.is_finite() {
        return Ok((0.0, 0.0));
    }
    Ok((w, h))
}

pub(super) fn check_rect_in_page(
    page: &mupdf::pdf::PdfPage,
    rect: Rect,
) -> Result<(), EngineError> {
    let bounds = page.bounds()?;
    if rect.x0 < bounds.x0 || rect.y0 < bounds.y0 || rect.x1 > bounds.x1 || rect.y1 > bounds.y1 {
        return Err(EngineError::InvalidEdit(
            "field rectangle is outside page bounds",
        ));
    }
    Ok(())
}

fn count_page_widgets(
    doc: &mupdf::pdf::PdfDocument,
    page_index: u32,
) -> Result<usize, EngineError> {
    #[cfg(test)]
    count_walk();
    let page_obj = doc.find_page(
        i32::try_from(page_index).map_err(|_| EngineError::PageOutOfRange(page_index))?,
    )?;
    let Some(annots) = page_obj.get_dict("Annots")? else {
        return Ok(0);
    };
    if !annots.is_array()? {
        return Ok(0);
    }
    let mut count = 0usize;
    let len = annots.len()?.min(MAX_GROUP_WIDGETS);
    for i in 0..len {
        if let Some(item) = annots.get_array(i as i32)?
            && is_widget_dict(&item)?
        {
            count += 1;
        }
    }
    Ok(count)
}

fn page_annots_contains(page_obj: &PdfObject, wanted_xref: i32) -> Result<bool, EngineError> {
    let Some(annots) = page_obj.get_dict("Annots")? else {
        return Ok(false);
    };
    if !annots.is_array()? {
        return Ok(false);
    }
    let len = annots.len()?.min(MAX_GROUP_WIDGETS);
    for i in 0..len {
        if let Some(item) = annots.get_array(i as i32)?
            && item.is_indirect()?
            && item.as_indirect()? == wanted_xref
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_widget_dict(obj: &PdfObject) -> Result<bool, EngineError> {
    if !obj.is_dict()? {
        return Ok(false);
    }
    Ok(obj
        .get_dict("Subtype")?
        .and_then(|s| s.as_name().ok())
        .is_some_and(|name| name == b"Widget"))
}

fn has_normal_appearance(widget_obj: &PdfObject) -> Result<bool, EngineError> {
    Ok(widget_obj
        .get_dict("AP")?
        .and_then(|ap| ap.get_dict("N").ok().flatten())
        .is_some())
}

/// Strictly resolves the field head (first ancestor with `/T`) and ancestor `/T` prefix,
/// rejecting any `/Parent` cycle or depth overflow.
fn resolve_field_head_strict(start: &PdfObject) -> Result<(PdfObject, i32, String), EngineError> {
    let mut visited = HashSet::new();
    let mut chain: Vec<(PdfObject, i32, Option<String>)> = Vec::new();
    let mut node = start.try_clone()?;

    for _ in 0..=MAX_FIELD_DEPTH {
        let xref = if node.is_indirect()? {
            node.as_indirect()?
        } else {
            0
        };
        if xref > 0 && !visited.insert(xref) {
            return Err(EngineError::TooComplex);
        }
        let t = node
            .get_dict("T")?
            .and_then(|o| o.as_string().ok())
            .filter(|s| !s.is_empty());
        chain.push((node.try_clone()?, xref, t));
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => {
                if chain.len() > MAX_FIELD_DEPTH {
                    return Err(EngineError::TooComplex);
                }
                node = parent;
            }
            _ => break,
        }
    }

    let head_idx = chain.iter().position(|(_, _, t)| t.is_some()).unwrap_or(0);
    let (head_obj, head_xref, _) = &chain[head_idx];
    let prefix_parts: Vec<&str> = chain[head_idx + 1..]
        .iter()
        .rev()
        .filter_map(|(_, _, t)| t.as_deref())
        .collect();
    Ok((head_obj.try_clone()?, *head_xref, prefix_parts.join(".")))
}

/// Collects all widget xrefs beneath `head` (cycle-safe, bounded).
fn collect_head_widget_xrefs(
    head: &PdfObject,
    fallback_xref: i32,
) -> Result<Vec<i32>, EngineError> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let mut budget = MAX_GROUP_WIDGETS;
    collect_kids_widgets(head, 0, &mut budget, &mut visited, &mut out)?;
    if out.is_empty() && fallback_xref > 0 {
        out.push(fallback_xref);
    }
    Ok(out)
}

fn collect_kids_widgets(
    node: &PdfObject,
    depth: usize,
    budget: &mut usize,
    visited: &mut HashSet<i32>,
    out: &mut Vec<i32>,
) -> Result<(), EngineError> {
    if depth > MAX_FIELD_DEPTH || *budget == 0 {
        return Err(EngineError::TooComplex);
    }
    *budget -= 1;
    let xref = if node.is_indirect()? {
        node.as_indirect()?
    } else {
        0
    };
    if xref > 0 && !visited.insert(xref) {
        return Err(EngineError::TooComplex);
    }
    if let Some(kids) = node.get_dict("Kids")?
        && kids.is_array()?
    {
        for i in 0..kids.len()? {
            if let Some(kid) = kids.get_array(i as i32)?
                && kid.is_dict()?
            {
                collect_kids_widgets(&kid, depth + 1, budget, visited, out)?;
            }
        }
        return Ok(());
    }
    if xref > 0 && is_widget_dict(node)? {
        out.push(xref);
    }
    Ok(())
}

fn classify_editable_kind(widget_obj: &PdfObject) -> Result<EditableKind, EngineError> {
    let Some(ft) = read_inheritable_name(widget_obj, "FT")? else {
        return Err(EngineError::InvalidEdit("form field has no /FT"));
    };
    let ff = read_inheritable_int(widget_obj, "Ff")?.unwrap_or(0);
    match ft.as_slice() {
        b"Tx" => Ok(EditableKind::Text),
        b"Btn" => {
            if ff & FF_PUSH_BUTTON != 0 {
                Err(EngineError::InvalidEdit(
                    "push button fields cannot be edited",
                ))
            } else if ff & FF_RADIO != 0 {
                Ok(EditableKind::Radio)
            } else {
                Ok(EditableKind::Checkbox)
            }
        }
        b"Ch" => {
            if ff & FF_COMBO != 0 {
                Ok(EditableKind::Combo)
            } else {
                Ok(EditableKind::List)
            }
        }
        b"Sig" => Ok(EditableKind::Signature),
        _ => Err(EngineError::InvalidEdit("unsupported form field kind")),
    }
}

fn read_inheritable_name(obj: &PdfObject, key: &str) -> Result<Option<Vec<u8>>, EngineError> {
    let mut visited = HashSet::new();
    let mut node = obj.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if node.is_indirect()? && !visited.insert(node.as_indirect()?) {
            return Err(EngineError::TooComplex);
        }
        if let Some(val) = node.get_dict(key)?
            && val.is_name()?
        {
            return Ok(Some(val.as_name()?));
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(None)
}

fn read_inheritable_int(obj: &PdfObject, key: &str) -> Result<Option<i32>, EngineError> {
    let mut visited = HashSet::new();
    let mut node = obj.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if node.is_indirect()? && !visited.insert(node.as_indirect()?) {
            return Err(EngineError::TooComplex);
        }
        if let Some(val) = node.get_dict(key)?
            && let Ok(n) = val.as_int()
        {
            return Ok(Some(n));
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(None)
}

fn remove_indirect_from_array(arr: &mut PdfObject, target_xref: i32) -> Result<(), EngineError> {
    let mut i = arr.len()?;
    while i > 0 {
        i -= 1;
        if let Some(item) = arr.get_array(i as i32)?
            && item.is_indirect()?
            && item.as_indirect()? == target_xref
        {
            arr.array_delete(i as i32)?;
        }
    }
    Ok(())
}

fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

// ============================================================================
// Read-only editable field property extraction (B7-05, #687, ADR 0030)
// ============================================================================

fn read_editable_field(
    doc: &mupdf::pdf::PdfDocument,
    widget: &PdfWidget,
) -> Result<Option<EditableFormField>, EngineError> {
    let raw_xref = widget.xref()?;
    let Some(id_num) = u32::try_from(raw_xref).ok().filter(|&n| n > 0) else {
        return Ok(None);
    };
    let annot = widget.annotation();
    let widget_obj = annot.object();

    let Ok((head, head_xref, raw_prefix)) = resolve_field_head_strict(&widget_obj) else {
        return Ok(None);
    };
    let Ok(editable_kind) = classify_editable_kind(&widget_obj) else {
        return Ok(None);
    };
    let kind = match editable_kind {
        EditableKind::Text => NewFieldKind::Text,
        EditableKind::Checkbox => NewFieldKind::Checkbox,
        EditableKind::Radio => NewFieldKind::Radio,
        EditableKind::Combo => NewFieldKind::Combo,
        EditableKind::List => NewFieldKind::List,
        EditableKind::Signature => NewFieldKind::Signature,
    };

    // Only unsigned signature fields are editable.
    if kind == NewFieldKind::Signature && signature_field_is_signed(&widget_obj, &head)? {
        return Ok(None);
    }

    let raw_rect = annot.rect()?;
    let rect = Rect {
        x0: raw_rect.x0.min(raw_rect.x1),
        y0: raw_rect.y0.min(raw_rect.y1),
        x1: raw_rect.x0.max(raw_rect.x1),
        y1: raw_rect.y0.max(raw_rect.y1),
    };
    if [rect.x0, rect.y0, rect.x1, rect.y1]
        .iter()
        .any(|v| !v.is_finite() || v.abs() > MAX_PAGE_SIDE_PT)
    {
        return Ok(None);
    }

    let Ok(group_xrefs) = collect_head_widget_xrefs(&head, raw_xref) else {
        return Ok(None);
    };
    let widget_count = u32::try_from(group_xrefs.len().clamp(1, MAX_PAGE_COUNT as usize))
        .unwrap_or(MAX_PAGE_COUNT);

    let group_num = u32::try_from(head_xref)
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(id_num);

    let name = head
        .get_dict("T")?
        .and_then(|o| o.as_string().ok())
        .map(|s| clean_field_text(&s, MAX_FIELD_NAME_BYTES as usize, false).0)
        .unwrap_or_default();
    let ancestor_prefix = clean_field_text(&raw_prefix, MAX_TEXT_BYTES as usize, false).0;
    let tooltip = head
        .get_dict("TU")?
        .or(widget_obj.get_dict("TU")?)
        .and_then(|o| o.as_string().ok())
        .map(|s| clean_display_text(&s, MAX_FIELD_TOOLTIP_BYTES as usize))
        .unwrap_or_default();

    let ff = read_inheritable_int(&widget_obj, "Ff")?.unwrap_or(0);
    let read_only = ff & FF_READ_ONLY != 0;
    let required = ff & FF_REQUIRED != 0;
    let multiline = kind == NewFieldKind::Text && (ff & FF_MULTILINE != 0);
    let password = kind == NewFieldKind::Text && (ff & FF_PASSWORD != 0);
    let comb = kind == NewFieldKind::Text && (ff & FF_COMB != 0);
    let do_not_scroll = kind == NewFieldKind::Text && (ff & FF_DO_NOT_SCROLL != 0);
    let do_not_spell_check = kind == NewFieldKind::Text && (ff & FF_DO_NOT_SPELL_CHECK != 0);
    let editable = kind == NewFieldKind::Combo && (ff & FF_EDIT != 0);

    let flags = annot.flags()?;
    let print = flags.contains(AnnotationFlags::IS_PRINT);
    let hidden = flags.contains(AnnotationFlags::IS_HIDDEN);

    let mk = widget_obj.get_dict("MK")?;
    let border_color = read_mk_color(mk.as_ref(), "BC")?;
    let background_color = read_mk_color(mk.as_ref(), "BG")?;
    let (border_width, border_style) = read_widget_border(&widget_obj)?;

    let (font, font_size, text_color) = if kind == NewFieldKind::Signature {
        (None, None, FieldTextColorValue::Other)
    } else {
        match read_effective_da_string(doc, &widget_obj)? {
            Some(da) => parse_da_properties(&da),
            None => (None, None, FieldTextColorValue::Other),
        }
    };

    let default_value = if matches!(
        kind,
        NewFieldKind::Text | NewFieldKind::Combo | NewFieldKind::List
    ) && !password
    {
        read_inheritable_string(&widget_obj, "DV")?
            .map(|raw| clean_field_text(&raw, MAX_FIELD_VALUE_BYTES as usize, multiline).0)
            .unwrap_or_default()
    } else {
        String::new()
    };

    let max_len = if kind == NewFieldKind::Text {
        read_inheritable_max_len(&widget_obj)?
    } else {
        FieldMaxLenValue::Unlimited
    };

    let align = if kind == NewFieldKind::Text {
        read_inheritable_align(&widget_obj)?
    } else {
        None
    };

    let (export_value, checked) = if matches!(kind, NewFieldKind::Checkbox | NewFieldKind::Radio) {
        let export = on_state(&widget_obj)?
            .map(|s| clean_field_text(&s, MAX_FIELD_NAME_BYTES as usize, false).0)
            .filter(|s| !s.is_empty());
        let default_state = match read_inheritable_name_or_string(&widget_obj, "DV")? {
            Some(dv) => dv,
            None => button_state(&widget_obj)?,
        };
        let is_checked = export.as_deref().is_some_and(|exp| default_state == exp);
        (export, is_checked)
    } else {
        (None, false)
    };

    let options = if matches!(kind, NewFieldKind::Combo | NewFieldKind::List) {
        raw_options(&widget_obj)?
            .into_iter()
            .take(MAX_FIELD_OPTIONS as usize)
            .map(|(_, opt)| opt)
            .collect()
    } else {
        Vec::new()
    };

    Ok(Some(EditableFormField {
        id: FieldId(id_num),
        group: FieldId(group_num),
        widget_count,
        kind,
        rect,
        has_script: has_script(&widget_obj)?,
        password,
        name,
        ancestor_prefix,
        tooltip,
        read_only,
        required,
        print,
        hidden,
        border_color,
        background_color,
        border_width,
        border_style,
        font,
        font_size,
        text_color,
        default_value,
        multiline,
        max_len,
        comb,
        align,
        do_not_scroll,
        do_not_spell_check,
        export_value,
        checked,
        options,
        editable,
    }))
}

fn signature_field_is_signed(
    widget_obj: &PdfObject,
    head: &PdfObject,
) -> Result<bool, EngineError> {
    for obj in [widget_obj, head] {
        if let Some(v) = obj.get_dict("V")?
            && !v.is_null()?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn read_mk_color(mk: Option<&PdfObject>, key: &str) -> Result<FieldColorValue, EngineError> {
    let Some(mk_dict) = mk else {
        return Ok(FieldColorValue::Transparent);
    };
    if mk_dict.is_null()? {
        return Ok(FieldColorValue::Transparent);
    }
    if !mk_dict.is_dict()? {
        return Ok(FieldColorValue::Other);
    }
    let Some(color_obj) = mk_dict.get_dict(key)? else {
        return Ok(FieldColorValue::Transparent);
    };
    if color_obj.is_null()? {
        return Ok(FieldColorValue::Transparent);
    }
    if !color_obj.is_array()? {
        return Ok(FieldColorValue::Other);
    }
    let len = color_obj.len()?;
    if len == 0 {
        return Ok(FieldColorValue::Transparent);
    }
    if len != 1 && len != 3 {
        return Ok(FieldColorValue::Other);
    }
    let mut vals = Vec::with_capacity(len);
    for i in 0..len {
        let Some(item) = color_obj.get_array(i as i32)? else {
            return Ok(FieldColorValue::Other);
        };
        let Ok(v) = item.as_float() else {
            return Ok(FieldColorValue::Other);
        };
        if !v.is_finite() {
            return Ok(FieldColorValue::Other);
        }
        vals.push(v);
    }
    Ok(match vals.as_slice() {
        [g] => {
            let b = float_to_u8(*g);
            FieldColorValue::Rgb(Rgb { r: b, g: b, b })
        }
        [r, g, b] => FieldColorValue::Rgb(Rgb {
            r: float_to_u8(*r),
            g: float_to_u8(*g),
            b: float_to_u8(*b),
        }),
        _ => FieldColorValue::Other,
    })
}

fn read_widget_border(
    widget_obj: &PdfObject,
) -> Result<(Option<f32>, Option<FieldBorderStyle>), EngineError> {
    if let Some(bs) = widget_obj.get_dict("BS")?
        && !bs.is_null()?
    {
        if !bs.is_dict()? {
            return Ok((None, None));
        }
        let width = match bs.get_dict("W")? {
            None => Some(1.0),
            Some(obj) if obj.is_null()? => Some(1.0),
            Some(obj) => obj.as_float().ok().filter(|w| {
                w.is_finite() && (MIN_FIELD_BORDER_WIDTH_PT..=MAX_FIELD_BORDER_WIDTH_PT).contains(w)
            }),
        };
        let style = match bs.get_dict("S")? {
            None => Some(FieldBorderStyle::Solid),
            Some(obj) if obj.is_null()? => Some(FieldBorderStyle::Solid),
            Some(obj) if obj.is_name()? => match obj.as_name()?.as_slice() {
                b"S" => Some(FieldBorderStyle::Solid),
                b"D" => Some(FieldBorderStyle::Dashed),
                b"B" => Some(FieldBorderStyle::Beveled),
                b"I" => Some(FieldBorderStyle::Inset),
                b"U" => Some(FieldBorderStyle::Underline),
                _ => None,
            },
            Some(_) => None,
        };
        return Ok((width, style));
    }

    if let Some(border) = widget_obj.get_dict("Border")?
        && !border.is_null()?
    {
        if !border.is_array()? || border.len()? < 3 {
            return Ok((None, None));
        }
        let width = border
            .get_array(2)?
            .and_then(|v| v.as_float().ok())
            .filter(|w| {
                w.is_finite() && (MIN_FIELD_BORDER_WIDTH_PT..=MAX_FIELD_BORDER_WIDTH_PT).contains(w)
            });
        let style = if border.len()? >= 4
            && border
                .get_array(3)?
                .is_some_and(|d| d.is_array().unwrap_or(false) && d.len().unwrap_or(0) > 0)
        {
            Some(FieldBorderStyle::Dashed)
        } else {
            Some(FieldBorderStyle::Solid)
        };
        return Ok((width, style));
    }

    Ok((Some(1.0), Some(FieldBorderStyle::Solid)))
}

fn read_effective_da_string(
    doc: &mupdf::pdf::PdfDocument,
    widget_obj: &PdfObject,
) -> Result<Option<String>, EngineError> {
    if let Some(da) = read_inheritable_string(widget_obj, "DA")? {
        return Ok(Some(da));
    }
    if let Some(acroform) = doc.catalog()?.get_dict("AcroForm")?
        && acroform.is_dict()?
        && let Some(da) = acroform.get_dict("DA")?
        && da.is_string()?
    {
        return Ok(Some(da.as_string()?));
    }
    Ok(None)
}

fn read_inheritable_string(obj: &PdfObject, key: &str) -> Result<Option<String>, EngineError> {
    let mut visited = HashSet::new();
    let mut node = obj.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if node.is_indirect()? && !visited.insert(node.as_indirect()?) {
            return Err(EngineError::TooComplex);
        }
        if let Some(val) = node.get_dict(key)?
            && !val.is_null()?
        {
            return Ok(if val.is_string()? {
                Some(val.as_string()?)
            } else {
                None
            });
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(None)
}

fn read_inheritable_name_or_string(
    obj: &PdfObject,
    key: &str,
) -> Result<Option<String>, EngineError> {
    let mut visited = HashSet::new();
    let mut node = obj.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if node.is_indirect()? && !visited.insert(node.as_indirect()?) {
            return Err(EngineError::TooComplex);
        }
        if let Some(val) = node.get_dict(key)?
            && !val.is_null()?
        {
            let text = if val.is_name()? {
                Some(String::from_utf8_lossy(&val.as_name()?).into_owned())
            } else if val.is_string()? {
                Some(val.as_string()?)
            } else {
                None
            };
            return Ok(text
                .map(|s| clean_field_text(&s, MAX_FIELD_NAME_BYTES as usize, false).0)
                .filter(|s| !s.is_empty()));
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(None)
}

fn read_inheritable_max_len(obj: &PdfObject) -> Result<FieldMaxLenValue, EngineError> {
    let mut visited = HashSet::new();
    let mut node = obj.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if node.is_indirect()? && !visited.insert(node.as_indirect()?) {
            return Err(EngineError::TooComplex);
        }
        if let Some(val) = node.get_dict("MaxLen")?
            && !val.is_null()?
        {
            return Ok(match val.as_int() {
                Ok(n) if n >= 1 && (n as u32) <= MAX_FIELD_MAX_LEN => {
                    FieldMaxLenValue::Limit(n as u32)
                }
                _ => FieldMaxLenValue::Other,
            });
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(FieldMaxLenValue::Unlimited)
}

fn read_inheritable_align(obj: &PdfObject) -> Result<Option<TextAlign>, EngineError> {
    let mut visited = HashSet::new();
    let mut node = obj.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if node.is_indirect()? && !visited.insert(node.as_indirect()?) {
            return Err(EngineError::TooComplex);
        }
        if let Some(val) = node.get_dict("Q")?
            && !val.is_null()?
        {
            return Ok(match val.as_int() {
                Ok(0) => Some(TextAlign::Left),
                Ok(1) => Some(TextAlign::Center),
                Ok(2) => Some(TextAlign::Right),
                _ => None,
            });
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(Some(TextAlign::Left))
}

#[derive(Debug)]
enum DaOperand {
    Name(String),
    Number(f32),
}

/// Parses a PDF `/DA` string for standard font (`Helv`/`TiRo`/`Cour`), font size (`0` or
/// `4..=144`), and text color (Gray or RGB). Any unrecognized font, out-of-range size, or
/// CMYK/other color produces `None` / `FieldTextColorValue::Other`.
fn parse_da_properties(da: &str) -> (Option<FieldFont>, Option<f32>, FieldTextColorValue) {
    if da.len() > MAX_TEXT_BYTES as usize {
        return (None, None, FieldTextColorValue::Other);
    }
    let bytes = da.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<DaOperand> = Vec::new();
    let mut font: Option<FieldFont> = None;
    let mut font_size: Option<f32> = None;
    let mut text_color = FieldTextColorValue::Other;

    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
            continue;
        }
        if b == b'%' {
            while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
            continue;
        }
        if b == b'/' {
            pos += 1;
            let start = pos;
            while pos < bytes.len()
                && !bytes[pos].is_ascii_whitespace()
                && !matches!(
                    bytes[pos],
                    b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'%'
                )
            {
                pos += 1;
            }
            let name = String::from_utf8_lossy(&bytes[start..pos]).into_owned();
            if stack.len() < 16 {
                stack.push(DaOperand::Name(name));
            }
            continue;
        }
        if matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}') {
            // Skip delimiter token cleanly without panicking.
            pos += 1;
            stack.clear();
            continue;
        }
        let start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(
                bytes[pos],
                b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'%'
            )
        {
            pos += 1;
        }
        let token = &da[start..pos];
        if let Ok(num) = token.parse::<f32>()
            && num.is_finite()
        {
            if stack.len() < 16 {
                stack.push(DaOperand::Number(num));
            }
            continue;
        }

        // Operator token.
        match token {
            "Tf" => {
                if let [.., DaOperand::Name(name), DaOperand::Number(size)] = stack.as_slice() {
                    font = match name.as_str() {
                        "Helv" | "Helvetica" => Some(FieldFont::Helvetica),
                        "TiRo" | "Times-Roman" => Some(FieldFont::Times),
                        "Cour" | "Courier" => Some(FieldFont::Courier),
                        _ => None,
                    };
                    font_size = if *size == 0.0
                        || (MIN_FIELD_FONT_SIZE_PT..=MAX_FIELD_FONT_SIZE_PT).contains(size)
                    {
                        Some(*size)
                    } else {
                        None
                    };
                } else {
                    font = None;
                    font_size = None;
                }
            }
            "g" | "G" => {
                if let [.., DaOperand::Number(g)] = stack.as_slice() {
                    let c = float_to_u8(*g);
                    text_color = FieldTextColorValue::Rgb(Rgb { r: c, g: c, b: c });
                } else {
                    text_color = FieldTextColorValue::Other;
                }
            }
            "rg" | "RG" => {
                if let [
                    ..,
                    DaOperand::Number(r),
                    DaOperand::Number(g),
                    DaOperand::Number(b),
                ] = stack.as_slice()
                {
                    text_color = FieldTextColorValue::Rgb(Rgb {
                        r: float_to_u8(*r),
                        g: float_to_u8(*g),
                        b: float_to_u8(*b),
                    });
                } else {
                    text_color = FieldTextColorValue::Other;
                }
            }
            "k" | "K" | "sc" | "SC" | "scn" | "SCN" | "cs" | "CS" => {
                text_color = FieldTextColorValue::Other;
            }
            _ => {}
        }
        stack.clear();
    }

    (font, font_size, text_color)
}
