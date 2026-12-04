//! A text box as PDF objects: the font of its model (a subset, as a Type0 font over a
//! CIDFontType2), and the private entry of its annotation that holds the model again, so that a
//! box can be set again from the file alone (moved, resized, another colour) without the font.

use std::collections::BTreeMap;

use ipc_contract::limits::{MAX_PAGE_SIDE_PT, MAX_TEXT_BOX_GLYPHS, MAX_TEXT_BOX_SUBSET_BYTES};
use ipc_contract::types::{Rgb, TextAlign, TextBoxStyle};
use ipc_contract::validate::{Validate, check_text_box_text};
use ipc_contract::worker::{ModelGlyph, TextBoxModel};
use mupdf::Buffer;
use mupdf::pdf::PdfObject;

use super::EngineError;

/// The entry of the annotation dictionary that says the app made it, and holds the model.
pub(in crate::engine) const KEY: &str = "PdfReaderTextBox";

/// Oldest private entry version still supported (v1 = plain text box; v2 = optional callout).
const MIN_VERSION: i32 = 1;
/// Current private entry version when a callout is attached (B7-10).
const VERSION_CALLOUT: i32 = 2;

/// Callout geometry stored in the private entry in PDF user space (so page `/Rotate` stays exact).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::engine) struct StoredCallout {
    /// Inner text box rectangle `[x0, y0, x1, y1]` in PDF user space (`x0 < x1`, `y0 < y1`).
    pub box_pdf: [f32; 4],
    /// Callout leader points (2 or 3 `[x, y]` pairs) in PDF user space.
    pub points_pdf: Vec<[f32; 2]>,
    /// Whether the start point has an open arrowhead (`/LE /OpenArrow`).
    pub arrow: bool,
}

pub(super) fn parse(doc: &mupdf::pdf::PdfDocument, source: &str) -> Result<PdfObject, EngineError> {
    Ok(doc.new_object_from_str(source)?)
}

pub(super) fn object_number(object: &PdfObject) -> Result<i32, EngineError> {
    Ok(object.as_indirect()?)
}

/// `text` as a PDF text string: UTF-16 with a byte order mark, in hexadecimal.
pub(in crate::engine) fn utf16_hex(text: &str) -> String {
    let units: String = text
        .encode_utf16()
        .map(|unit| format!("{unit:04X}"))
        .collect();
    format!("<FEFF{units}>")
}

/// The text of a PDF text string made by [`utf16_hex`]; `None` for anything else.
fn from_utf16(bytes: &[u8]) -> Option<String> {
    let body = bytes.strip_prefix(&[0xFE, 0xFF])?;
    let (pairs, rest) = body.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    String::from_utf16(
        &pairs
            .iter()
            .map(|&[high, low]| u16::from_be_bytes([high, low]))
            .collect::<Vec<_>>(),
    )
    .ok()
}

/// What the glyphs mean, so that other readers can search and copy the words.
fn to_unicode(
    doc: &mut mupdf::pdf::PdfDocument,
    model: &TextBoxModel,
) -> Result<PdfObject, EngineError> {
    let mut pairs: BTreeMap<u16, char> = BTreeMap::new();
    for glyph in &model.glyphs {
        pairs.entry(glyph.cid).or_insert(glyph.ch);
    }
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def \
         /CMapName /Adobe-Identity-UCS def /CMapType 2 def \
         1 begincodespacerange <0000> <FFFF> endcodespacerange\n",
    );
    cmap.push_str(&format!("{} beginbfchar\n", pairs.len()));
    for (cid, ch) in &pairs {
        let mut units = [0u16; 2];
        let text: String = ch
            .encode_utf16(&mut units)
            .iter()
            .map(|unit| format!("{unit:04X}"))
            .collect();
        cmap.push_str(&format!("<{cid:04X}> <{text}>\n"));
    }
    cmap.push_str("endbfchar\nendcmap CMapName currentdict /CMap defineresource pop end end\n");
    Ok(doc.add_stream(&Buffer::from_bytes(cmap.as_bytes())?, None, false)?)
}

/// The font of `model` as objects of `doc`, with `subset` as its file: the Type0 font, and the
/// stream of the file.
pub(super) fn write_font(
    doc: &mut mupdf::pdf::PdfDocument,
    model: &TextBoxModel,
    subset: &[u8],
) -> Result<(PdfObject, PdfObject), EngineError> {
    let base = &model.base;
    let length = parse(doc, &format!("<< /Length1 {} >>", subset.len()))?;
    let file = doc.add_stream(&Buffer::from_bytes(subset)?, Some(&length), false)?;
    let descriptor = parse(
        doc,
        &format!(
            "<< /Type /FontDescriptor /FontName /{base} /Flags 4 /FontBBox [{} {} {} {}] \
             /ItalicAngle 0 /Ascent {} /Descent {} /CapHeight {} /StemV 80 /FontFile2 {} 0 R >>",
            model.bbox[0],
            model.bbox[1],
            model.bbox[2],
            model.bbox[3],
            model.ascent,
            model.descent,
            model.cap_height,
            object_number(&file)?,
        ),
    )?;
    let descriptor = doc.add_object(&descriptor)?;
    let widths: BTreeMap<u16, u16> = model
        .glyphs
        .iter()
        .map(|glyph| (glyph.cid, glyph.advance))
        .collect();
    let widths: String = widths
        .iter()
        .map(|(cid, width)| format!("{cid} [{width}] "))
        .collect();
    let descendant = parse(
        doc,
        &format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{base} \
             /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
             /FontDescriptor {} 0 R /CIDToGIDMap /Identity /DW 1000 /W [{widths}] >>",
            object_number(&descriptor)?,
        ),
    )?;
    let descendant = doc.add_object(&descendant)?;
    let unicode = to_unicode(doc, model)?;
    let type0 = parse(
        doc,
        &format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /{base} /Encoding /Identity-H \
             /DescendantFonts [{} 0 R] /ToUnicode {} 0 R >>",
            object_number(&descendant)?,
            object_number(&unicode)?,
        ),
    )?;
    Ok((doc.add_object(&type0)?, file))
}

fn quadding(align: TextAlign) -> i32 {
    match align {
        TextAlign::Left => 0,
        TextAlign::Center => 1,
        TextAlign::Right => 2,
    }
}

/// The private entry that holds `model`, `style`, and optional `callout`, as dictionary source;
/// `file` is the stream of the subset. `overflow`: the words do not fit the box.
pub(super) fn entry_source(
    model: &TextBoxModel,
    style: &TextBoxStyle,
    overflow: bool,
    file: &PdfObject,
    callout: Option<&StoredCallout>,
) -> Result<String, EngineError> {
    let glyphs: String = model
        .glyphs
        .iter()
        .map(|glyph| format!("{} {} {} ", glyph.cid, glyph.advance, u32::from(glyph.ch)))
        .collect();
    let version = if callout.is_some() {
        VERSION_CALLOUT
    } else {
        MIN_VERSION
    };
    let callout_entry = match callout {
        Some(co) => {
            let pts: String = co
                .points_pdf
                .iter()
                .map(|p| format!("{:.3} {:.3} ", p[0], p[1]))
                .collect();
            format!(
                " /Callout << /Box [{:.3} {:.3} {:.3} {:.3}] /CL [{pts}] /Arrow {} >>",
                co.box_pdf[0], co.box_pdf[1], co.box_pdf[2], co.box_pdf[3], co.arrow,
            )
        }
        None => String::new(),
    };
    Ok(format!(
        "<< /V {version} /Text {} /Font {} /Face {} /Base /{} \
         /M [{} {} {} {} {} {} {} {}] /G [{glyphs}] /S {} /C [{} {} {}] /A {} \
         /Over {overflow} /View {} /File {} 0 R{callout_entry} >>",
        utf16_hex(&model.text),
        utf16_hex(&model.font),
        model.face,
        model.base,
        model.ascent,
        model.descent,
        model.cap_height,
        model.step,
        model.bbox[0],
        model.bbox[1],
        model.bbox[2],
        model.bbox[3],
        style.size,
        style.color.r,
        style.color.g,
        style.color.b,
        quadding(style.align),
        model.view_only,
        object_number(file)?,
    ))
}

fn check_version(entry: &PdfObject) -> Result<i32, EngineError> {
    let v = int(entry, "V")?;
    if !(MIN_VERSION..=VERSION_CALLOUT).contains(&v) {
        return Err(EngineError::InvalidEdit("a text box that is not the app's"));
    }
    Ok(v)
}

fn foreign() -> EngineError {
    EngineError::InvalidEdit("a text box that is not the app's")
}

/// Reads a 4-element PDF number array whose coordinates are finite and within `MAX_PAGE_SIDE_PT`.
fn read_four_floats(array: &PdfObject) -> Result<[f32; 4], EngineError> {
    if array.len()? != 4 {
        return Err(foreign());
    }
    let mut out = [0.0f32; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        let v = array.get_array(i as i32)?.ok_or_else(foreign)?.as_float()?;
        if !v.is_finite() || v.abs() > MAX_PAGE_SIDE_PT {
            return Err(foreign());
        }
        *slot = v;
    }
    Ok(out)
}

/// Reads a `/CL` array (4 or 6 finite numbers within `MAX_PAGE_SIDE_PT`, no duplicate adjacent
/// points) in PDF user space.
fn read_callout_points(dict: &PdfObject) -> Result<Vec<[f32; 2]>, EngineError> {
    let cl_obj = field(dict, "CL")?;
    let cl_len = cl_obj.len()?;
    if cl_len != 4 && cl_len != 6 {
        return Err(foreign());
    }
    let mut points_pdf = Vec::with_capacity(cl_len / 2);
    for i in 0..(cl_len / 2) {
        let x = cl_obj
            .get_array((i * 2) as i32)?
            .ok_or_else(foreign)?
            .as_float()?;
        let y = cl_obj
            .get_array((i * 2 + 1) as i32)?
            .ok_or_else(foreign)?
            .as_float()?;
        if !x.is_finite()
            || !y.is_finite()
            || x.abs() > MAX_PAGE_SIDE_PT
            || y.abs() > MAX_PAGE_SIDE_PT
        {
            return Err(foreign());
        }
        points_pdf.push([x, y]);
    }
    if points_pdf.windows(2).any(|w| w[0] == w[1]) {
        return Err(foreign());
    }
    Ok(points_pdf)
}

/// Reads optional callout geometry stored in PDF user space from the private entry (B7-10).
/// Version 1 entries (pre-1.2.0) have no `/Callout` key and return `Ok(None)`.
pub(in crate::engine) fn read_stored_callout(
    entry: &PdfObject,
) -> Result<Option<StoredCallout>, EngineError> {
    check_version(entry)?;
    let Some(co) = entry.get_dict("Callout")? else {
        return Ok(None);
    };
    let box_raw = read_four_floats(&field(&co, "Box")?)?;
    let box_pdf = [
        box_raw[0].min(box_raw[2]),
        box_raw[1].min(box_raw[3]),
        box_raw[0].max(box_raw[2]),
        box_raw[1].max(box_raw[3]),
    ];
    if box_pdf[2] <= box_pdf[0] || box_pdf[3] <= box_pdf[1] {
        return Err(foreign());
    }
    let points_pdf = read_callout_points(&co)?;
    let arrow = field(&co, "Arrow")?.as_bool()?;
    Ok(Some(StoredCallout {
        box_pdf,
        points_pdf,
        arrow,
    }))
}

/// Reads callout geometry directly from the annotation dictionary's `/Rect`, `/RD`, and `/CL`
/// entries in PDF user space (Issue #784). Rejects non-finite coordinates, coordinates beyond
/// `MAX_PAGE_SIDE_PT`, negative `/RD`, collapsed inner boxes, and invalid `/CL` arrays.
pub(in crate::engine) fn read_file_callout(
    annotation: &PdfObject,
    arrow: bool,
) -> Result<StoredCallout, EngineError> {
    let rect_raw = read_four_floats(&field(annotation, "Rect")?)?;
    let rect_pdf = [
        rect_raw[0].min(rect_raw[2]),
        rect_raw[1].min(rect_raw[3]),
        rect_raw[0].max(rect_raw[2]),
        rect_raw[1].max(rect_raw[3]),
    ];
    let rd = match annotation.get_dict("RD")? {
        Some(rd_obj) => {
            let values = read_four_floats(&rd_obj)?;
            if values.iter().any(|&v| v < 0.0) {
                return Err(foreign());
            }
            values
        }
        None => [0.0; 4],
    };
    let box_pdf = [
        rect_pdf[0] + rd[0],
        rect_pdf[1] + rd[1],
        rect_pdf[2] - rd[2],
        rect_pdf[3] - rd[3],
    ];
    if box_pdf[2] <= box_pdf[0] || box_pdf[3] <= box_pdf[1] {
        return Err(foreign());
    }
    let points_pdf = read_callout_points(annotation)?;
    Ok(StoredCallout {
        box_pdf,
        points_pdf,
        arrow,
    })
}

/// The value of `key` in `entry`, which must be there.
fn field(entry: &PdfObject, key: &str) -> Result<PdfObject, EngineError> {
    entry
        .get_dict(key)?
        .ok_or(EngineError::InvalidEdit("a text box that is not the app's"))
}

fn int(entry: &PdfObject, key: &str) -> Result<i32, EngineError> {
    Ok(field(entry, key)?.as_int()?)
}

/// The integers of the array `key` of `entry`, at most `max` of them.
fn ints(entry: &PdfObject, key: &str, max: usize) -> Result<Vec<i32>, EngineError> {
    let array = field(entry, key)?;
    let length = array.len()?;
    if length > max {
        return Err(EngineError::InvalidEdit("a text box that is not the app's"));
    }
    (0..length)
        .map(|at| {
            let item = array
                .get_array(i32::try_from(at).map_err(|_| EngineError::TooComplex)?)?
                .ok_or(EngineError::InvalidEdit("a text box that is not the app's"))?;
            Ok(item.as_int()?)
        })
        .collect()
}

/// The size, colour and alignment in the private entry `entry`.
fn style_of(entry: &PdfObject) -> Result<TextBoxStyle, EngineError> {
    let foreign = || EngineError::InvalidEdit("a text box that is not the app's");
    let size = field(entry, "S")?.as_float()?;
    let color = ints(entry, "C", 3)?;
    let [r, g, b] = <[i32; 3]>::try_from(color).map_err(|_| foreign())?;
    let channel = |value: i32| u8::try_from(value).map_err(|_| foreign());
    let align = match int(entry, "A")? {
        0 => TextAlign::Left,
        1 => TextAlign::Center,
        2 => TextAlign::Right,
        _ => return Err(foreign()),
    };
    Ok(TextBoxStyle {
        size,
        color: Rgb {
            r: channel(r)?,
            g: channel(g)?,
            b: channel(b)?,
        },
        align,
    })
}

/// The words, the font family and the style of a text box, read back from its private entry
/// without its font file (B3-23, ADR 0019).
pub(in crate::engine) fn read_source_text_box_info(
    entry: &PdfObject,
) -> Result<(String, String, TextBoxStyle), EngineError> {
    let foreign = || EngineError::InvalidEdit("a text box that is not the app's");
    check_version(entry)?;
    let text = from_utf16(&field(entry, "Text")?.as_bytes()?).ok_or_else(foreign)?;
    check_text_box_text(&text).map_err(|_| foreign())?;
    let font = from_utf16(&field(entry, "Font")?.as_bytes()?).ok_or_else(foreign)?;
    let style = style_of(entry)?;
    style.validate().map_err(|_| foreign())?;
    Ok((text, font, style))
}

/// The words, the glyph widths and the style of a text box, read back from its private entry
/// without its font file: what the text layer needs (B2-29). The model has no subset, so it is not
/// one to set a box from. What a file says is not trusted: the words and the style are checked,
/// and the glyph table is bounded.
pub(super) fn read_for_layout(
    entry: &PdfObject,
) -> Result<(TextBoxModel, TextBoxStyle), EngineError> {
    let foreign = || EngineError::InvalidEdit("a text box that is not the app's");
    check_version(entry)?;
    let text = from_utf16(&field(entry, "Text")?.as_bytes()?).ok_or_else(foreign)?;
    check_text_box_text(&text).map_err(|_| foreign())?;
    let metrics = ints(entry, "M", 8)?;
    let [ascent, descent, cap_height, step, left, bottom, right, top] =
        <[i32; 8]>::try_from(metrics).map_err(|_| foreign())?;
    let flat = ints(entry, "G", 3 * MAX_TEXT_BOX_GLYPHS)?;
    let (triples, rest) = flat.as_chunks::<3>();
    if !rest.is_empty() {
        return Err(foreign());
    }
    let glyphs = triples
        .iter()
        .map(|&[cid, advance, code]| {
            Some(ModelGlyph {
                ch: char::from_u32(u32::try_from(code).ok()?)?,
                cid: u16::try_from(cid).ok()?,
                advance: u16::try_from(advance).ok()?,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(foreign)?;
    let style = style_of(entry)?;
    style.validate().map_err(|_| foreign())?;
    let model = TextBoxModel {
        text,
        font: String::new(),
        face: 0,
        view_only: false,
        base: String::new(),
        ascent,
        descent,
        cap_height,
        step,
        bbox: [left, bottom, right, top],
        glyphs,
        subset: Vec::new(),
    };
    Ok((model, style))
}

/// The model, the style and whether the words overflow, read back from the private entry of a
/// text box; checked like a model from anywhere else. What a file says is not trusted.
pub(super) fn read_entry(
    entry: &PdfObject,
) -> Result<(TextBoxModel, TextBoxStyle, bool), EngineError> {
    let foreign = || EngineError::InvalidEdit("a text box that is not the app's");
    check_version(entry)?;
    let text = from_utf16(&field(entry, "Text")?.as_bytes()?).ok_or_else(foreign)?;
    let font = from_utf16(&field(entry, "Font")?.as_bytes()?).ok_or_else(foreign)?;
    let base = String::from_utf8(field(entry, "Base")?.as_name()?).map_err(|_| foreign())?;
    let metrics = ints(entry, "M", 8)?;
    let [ascent, descent, cap_height, step, left, bottom, right, top] =
        <[i32; 8]>::try_from(metrics).map_err(|_| foreign())?;
    let flat = ints(entry, "G", 3 * MAX_TEXT_BOX_GLYPHS)?;
    let (triples, rest) = flat.as_chunks::<3>();
    if !rest.is_empty() {
        return Err(foreign());
    }
    let glyphs = triples
        .iter()
        .map(|&[cid, advance, code]| {
            Some(ModelGlyph {
                ch: char::from_u32(u32::try_from(code).ok()?)?,
                cid: u16::try_from(cid).ok()?,
                advance: u16::try_from(advance).ok()?,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(foreign)?;
    let style = style_of(entry)?;
    let overflow = field(entry, "Over")?.as_bool()?;
    let view_only = field(entry, "View")?.as_bool()?;
    let file = field(entry, "File")?;
    if !file.is_stream()? {
        return Err(foreign());
    }
    let subset = file.read_stream()?;
    if subset.len() > MAX_TEXT_BOX_SUBSET_BYTES {
        return Err(foreign());
    }
    let model = TextBoxModel {
        text,
        font,
        face: u32::try_from(int(entry, "Face")?).map_err(|_| foreign())?,
        view_only,
        base,
        ascent,
        descent,
        cap_height,
        step,
        bbox: [left, bottom, right, top],
        glyphs,
        subset,
    };
    model.validate().map_err(|_| foreign())?;
    style.validate().map_err(|_| foreign())?;
    Ok((model, style, overflow))
}

/// The `/DA` default appearance string other readers use to draw the text again.
pub(super) fn default_appearance(style: &TextBoxStyle) -> String {
    format!(
        "/Helv {} Tf {:.4} {:.4} {:.4} rg",
        style.size,
        f32::from(style.color.r) / 255.0,
        f32::from(style.color.g) / 255.0,
        f32::from(style.color.b) / 255.0,
    )
}

pub(super) fn quadding_of(style: &TextBoxStyle) -> i32 {
    quadding(style.align)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_of_a_pdf_string_is_utf16_with_a_byte_order_mark_and_comes_back() {
        assert_eq!(utf16_hex("A你"), "<FEFF00414F60>");
        assert_eq!(utf16_hex("😀"), "<FEFFD83DDE00>");
        assert_eq!(utf16_hex(""), "<FEFF>");
        assert_eq!(
            from_utf16(&[0xFE, 0xFF, 0, 0x41, 0x4F, 0x60]).as_deref(),
            Some("A你")
        );
        assert_eq!(
            from_utf16(&[0xFE, 0xFF, 0xD8, 0x3D, 0xDE, 0x00]).as_deref(),
            Some("😀")
        );
        // Not made by `utf16_hex`: no mark, an odd length, half of a pair.
        assert_eq!(from_utf16(b"A"), None);
        assert_eq!(from_utf16(&[0xFE, 0xFF, 0x41]), None);
        assert_eq!(from_utf16(&[0xFE, 0xFF, 0xD8, 0x3D]), None);
    }
}
