//! Form fields (B2-09, docs/architecture/forms.md): listing a page's fields, filling them in, and
//! flattening the form into page content.
//!
//! Nothing is ever run. MuPDF is built without JavaScript; a field is only told that its value
//! changed (`ignore_trigger_events`), and a field's scripts only make `FormField::has_script` true,
//! so the page can say that they will not run.

use std::collections::HashMap;
use std::fmt::Write as _;

use ipc_contract::limits::{
    MAX_FIELD_OPTIONS, MAX_FIELD_VALUE_BYTES, MAX_FIELDS_PER_PAGE, MAX_TEXT_BYTES,
};
use ipc_contract::text::{clean_display_text, clean_field_text};
use ipc_contract::types::{FieldId, FieldKind, FieldOption, FormField, Rect};
use ipc_contract::validate::check_field_value;
use mupdf::color::AnnotationColor;
use mupdf::pdf::{
    AnnotationFlags, AnnotationTextAlign, FieldFlags, PdfObject, PdfWidget, WidgetType,
};
use mupdf::{Buffer, Font, SimpleFontEncoding};

use super::{EngineError, PdfDocument};

/// How far up the chain of parent fields, and down the kids of a field group, to go: a cycle or
/// an absurd depth is cut.
const MAX_FIELD_DEPTH: usize = 64;

/// Most widgets set when a radio group or check box group takes a new state.
const MAX_GROUP_WIDGETS: usize = 100_000;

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
            if let Ok(Some(field)) = read_field(&widget) {
                fields.push(field);
            }
        }
        Ok(fields)
    }

    /// Sets the value of field `field` of page `index` (see `Edit::SetFieldValue`). A field the
    /// page does not list, one that cannot be changed, and a value the field cannot have (not an
    /// option of a list, too long, several lines in one line, a check box neither on nor off)
    /// change nothing.
    pub fn set_field_value(
        &mut self,
        index: u32,
        field: FieldId,
        value: &str,
    ) -> Result<(), EngineError> {
        let page = self.pdf_page(index)?;
        let wanted = i32::try_from(field.0).map_err(|_| no_such_field())?;
        let mut widget = page
            .widgets()
            .find(|widget| widget.xref().is_ok_and(|number| number == wanted))
            .ok_or_else(no_such_field)?;
        let listed = read_field(&widget)?.ok_or_else(no_such_field)?;
        if listed.read_only {
            return Err(EngineError::InvalidEdit("the field cannot be changed"));
        }
        let object = widget.annotation().object();
        let edit = validate_field_edit(&object, &listed, value, false)?;
        self.apply_field_edit(&mut widget, &edit)
    }

    /// Resets every fillable form field on every page back to its default value (`/DV`) when valid,
    /// or clears it otherwise (B8-02, Issue #832). Read-only, hidden, push-button, and signature
    /// fields are untouched. All target values are computed and validated before any widget is
    /// modified; no scripts are run.
    pub fn reset_form(&mut self) -> Result<(), EngineError> {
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
                if listed.read_only {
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
        let widget_obj = widget.annotation().object();
        // When neither the field hierarchy nor the document catalog specifies `/Lang`, MuPDF
        // defaults Han characters to Adobe-Japan1 (`/Mincho`, `UniJIS-UTF16-H`), which drops
        // Traditional Chinese glyphs in readers such as Chrome. Temporarily set `/Lang` to
        // `zh-Hant` during appearance synthesis so MuPDF emits Adobe-CNS1 (`/Ming`,
        // `UniCNS-UTF16-H`), then remove it without touching the document catalog or leaving
        // PDF 2.0 annotation `/Lang` metadata behind on fields that did not have one (#865).
        let temp_lang = if has_explicit_language(&self.doc, &widget_obj)? {
            None
        } else {
            let mut target = if widget_obj.get_dict("Lang")?.is_some() {
                widget_obj.try_clone()?
            } else {
                field_head(&widget_obj)?
            };
            let previous = target.get_dict("Lang")?;
            target.dict_put("Lang", PdfObject::new_string("zh-Hant")?)?;
            Some((target, previous))
        };
        let update_result = widget.update();
        if let Some((mut target, previous)) = temp_lang {
            let restore = match previous {
                Some(old) => target.dict_put("Lang", old),
                None => target.dict_delete("Lang"),
            };
            if update_result.is_ok() {
                restore?;
            }
        }
        update_result?;
        self.postprocess_appearance(widget, value)?;
        Ok(())
    }

    /// Post-processes a widget's MuPDF-generated `/AP /N` appearance stream after `widget.update()`
    /// to:
    /// 1. move ASCII spaces following CJK characters to the field's Latin Base-14 font with
    ///    consistent width metrics for sizing, alignment, and line wrapping; and
    /// 2. draw a selection highlight rectangle behind the selected option of a list box based on
    ///    `/TI` and font size (#865).
    fn postprocess_appearance(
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
        let mut measured_paragraphs: Vec<Vec<MeasuredGlyph>> =
            Vec::with_capacity(paragraphs.len());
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

fn push_listbox_highlight(
    out: &mut Vec<u8>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    light_text: bool,
) {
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
fn push_pdf_num(out: &mut Vec<u8>, value: f32) {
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

enum FieldEditValue {
    Text(String),
    Button(String),
}

/// Checks that `value` may be written into `listed` (`object` is its widget dictionary) and returns
/// the exact value to store. Shared by `set_field_value` and `reset_form` so an untrusted `/DV`
/// from the file faces every check an IPC edit does.
fn validate_field_edit(
    object: &PdfObject,
    listed: &FormField,
    value: &str,
    allow_radio_off: bool,
) -> Result<FieldEditValue, EngineError> {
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

fn no_such_field() -> EngineError {
    EngineError::InvalidEdit("no such field on the page")
}

/// `widget` as the page lists it; `None` for what it does not list.
fn read_field(widget: &PdfWidget) -> Result<Option<FormField>, EngineError> {
    let annotation = widget.annotation();
    if annotation.flags()?.intersects(
        AnnotationFlags::IS_HIDDEN | AnnotationFlags::NO_VIEW | AnnotationFlags::IS_INVISIBLE,
    ) {
        return Ok(None);
    }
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
    }))
}

/// What a check box or radio button is: the state its appearance shows (`/AS`), else the value
/// of its field, else off.
fn button_state(widget: &PdfObject) -> Result<String, EngineError> {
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
fn on_state(widget: &PdfObject) -> Result<Option<String>, EngineError> {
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
fn raw_options(widget: &PdfObject) -> Result<Vec<(String, FieldOption)>, EngineError> {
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
/// above it (`/AA` to format, check, calculate or react to keys; `/A` of a button). They are
/// never run, MuPDF having no JavaScript; the page says so.
fn has_script(widget: &PdfObject) -> Result<bool, EngineError> {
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
fn set_button_state(widget: &PdfObject, name: &str) -> Result<(), EngineError> {
    let mut head = field_head(widget)?;
    let mut budget = MAX_GROUP_WIDGETS;
    set_states(&head, name, 0, &mut budget)?;
    head.dict_put("V", PdfObject::new_name(name)?)?;
    Ok(())
}

/// The field a widget belongs to: the first of it and its parents that has a name (`/T`).
fn field_head(widget: &PdfObject) -> Result<PdfObject, EngineError> {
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
