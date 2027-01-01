//! Form fields (B2-09, docs/architecture/forms.md): listing a page's fields, filling them in, and
//! flattening the form into page content.
//!
//! Nothing is run here. The open document never has JavaScript enabled; a field is only told that
//! its value changed (`ignore_trigger_events`), and a field's scripts only make
//! `FormField::has_script` true. Once the user agreed, `form_scripts.rs` runs them in a copy of the
//! document, and what they changed is filled in here (`set_field_values`, #238, ADR 0021).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use ipc_contract::form_scripts::ChangedField;
use ipc_contract::limits::{
    MAX_FIELD_OPTIONS, MAX_FIELD_VALUE_BYTES, MAX_FIELDS_PER_PAGE, MAX_FORM_DATA_FIELDS,
    MAX_FORM_DATA_TOTAL_BYTES, MAX_TEXT_BYTES,
};
use ipc_contract::text::{clean_display_text, clean_field_text};
use ipc_contract::types::{FieldId, FieldKind, FieldOption, FormField, Rect};
use ipc_contract::validate::check_field_value;
use ipc_contract::worker::{ExportedFormData, ExportedFormField};
use mupdf::color::AnnotationColor;
use mupdf::pdf::{
    AnnotationFlags, AnnotationTextAlign, FieldFlags, PdfObject, PdfPage, PdfWidget, WidgetType,
};
use mupdf::{Buffer, Font, SimpleFontEncoding};

use super::{EngineError, PdfDocument};

/// How far up the chain of parent fields, and down the kids of a field group, to go: a cycle or
/// an absurd depth is cut.
pub(super) const MAX_FIELD_DEPTH: usize = 64;

/// Most widgets set when a radio group or check box group takes a new state.
pub(super) const MAX_GROUP_WIDGETS: usize = 100_000;

impl PdfDocument {
    /// The form fields of page `index` that the app fills in: text fields, check boxes, radio
    /// buttons, combo boxes and list boxes. Hidden fields, push buttons and signature fields are
    /// not listed. At most `MAX_FIELDS_PER_PAGE`; one that cannot be read is skipped.
    pub fn page_fields(&self, index: u32) -> Result<Vec<FormField>, EngineError> {
        let page = self.pdf_page(index)?;
        let mut fields = Vec::new();
        for widget in page.widgets() {
            if fields.len() == MAX_FIELDS_PER_PAGE as usize {
                break;
            }
            if let Ok(Some(mut field)) = read_field(&widget) {
                field.shown = i32::try_from(field.group.0)
                    .ok()
                    .and_then(|group| self.shown.get(&group))
                    .filter(|(value, _)| *value == field.value)
                    .map(|(_, shown)| shown.clone());
                fields.push(field);
            }
        }
        Ok(fields)
    }

    /// Collects every exportable form field across the document for FDF/XFDF/XML/CSV export
    /// (B9-05, #905, ADR 0042).
    ///
    /// Lists the same fields the app shows (text fields, check boxes, radio buttons, combo boxes,
    /// and list boxes), excluding hidden fields, push buttons, signature fields, and password
    /// fields. Values reflect the current in-memory document, including unsaved edits. A list box
    /// with several choices made is not listed but counted (`several_choices`): MuPDF gives no value
    /// for it, and an empty one would say that nothing is chosen.
    ///
    /// Bounded to `MAX_FORM_DATA_FIELDS` fields, `MAX_FIELD_VALUE_BYTES` per value, and
    /// `MAX_FORM_DATA_TOTAL_BYTES` total; sets `truncated = true` when any limit is hit.
    pub fn form_data_export(&self) -> Result<ExportedFormData, EngineError> {
        let page_count = self.page_count()?;
        let mut fields: Vec<ExportedFormField> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut total_bytes = 0usize;
        let mut truncated = false;
        let mut several_choices: HashSet<String> = HashSet::new();

        'pages: for page_index in 0..page_count {
            let page = self.pdf_page(page_index)?;
            let mut page_listed = 0usize;
            for widget in page.widgets() {
                let Ok(Some(listed)) = read_field(&widget) else {
                    continue;
                };
                if page_listed == MAX_FIELDS_PER_PAGE as usize {
                    truncated = true;
                    break;
                }
                page_listed += 1;
                if listed.password {
                    continue;
                }
                let object = widget.annotation().object();
                let Some(name) = full_field_name(&object)? else {
                    continue;
                };
                if name.len() > MAX_TEXT_BYTES as usize {
                    truncated = true;
                    continue;
                }
                let value = match listed.kind {
                    FieldKind::Checkbox | FieldKind::Radio => listed.value,
                    FieldKind::Text | FieldKind::Combo | FieldKind::List => {
                        let raw = match chosen(&object, listed.kind)? {
                            Chosen::One(value) => value,
                            Chosen::Several => {
                                if several_choices.len() == MAX_FORM_DATA_FIELDS as usize
                                    && !several_choices.contains(&name)
                                {
                                    truncated = true;
                                    break 'pages;
                                }
                                several_choices.insert(name);
                                continue;
                            }
                            Chosen::NotAList => widget.value()?.unwrap_or_default(),
                        };
                        let (cleaned, was_cut) = clean_field_text(
                            &raw,
                            MAX_FIELD_VALUE_BYTES as usize,
                            listed.multiline,
                        );
                        if was_cut {
                            truncated = true;
                        }
                        cleaned
                    }
                };

                if let Some(&idx) = seen.get(&name) {
                    // For a radio button or check box group with multiple widgets, an active
                    // state wins over `"Off"`.
                    if matches!(listed.kind, FieldKind::Checkbox | FieldKind::Radio)
                        && matches!(fields[idx].kind, FieldKind::Checkbox | FieldKind::Radio)
                        && fields[idx].value == "Off"
                        && value != "Off"
                    {
                        let next_total = total_bytes
                            .saturating_sub(fields[idx].value.len())
                            .saturating_add(value.len());
                        if next_total <= MAX_FORM_DATA_TOTAL_BYTES {
                            total_bytes = next_total;
                            fields[idx].value = value;
                        } else {
                            truncated = true;
                        }
                    }
                    continue;
                }

                if fields.len() == MAX_FORM_DATA_FIELDS as usize {
                    truncated = true;
                    break 'pages;
                }
                let entry_bytes = name.len().saturating_add(value.len());
                if total_bytes.saturating_add(entry_bytes) > MAX_FORM_DATA_TOTAL_BYTES {
                    truncated = true;
                    break 'pages;
                }
                total_bytes += entry_bytes;
                seen.insert(name.clone(), fields.len());
                fields.push(ExportedFormField {
                    name,
                    kind: listed.kind,
                    value,
                });
            }
        }

        // Two fields of one name: what is written for it is not left out as well.
        several_choices.retain(|name| !seen.contains_key(name));
        Ok(ExportedFormData {
            fields,
            truncated,
            several_choices: several_choices.len() as u32,
        })
    }

    /// Sets the value of field `field` of page `index` (see `Edit::SetFieldValue`). A field the
    /// page does not list, one that cannot be changed (read-only or password), and a value the
    /// field cannot have (not an option of a list, too long, several lines in one line, a check
    /// box neither on nor off) change nothing.
    pub fn set_field_value(
        &mut self,
        index: u32,
        field: FieldId,
        value: &str,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let mut widget = find_widget(&page, field)?;
        let listed = fillable(&widget)?;
        let object = widget.annotation().object();
        let edit = validate_field_edit(&object, &listed, value, false)?;
        self.shown.remove(&object_number(&field_head(&object)?)?);
        self.apply_field_edit(&mut widget, &edit)
    }

    /// Checks `value` for field `field` of page `index` as [`Self::set_field_value`] does, and
    /// returns it as the file would keep it. Changes nothing (#238).
    pub(super) fn check_field_value_for(
        &self,
        index: u32,
        field: FieldId,
        value: &str,
    ) -> Result<String, EngineError> {
        let page = self.pdf_page(index)?;
        let widget = find_widget(&page, field)?;
        let listed = fillable(&widget)?;
        let object = widget.annotation().object();
        Ok(match validate_field_edit(&object, &listed, value, false)? {
            FieldEditValue::Text(stored) | FieldEditValue::Button(stored) => stored,
        })
    }

    /// Checks that the user can type into field `field` of page `index`, and that `value` and
    /// `change` are text a field can have (#238).
    pub(super) fn check_keystroke(
        &self,
        index: u32,
        field: FieldId,
        value: &str,
        change: &str,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let listed = fillable(&find_widget(&page, field)?)?;
        let typed =
            listed.kind == FieldKind::Text || (listed.kind == FieldKind::Combo && listed.editable);
        if !typed {
            return Err(EngineError::InvalidEdit("nothing is typed into the field"));
        }
        [value, change]
            .into_iter()
            .try_for_each(check_field_value)
            .map_err(|_| EngineError::InvalidEdit("invalid field value"))
    }

    /// Gives fields the values one form event left them with (see `Edit::SetFieldValues`, #238):
    /// what the user typed and what the form's scripts made of it. No script runs. Unlike
    /// [`Self::set_field_value`] this also reaches read-only and hidden fields, as a total usually
    /// is one, and a script is not held to a field's length limit; a password field is refused all
    /// the same. Every value is checked before the first field changes.
    pub fn set_field_values(&mut self, changes: &[ChangedField]) -> Result<(), EngineError> {
        struct Planned<'a> {
            page: u32,
            field: FieldId,
            head: i32,
            edit: FieldEditValue,
            change: &'a ChangedField,
        }
        let mut planned = Vec::with_capacity(changes.len());
        let mut open: Option<(u32, PdfPage)> = None;
        for change in changes {
            let page = match open.take() {
                Some((index, page)) if index == change.page => page,
                _ => self.pdf_page(change.page)?,
            };
            let widget = find_widget(&page, change.field)?;
            let mut listed = read_any_field(&widget)?.ok_or_else(no_such_field)?;
            listed.max_len = None;
            let object = widget.annotation().object();
            planned.push(Planned {
                page: change.page,
                field: change.field,
                head: object_number(&field_head(&object)?)?,
                edit: validate_field_edit(&object, &listed, &change.value, true)?,
                change,
            });
            drop(widget);
            open = Some((change.page, page));
        }
        drop(open);

        let mut done: HashSet<i32> = HashSet::new();
        for first in 0..planned.len() {
            let head = planned[first].head;
            if !done.insert(head) {
                continue;
            }
            self.shown.remove(&head);
            let Planned {
                page,
                field,
                ref edit,
                change,
                ..
            } = planned[first];
            let stored = match edit {
                FieldEditValue::Button(state) => {
                    let page = self.pdf_page(page)?;
                    let widget = find_widget(&page, field)?;
                    set_button_state(&widget.annotation().object(), state)?;
                    continue;
                }
                FieldEditValue::Text(stored) => stored,
            };
            let widgets: Vec<(u32, FieldId)> = planned
                .iter()
                .filter(|other| other.head == head)
                .map(|other| (other.page, other.field))
                .collect();
            self.fill_group(&widgets, stored, change.shown.as_deref())?;
            if let Some(shown) = &change.shown {
                self.shown
                    .insert(head, (change.value.clone(), shown.clone()));
            }
        }
        Ok(())
    }

    /// Gives the one field that `widgets` (page and number) belong to the value `stored`, and
    /// draws each of them with `shown`, or with the value itself.
    fn fill_group(
        &mut self,
        widgets: &[(u32, FieldId)],
        stored: &str,
        shown: Option<&str>,
    ) -> Result<(), EngineError> {
        let Some(&(index, field)) = widgets.first() else {
            return Ok(());
        };
        let page = self.pdf_page(index)?;
        let mut widget = find_widget(&page, field)?;
        let object = widget.annotation().object();
        let mut head = field_head(&object)?;
        // As `update_text_or_choice_appearance` does for one widget, for all of them: MuPDF draws
        // the others again as soon as their page is loaded.
        let added_language = !has_explicit_language(&self.doc, &object)?;
        let previous = head.get_dict("Lang")?;
        if added_language {
            head.dict_put("Lang", PdfObject::new_string("zh-Hant")?)?;
        }
        let words = shown.unwrap_or(stored);
        let drawn = (|| -> Result<(), EngineError> {
            // MuPDF draws a field again only when its value changes, and it may have this one
            // while showing something else.
            head.dict_put("V", PdfObject::new_string(&format!("{words}."))?)?;
            widget.set_value(&mut self.doc, words, true)?;
            self.update_text_or_choice_appearance(&mut widget, words)?;
            for &(index, field) in &widgets[1..] {
                let page = self.pdf_page(index)?;
                let mut widget = find_widget(&page, field)?;
                self.update_text_or_choice_appearance(&mut widget, words)?;
            }
            Ok(())
        })();
        if added_language {
            match previous {
                Some(language) => head.dict_put("Lang", language)?,
                None => head.dict_delete("Lang")?,
            }
        }
        // Written to the object itself, which does not make MuPDF draw the field again.
        head.dict_put("V", PdfObject::new_string(stored)?)?;
        drawn
    }

    /// Resets every fillable form field on every page back to its default value (`/DV`) when valid,
    /// or clears it otherwise (B8-02, Issue #832). Read-only, password, hidden, push-button, and
    /// signature fields are untouched. All target values are computed and validated before any
    /// widget is modified; no scripts are run.
    pub fn reset_form(&mut self) -> Result<(), EngineError> {
        self.shown.clear();
        let page_count = self.page_count()?;
        let mut per_page: Vec<(u32, HashMap<i32, FieldEditValue>)> = Vec::new();
        // One planned button state per field group: an `on_value` match in the group wins over
        // `"Off"` so another widget in the same radio group does not clear it back.
        let mut button_groups: HashMap<FieldId, (u32, i32, FieldEditValue)> = HashMap::new();

        for page_index in 0..page_count {
            let page = self.pdf_page(page_index)?;
            let mut listed_count = 0usize;
            let mut page_edits = HashMap::new();
            for widget in page.widgets() {
                if listed_count == MAX_FIELDS_PER_PAGE as usize {
                    break;
                }
                let Ok(Some(listed)) = read_field(&widget) else {
                    continue;
                };
                listed_count += 1;
                if listed.read_only || listed.password {
                    continue;
                }
                let xref = widget.xref()?;
                let object = widget.annotation().object();
                let clear_value = match listed.kind {
                    FieldKind::Checkbox | FieldKind::Radio => "Off",
                    FieldKind::Text | FieldKind::Combo | FieldKind::List => "",
                };
                let planned = match read_default_value(&object, listed.kind)? {
                    Some(default) => match validate_field_edit(&object, &listed, &default, false) {
                        Ok(valid) => valid,
                        Err(_) => validate_field_edit(&object, &listed, clear_value, true)?,
                    },
                    None => validate_field_edit(&object, &listed, clear_value, true)?,
                };
                match &planned {
                    FieldEditValue::Text(_) => {
                        page_edits.insert(xref, planned);
                    }
                    FieldEditValue::Button(state) => {
                        let is_off = state == "Off";
                        match button_groups.get(&listed.group) {
                            Some((_, _, FieldEditValue::Button(existing)))
                                if existing != "Off" && is_off => {}
                            _ => {
                                button_groups.insert(listed.group, (page_index, xref, planned));
                            }
                        }
                    }
                }
            }
            if !page_edits.is_empty() {
                per_page.push((page_index, page_edits));
            }
        }

        for (page_index, xref, edit) in button_groups.into_values() {
            if let Some((_, map)) = per_page.iter_mut().find(|(p, _)| *p == page_index) {
                map.insert(xref, edit);
            } else {
                let mut map = HashMap::new();
                map.insert(xref, edit);
                per_page.push((page_index, map));
            }
        }
        per_page.sort_by_key(|(page_index, _)| *page_index);
        self.apply_field_edits(per_page)
    }

    /// Applies checked edits: for each page, what the widgets with these object numbers become.
    pub(super) fn apply_field_edits(
        &mut self,
        per_page: Vec<(u32, HashMap<i32, FieldEditValue>)>,
    ) -> Result<(), EngineError> {
        for (page_index, mut edits) in per_page {
            let page = self.pdf_page(page_index)?;
            for mut widget in page.widgets() {
                if edits.is_empty() {
                    break;
                }
                let Ok(xref) = widget.xref() else { continue };
                if let Some(edit) = edits.remove(&xref) {
                    self.apply_field_edit(&mut widget, &edit)?;
                }
            }
        }
        Ok(())
    }

    /// Applies a validated [`FieldEditValue`] to `widget` without running any scripts.
    fn apply_field_edit(
        &mut self,
        widget: &mut PdfWidget,
        edit: &FieldEditValue,
    ) -> Result<(), EngineError> {
        match edit {
            FieldEditValue::Text(value) => self.fill(widget, value),
            FieldEditValue::Button(state) => {
                let object = widget.annotation().object();
                set_button_state(&object, state)
            }
        }
    }

    /// Turns the form into page content: each field's appearance becomes part of its page, and
    /// the fields and the form go. A signed document is refused: that would make its signatures
    /// worthless.
    pub fn flatten_form(&mut self) -> Result<(), EngineError> {
        if self.is_signed() {
            return Err(EngineError::InvalidEdit(
                "a signed document cannot be flattened",
            ));
        }
        // Annotations stay what they are; only the widgets are baked. MuPDF takes the fields and
        // the form (`/AcroForm`) out with them, so a rewrite leaves out the fields, and with them
        // what is now only on the pages.
        self.doc.bake(false, true)?;
        Ok(())
    }

    /// Writes `value` into the field `widget` and draws it again.
    fn fill(&mut self, widget: &mut PdfWidget, value: &str) -> Result<(), EngineError> {
        // `true`: no script is told of it. There is none to run, and none would be.
        widget.set_value(&mut self.doc, value, true)?;
        self.update_text_or_choice_appearance(widget, value)
    }

    /// Synthesizes `/AP /N` for a text, combo, or list widget using the shared #865 appearance
    /// pipeline: temporary `/Lang (zh-Hant)` default for Adobe-CNS1 Han glyphs, Latin Base-14
    /// space rewriting after CJK runs, and listbox selection highlight rectangle.
    pub(super) fn update_text_or_choice_appearance(
        &mut self,
        widget: &mut PdfWidget,
        value: &str,
    ) -> Result<(), EngineError> {
        let lent = self.lend_language(&widget.annotation().object())?;
        #[cfg(test)]
        super::form_edits::count_walk();
        let update_result = widget.update();
        let returned = return_language(lent);
        if update_result.is_ok() {
            returned?;
        }
        update_result?;
        self.postprocess_appearance(widget, value)?;
        Ok(())
    }

    /// When neither the field hierarchy nor the document catalog specifies `/Lang`, MuPDF
    /// defaults Han characters to Adobe-Japan1 (`/Mincho`, `UniJIS-UTF16-H`), which drops
    /// Traditional Chinese glyphs in readers such as Chrome. Temporarily set `/Lang` to
    /// `zh-Hant` during appearance synthesis so MuPDF emits Adobe-CNS1 (`/Ming`,
    /// `UniCNS-UTF16-H`), then remove it ([`return_language`]) without touching the document
    /// catalog or leaving PDF 2.0 annotation `/Lang` metadata behind on fields that did not have
    /// one (#865).
    pub(super) fn lend_language(
        &self,
        widget_obj: &PdfObject,
    ) -> Result<Option<LentLanguage>, EngineError> {
        if has_explicit_language(&self.doc, widget_obj)? {
            return Ok(None);
        }
        let mut target = if widget_obj.get_dict("Lang")?.is_some() {
            widget_obj.try_clone()?
        } else {
            field_head(widget_obj)?
        };
        let previous = target.get_dict("Lang")?;
        target.dict_put("Lang", PdfObject::new_string("zh-Hant")?)?;
        Ok(Some(LentLanguage { target, previous }))
    }

    /// Post-processes a widget's MuPDF-generated `/AP /N` appearance stream after `widget.update()`
    /// to:
    /// 1. move ASCII spaces following CJK characters to the field's Latin Base-14 font with
    ///    consistent width metrics for sizing, alignment, and line wrapping; and
    /// 2. draw a selection highlight rectangle behind the selected option of a list box based on
    ///    `/TI` and font size (#865).
    pub(super) fn postprocess_appearance(
        &mut self,
        widget: &PdfWidget,
        value: &str,
    ) -> Result<(), EngineError> {
        let widget_type = widget.r#type()?;
        if !matches!(
            widget_type,
            WidgetType::Text | WidgetType::Combobox | WidgetType::Listbox
        ) {
            return Ok(());
        }
        let annot = widget.annotation();
        let widget_obj = annot.object();
        let Some(mut ap_n) = widget_obj
            .get_dict("AP")?
            .and_then(|ap| ap.get_dict("N").ok().flatten())
        else {
            return Ok(());
        };
        if !ap_n.is_stream()? {
            return Ok(());
        }
        let Some((w, h)) = appearance_bbox_size(&ap_n)? else {
            return Ok(());
        };
        let stream_bytes = ap_n.read_stream()?;
        let Some(split) = split_tx_appearance_stream(&stream_bytes) else {
            return Ok(());
        };
        let Some(mut tokens) = parse_bt_glyphs(split.ops) else {
            return Ok(());
        };
        let has_cjk_space = tokens.iter().any(GlyphToken::is_cjk_space);

        let listbox_options = if widget_type == WidgetType::Listbox {
            Some(visible_listbox_options(&widget_obj)?)
        } else {
            None
        };
        let selected_visible_option = listbox_options.as_ref().and_then(|opts| {
            if value.is_empty() {
                None
            } else {
                opts.iter().position(|(export, _)| export == value)
            }
        });
        if !has_cjk_space && selected_visible_option.is_none() {
            return Ok(());
        }

        let flags = widget.field_flags()?;
        let border = annot.border_width()?.max(0.0);
        let quadding = match annot.quadding()? {
            AnnotationTextAlign::Left => 0,
            AnnotationTextAlign::Center => 1,
            AnnotationTextAlign::Right => 2,
        };
        let da = annot.default_appearance()?;
        let raw_font = da.as_ref().map(|d| d.font_name.as_str()).unwrap_or("");
        let (short_font, base14_name) = map_da_font(raw_font);
        let da_size = da.as_ref().map(|d| d.size).unwrap_or(12.0);
        if !da_size.is_finite() || da_size < 0.0 {
            return Ok(());
        }

        let (layout_mode, displayed_text, option_para_counts) = match widget_type {
            WidgetType::Listbox => {
                let opts = listbox_options.as_deref().unwrap_or(&[]);
                let mut text = String::new();
                let mut counts = Vec::with_capacity(opts.len());
                for (_, label) in opts {
                    let mut with_nl = String::with_capacity(label.len() + 1);
                    with_nl.push_str(label);
                    with_nl.push('\n');
                    counts.push(split_mupdf_paragraphs(&with_nl).len());
                    text.push_str(&with_nl);
                }
                (
                    TextLayoutMode::Multiline {
                        padding: border * 2.0,
                    },
                    text,
                    counts,
                )
            }
            WidgetType::Combobox => (
                TextLayoutMode::SingleLine {
                    padding: border * 2.0,
                },
                value.to_owned(),
                Vec::new(),
            ),
            WidgetType::Text => {
                let mode = if flags.contains(FieldFlags::MULTILINE) {
                    TextLayoutMode::Multiline {
                        padding: border * 2.0,
                    }
                } else if flags.contains(FieldFlags::COMB) {
                    let maxlen = widget_obj
                        .get_dict_inheritable("MaxLen")?
                        .and_then(|o| o.as_int().ok())
                        .unwrap_or(0);
                    if maxlen > 0 {
                        TextLayoutMode::Comb {
                            cells: maxlen as usize,
                        }
                    } else {
                        TextLayoutMode::SingleLine { padding: 0.0 }
                    }
                } else {
                    TextLayoutMode::SingleLine {
                        padding: border * 2.0,
                    }
                };
                (mode, value.to_owned(), Vec::new())
            }
            _ => return Ok(()),
        };

        let paragraphs = match layout_mode {
            TextLayoutMode::Multiline { .. } => split_mupdf_paragraphs(&displayed_text),
            TextLayoutMode::SingleLine { .. } | TextLayoutMode::Comb { .. } => {
                vec![displayed_text.as_str()]
            }
        };
        let expected_chars: usize = paragraphs.iter().map(|p| p.chars().count()).sum();
        if tokens.len() != expected_chars {
            return Ok(());
        }

        let base14 = Font::new(base14_name)?;
        let space_width = base14_char_width(&base14, ' ')?;
        let short_font_bytes = short_font.as_bytes();

        // Pair each MuPDF glyph token with its Unicode character, moving CJK-inherited ASCII
        // spaces to the field's Latin Base-14 font and measuring every character with the same
        // font metrics MuPDF uses in `next_text_walk`.
        let mut measured_paragraphs: Vec<Vec<MeasuredGlyph>> = Vec::with_capacity(paragraphs.len());
        let mut token_iter = tokens.drain(..);
        for para in paragraphs {
            let mut measured = Vec::new();
            for ch in para.chars() {
                let Some(token) = token_iter.next() else {
                    return Ok(());
                };
                if token.is_cjk_space() {
                    if ch != ' ' {
                        return Ok(());
                    }
                    measured.push(MeasuredGlyph {
                        ch,
                        token: GlyphToken::SingleByte {
                            font: short_font_bytes.to_vec(),
                            byte: b' ',
                        },
                        width: space_width,
                    });
                } else {
                    let width = match &token {
                        GlyphToken::Cjk { .. } => 1.0,
                        GlyphToken::SingleByte { .. } => base14_char_width(&base14, ch)?,
                    };
                    measured.push(MeasuredGlyph { ch, token, width });
                }
            }
            measured_paragraphs.push(measured);
        }

        let highlight_rect = selected_visible_option.and_then(|sel_opt| {
            listbox_highlight_rect(
                &measured_paragraphs,
                &option_para_counts,
                sel_opt,
                da_size,
                border,
                w,
                h,
            )
        });
        if !has_cjk_space && highlight_rect.is_none() {
            return Ok(());
        }

        if has_cjk_space {
            // Ensure `/Resources /Font` defines `short_font` (MuPDF omits it for Chinese-only text).
            ensure_latin_font_resource(&mut self.doc, &ap_n, short_font, &base14)?;
        }

        let mut new_stream = Vec::with_capacity(stream_bytes.len() + 128);
        new_stream.extend_from_slice(split.prefix);
        if let Some((rx, ry, rw, rh)) = highlight_rect {
            let light_text = text_color_is_light(da.as_ref().and_then(|d| d.color));
            push_listbox_highlight(&mut new_stream, rx, ry, rw, rh, light_text);
        }
        new_stream.extend_from_slice(b"BT\n");
        new_stream.extend_from_slice(split.color_line);
        new_stream.push(b'\n');
        if has_cjk_space {
            emit_variable_text(
                &mut new_stream,
                &measured_paragraphs,
                layout_mode,
                da_size,
                quadding,
                w,
                h,
            );
        } else {
            new_stream.extend_from_slice(split.ops);
        }
        new_stream.extend_from_slice(b"ET\nQ\nEMC\n");

        let buffer = Buffer::from_bytes(&new_stream)?;
        ap_n.write_stream_buffer(&buffer)?;
        Ok(())
    }
}

enum TextLayoutMode {
    SingleLine { padding: f32 },
    Multiline { padding: f32 },
    Comb { cells: usize },
}

struct TxStreamSplit<'a> {
    prefix: &'a [u8],
    color_line: &'a [u8],
    ops: &'a [u8],
}

#[derive(Debug)]
enum GlyphToken {
    SingleByte { font: Vec<u8>, byte: u8 },
    Cjk { font: Vec<u8>, code: u16 },
}

impl GlyphToken {
    fn font(&self) -> &[u8] {
        match self {
            Self::SingleByte { font, .. } | Self::Cjk { font, .. } => font,
        }
    }

    fn is_cjk(&self) -> bool {
        matches!(self, Self::Cjk { .. })
    }

    fn is_cjk_space(&self) -> bool {
        matches!(
            self,
            Self::Cjk { font, code: 0x0020 } if is_cjk_font_name(font)
        )
    }
}

struct MeasuredGlyph {
    ch: char,
    token: GlyphToken,
    width: f32,
}

fn is_cjk_font_name(name: &[u8]) -> bool {
    matches!(name, b"Batang" | b"Mincho" | b"Ming" | b"Song")
}

/// Maps an unmapped `/DA` font name the same way MuPDF's `pdf_parse_default_appearance` and
/// `full_font_name` do.
fn map_da_font(raw: &str) -> (&'static str, &'static str) {
    match raw {
        "Cour" => ("Cour", "Courier"),
        "Helv" => ("Helv", "Helvetica"),
        "TiRo" => ("TiRo", "Times-Roman"),
        "Symb" => ("Symb", "Symbol"),
        "ZaDb" => ("ZaDb", "ZapfDingbats"),
        _ => ("Helv", "Helvetica"),
    }
}

fn base14_char_width(font: &Font, ch: char) -> Result<f32, EngineError> {
    let glyph = font.encode_character(ch as i32)?;
    Ok(font.advance_glyph(glyph)?)
}

fn appearance_bbox_size(ap_n: &PdfObject) -> Result<Option<(f32, f32)>, EngineError> {
    let Some(bbox) = ap_n.get_dict("BBox")? else {
        return Ok(None);
    };
    if !bbox.is_array()? || bbox.len()? < 4 {
        return Ok(None);
    }
    let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
        bbox.get_array(0)?.and_then(|v| v.as_float().ok()),
        bbox.get_array(1)?.and_then(|v| v.as_float().ok()),
        bbox.get_array(2)?.and_then(|v| v.as_float().ok()),
        bbox.get_array(3)?.and_then(|v| v.as_float().ok()),
    ) else {
        return Ok(None);
    };
    let w = (x1 - x0).abs();
    let h = (y1 - y0).abs();
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    Ok(Some((w, h)))
}

/// Splits a MuPDF `pdf_write_tx_widget_appearance` stream (`/Tx BMC\nq\n ... BT\n<color>\n<ops>ET\nQ\nEMC\n`).
/// Returns `None` if the stream does not match MuPDF's `write_variable_text` structure (for
/// instance, rich-text HTML output).
fn split_tx_appearance_stream(stream: &[u8]) -> Option<TxStreamSplit<'_>> {
    const HEAD: &[u8] = b"/Tx BMC\nq\n";
    const TAIL: &[u8] = b"ET\nQ\nEMC\n";
    if !stream.starts_with(HEAD) || !stream.ends_with(TAIL) {
        return None;
    }
    let before_tail = &stream[..stream.len() - TAIL.len()];
    let bt_needle = b"\nBT\n";
    let bt_pos = before_tail
        .windows(bt_needle.len())
        .rposition(|window| window == bt_needle)?;
    let prefix = &before_tail[..=bt_pos];
    let bt_body = &before_tail[bt_pos + bt_needle.len()..];
    if bt_body.windows(4).any(|w| w == b"\nBT\n" || w == b"\nET\n") {
        return None;
    }
    let nl = bt_body.iter().position(|&b| b == b'\n')?;
    let color_line = &bt_body[..nl];
    if !(color_line.ends_with(b" g") || color_line.ends_with(b" rg") || color_line.ends_with(b" k"))
    {
        return None;
    }
    let ops = &bt_body[nl + 1..];
    Some(TxStreamSplit {
        prefix,
        color_line,
        ops,
    })
}

/// Parses the operator sequence MuPDF's `write_variable_text` emits inside `BT ... ET` (after the
/// color line): `Td`, `Tf`, `(...) Tj`, `<hex> Tj`, and `[...] TJ`.
fn parse_bt_glyphs(ops: &[u8]) -> Option<Vec<GlyphToken>> {
    let mut pos = 0usize;
    let mut current_font: Option<Vec<u8>> = None;
    let mut tokens = Vec::new();
    while pos < ops.len() {
        skip_ws(ops, &mut pos);
        if pos >= ops.len() {
            break;
        }
        match ops[pos] {
            b'/' => {
                pos += 1;
                let start = pos;
                while pos < ops.len() && !ops[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos == start {
                    return None;
                }
                let font = ops[start..pos].to_vec();
                skip_ws(ops, &mut pos);
                read_pdf_number(ops, &mut pos)?;
                skip_ws(ops, &mut pos);
                expect_operator(ops, &mut pos, b"Tf")?;
                current_font = Some(font);
            }
            b'(' => {
                let bytes = parse_pdf_literal(ops, &mut pos)?;
                skip_ws(ops, &mut pos);
                expect_operator(ops, &mut pos, b"Tj")?;
                let font = current_font.as_ref()?;
                for byte in bytes {
                    tokens.push(GlyphToken::SingleByte {
                        font: font.clone(),
                        byte,
                    });
                }
            }
            b'<' => {
                let codes = parse_pdf_hex_u16s(ops, &mut pos)?;
                skip_ws(ops, &mut pos);
                expect_operator(ops, &mut pos, b"Tj")?;
                let font = current_font.as_ref()?;
                for code in codes {
                    tokens.push(GlyphToken::Cjk {
                        font: font.clone(),
                        code,
                    });
                }
            }
            b'[' => {
                pos += 1;
                let font = current_font.as_ref()?;
                loop {
                    skip_ws(ops, &mut pos);
                    if pos >= ops.len() {
                        return None;
                    }
                    match ops[pos] {
                        b']' => {
                            pos += 1;
                            break;
                        }
                        b'(' => {
                            for byte in parse_pdf_literal(ops, &mut pos)? {
                                tokens.push(GlyphToken::SingleByte {
                                    font: font.clone(),
                                    byte,
                                });
                            }
                        }
                        b'<' => {
                            for code in parse_pdf_hex_u16s(ops, &mut pos)? {
                                tokens.push(GlyphToken::Cjk {
                                    font: font.clone(),
                                    code,
                                });
                            }
                        }
                        _ => {
                            read_pdf_number(ops, &mut pos)?;
                        }
                    }
                }
                skip_ws(ops, &mut pos);
                expect_operator(ops, &mut pos, b"TJ")?;
            }
            _ => {
                read_pdf_number(ops, &mut pos)?;
                skip_ws(ops, &mut pos);
                read_pdf_number(ops, &mut pos)?;
                skip_ws(ops, &mut pos);
                expect_operator(ops, &mut pos, b"Td")?;
            }
        }
    }
    Some(tokens)
}

fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
}

fn read_pdf_number(bytes: &[u8], pos: &mut usize) -> Option<()> {
    let start = *pos;
    if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
        *pos += 1;
    }
    let mut digits = false;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        digits = true;
        *pos += 1;
    }
    if *pos < bytes.len() && bytes[*pos] == b'.' {
        *pos += 1;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            digits = true;
            *pos += 1;
        }
    }
    // MuPDF formats floats with `%g`, which can emit scientific notation for very small values.
    if digits && *pos < bytes.len() && matches!(bytes[*pos], b'e' | b'E') {
        let exp_start = *pos;
        *pos += 1;
        if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
            *pos += 1;
        }
        let mut exp_digits = false;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            exp_digits = true;
            *pos += 1;
        }
        if !exp_digits {
            *pos = exp_start;
        }
    }
    if digits && *pos > start {
        Some(())
    } else {
        None
    }
}

fn expect_operator(bytes: &[u8], pos: &mut usize, op: &[u8]) -> Option<()> {
    if bytes[*pos..].starts_with(op) {
        let end = *pos + op.len();
        if end == bytes.len() || bytes[end].is_ascii_whitespace() {
            *pos = end;
            return Some(());
        }
    }
    None
}

fn parse_pdf_literal(bytes: &[u8], pos: &mut usize) -> Option<Vec<u8>> {
    if bytes.get(*pos) != Some(&b'(') {
        return None;
    }
    *pos += 1;
    let mut out = Vec::new();
    let mut depth = 1u32;
    while *pos < bytes.len() {
        let b = bytes[*pos];
        *pos += 1;
        match b {
            b'\\' => {
                if *pos >= bytes.len() {
                    return None;
                }
                let esc = bytes[*pos];
                *pos += 1;
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'(' | b')' | b'\\' => out.push(esc),
                    b'0'..=b'7' => {
                        let mut val = (esc - b'0') as u32;
                        for _ in 0..2 {
                            if let Some(&next) = bytes.get(*pos)
                                && matches!(next, b'0'..=b'7')
                            {
                                val = val * 8 + (next - b'0') as u32;
                                *pos += 1;
                            } else {
                                break;
                            }
                        }
                        out.push((val & 0xff) as u8);
                    }
                    b'\r' => {
                        if bytes.get(*pos) == Some(&b'\n') {
                            *pos += 1;
                        }
                    }
                    b'\n' => {}
                    other => out.push(other),
                }
            }
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(out);
                }
                out.push(b')');
            }
            other => out.push(other),
        }
    }
    None
}

fn parse_pdf_hex_u16s(bytes: &[u8], pos: &mut usize) -> Option<Vec<u16>> {
    if bytes.get(*pos) != Some(&b'<') {
        return None;
    }
    *pos += 1;
    let mut nibbles = Vec::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        *pos += 1;
        if b == b'>' {
            let (chunks, remainder) = nibbles.as_chunks::<4>();
            if !remainder.is_empty() {
                return None;
            }
            let mut codes = Vec::with_capacity(chunks.len());
            for chunk in chunks {
                let code = ((chunk[0] as u16) << 12)
                    | ((chunk[1] as u16) << 8)
                    | ((chunk[2] as u16) << 4)
                    | (chunk[3] as u16);
                codes.push(code);
            }
            return Some(codes);
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        nibbles.push(digit);
    }
    None
}

/// Returns the visible `(export_value, display_label)` listbox options starting at `/TI`, matching
/// MuPDF's `pdf_write_ch_widget_appearance`.
fn visible_listbox_options(widget: &PdfObject) -> Result<Vec<(String, String)>, EngineError> {
    let Some(opt) = widget.get_dict("Opt")? else {
        return Ok(Vec::new());
    };
    if !opt.is_array()? {
        return Ok(Vec::new());
    }
    let ti = widget
        .get_dict("TI")?
        .and_then(|v| v.as_int().ok())
        .unwrap_or(0)
        .max(0) as usize;
    let len = opt.len()?;
    let mut out = Vec::new();
    for idx in ti..len {
        let Some(item) = opt.get_array(i32::try_from(idx).unwrap_or(i32::MAX))? else {
            continue;
        };
        let (export, label) = if item.is_array()? {
            let export = item
                .get_array(0)?
                .and_then(|v| v.as_string().ok())
                .unwrap_or_default();
            let label = item
                .get_array(1)?
                .and_then(|v| v.as_string().ok())
                .unwrap_or_default();
            (export, label)
        } else {
            let text = item.as_string().unwrap_or_default();
            (text.clone(), text)
        };
        out.push((export, label));
    }
    Ok(out)
}

/// Computes the highlight rectangle `(x, y, w, h)` in `/AP /N` coordinates for visible listbox
/// option `selected_visible_option`, using the same font size, padding, baseline, and line
/// wrapping as MuPDF's multiline `write_variable_text`.
fn listbox_highlight_rect(
    measured_paragraphs: &[Vec<MeasuredGlyph>],
    option_para_counts: &[usize],
    selected_visible_option: usize,
    da_size: f32,
    border: f32,
    w: f32,
    h: f32,
) -> Option<(f32, f32, f32, f32)> {
    let padding = border * 2.0;
    let inner_w = w - padding * 2.0;
    let inner_h = h - padding * 2.0;
    let size = if da_size == 0.0 { 12.0 } else { da_size };
    if size <= 0.0 || !size.is_finite() {
        return None;
    }
    let lineheight = size * 1.116;
    let mut baseline = size * 1.116;
    if baseline + 0.2 * size > inner_h {
        baseline = inner_h - 0.2 * size;
    }

    let mut para_idx = 0usize;
    let mut line_idx = 0usize;
    let mut selected_range = None;
    for (opt_idx, &para_count) in option_para_counts.iter().enumerate() {
        let opt_start_line = line_idx;
        for _ in 0..para_count {
            let para = measured_paragraphs.get(para_idx)?;
            line_idx += wrap_paragraph(para, size, inner_w).len();
            para_idx += 1;
        }
        if opt_idx == selected_visible_option {
            selected_range = Some((opt_start_line, line_idx - opt_start_line));
            break;
        }
    }
    let (start_line, line_count) = selected_range?;
    if line_count == 0 {
        return None;
    }

    let y_base_0 = padding + inner_h - baseline;
    let last_line = start_line + line_count - 1;
    let rect_x = border;
    let rect_w = w - border * 2.0;
    let rect_y = y_base_0 - (last_line as f32) * lineheight - 0.2 * size;
    let rect_h = (line_count as f32) * lineheight;
    if rect_w > 0.0 && rect_h > 0.0 && rect_y + rect_h > border && rect_y < h - border {
        Some((rect_x, rect_y, rect_w, rect_h))
    } else {
        None
    }
}

fn text_color_is_light(color: Option<AnnotationColor>) -> bool {
    let luminance = match color {
        Some(AnnotationColor::Gray(g)) => g,
        Some(AnnotationColor::Rgb { red, green, blue }) => {
            0.2126 * red + 0.7152 * green + 0.0722 * blue
        }
        Some(AnnotationColor::Cmyk {
            cyan,
            magenta,
            yellow,
            key,
        }) => {
            let r = (1.0 - cyan) * (1.0 - key);
            let g = (1.0 - magenta) * (1.0 - key);
            let b = (1.0 - yellow) * (1.0 - key);
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        None => 0.0,
    };
    luminance > 0.7
}

fn push_listbox_highlight(out: &mut Vec<u8>, x: f32, y: f32, w: f32, h: f32, light_text: bool) {
    out.extend_from_slice(b"q\n");
    if light_text {
        out.extend_from_slice(b"0.2 0.45 0.75 rg\n");
    } else {
        out.extend_from_slice(b"0.72 0.84 0.98 rg\n");
    }
    push_pdf_num(out, x);
    out.push(b' ');
    push_pdf_num(out, y);
    out.push(b' ');
    push_pdf_num(out, w);
    out.push(b' ');
    push_pdf_num(out, h);
    out.extend_from_slice(b" re\nf\nQ\n");
}

/// Splits `text` into paragraphs matching MuPDF's `write_string_with_quadding` (`while (*a)` +
/// `\r\n`, `\n`, `\r` handling): a trailing newline closes the last paragraph without starting an
/// extra empty paragraph.
fn split_mupdf_paragraphs(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut paragraphs = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' || bytes[i] == b'\n' {
            paragraphs.push(&text[start..i]);
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        paragraphs.push(&text[start..]);
    }
    paragraphs
}

fn ensure_latin_font_resource(
    doc: &mut mupdf::pdf::PdfDocument,
    ap_n: &PdfObject,
    short_font: &str,
    base14: &Font,
) -> Result<(), EngineError> {
    let mut res = match ap_n.get_dict("Resources")? {
        Some(res) if res.is_dict()? => res,
        _ => {
            let dict = doc.new_dict()?;
            let mut ap_clone = ap_n.try_clone()?;
            ap_clone.dict_put("Resources", dict.try_clone()?)?;
            dict
        }
    };
    let mut res_font = match res.get_dict("Font")? {
        Some(fonts) if fonts.is_dict()? => fonts,
        _ => {
            let dict = doc.new_dict()?;
            res.dict_put("Font", dict.try_clone()?)?;
            dict
        }
    };
    if res_font.get_dict(short_font)?.is_none() {
        let latin_font = doc.add_simple_font(base14, SimpleFontEncoding::Latin)?;
        res_font.dict_put(short_font, latin_font)?;
    }
    Ok(())
}

/// Re-emits the layout and text operators inside `BT ... ET` using the exact formulas of MuPDF's
/// `write_variable_text`, `write_string_with_quadding`, `write_comb_string`, and `write_string`.
fn emit_variable_text(
    out: &mut Vec<u8>,
    paragraphs: &[Vec<MeasuredGlyph>],
    mode: TextLayoutMode,
    da_size: f32,
    quadding: i32,
    w: f32,
    h: f32,
) {
    match mode {
        TextLayoutMode::Multiline { padding } => {
            let inner_w = w - padding * 2.0;
            let inner_h = h - padding * 2.0;
            let size = if da_size == 0.0 { 12.0 } else { da_size };
            let lineheight = size * 1.116;
            let mut baseline = size * 1.116;
            if baseline + 0.2 * size > inner_h {
                baseline = inner_h - 0.2 * size;
            }
            push_td(out, padding, padding + inner_h - baseline + lineheight);
            let mut px = 0.0_f32;
            for para in paragraphs {
                for (line, line_w) in wrap_paragraph(para, size, inner_w) {
                    let x = match quadding {
                        0 => 0.0,
                        1 => (inner_w - line_w) / 2.0,
                        _ => inner_w - line_w,
                    };
                    push_td(out, x - px, -lineheight);
                    emit_runs(out, line, size);
                    px = x;
                }
            }
        }
        TextLayoutMode::Comb { cells } => {
            let chars = paragraphs.first().map(Vec::as_slice).unwrap_or(&[]);
            let size = if da_size == 0.0 {
                let ms: f32 = chars.iter().map(|c| c.width).sum();
                let s = if ms > 0.0 { w / ms } else { 12.0 };
                s.min(h)
            } else {
                da_size
            };
            let baseline = size * 0.8;
            let ty = (h - size) / 2.0;
            push_td(out, 0.0, h - baseline - ty);
            let cell_w = (w * 1000.0 / size) / (cells as f32);
            emit_comb_runs(out, chars, size, cell_w);
        }
        TextLayoutMode::SingleLine { padding } => {
            let chars = paragraphs.first().map(Vec::as_slice).unwrap_or(&[]);
            let inner_w = w - padding * 2.0;
            let inner_h = h - padding * 2.0;
            let ms: f32 = chars.iter().map(|c| c.width).sum();
            let size = if da_size == 0.0 {
                let s = if ms > 0.0 { inner_w / ms } else { 12.0 };
                s.min(inner_h)
            } else {
                da_size
            };
            let baseline = size * 0.8;
            let ty = (inner_h - size) / 2.0;
            let tx = if quadding > 0 {
                let tw = ms * size;
                if quadding == 1 {
                    (inner_w - tw) / 2.0
                } else {
                    inner_w - tw
                }
            } else {
                0.0
            };
            push_td(out, padding + tx, padding + inner_h - baseline - ty);
            emit_runs(out, chars, size);
        }
    }
}

/// Breaks a single paragraph into visual lines matching MuPDF's `break_string`.
fn wrap_paragraph(chars: &[MeasuredGlyph], size: f32, maxw: f32) -> Vec<(&[MeasuredGlyph], f32)> {
    if chars.is_empty() {
        return vec![(&[], 0.0)];
    }
    let mut lines = Vec::new();
    let mut rest = chars;
    while !rest.is_empty() {
        let mut space_end: Option<(usize, f32)> = None;
        let mut x = 0.0_f32;
        let mut split = None;
        for (idx, item) in rest.iter().enumerate() {
            if item.ch == ' ' {
                space_end = Some((idx + 1, x));
            }
            x += item.width * size;
            if let Some((end_idx, space_x)) = space_end
                && x > maxw
            {
                split = Some((end_idx, space_x));
                break;
            }
        }
        match split {
            Some((end_idx, space_x)) => {
                lines.push((&rest[..end_idx], space_x));
                rest = &rest[end_idx..];
            }
            None => {
                lines.push((rest, x));
                break;
            }
        }
    }
    lines
}

fn emit_runs(out: &mut Vec<u8>, chars: &[MeasuredGlyph], size: f32) {
    let mut last_font: Option<(&[u8], bool)> = None;
    for item in chars {
        let font = item.token.font();
        let is_cjk = item.token.is_cjk();
        if last_font != Some((font, is_cjk)) {
            if let Some((_, prev_cjk)) = last_font {
                out.push(if prev_cjk { b'>' } else { b')' });
                out.extend_from_slice(b" Tj\n");
            }
            push_tf(out, font, size);
            out.push(if is_cjk { b'<' } else { b'(' });
            last_font = Some((font, is_cjk));
        }
        match &item.token {
            GlyphToken::SingleByte { byte, .. } => push_escaped_pdf_byte(out, *byte),
            GlyphToken::Cjk { code, .. } => {
                let mut hex = String::with_capacity(4);
                let _ = write!(hex, "{code:04x}");
                out.extend_from_slice(hex.as_bytes());
            }
        }
    }
    if let Some((_, prev_cjk)) = last_font {
        out.push(if prev_cjk { b'>' } else { b')' });
        out.extend_from_slice(b" Tj\n");
    }
}

fn emit_comb_runs(out: &mut Vec<u8>, chars: &[MeasuredGlyph], size: f32, cell_w: f32) {
    let mut last_font: Option<(&[u8], bool)> = None;
    let mut carry = 0.0_f32;
    for item in chars {
        let font = item.token.font();
        let is_cjk = item.token.is_cjk();
        if last_font != Some((font, is_cjk)) {
            if last_font.is_some() {
                out.extend_from_slice(b"] TJ\n");
            }
            push_tf(out, font, size);
            out.push(b'[');
            last_font = Some((font, is_cjk));
        }
        let pad = (cell_w - item.width * 1000.0) / 2.0;
        push_pdf_num(out, -(carry + pad));
        carry = pad;
        match &item.token {
            GlyphToken::SingleByte { byte, .. } => {
                out.push(b'(');
                push_escaped_pdf_byte(out, *byte);
                out.push(b')');
            }
            GlyphToken::Cjk { code, .. } => {
                let mut hex = String::with_capacity(6);
                let _ = write!(hex, "<{code:04x}>");
                out.extend_from_slice(hex.as_bytes());
            }
        }
    }
    if last_font.is_some() {
        out.extend_from_slice(b"] TJ\n");
    }
}

fn push_escaped_pdf_byte(out: &mut Vec<u8>, byte: u8) {
    if matches!(byte, b'(' | b')' | b'\\') {
        out.push(b'\\');
    }
    out.push(byte);
}

fn push_tf(out: &mut Vec<u8>, font: &[u8], size: f32) {
    out.push(b'/');
    out.extend_from_slice(font);
    out.push(b' ');
    push_pdf_num(out, size);
    out.extend_from_slice(b" Tf\n");
}

fn push_td(out: &mut Vec<u8>, x: f32, y: f32) {
    push_pdf_num(out, x);
    out.push(b' ');
    push_pdf_num(out, y);
    out.extend_from_slice(b" Td\n");
}

/// Formats a PDF real number without scientific notation (ISO 32000-1 §7.3.3).
pub(super) fn push_pdf_num(out: &mut Vec<u8>, value: f32) {
    let clean = if !value.is_finite() || value.abs() < 0.000_05 {
        0.0
    } else {
        value
    };
    let mut s = format!("{clean:.4}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" {
        out.push(b'0');
    } else {
        out.extend_from_slice(s.as_bytes());
    }
}

/// Whether `widget` (or any `/Parent` ancestor) or the document catalog has a non-empty `/Lang`
/// string.
/// The object that has a `/Lang` for now, and what it had before.
pub(super) struct LentLanguage {
    target: PdfObject,
    previous: Option<PdfObject>,
}

pub(super) fn return_language(lent: Option<LentLanguage>) -> Result<(), EngineError> {
    if let Some(LentLanguage {
        mut target,
        previous,
    }) = lent
    {
        match previous {
            Some(old) => target.dict_put("Lang", old)?,
            None => target.dict_delete("Lang")?,
        }
    }
    Ok(())
}

fn has_explicit_language(
    doc: &mupdf::pdf::PdfDocument,
    widget: &PdfObject,
) -> Result<bool, EngineError> {
    if let Some(lang) = widget.get_dict_inheritable("Lang")?
        && is_non_empty_pdf_string(&lang)?
    {
        return Ok(true);
    }
    if let Ok(catalog) = doc.catalog()
        && let Some(lang) = catalog.get_dict("Lang")?
        && is_non_empty_pdf_string(&lang)?
    {
        return Ok(true);
    }
    Ok(false)
}

fn is_non_empty_pdf_string(obj: &PdfObject) -> Result<bool, EngineError> {
    if !obj.is_string()? {
        return Ok(false);
    }
    match obj.as_string() {
        Ok(text) => Ok(!text.is_empty()),
        Err(_) => Ok(!obj.as_bytes()?.is_empty()),
    }
}

pub(super) enum FieldEditValue {
    Text(String),
    Button(String),
}

/// Checks that `value` may be written into `listed` (`object` is its widget dictionary) and returns
/// the exact value to store. Shared by `set_field_value` and `reset_form` so an untrusted `/DV`
/// from the file faces every check an IPC edit does.
pub(super) fn validate_field_edit(
    object: &PdfObject,
    listed: &FormField,
    value: &str,
    allow_radio_off: bool,
) -> Result<FieldEditValue, EngineError> {
    if listed.password {
        return Err(EngineError::InvalidEdit(
            "password field values are not saved",
        ));
    }
    check_field_value(value).map_err(|_| EngineError::InvalidEdit("invalid field value"))?;
    match listed.kind {
        FieldKind::Text => {
            if !listed.multiline && value.contains('\n') {
                return Err(EngineError::InvalidEdit("the field has one line"));
            }
            if let Some(max) = listed.max_len
                && value.chars().count() > max as usize
            {
                return Err(EngineError::InvalidEdit("longer than the field allows"));
            }
            Ok(FieldEditValue::Text(value.to_owned()))
        }
        FieldKind::Combo | FieldKind::List => {
            // The value stored is the option's own, as the file has it.
            let stored = match raw_options(object)?
                .into_iter()
                .find(|(_, option)| option.value == value)
            {
                Some((raw, _)) => raw,
                None if listed.editable || value.is_empty() => value.to_owned(),
                None => return Err(EngineError::InvalidEdit("not one of the field's options")),
            };
            Ok(FieldEditValue::Text(stored))
        }
        FieldKind::Checkbox | FieldKind::Radio => {
            let on = listed.on_value.as_deref();
            let off_allowed = listed.kind == FieldKind::Checkbox || allow_radio_off;
            let allowed = on == Some(value) || (off_allowed && value == "Off");
            if !allowed {
                return Err(EngineError::InvalidEdit("neither on nor off"));
            }
            Ok(FieldEditValue::Button(value.to_owned()))
        }
    }
}

/// Reads `/DV` from `widget` or an ancestor field (up to `MAX_FIELD_DEPTH` levels of `/Parent`).
/// Returns `Ok(None)` when absent, null, of an unexpected PDF type, or over the byte limit.
fn read_default_value(widget: &PdfObject, kind: FieldKind) -> Result<Option<String>, EngineError> {
    let mut node = widget.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if let Some(dv) = node.get_dict("DV")?
            && !dv.is_null()?
        {
            let text = match kind {
                FieldKind::Checkbox | FieldKind::Radio => {
                    if dv.is_name()? {
                        Some(String::from_utf8_lossy(&dv.as_name()?).into_owned())
                    } else if dv.is_string()? {
                        Some(dv.as_string()?)
                    } else {
                        None
                    }
                }
                FieldKind::Text | FieldKind::Combo | FieldKind::List => {
                    if dv.is_string()? {
                        Some(dv.as_string()?)
                    } else {
                        None
                    }
                }
            };
            return Ok(text.filter(|s| s.len() <= MAX_FIELD_VALUE_BYTES as usize));
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(None)
}

/// The widget `field` of `page`.
fn find_widget(page: &PdfPage, field: FieldId) -> Result<PdfWidget, EngineError> {
    let wanted = i32::try_from(field.0).map_err(|_| no_such_field())?;
    page.widgets()
        .find(|widget| widget.xref().is_ok_and(|number| number == wanted))
        .ok_or_else(no_such_field)
}

/// `widget` as the page lists it, if the user can fill it in.
fn fillable(widget: &PdfWidget) -> Result<FormField, EngineError> {
    let listed = read_field(widget)?.ok_or_else(no_such_field)?;
    if listed.read_only {
        return Err(EngineError::InvalidEdit("the field cannot be changed"));
    }
    if listed.password {
        return Err(EngineError::InvalidEdit(
            "password field values are not saved",
        ));
    }
    Ok(listed)
}

/// The object number of `object`; 0 for one that is part of another.
fn object_number(object: &PdfObject) -> Result<i32, EngineError> {
    Ok(if object.is_indirect()? {
        object.as_indirect()?
    } else {
        0
    })
}

pub(super) fn no_such_field() -> EngineError {
    EngineError::InvalidEdit("no such field on the page")
}

/// `widget` as the page lists it; `None` for what it does not list.
pub(super) fn read_field(widget: &PdfWidget) -> Result<Option<FormField>, EngineError> {
    let annotation = widget.annotation();
    if annotation.flags()?.intersects(
        AnnotationFlags::IS_HIDDEN | AnnotationFlags::NO_VIEW | AnnotationFlags::IS_INVISIBLE,
    ) {
        return Ok(None);
    }
    read_any_field(widget)
}

/// As [`read_field`], hidden fields too.
fn read_any_field(widget: &PdfWidget) -> Result<Option<FormField>, EngineError> {
    let annotation = widget.annotation();
    let kind = match widget.r#type()? {
        WidgetType::Text => FieldKind::Text,
        WidgetType::Checkbox => FieldKind::Checkbox,
        WidgetType::RadioButton => FieldKind::Radio,
        WidgetType::Combobox => FieldKind::Combo,
        WidgetType::Listbox => FieldKind::List,
        _ => return Ok(None),
    };
    let Some(id) = u32::try_from(widget.xref()?)
        .ok()
        .filter(|&number| number > 0)
    else {
        return Ok(None);
    };
    let flags = widget.field_flags()?;
    let object = annotation.object();
    let rect = annotation.rect()?;
    let rect = Rect {
        x0: rect.x0.min(rect.x1),
        y0: rect.y0.min(rect.y1),
        x1: rect.x0.max(rect.x1),
        y1: rect.y0.max(rect.y1),
    };
    if [rect.x0, rect.y0, rect.x1, rect.y1]
        .iter()
        .any(|value| !value.is_finite())
    {
        return Ok(None);
    }

    let label = widget
        .label()?
        .filter(|tooltip| !tooltip.trim().is_empty())
        .or(widget.name()?)
        .map(|text| clean_display_text(&text, MAX_TEXT_BYTES as usize))
        .filter(|text| !text.is_empty());

    let multiline = kind == FieldKind::Text && flags.contains(FieldFlags::MULTILINE);
    let mut cut = false;
    let (value, on_value) = match kind {
        FieldKind::Checkbox | FieldKind::Radio => (button_state(&object)?, on_state(&object)?),
        _ => {
            let raw = widget.value()?.unwrap_or_default();
            let (value, was_cut) =
                clean_field_text(&raw, MAX_FIELD_VALUE_BYTES as usize, multiline);
            cut = was_cut;
            (value, None)
        }
    };

    let options = match kind {
        FieldKind::Combo | FieldKind::List => {
            let all = raw_options(&object)?;
            cut |= all.len() > MAX_FIELD_OPTIONS as usize;
            all.into_iter()
                .take(MAX_FIELD_OPTIONS as usize)
                .map(|(_, option)| option)
                .collect()
        }
        _ => Vec::new(),
    };

    let multi_select = kind == FieldKind::List && flags.contains(FieldFlags::MULTI_SELECT);
    // A check box or radio button without an "on" state cannot be turned on.
    let stateless = matches!(kind, FieldKind::Checkbox | FieldKind::Radio) && on_value.is_none();
    let read_only = widget.is_readonly()?
        || flags.contains(FieldFlags::READ_ONLY)
        || multi_select
        || stateless
        || cut;
    let max_len = if kind == FieldKind::Text {
        object
            .get_dict_inheritable("MaxLen")?
            .and_then(|length| length.as_int().ok())
            .and_then(|length| u32::try_from(length).ok())
            .filter(|&length| length > 0)
            .map(|length| length.min(MAX_FIELD_VALUE_BYTES))
    } else {
        None
    };

    // The field the widget belongs to; a widget that is its own field is its own group.
    let head = field_head(&object)?;
    let group = if head.is_indirect()? {
        u32::try_from(head.as_indirect()?)
            .ok()
            .filter(|&number| number > 0)
            .unwrap_or(id)
    } else {
        id
    };

    Ok(Some(FormField {
        id: FieldId(id),
        group: FieldId(group),
        kind,
        rect,
        label,
        value,
        on_value,
        options,
        read_only,
        required: flags.contains(FieldFlags::REQUIRED),
        multiline,
        password: kind == FieldKind::Text && flags.contains(FieldFlags::PASSWORD),
        editable: kind == FieldKind::Combo && flags.contains(FieldFlags::EDIT),
        multi_select,
        max_len,
        has_script: has_script(&object)?,
        shown: None,
    }))
}

/// What a check box or radio button is: the state its appearance shows (`/AS`), else the value
/// of its field, else off.
pub(super) fn button_state(widget: &PdfObject) -> Result<String, EngineError> {
    for key in ["AS", "V"] {
        let Some(value) = widget.get_dict_inheritable(key)? else {
            continue;
        };
        let state = if value.is_name()? {
            Some(String::from_utf8_lossy(&value.as_name()?).into_owned())
        } else if value.is_string()? {
            Some(value.as_string()?)
        } else {
            None
        };
        if let Some(state) = state.filter(|state| !state.is_empty()) {
            return Ok(clean_field_text(&state, MAX_TEXT_BYTES as usize, false).0);
        }
    }
    Ok("Off".to_owned())
}

/// The state a check box or radio button is in when on: the name in its appearances other than
/// `Off`. `None` if it has none, or if the name is not text.
pub(super) fn on_state(widget: &PdfObject) -> Result<Option<String>, EngineError> {
    let Some(normal) = widget
        .get_dict("AP")?
        .and_then(|appearances| appearances.get_dict("N").ok().flatten())
    else {
        return Ok(None);
    };
    if !normal.is_dict()? {
        return Ok(None);
    }
    for index in 0..normal.dict_len()? {
        let Some(key) = normal.get_dict_key(i32::try_from(index).unwrap_or(i32::MAX))? else {
            continue;
        };
        if !key.is_name()? {
            continue;
        }
        let name = key.as_name()?;
        if name != b"Off" {
            return Ok(String::from_utf8(name)
                .ok()
                .map(|name| clean_field_text(&name, MAX_TEXT_BYTES as usize, false).0)
                .filter(|name| !name.is_empty()));
        }
    }
    Ok(None)
}

/// The choices of a combo box or list box (`/Opt`: texts, or pairs of the value kept and the text
/// shown): as the file has them, and as the page gets them.
pub(super) fn raw_options(widget: &PdfObject) -> Result<Vec<(String, FieldOption)>, EngineError> {
    let Some(options) = widget.get_dict_inheritable("Opt")? else {
        return Ok(Vec::new());
    };
    if !options.is_array()? {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for item in options.array_iter()? {
        // One more than may be listed, to tell that there were more.
        if found.len() > MAX_FIELD_OPTIONS as usize {
            break;
        }
        let Ok(item) = item else { continue };
        let (value, label) = if item.is_array()? {
            match (item.get_array(0)?, item.get_array(1)?) {
                (Some(value), Some(label)) if value.is_string()? && label.is_string()? => {
                    (value.as_string()?, label.as_string()?)
                }
                _ => continue,
            }
        } else if item.is_string()? {
            let text = item.as_string()?;
            (text.clone(), text)
        } else {
            continue;
        };
        let clean = |text: &str| clean_field_text(text, MAX_TEXT_BYTES as usize, false).0;
        found.push((
            value.clone(),
            FieldOption {
                value: clean(&value),
                label: clean(&label),
            },
        ));
    }
    Ok(found)
}

/// Whether the field has scripts, or is made of an action that is one: in the widget or any field
/// above it (`/AA` to format, check, calculate or react to keys; `/A` of a button). Nothing is run
/// here, and a button's never is (ADR 0021).
pub(super) fn has_script(widget: &PdfObject) -> Result<bool, EngineError> {
    let mut node = widget.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if let Some(triggers) = node.get_dict("AA")?
            && triggers.is_dict()?
        {
            for index in 0..triggers.dict_len()? {
                if let Some(action) =
                    triggers.get_dict_val(i32::try_from(index).unwrap_or(i32::MAX))?
                    && is_script(&action)?
                {
                    return Ok(true);
                }
            }
        }
        if let Some(action) = node.get_dict("A")?
            && is_script(&action)?
        {
            return Ok(true);
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(false)
}

/// Whether `action` is a JavaScript action.
fn is_script(action: &PdfObject) -> Result<bool, EngineError> {
    if !action.is_dict()? {
        return Ok(false);
    }
    let named = action
        .get_dict("S")?
        .map(|name| name.as_name())
        .transpose()?
        .is_some_and(|name| name == b"JavaScript");
    Ok(named || action.get_dict("JS")?.is_some())
}

/// Puts check box or radio button `widget` in state `name` (`Off` or its "on" name), and with it
/// every widget of its field: the others of a radio group go off, and the field's value is the
/// state, as MuPDF's own forms do it. MuPDF writes a value as text; a name is what a button's is.
pub(super) fn set_button_state(widget: &PdfObject, name: &str) -> Result<(), EngineError> {
    let mut head = field_head(widget)?;
    let mut budget = MAX_GROUP_WIDGETS;
    set_states(&head, name, 0, &mut budget)?;
    head.dict_put("V", PdfObject::new_name(name)?)?;
    Ok(())
}

/// What the `/V` of a choice field says when it is an array, as for a list box that takes several
/// choices (ISO 32000-1, 12.7.4.4).
enum Chosen {
    /// `/V` is not an array: MuPDF reads it.
    NotAList,
    One(String),
    Several,
}

fn chosen(widget: &PdfObject, kind: FieldKind) -> Result<Chosen, EngineError> {
    if !matches!(kind, FieldKind::Combo | FieldKind::List) {
        return Ok(Chosen::NotAList);
    }
    let Some(value) = widget.get_dict_inheritable("V")? else {
        return Ok(Chosen::NotAList);
    };
    if !value.is_array()? {
        return Ok(Chosen::NotAList);
    }
    Ok(match value.len()? {
        0 => Chosen::One(String::new()),
        1 => match value.get_array(0)? {
            Some(only) if only.is_string()? => Chosen::One(only.as_string()?),
            _ => Chosen::One(String::new()),
        },
        _ => Chosen::Several,
    })
}

/// Constructs the fully qualified PDF field name (ISO 32000-1 §12.7.3.2) by walking `/Parent`
/// up to `MAX_FIELD_DEPTH` levels (with cycle detection) and joining non-empty cleaned `/T`
/// segments with `.`. Returns `Ok(None)` if the widget and its ancestors have no usable `/T`.
pub(super) fn full_field_name(widget: &PdfObject) -> Result<Option<String>, EngineError> {
    let mut parts: Vec<String> = Vec::new();
    let mut visited: HashSet<i32> = HashSet::new();
    let mut node = widget.try_clone()?;

    for _ in 0..MAX_FIELD_DEPTH {
        if node.is_indirect()? {
            let xref = node.as_indirect()?;
            if !visited.insert(xref) {
                break;
            }
        }
        if let Some(t) = node.get_dict("T")?
            && t.is_string()?
            && let Ok(raw) = t.as_string()
        {
            let (cleaned, _) = clean_field_text(&raw, MAX_TEXT_BYTES as usize, false);
            // Partial names must not produce empty hierarchy segments (e.g. leading/trailing `.`).
            let segs: Vec<&str> = cleaned.split('.').filter(|s| !s.is_empty()).collect();
            for seg in segs.into_iter().rev() {
                parts.push(seg.to_owned());
            }
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }

    if parts.is_empty() {
        return Ok(None);
    }
    parts.reverse();
    Ok(Some(parts.join(".")))
}

/// The field a widget belongs to: the first of it and its parents that has a name (`/T`).
pub(super) fn field_head(widget: &PdfObject) -> Result<PdfObject, EngineError> {
    let mut node = widget.try_clone()?;
    for _ in 0..MAX_FIELD_DEPTH {
        if node.get_dict("T")?.is_some() {
            return Ok(node);
        }
        match node.get_dict("Parent")? {
            Some(parent) if parent.is_dict()? => node = parent,
            _ => break,
        }
    }
    Ok(widget.try_clone()?)
}

/// Sets the appearance state of every widget under `node` to `name`, or to `Off` if its
/// appearances have no such state.
fn set_states(
    node: &PdfObject,
    name: &str,
    depth: usize,
    budget: &mut usize,
) -> Result<(), EngineError> {
    if depth > MAX_FIELD_DEPTH || *budget == 0 {
        return Err(EngineError::TooComplex);
    }
    *budget -= 1;
    if let Some(kids) = node.get_dict("Kids")?
        && kids.is_array()?
    {
        // A kid that cannot be read is left as it is.
        for kid in kids.array_iter()?.flatten() {
            set_states(&kid, name, depth + 1, budget)?;
        }
        return Ok(());
    }
    let has_state = match node
        .get_dict("AP")?
        .and_then(|appearances| appearances.get_dict("N").ok().flatten())
    {
        Some(normal) if normal.is_dict()? => normal.get_dict(name)?.is_some(),
        _ => false,
    };
    let mut terminal = node.try_clone()?;
    terminal.dict_put(
        "AS",
        PdfObject::new_name(if has_state { name } else { "Off" })?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::build_pdf;

    /// Builds a single-page PDF containing the given widget dictionary bodies (starting at object
    /// number 5), with an optional document-level `/Lang` on the catalog.
    fn build_form_pdf(catalog_lang: Option<&str>, widgets: &[&str]) -> Vec<u8> {
        let mut objs: Vec<String> = Vec::with_capacity(4 + widgets.len());
        let lang_entry = catalog_lang
            .map(|l| format!(" /Lang ({l})"))
            .unwrap_or_default();
        objs.push(format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm 4 0 R{lang_entry} >>"
        ));
        objs.push("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned());
        let refs: String = (0..widgets.len())
            .map(|i| format!("{} 0 R", 5 + i))
            .collect::<Vec<_>>()
            .join(" ");
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{refs}] >>"
        ));
        objs.push(format!("<< /Fields [{refs}] /DA (/Helv 12 Tf 0 g) >>"));
        for widget in widgets {
            objs.push((*widget).to_owned());
        }
        let refs_str: Vec<&str> = objs.iter().map(String::as_str).collect();
        build_pdf(&refs_str)
    }

    fn pdf_utf16be_hex(text: &str) -> String {
        let mut out = String::from("<FEFF");
        for unit in text.encode_utf16() {
            let _ = write!(out, "{unit:04X}");
        }
        out.push('>');
        out
    }

    fn appearance_stream_and_fonts(doc: &PdfDocument, field_xref: u32) -> (Vec<u8>, PdfObject) {
        let obj = doc
            .doc
            .xref_object(field_xref as i32)
            .expect("xref")
            .expect("widget object");
        let ap_n = obj
            .get_dict("AP")
            .expect("AP")
            .expect("AP dict")
            .get_dict("N")
            .expect("N")
            .expect("AP/N stream");
        let stream = ap_n.read_stream().expect("read AP/N stream");
        let fonts = ap_n
            .get_dict("Resources")
            .expect("Resources")
            .expect("Resources dict")
            .get_dict("Font")
            .expect("Font")
            .expect("Font dict");
        (stream, fonts)
    }

    fn font_encoding_name(fonts: &PdfObject, key: &str) -> Option<String> {
        let font = fonts.get_dict(key).ok().flatten()?;
        let enc = font.get_dict("Encoding").ok().flatten()?;
        let name = enc.as_name().ok()?;
        String::from_utf8(name).ok()
    }

    fn font_cid_ordering(fonts: &PdfObject, key: &str) -> Option<String> {
        let font = fonts.get_dict(key).ok().flatten()?;
        let descendants = font.get_dict("DescendantFonts").ok().flatten()?;
        let desc = descendants.get_array(0).ok().flatten()?;
        let info = desc.get_dict("CIDSystemInfo").ok().flatten()?;
        info.get_dict("Ordering").ok().flatten()?.as_string().ok()
    }

    /// Strips `/ID [ <...> <...> ]` from PDF bytes so two saves can be compared byte-for-byte.
    fn strip_trailer_id(bytes: &[u8]) -> Vec<u8> {
        let needle = b"/ID";
        let Some(pos) = bytes.windows(needle.len()).rposition(|w| w == needle) else {
            return bytes.to_vec();
        };
        let rest = &bytes[pos + needle.len()..];
        let Some(open) = rest.iter().position(|&b| b == b'[') else {
            return bytes.to_vec();
        };
        let Some(close_rel) = rest[open..].iter().position(|&b| b == b']') else {
            return bytes.to_vec();
        };
        let end = pos + needle.len() + open + close_rel + 1;
        let mut out = Vec::with_capacity(bytes.len());
        out.extend_from_slice(&bytes[..pos]);
        out.extend_from_slice(&bytes[end..]);
        out
    }

    /// Parses all `<x> <y> Td` coordinates from an appearance stream.
    fn parse_td_coords(stream: &[u8]) -> Vec<(f32, f32)> {
        let text = String::from_utf8_lossy(stream);
        let mut coords = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() == 3
                && parts[2] == "Td"
                && let (Ok(x), Ok(y)) = (parts[0].parse::<f32>(), parts[1].parse::<f32>())
            {
                coords.push((x, y));
            }
        }
        coords
    }

    /// Extracts `(x, y, w, h)` of any `q\n<r> <g> <b> rg\n<x> <y> <w> <h> re\nf\nQ` highlight block
    /// placed before `BT\n`.
    fn parse_highlight_rects(stream: &[u8]) -> Vec<(f32, f32, f32, f32)> {
        let text = String::from_utf8_lossy(stream);
        let before_bt = text.split("\nBT\n").next().unwrap_or("");
        let lines: Vec<&str> = before_bt.lines().collect();
        let mut rects = Vec::new();
        for window in lines.windows(5) {
            if window[0] == "q"
                && window[1].ends_with(" rg")
                && window[3] == "f"
                && window[4] == "Q"
            {
                let parts: Vec<&str> = window[2].split_whitespace().collect();
                if parts.len() == 5
                    && parts[4] == "re"
                    && let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                        parts[0].parse::<f32>(),
                        parts[1].parse::<f32>(),
                        parts[2].parse::<f32>(),
                        parts[3].parse::<f32>(),
                    )
                {
                    rects.push((x, y, w, h));
                }
            }
        }
        rects
    }

    fn save_document_bytes(doc: &PdfDocument) -> Vec<u8> {
        let mut out = Vec::new();
        doc.doc.write_to(&mut out).expect("write pdf");
        out
    }

    #[test]
    fn default_language_uses_cns1_without_mutating_catalog_or_widget_lang() {
        let pdf = build_form_pdf(
            None,
            &[
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [50 700 260 724] /DA (/Helv 12 Tf 0 g) >>",
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (other) /Rect [50 660 260 684] /DA (/Helv 12 Tf 0 g) >>",
            ],
        );
        let mut doc = PdfDocument::from_bytes(&pdf).expect("open");
        doc.set_field_value(0, FieldId(5), "閱讀 Reading")
            .expect("fill chinese + english");

        let (stream, fonts) = appearance_stream_and_fonts(&doc, 5);
        assert_eq!(
            font_encoding_name(&fonts, "Ming").as_deref(),
            Some("UniCNS-UTF16-H"),
            "missing /Lang must default to Adobe-CNS1 UniCNS-UTF16-H"
        );
        assert_eq!(font_cid_ordering(&fonts, "Ming").as_deref(), Some("CNS1"));
        assert!(
            fonts.get_dict("Mincho").expect("Mincho").is_none(),
            "Japan1 /Mincho must not be emitted when defaulting to Traditional Chinese"
        );
        assert!(
            String::from_utf8_lossy(&stream).contains("/Ming 12 Tf"),
            "appearance stream should select /Ming"
        );

        // Neither the document catalog nor the widget should retain a newly added `/Lang`.
        assert!(
            doc.doc
                .catalog()
                .expect("catalog")
                .get_dict("Lang")
                .expect("catalog Lang")
                .is_none(),
            "catalog /Lang must not be modified"
        );
        assert!(
            doc.doc
                .xref_object(5)
                .expect("xref 5")
                .expect("widget 5")
                .get_dict("Lang")
                .expect("widget Lang")
                .is_none(),
            "temporary widget /Lang must be removed after synthesis"
        );

        // Editing a second field on the same page must not re-synthesize field 5 back to Japan1.
        doc.set_field_value(0, FieldId(6), "Second field")
            .expect("fill second field");
        let saved_a = save_document_bytes(&doc);
        let saved_b = save_document_bytes(&doc);
        assert_eq!(
            strip_trailer_id(&saved_a),
            strip_trailer_id(&saved_b),
            "repeated saves should be identical apart from trailer /ID"
        );

        let reopened = PdfDocument::from_bytes(&saved_a).expect("reopen");
        let (_, reopened_fonts) = appearance_stream_and_fonts(&reopened, 5);
        assert_eq!(
            font_encoding_name(&reopened_fonts, "Ming").as_deref(),
            Some("UniCNS-UTF16-H"),
            "first field must keep UniCNS-UTF16-H after editing another field and saving"
        );
        assert!(reopened_fonts.get_dict("Mincho").expect("Mincho").is_none());
    }

    #[test]
    fn explicit_document_and_field_languages_are_respected() {
        // Document `/Lang (ja)` -> keep Adobe-Japan1.
        let pdf_ja = build_form_pdf(
            Some("ja"),
            &[
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [50 700 260 724] /DA (/Helv 12 Tf 0 g) >>",
            ],
        );
        let mut doc_ja = PdfDocument::from_bytes(&pdf_ja).expect("open ja");
        doc_ja
            .set_field_value(0, FieldId(5), "閱讀 Reading")
            .expect("fill ja");
        let (_, fonts_ja) = appearance_stream_and_fonts(&doc_ja, 5);
        assert_eq!(
            font_encoding_name(&fonts_ja, "Mincho").as_deref(),
            Some("UniJIS-UTF16-H"),
            "document /Lang (ja) must stay Adobe-Japan1"
        );
        assert_eq!(
            font_cid_ordering(&fonts_ja, "Mincho").as_deref(),
            Some("Japan1")
        );
        assert!(fonts_ja.get_dict("Ming").expect("Ming").is_none());

        // Field `/Lang (zh-CN)` without document `/Lang` -> keep Adobe-GB1.
        let pdf_cn = build_form_pdf(
            None,
            &[
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Lang (zh-CN) /Rect [50 700 260 724] /DA (/Helv 12 Tf 0 g) >>",
            ],
        );
        let mut doc_cn = PdfDocument::from_bytes(&pdf_cn).expect("open cn");
        doc_cn
            .set_field_value(0, FieldId(5), "閱讀 Reading")
            .expect("fill cn");
        let (_, fonts_cn) = appearance_stream_and_fonts(&doc_cn, 5);
        assert_eq!(
            font_encoding_name(&fonts_cn, "Song").as_deref(),
            Some("UniGB-UTF16-H"),
            "field /Lang (zh-CN) must stay Adobe-GB1"
        );
        assert!(fonts_cn.get_dict("Ming").expect("Ming").is_none());

        // Field `/Lang (zh-Hant)` overrides document `/Lang (ja)`.
        let pdf_override = build_form_pdf(
            Some("ja"),
            &[
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Lang (zh-Hant) /Rect [50 700 260 724] /DA (/Helv 12 Tf 0 g) >>",
            ],
        );
        let mut doc_override = PdfDocument::from_bytes(&pdf_override).expect("open override");
        doc_override
            .set_field_value(0, FieldId(5), "閱讀 Reading")
            .expect("fill override");
        let (_, fonts_override) = appearance_stream_and_fonts(&doc_override, 5);
        assert_eq!(
            font_encoding_name(&fonts_override, "Ming").as_deref(),
            Some("UniCNS-UTF16-H"),
            "field /Lang (zh-Hant) must override document /Lang (ja)"
        );
        assert!(fonts_override.get_dict("Mincho").expect("Mincho").is_none());
    }

    #[test]
    fn space_after_chinese_uses_latin_font_and_consistent_layout() {
        let pdf = build_form_pdf(
            None,
            &[
                // 5: left-aligned mixed text
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (mixed) /Rect [50 700 260 724] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>",
                // 6: Chinese-only with space (MuPDF originally omits /Helv from Resources/Font)
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (cjk_only) /Rect [50 660 260 684] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>",
                // 7: right-aligned (`Q = 2`)
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (right) /Q 2 /Rect [50 620 260 644] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>",
                // 8: center-aligned (`Q = 1`)
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (center) /Q 1 /Rect [50 580 260 604] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>",
                // 9: auto font size (`0 Tf`) fitting width
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (autosize) /Rect [50 520 110 560] /DA (/Helv 0 Tf 0 g) /BS << /W 1 >> >>",
                // 10: narrow multiline box where 1em space wrongly wraps but Latin space fits on 1 line
                "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 4096 /T (wrap) /Rect [50 400 100 480] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>",
            ],
        );
        let mut doc = PdfDocument::from_bytes(&pdf).expect("open");

        doc.set_field_value(0, FieldId(5), "王小明 John Doe")
            .expect("fill mixed");
        let (stream5, _) = appearance_stream_and_fonts(&doc, 5);
        let text5 = String::from_utf8_lossy(&stream5);
        assert!(
            !text5.contains("0020"),
            "ASCII space after CJK must not be encoded in CJK hex string: {text5}"
        );
        assert!(
            text5.contains("/Helv 12 Tf\n( John Doe) Tj"),
            "space before Latin text should be emitted in /Helv: {text5}"
        );

        doc.set_field_value(0, FieldId(6), "王小明 陳大文")
            .expect("fill cjk_only");
        let (stream6, fonts6) = appearance_stream_and_fonts(&doc, 6);
        let text6 = String::from_utf8_lossy(&stream6);
        assert!(
            fonts6.get_dict("Helv").expect("Helv").is_some(),
            "Chinese-only text with space must add /Helv to /Resources /Font"
        );
        assert!(
            !text6.contains("0020"),
            "ASCII space between Chinese runs must not use CJK hex: {text6}"
        );
        assert!(
            text6.contains("/Helv 12 Tf\n( ) Tj"),
            "space between Chinese runs must be drawn with /Helv: {text6}"
        );

        // Verify right-aligned and center-aligned Td x matches Latin space advance, not 1em.
        let helv = Font::new("Helvetica").expect("Helvetica");
        let space_w = base14_char_width(&helv, ' ').expect("space advance");
        let john_w: f32 = "John"
            .chars()
            .map(|c| base14_char_width(&helv, c).expect("advance"))
            .sum();
        let expected_tw = (3.0 + space_w + john_w) * 12.0;
        let inner_w = (260.0 - 50.0) - 4.0; // padding = 2 * border(1) = 2 each side

        doc.set_field_value(0, FieldId(7), "王小明 John")
            .expect("fill right");
        let (stream7, _) = appearance_stream_and_fonts(&doc, 7);
        let td7 = parse_td_coords(&stream7);
        assert_eq!(td7.len(), 1);
        let expected_right_x = 2.0 + (inner_w - expected_tw);
        assert!(
            (td7[0].0 - expected_right_x).abs() < 0.05,
            "right-aligned Td x ({}) should match Latin space width ({expected_right_x})",
            td7[0].0
        );

        doc.set_field_value(0, FieldId(8), "王小明 John")
            .expect("fill center");
        let (stream8, _) = appearance_stream_and_fonts(&doc, 8);
        let td8 = parse_td_coords(&stream8);
        assert_eq!(td8.len(), 1);
        let expected_center_x = 2.0 + (inner_w - expected_tw) / 2.0;
        assert!(
            (td8[0].0 - expected_center_x).abs() < 0.05,
            "center-aligned Td x ({}) should match Latin space width ({expected_center_x})",
            td8[0].0
        );

        // Verify auto-size (`0 Tf`) computes font size using Latin space width (`4 + space_w`),
        // not `5.0`.
        doc.set_field_value(0, FieldId(9), "中文 中文")
            .expect("fill autosize");
        let (stream9, _) = appearance_stream_and_fonts(&doc, 9);
        let text9 = String::from_utf8_lossy(&stream9);
        let auto_inner_w = (110.0 - 50.0) - 4.0; // 56pt
        let expected_size = auto_inner_w / (4.0 + space_w);
        let tf_size = text9
            .lines()
            .find_map(|line| {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() == 3 && parts[0] == "/Ming" && parts[2] == "Tf" {
                    parts[1].parse::<f32>().ok()
                } else {
                    None
                }
            })
            .expect("Tf size in auto-sized stream");
        assert!(
            (tf_size - expected_size).abs() < 0.05,
            "auto font size ({tf_size}) should match Latin space width ({expected_size})"
        );

        // Verify multiline wrapping uses Latin space width:
        // Rect width = 50, border = 1 -> inner_w = 46.
        // "閱讀 ab" with Latin space = (2 + 0.278 + width("ab")) * 12 ≈ 40.7 <= 46 -> 1 visual line.
        // With buggy 1em space = (2 + 1.0 + width("ab")) * 12 ≈ 49.3 > 46 -> 2 visual lines.
        doc.set_field_value(0, FieldId(10), "閱讀 ab")
            .expect("fill wrap");
        let (stream10, _) = appearance_stream_and_fonts(&doc, 10);
        let text10 = String::from_utf8_lossy(&stream10);
        assert!(!text10.contains("0020"));
        let td10 = parse_td_coords(&stream10);
        // 1 initial Td + 1 line Td = 2 Td operators total when kept on one line.
        assert_eq!(
            td10.len(),
            2,
            "\"閱讀 ab\" should fit on 1 wrapped line with Latin space width, got stream:\n{text10}"
        );
    }

    #[test]
    fn listbox_highlights_selected_row_using_ti_and_font_size() {
        let opt_array = format!(
            "[ [(v0) {}] [(v1) {}] [(v2) {}] [(v3) {}] ]",
            pdf_utf16be_hex("第一項 First"),
            pdf_utf16be_hex("第二項 Second"),
            pdf_utf16be_hex("第三項 Third"),
            pdf_utf16be_hex("第四項 Fourth"),
        );
        let w5 = format!(
            "<< /Type /Annot /Subtype /Widget /FT /Ch /T (list_top0) /Opt {opt_array} /Rect [50 600 230 690] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>"
        );
        let w6 = format!(
            "<< /Type /Annot /Subtype /Widget /FT /Ch /T (list_top2) /TI 2 /Opt {opt_array} /Rect [50 480 230 570] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>"
        );
        let w7 = format!(
            "<< /Type /Annot /Subtype /Widget /FT /Ch /T (list_big) /Opt {opt_array} /Rect [50 320 230 440] /DA (/Helv 16 Tf 0 g) /BS << /W 1 >> >>"
        );
        let pdf = build_form_pdf(None, &[&w5, &w6, &w7]);
        let mut doc = PdfDocument::from_bytes(&pdf).expect("open");

        // Select second item (`v1`, row 1 when `/TI = 0`).
        doc.set_field_value(0, FieldId(5), "v1").expect("select v1");
        let (stream5, fonts5) = appearance_stream_and_fonts(&doc, 5);
        assert_eq!(
            font_encoding_name(&fonts5, "Ming").as_deref(),
            Some("UniCNS-UTF16-H")
        );
        assert!(
            !String::from_utf8_lossy(&stream5).contains("0020"),
            "listbox options should also use Latin spaces"
        );
        let rects5 = parse_highlight_rects(&stream5);
        assert_eq!(
            rects5.len(),
            1,
            "selected listbox item must draw 1 highlight"
        );
        let (rx, ry, rw, rh) = rects5[0];
        let expected_lh_12 = 12.0 * 1.116;
        // BBox: w=180, h=90, border=1, padding=2, inner_h=86, y_base_0 = 2 + 86 - 13.392 = 74.608
        // row 1 bottom = 74.608 - 13.392 - 2.4 = 58.816
        let expected_y_row1 = (2.0 + 86.0 - expected_lh_12) - expected_lh_12 - 0.2 * 12.0;
        assert!((rx - 1.0).abs() < 0.01);
        assert!((rw - 178.0).abs() < 0.01);
        assert!((rh - expected_lh_12).abs() < 0.01);
        assert!(
            (ry - expected_y_row1).abs() < 0.05,
            "row 1 highlight y ({ry}) should match {expected_y_row1}"
        );

        // Clear selection (`""`) -> no highlight rectangle.
        doc.set_field_value(0, FieldId(5), "")
            .expect("clear listbox");
        let (stream5_empty, _) = appearance_stream_and_fonts(&doc, 5);
        assert!(
            parse_highlight_rects(&stream5_empty).is_empty(),
            "cleared listbox must not draw a highlight rectangle"
        );

        // `/TI = 2`, select `v3` (index 3 -> visible row 1, same y as `v1` with `/TI = 0`).
        doc.set_field_value(0, FieldId(6), "v3")
            .expect("select v3 with TI=2");
        let (stream6, _) = appearance_stream_and_fonts(&doc, 6);
        let rects6 = parse_highlight_rects(&stream6);
        assert_eq!(rects6.len(), 1);
        assert!(
            (rects6[0].1 - expected_y_row1).abs() < 0.05,
            "with /TI=2, index 3 should highlight visible row 1 ({expected_y_row1}), got {}",
            rects6[0].1
        );

        // `/TI = 2`, select `v0` (index 0 < `/TI = 2`, scrolled off above top) -> no highlight.
        doc.set_field_value(0, FieldId(6), "v0")
            .expect("select v0 above TI=2");
        let (stream6_off, _) = appearance_stream_and_fonts(&doc, 6);
        assert!(
            parse_highlight_rects(&stream6_off).is_empty(),
            "selection scrolled above /TI must not draw a highlight"
        );

        // Larger font size (`16 Tf`) scales highlight height to `16 * 1.116`.
        doc.set_field_value(0, FieldId(7), "v0")
            .expect("select v0 at 16pt");
        let (stream7, _) = appearance_stream_and_fonts(&doc, 7);
        let rects7 = parse_highlight_rects(&stream7);
        assert_eq!(rects7.len(), 1);
        let expected_lh_16 = 16.0 * 1.116;
        assert!(
            (rects7[0].3 - expected_lh_16).abs() < 0.01,
            "16pt listbox highlight height ({}) should match {expected_lh_16}",
            rects7[0].3
        );
    }

    #[test]
    fn combo_multiline_and_comb_fields_still_work_and_flatten() {
        let opt_combo = format!(
            "[ {} {} ]",
            pdf_utf16be_hex("選項 A"),
            pdf_utf16be_hex("選項 B"),
        );
        let w5 = format!(
            "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (combo) /Opt {opt_combo} /Rect [50 700 240 724] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>"
        );
        let w6 = "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 4096 /T (multi) /Rect [50 610 240 680] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> >>";
        let w7 = "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 16777216 /MaxLen 6 /T (comb) /Rect [50 560 230 584] /DA (/Helv 12 Tf 0 g) /BS << /W 1 >> /MK << /BC [0] >> >>";
        let pdf = build_form_pdf(None, &[&w5, w6, w7]);
        let mut doc = PdfDocument::from_bytes(&pdf).expect("open");

        doc.set_field_value(0, FieldId(5), "選項 A")
            .expect("fill combo");
        doc.set_field_value(0, FieldId(6), "第一行 One\n第二行 Two")
            .expect("fill multiline");
        doc.set_field_value(0, FieldId(7), "甲乙 CD")
            .expect("fill comb");

        let (stream5, fonts5) = appearance_stream_and_fonts(&doc, 5);
        assert_eq!(
            font_encoding_name(&fonts5, "Ming").as_deref(),
            Some("UniCNS-UTF16-H")
        );
        assert!(!String::from_utf8_lossy(&stream5).contains("0020"));
        assert!(parse_highlight_rects(&stream5).is_empty());

        let (stream6, fonts6) = appearance_stream_and_fonts(&doc, 6);
        assert_eq!(
            font_encoding_name(&fonts6, "Ming").as_deref(),
            Some("UniCNS-UTF16-H")
        );
        assert!(!String::from_utf8_lossy(&stream6).contains("0020"));
        assert_eq!(parse_td_coords(&stream6).len(), 3); // initial Td + 2 lines

        let (stream7, fonts7) = appearance_stream_and_fonts(&doc, 7);
        let text7 = String::from_utf8_lossy(&stream7);
        assert_eq!(
            font_encoding_name(&fonts7, "Ming").as_deref(),
            Some("UniCNS-UTF16-H")
        );
        assert!(!text7.contains("0020"));
        assert!(text7.contains("] TJ"), "comb field must keep TJ layout");
        assert!(
            text7.contains(" l s\n"),
            "comb field must keep vertical cell divider lines"
        );

        // Save and reopen: values persist.
        let bytes = save_document_bytes(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let fields = reopened.page_fields(0).expect("page_fields");
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].value, "選項 A");
        assert_eq!(fields[1].value, "第一行 One\n第二行 Two");
        assert_eq!(fields[2].value, "甲乙 CD");

        // Flattening keeps the filled text on the page.
        let mut flat = PdfDocument::from_bytes(&bytes).expect("reopen for flatten");
        flat.flatten_form().expect("flatten");
        assert!(
            flat.page_fields(0)
                .expect("fields after flatten")
                .is_empty()
        );
        let flat_bytes = save_document_bytes(&flat);
        let flat_reopened = PdfDocument::from_bytes(&flat_bytes).expect("reopen flat");
        let page_text = flat_reopened.page_text(0, 10_000).expect("page text");
        let joined: String = page_text.lines.iter().map(|l| l.text.as_str()).collect();
        assert!(joined.contains("選項") && joined.contains("One") && joined.contains("Two"));
    }
}
