//! Shared logic for drawing text and Form XObjects onto page content (B3-04, B3-16).
//!
//! Watermarks and page marks are drawn as page content (not annotations) so that every reader
//! shows them and text search finds them. The page's own content is enclosed in `[q, ..., Q]` so
//! that its graphics state does not leak into the marks, with as many of each as it takes: content
//! may restore more states than it saves, or leave some open ([`Enclosing`]). Inherited page resources are copied so
//! that modifying the page's resources dictionary does not affect other pages.

use std::cell::Cell;
use std::rc::Rc;

use ipc_contract::types::Rgb;
use mupdf::pdf::{PdfDocument as MuPdfDocument, PdfObject, PdfPage};
use mupdf::{Buffer, ColorParams, Colorspace, Device, Matrix, NativeDevice, Path, PathWalker};

use super::EngineError;
use super::edit_text::ContentWords;
use super::text_box::{LineFont, TextBoxFont, line_font, line_form};

/// The built-in font of the words: it has Chinese and Latin letters.
const FONT_NAME: &str = "Droid Sans Fallback";

fn droid_sans() -> Result<TextBoxFont<'static>, EngineError> {
    let font = mupdf_fonts_droid::find_by_name(FONT_NAME, false, false)
        .ok_or(EngineError::InvalidEdit("no font for the words"))?;
    Ok(TextBoxFont {
        bytes: font.data,
        face: 0,
        name: FONT_NAME,
    })
}

/// Creates a Form XObject stream containing `text` on one line in the embedded font,
/// returning the stream object and its width and height in points.
pub fn droid_sans_line_form(
    doc: &mut MuPdfDocument,
    text: &str,
    size: f32,
    color: Rgb,
) -> Result<(PdfObject, f32, f32), EngineError> {
    line_form(doc, &droid_sans()?, text, size, color)
}

/// Writes into `doc` one subset of the embedded font with the glyphs of `characters`, for many
/// lines set with `text_box::line_form_in`.
pub fn droid_sans_line_font(
    doc: &mut MuPdfDocument,
    characters: &str,
) -> Result<LineFont, EngineError> {
    line_font(doc, &droid_sans()?, characters)
}

/// What goes around the content of a page for what comes after it to be drawn in the state a page
/// starts with.
#[derive(Debug, PartialEq, Eq)]
struct Enclosing {
    before: String,
    after: String,
}

impl Enclosing {
    /// For the decoded content `content`.
    fn of(content: &[u8]) -> Self {
        // States saved and not restored so far, and the fewest there were: below zero, more were
        // restored than saved. Marked content may be left open too, and may be hidden by a layer;
        // so may a text object, and a path, which would be drawn with what comes after.
        let (mut saved, mut fewest, mut marked) = (0i32, 0i32, 0usize);
        let (mut in_text, mut in_path) = (false, false);
        let mut words = ContentWords::new(content);
        for word in words.by_ref() {
            match word {
                b"q" => saved = saved.saturating_add(1),
                b"Q" => {
                    saved = saved.saturating_sub(1);
                    fewest = fewest.min(saved);
                }
                b"BMC" | b"BDC" => marked += 1,
                b"EMC" => marked = marked.saturating_sub(1),
                b"BT" => in_text = true,
                b"ET" => in_text = false,
                b"m" | b"re" => in_path = true,
                b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => {
                    in_path = false;
                }
                _ => {}
            }
        }
        let missing = fewest.unsigned_abs() as usize;
        let open = saved.abs_diff(fewest) as usize;
        Self {
            before: "q\n".repeat(missing + 1),
            after: [
                words.unclosed().as_str(),
                "\n",
                if in_path { "n\n" } else { "" },
                if in_text { "ET\n" } else { "" },
                &"EMC\n".repeat(marked),
                &"Q\n".repeat(open + 1),
            ]
            .concat(),
        }
    }
}

/// The decoded content of `page`, its streams in one. One that cannot be read is left out, as
/// it is when the page is drawn.
fn content_of(page: &PdfObject) -> Result<Vec<u8>, EngineError> {
    let mut content = Vec::new();
    let mut add = |part: &PdfObject| {
        if let Ok(data) = part.read_stream() {
            content.extend(data);
            content.push(b'\n');
        }
    };
    match page.get_dict("Contents")? {
        Some(parts) if parts.is_array()? => {
            for part in parts.array_iter()? {
                add(&part?);
            }
        }
        Some(stream) => add(&stream),
        None => {}
    }
    Ok(content)
}

/// A place no page has, for a path that is only looked for.
const PROBE: (f32, f32) = (123_456.0, -654_321.0);

/// Whether what `attach_forms_to_page` put after the content of `page` is drawn. It is not when
/// the content is so damaged that the rest of the page is given up, or taken for something else.
pub fn draws_what_was_attached(page: &PdfPage) -> Result<bool, EngineError> {
    let Some(contents) = page.object().get_dict("Contents")? else {
        return Ok(false);
    };
    let last = contents.len()?.saturating_sub(1);
    let Some(mut last) = contents.get_array(last as i32)? else {
        return Ok(false);
    };
    // Something more at the end, which nothing else on a page looks like, for as long as it takes.
    let attached = last.read_stream()?;
    let (x, y) = PROBE;
    let probe = format!("q {x:.0} {y:.0} m {x:.0} 0 l 0 0 l f Q\n");
    let with_probe = [attached.as_slice(), probe.as_bytes()].concat();
    last.write_stream_buffer(&Buffer::from_bytes(&with_probe)?)?;
    let found = Rc::new(Cell::new(false));
    let drawn = Device::from_native(Probe(Rc::clone(&found)))
        .and_then(|device| page.run_contents(&device, &Matrix::IDENTITY));
    last.write_stream_buffer(&Buffer::from_bytes(&attached)?)?;
    drawn?;
    Ok(found.get())
}

/// Notes whether a path that starts at [`PROBE`] is filled.
struct Probe(Rc<Cell<bool>>);

impl NativeDevice for Probe {
    fn fill_path(
        &mut self,
        path: &Path,
        _even_odd: bool,
        _cmt: Matrix,
        _color_space: &Colorspace,
        _color: &[f32],
        _alpha: f32,
        _cp: ColorParams,
    ) {
        // A path that cannot be read is not the one.
        let _ = path.walk(self);
    }
}

impl PathWalker for Probe {
    fn move_to(&mut self, x: f32, y: f32) {
        if (x, y) == PROBE {
            self.0.set(true);
        }
    }

    fn line_to(&mut self, _x: f32, _y: f32) {}

    fn curve_to(&mut self, _cx1: f32, _cy1: f32, _cx2: f32, _cy2: f32, _ex: f32, _ey: f32) {}

    fn close(&mut self) {}
}

/// Attaches multiple Form XObjects with their transformation matrices to `page`.
/// Ensures inherited resources are copied so that `page` has its own `Resources` and `XObject`
/// dictionaries, and wraps the page's `/Contents` in `[q, ...original..., Q, ...marks...]`, with more
/// of each if its content needs them.
pub fn attach_forms_to_page(
    doc: &mut MuPdfDocument,
    page: &mut PdfObject,
    forms: &[(&str, &PdfObject, &Matrix)],
) -> Result<(), EngineError> {
    if forms.is_empty() {
        return Ok(());
    }

    // The page's resources, its own: a page that takes them from its parent gets a copy.
    let mut resources = match page.get_dict("Resources")? {
        Some(resources) => resources,
        None => {
            let inherited = match page.get_dict_inheritable("Resources")? {
                Some(inherited) => inherited.copy_dict()?,
                None => doc.new_dict()?,
            };
            page.dict_put("Resources", inherited)?;
            page.get_dict("Resources")?
                .ok_or(EngineError::InvalidEdit("the page has no resources"))?
        }
    };
    let mut xobjects = match resources.get_dict("XObject")? {
        Some(xobjects) => xobjects,
        None => {
            resources.dict_put("XObject", doc.new_dict()?)?;
            resources
                .get_dict("XObject")?
                .ok_or(EngineError::InvalidEdit("the page has no resources"))?
        }
    };

    for (name, mark, _) in forms {
        xobjects.dict_put(*name, mark.try_clone()?)?;
    }

    let enclosing = Enclosing::of(&content_of(page)?);
    let before = doc.add_stream(
        &Buffer::from_bytes(enclosing.before.as_bytes())?,
        None,
        false,
    )?;

    let mut draw = enclosing.after;
    for (name, _, matrix) in forms {
        draw.push_str(&format!(
            "q {:.8} {:.8} {:.8} {:.8} {:.3} {:.3} cm /{name} Do Q\n",
            matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f,
        ));
    }
    let after = doc.add_stream(&Buffer::from_bytes(draw.as_bytes())?, None, false)?;

    let mut contents = doc.new_array()?;
    contents.array_push(before)?;
    match page.get_dict("Contents")? {
        Some(existing) if existing.is_array()? => {
            for part in existing.array_iter()? {
                contents.array_push(part?)?;
            }
        }
        Some(existing) => contents.array_push(existing)?,
        None => {}
    }
    contents.array_push(after)?;
    page.dict_put("Contents", contents)?;

    Ok(())
}

/// Convenience wrapper for attaching a single Form XObject to `page`.
pub fn attach_form_to_page(
    doc: &mut MuPdfDocument,
    page: &mut PdfObject,
    name: &str,
    mark: &PdfObject,
    matrix: &Matrix,
) -> Result<(), EngineError> {
    attach_forms_to_page(doc, page, &[(name, mark, matrix)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_enclosed_with_as_many_states_as_it_needs() {
        for (content, before, after) in [
            ("", 1, 1),
            ("q 1 0 0 1 5 5 cm Q", 1, 1),
            ("0.5 0 0 0.5 0 0 cm q q Q", 1, 2),
            ("q Q Q Q 1 0 0 rg", 3, 1),
            ("Q q q", 2, 3),
            // Only operators count.
            (
                "(q \\) q) Tj <71> Tj /q gs % q\n[(q)] TJ << /q (Q) >> q",
                1,
                2,
            ),
            // The data of a picture is no content, `EI` in it neither.
            ("BI /W 2 /H 2 /BPC 8 /CS /G ID q q EI\u{1} q q\nEI Q", 2, 1),
            // Without white space before its end; and `ID` is only the data's after `BI`.
            ("q BI /W 2 /F /AHx ID 71 71~>EI Q", 1, 1),
            ("ID q Q q", 1, 2),
        ] {
            let enclosing = Enclosing::of(content.as_bytes());
            assert_eq!(
                (enclosing.before, enclosing.after),
                ("q\n".repeat(before), format!("\n{}", "Q\n".repeat(after))),
                "{content}"
            );
        }
        let open = Enclosing::of(b"/OC /L BDC q /Span BMC EMC");
        assert_eq!(open.after, "\nEMC\nQ\nQ\n");
        for (content, after) in [
            ("BT (Hel", ")\nET\nQ\n"),
            ("BT (a \\) (b) (c", "))\nET\nQ\n"),
            ("BT <48 65", ">\nET\nQ\n"),
            ("q BI /W 9 /H 9 ID abc", "\nEI\nQ\nQ\n"),
            ("0 0 50 50 re W*", "\nn\nQ\n"),
            ("/P <</MCID 0>> BDC EMC /P <</A <<", ">>>>\nn\nn\nQ\n"),
            ("/P <</A (b", ")>>\nn\nn\nQ\n"),
            ("BI /W 9", "\nn\nn\nQ\n"),
            ("0 0 50 50 re f BT (Hello) Tj ET", "\nQ\n"),
        ] {
            assert_eq!(Enclosing::of(content.as_bytes()).after, after, "{content}");
        }
    }
}
