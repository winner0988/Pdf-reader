//! Flattening annotations (B12-01, docs/architecture/annotations.md): what they draw becomes page
//! content, and they are taken out, so nobody can move, change or delete them any more.
//!
//! Only what is a mark on the page and shown there is flattened. MuPDF's own way
//! (`PdfDocument::bake`) takes every annotation but links and fields: a redaction mark would be
//! a mere drawing that nobody can apply any more, an attachment could not be opened, and a hidden
//! annotation would be gone without a word. It also draws into what pages share, shows what a
//! layer hides, and turns the icon of a note with the page.

use std::collections::HashSet;

use mupdf::pdf::{AnnotationFlags, PdfAnnotation, PdfAnnotationType, PdfObject, PdfPage};
use mupdf::{Buffer, Matrix, Rect};

use super::annotations::{collect_reply_descendants, hidden_replies};
use super::edit_text::writable_resources;
use super::page_overlay::{attach_forms_to_page, draws_what_was_attached};
use super::{EngineError, PdfDocument};

/// The start of the names the appearances have in the resources of a page.
const NAME: &str = "PdfReaderFlattened";

/// Whether the annotation `annotation` is a pop-up window.
fn is_popup(annotation: &PdfObject) -> bool {
    matches!(annotation.get_dict("Subtype"),
        Ok(Some(kind)) if kind.as_name().is_ok_and(|kind| kind == b"Popup"))
}

/// A scale below this is none once written with the digits `attach_forms_to_page` gives it.
const SMALLEST_SCALE: f32 = 1e-6;

/// Whether an annotation of type `kind` is a mark drawn on the page, and nothing else.
fn is_mark(kind: PdfAnnotationType) -> bool {
    matches!(
        kind,
        PdfAnnotationType::Text
            | PdfAnnotationType::FreeText
            | PdfAnnotationType::Line
            | PdfAnnotationType::Square
            | PdfAnnotationType::Circle
            | PdfAnnotationType::Polygon
            | PdfAnnotationType::PolyLine
            | PdfAnnotationType::Highlight
            | PdfAnnotationType::Underline
            | PdfAnnotationType::Squiggly
            | PdfAnnotationType::StrikeOut
            | PdfAnnotationType::Stamp
            | PdfAnnotationType::Caret
            | PdfAnnotationType::Ink
    )
}

impl PdfDocument {
    /// Makes the annotations that are marks shown on the pages part of the page content
    /// (B12-01). Their replies and pop-up windows, which are not on the page, go with them. Links,
    /// form fields, redaction marks, attachments, media and hidden annotations stay as they are.
    /// Refused when there is none to flatten, and for a signed document, whose signatures would
    /// not hold.
    pub fn flatten_annotations(&mut self) -> Result<(), EngineError> {
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        let (mut any, mut gone) = (false, HashSet::new());
        for index in 0..self.page_count()? {
            any |= self.flatten_annotations_of(index, &mut gone)?;
        }
        if !any {
            return Err(EngineError::InvalidEdit("no annotation to flatten"));
        }
        self.clear_text_cache();
        crate::unlink::unlink(&self.doc, &gone)
    }

    /// As `flatten_annotations`, for page `index`; adds the numbers of what it took out to `gone`.
    /// Returns whether there was anything to flatten.
    fn flatten_annotations_of(
        &mut self,
        index: u32,
        gone: &mut HashSet<i32>,
    ) -> Result<bool, EngineError> {
        let mut page = self.pdf_page(index)?;
        // Replies and review states are not drawn: they go with what they are about.
        let hidden = hidden_replies(&page)?;
        let mut annotations: Vec<_> = page.annotations().collect();
        // By their place in the list: one written in the page itself has no number, or rather
        // the number 0, like every other such one.
        let mut marks = Vec::new();
        for (at, annotation) in annotations.iter().enumerate() {
            if is_mark(annotation.r#type()?)
                && is_shown(annotation)?
                && !hidden.contains(&annotation.xref()?)
            {
                marks.push(at);
            }
        }
        make_appearances(&mut page, &mut annotations, &marks)?;

        let rotation = page.rotation()?.rem_euclid(360);
        // What is drawn: a form, and its matrix on the page.
        let mut drawn = Vec::new();
        let mut flattened = HashSet::new();
        for at in marks {
            let annotation = &annotations[at];
            let Some(form) = drawable_appearance(&annotation.object())? else {
                continue;
            };
            let Some(matrix) = placement(annotation, &form, rotation)? else {
                continue;
            };
            let form = match annotation.object().get_dict("OC")? {
                Some(layer) => self.in_layer(form, layer)?,
                None => form,
            };
            drawn.push((form, matrix));
            flattened.insert(at);
        }
        if flattened.is_empty() {
            return Ok(false);
        }

        // Other pages may have the same list: they keep theirs.
        let mut object = page.object();
        if let Some(list) = object.get_dict("Annots")? {
            object.dict_put("Annots", list.copy_array()?)?;
        }
        let mut numbers = Vec::new();
        for &at in &flattened {
            let number = annotations[at].xref()?;
            if number > 0 {
                numbers.push(number);
            }
        }
        let mut out = collect_reply_descendants(&page, &numbers)?;
        for (at, annotation) in annotations.into_iter().enumerate() {
            let number = annotation.xref()?;
            if flattened.contains(&at) || out.contains(&number) {
                self.redaction_groups.by_xref.remove(&number);
                // MuPDF takes out what it names as its window, whatever that is.
                let mut entry = annotation.object();
                if !entry
                    .get_dict("Popup")?
                    .is_some_and(|popup| is_popup(&popup))
                {
                    entry.dict_delete("Popup")?;
                }
                page.delete_annotation(annotation)?;
            }
        }
        self.take_out_popups(&object, &mut out)?;
        gone.extend(out);

        let names = self.free_names(&mut object, drawn.len())?;
        let forms: Vec<_> = names
            .iter()
            .zip(&drawn)
            .map(|(name, (form, matrix))| (name.as_str(), form, matrix))
            .collect();
        attach_forms_to_page(&mut self.doc, &mut object, &forms)?;
        // The annotations are gone: what stands for them must not be lost.
        if !draws_what_was_attached(&page)? {
            return Err(EngineError::EditNotVerified(
                "the page does not draw what was added to it",
            ));
        }
        Ok(true)
    }

    /// Takes the pop-up windows of the annotations `out` from the list of `page`, and adds them to
    /// `out`. MuPDF takes out the one an annotation names, but one may only name its annotation.
    fn take_out_popups(&self, page: &PdfObject, out: &mut HashSet<i32>) -> Result<(), EngineError> {
        let Some(mut list) = page.get_dict("Annots")? else {
            return Ok(());
        };
        for at in (0..list.len()? as i32).rev() {
            let Some(annotation) = list.get_array(at)? else {
                continue;
            };
            let Some(parent) = annotation.get_dict("Parent")? else {
                continue;
            };
            if is_popup(&annotation)
                && parent.is_indirect()?
                && out.contains(&parent.as_indirect()?)
            {
                if annotation.is_indirect()? {
                    out.insert(annotation.as_indirect()?);
                }
                list.array_delete(at)?;
            }
        }
        Ok(())
    }

    /// `count` names that no form of `page` has, such as one flattened before. Its resources are
    /// its own after this: what is added to them is not in the other pages as well.
    fn free_names(
        &mut self,
        page: &mut PdfObject,
        count: usize,
    ) -> Result<Vec<String>, EngineError> {
        let mut resources = writable_resources(&mut self.doc, page)?;
        let xobjects = match resources.get_dict("XObject")? {
            Some(xobjects) if xobjects.is_dict()? => xobjects.copy_dict()?,
            _ => self.doc.new_dict()?,
        };
        let mut names = Vec::with_capacity(count);
        let mut number = 0u32;
        while names.len() < count {
            let name = format!("{NAME}{number}");
            if xobjects.get_dict(name.as_str())?.is_none() {
                names.push(name);
            }
            number += 1;
        }
        resources.dict_put("XObject", xobjects)?;
        Ok(names)
    }

    /// A form that draws `form` in the layer `layer`.
    fn in_layer(&mut self, form: PdfObject, layer: PdfObject) -> Result<PdfObject, EngineError> {
        let mut xobjects = self.doc.new_dict()?;
        let bbox = form.get_dict("BBox")?;
        let bounds = transformed(rect_of(bbox.as_ref())?, &matrix_of(&form)?);
        xobjects.dict_put("Mark", form)?;
        let mut resources = self.doc.new_dict()?;
        resources.dict_put("XObject", xobjects)?;
        let mut outer = self.doc.new_object_from_str(&format!(
            "<< /Type /XObject /Subtype /Form /BBox [{} {} {} {}] >>",
            bounds.x0, bounds.y0, bounds.x1, bounds.y1
        ))?;
        outer.dict_put("Resources", resources)?;
        outer.dict_put("OC", layer)?;
        Ok(self
            .doc
            .add_stream(&Buffer::from_bytes(b"/Mark Do")?, Some(&outer), false)?)
    }
}

/// Whether the page shows `annotation`, as far as the annotation itself says.
fn is_shown(annotation: &PdfAnnotation) -> Result<bool, EngineError> {
    Ok(!annotation.flags()?.intersects(
        AnnotationFlags::IS_INVISIBLE | AnnotationFlags::IS_HIDDEN | AnnotationFlags::NO_VIEW,
    ))
}

/// Gives those of `annotations` at `marks` that have no appearance one: as MuPDF draws them, and
/// kept in the document, not only to show. All of them at once, for which MuPDF goes through the
/// annotations of the page one time.
fn make_appearances(
    page: &mut PdfPage,
    annotations: &mut [PdfAnnotation],
    marks: &[usize],
) -> Result<(), EngineError> {
    let mut missing = false;
    for &at in marks {
        let annotation = &mut annotations[at];
        if normal_appearance(&annotation.object())?.is_none() {
            // Setting anything asks for an appearance that is kept.
            let flags = annotation.flags()?;
            annotation.set_flags(flags)?;
            missing = true;
        }
    }
    if missing {
        page.update()?;
    }
    Ok(())
}

/// The appearance the page shows `annotation` with.
fn normal_appearance(annotation: &PdfObject) -> Result<Option<PdfObject>, EngineError> {
    let Some(normal) = annotation
        .get_dict("AP")?
        .and_then(|appearances| appearances.get_dict("N").transpose())
        .transpose()?
    else {
        return Ok(None);
    };
    let form = if normal.is_stream()? {
        Some(normal)
    } else {
        match annotation.get_dict("AS")? {
            Some(state) if state.is_name()? && normal.is_dict()? => normal.get_dict(state)?,
            _ => None,
        }
    };
    Ok(match form {
        Some(form) if form.is_stream()? => Some(form),
        _ => None,
    })
}

/// As `normal_appearance`, if a page can draw it as a form.
fn drawable_appearance(annotation: &PdfObject) -> Result<Option<PdfObject>, EngineError> {
    let Some(mut form) = normal_appearance(annotation)? else {
        return Ok(None);
    };
    match form.get_dict("Subtype")? {
        Some(kind) => {
            // A picture of the page, say: not to be changed.
            if !kind.as_name().is_ok_and(|kind| kind == b"Form") {
                return Ok(None);
            }
        }
        // An appearance may leave it out; a form drawn by a page may not.
        None => form.dict_put("Subtype", PdfObject::new_name("Form")?)?,
    }
    Ok(Some(form))
}

/// The matrix that puts `form` where the page shows `annotation`, as MuPDF's
/// `pdf_annot_transform`: into its rectangle, and upright on a page turned by `rotation` when the
/// annotation does not turn with it. None when it has no size, or next to none: nothing is drawn
/// then.
fn placement(
    annotation: &PdfAnnotation,
    form: &PdfObject,
    rotation: i32,
) -> Result<Option<Matrix>, EngineError> {
    let bbox = transformed(rect_of(form.get_dict("BBox")?.as_ref())?, &matrix_of(form)?);
    let (width, height) = (bbox.x1 - bbox.x0, bbox.y1 - bbox.y0);
    let rect = annotation.display_rect()?;
    let (across, up) = ((rect.x1 - rect.x0) / width, (rect.y1 - rect.y0) / height);
    if !(across.is_finite() && up.is_finite() && across.min(up) > SMALLEST_SCALE) {
        return Ok(None);
    }
    let turned = if annotation.flags()?.contains(AnnotationFlags::NO_ROTATE) {
        rotation
    } else {
        0
    };
    let turn = match turned {
        90 => Matrix::new(0.0, height / width, -width / height, 0.0, width, 0.0),
        180 => Matrix::new(-1.0, 0.0, 0.0, -1.0, width, height),
        270 => Matrix::new(0.0, -height / width, width / height, 0.0, 0.0, height),
        _ => Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
    };
    Ok(Some(Matrix::new(
        turn.a * across,
        turn.b * up,
        turn.c * across,
        turn.d * up,
        turn.e * across + rect.x0 - bbox.x0 * across,
        turn.f * up + rect.y0 - bbox.y0 * up,
    )))
}

fn numbers<const N: usize>(array: Option<&PdfObject>) -> Result<Option<[f32; N]>, EngineError> {
    let Some(array) = array else { return Ok(None) };
    if !array.is_array()? || array.len()? != N {
        return Ok(None);
    }
    let mut numbers = [0.0; N];
    for (index, number) in numbers.iter_mut().enumerate() {
        match array.get_array(index as i32)? {
            Some(value) if value.is_number()? => *number = value.as_float()?,
            _ => return Ok(None),
        }
    }
    Ok(Some(numbers))
}

fn rect_of(array: Option<&PdfObject>) -> Result<Rect, EngineError> {
    let [x0, y0, x1, y1] = numbers(array)?.unwrap_or_default();
    Ok(Rect {
        x0: x0.min(x1),
        y0: y0.min(y1),
        x1: x0.max(x1),
        y1: y0.max(y1),
    })
}

fn matrix_of(form: &PdfObject) -> Result<Matrix, EngineError> {
    let [a, b, c, d, e, f] =
        numbers(form.get_dict("Matrix")?.as_ref())?.unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    Ok(Matrix::new(a, b, c, d, e, f))
}

/// The smallest rectangle around `rect` under `matrix`.
fn transformed(rect: Rect, matrix: &Matrix) -> Rect {
    let corners = [
        (rect.x0, rect.y0),
        (rect.x1, rect.y0),
        (rect.x0, rect.y1),
        (rect.x1, rect.y1),
    ]
    .map(|(x, y)| mupdf::Point::new(x, y).transform(matrix));
    let mut around = Rect {
        x0: corners[0].x,
        y0: corners[0].y,
        x1: corners[0].x,
        y1: corners[0].y,
    };
    for corner in corners {
        around.x0 = around.x0.min(corner.x);
        around.y0 = around.y0.min(corner.y);
        around.x1 = around.x1.max(corner.x);
        around.y1 = around.y1.max(corner.y);
    }
    around
}

#[cfg(test)]
mod tests {
    use super::super::tests::build_pdf;
    use super::*;

    const NOTHING: &str =
        "<< /Type /XObject /Subtype /Form /BBox [0 0 1 1] /Length 0 >>\nstream\n\nendstream";

    /// Two pages turned by `rotation` that share their content and their resources; the first has
    /// `annotations`, objects from number 10 on.
    fn two_pages(rotation: i32, annotations: &[&str]) -> PdfDocument {
        let numbers: Vec<_> = (0..annotations.len())
            .map(|index| format!("{} 0 R", index + 10))
            .collect();
        let list = format!("/Annots [{}]", numbers.join(" "));
        // Ends in a state of its own: what comes after must not be drawn in it.
        let content = "0.5 0 0 0.5 20 20 cm 0.8 1 0.8 rg 0 0 300 200 re f";
        pages_with(
            &format!("/Rotate {rotation}"),
            content,
            [&list, ""],
            annotations,
        )
    }

    /// Two pages with the entries `both`, that draw `content`; each with its own entries `own`.
    /// `objects` are numbered from 10 on.
    fn pages_with(both: &str, content: &str, own: [&str; 2], objects: &[&str]) -> PdfDocument {
        let [first, second] =
            own.map(|own| format!("<< /Type /Page /Parent 2 0 R /Contents 5 0 R {both} {own} >>"));
        let content = format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        );
        let mut all = vec![
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [9 0 R] /D << /OFF [9 0 R] \
             /Order [9 0 R] >> >> >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 200] \
             /Resources 7 0 R >>",
            &first,
            &second,
            "[6 0 R]",
            &content,
            "<< /ProcSet [/PDF] >>",
            NOTHING,
            "<< /Type /OCG /Name (Layer) >>",
        ];
        all.extend(objects);
        PdfDocument::from_bytes(&build_pdf(&all)).expect("open")
    }

    fn saved_again(doc: &PdfDocument) -> (Vec<u8>, PdfDocument) {
        let mut bytes = Vec::new();
        doc.save(&mut bytes).expect("save");
        let again = PdfDocument::from_bytes(&bytes).expect("open again");
        (bytes, again)
    }

    fn picture(doc: &PdfDocument, page: u32) -> Vec<u8> {
        doc.render(page, 2.0, 0).expect("render").rgba
    }

    /// How many pixels of two pictures of the same size differ by more than a shade.
    fn difference(one: &[u8], other: &[u8]) -> usize {
        assert_eq!(one.len(), other.len());
        let (one, other) = (one.as_chunks::<4>().0, other.as_chunks::<4>().0);
        one.iter()
            .zip(other)
            .filter(|(one, other)| one.iter().zip(*other).any(|(a, b)| a.abs_diff(*b) > 32))
            .count()
    }

    /// Flattens the first page of `doc`, whose second page is the same without annotations: what
    /// the annotations draw is seen and stays as it was, in the saved file too.
    fn assert_looks_the_same(doc: &mut PdfDocument, what: &str) {
        let (before, without) = (picture(doc, 0), picture(doc, 1));
        let drawn = difference(&before, &without);
        assert!(
            drawn > 100,
            "{what}: only {drawn} pixels are of the annotations"
        );
        doc.flatten_annotations().expect(what);
        let again = saved_again(doc).1;
        for doc in [&*doc, &again] {
            // Of the pixels the annotations draw, next to none: edges may be drawn a bit off.
            let differ = difference(&before, &picture(doc, 0));
            assert!(differ * 50 <= drawn, "{what}: {differ} of {drawn} pixels");
            assert_eq!(picture(doc, 1), without, "{what}: the other page");
        }
    }

    /// The list of annotations of the first page.
    fn first_annotations(doc: &PdfDocument) -> PdfObject {
        let page = doc.doc.find_page(0).expect("page");
        page.get_dict("Annots").unwrap().expect("annotations")
    }

    /// The kinds of the annotations left on page `page`.
    fn kinds(doc: &PdfDocument, page: i32) -> Vec<String> {
        let page = doc.doc.find_page(page).expect("page");
        let Some(annotations) = page.get_dict("Annots").expect("annotations") else {
            return Vec::new();
        };
        annotations
            .array_iter()
            .expect("array")
            .map(|annotation| {
                let kind = annotation.unwrap().get_dict("Subtype").unwrap().unwrap();
                String::from_utf8(kind.as_name().unwrap()).unwrap()
            })
            .collect()
    }

    #[test]
    fn marks_become_page_content_that_looks_the_same() {
        let drawn = "0 0 1 rg 0 0 40 10 re f 1 0 0 rg 0 0 10 10 re f";
        let drawn = format!(
            "<< /Type /Annot /Subtype /Stamp /Rect [200 100 230 160] /F 4 /AP << /N 9 0 R >> >>|\
             << /BBox [0 0 40 10] /Matrix [0 1 -1 0 0 0] /Length {} >>\nstream\n{drawn}\nendstream",
            drawn.len()
        );
        let (stamp, form) = drawn.split_once('|').expect("two objects");
        let stamp = stamp.replace("9 0 R", "20 0 R");
        let marks = [
            "<< /Type /Annot /Subtype /Highlight /Rect [20 20 120 40] /C [1 1 0] \
             /QuadPoints [20 40 120 40 20 20 120 20] >>",
            "<< /Type /Annot /Subtype /Underline /Rect [20 50 120 70] /C [1 0 0] \
             /QuadPoints [20 70 120 70 20 50 120 50] >>",
            "<< /Type /Annot /Subtype /Square /Rect [20 80 60 110] /C [0 0 1] /IC [1 0 1] >>",
            "<< /Type /Annot /Subtype /Circle /Rect [70 80 110 110] /C [0 0 1] >>",
            "<< /Type /Annot /Subtype /Line /Rect [20 120 110 140] /L [25 125 105 135] \
             /C [0 0 0] >>",
            "<< /Type /Annot /Subtype /Ink /Rect [120 120 180 160] /C [1 0 0] \
             /InkList [[125 125 150 155 175 125]] >>",
            "<< /Type /Annot /Subtype /FreeText /Rect [120 80 190 110] /DA (/Helv 12 Tf 0 g) \
             /Contents (Words) >>",
            // An icon that neither turns nor grows with the page.
            "<< /Type /Annot /Subtype /Text /Rect [150 30 170 50] /F 28 /C [1 1 0] \
             /Contents (What the note says) >>",
            "<< /Type /Annot /Subtype /Polygon /Rect [180 20 240 70] /C [0 0.5 0] \
             /Vertices [185 25 235 25 210 65] >>",
            stamp.as_str(),
            form,
        ];
        for rotation in [0, 90, 180, 270] {
            // Each by itself: what is wrong with a small one is not lost among the others.
            for (at, mark) in marks[..10].iter().enumerate() {
                let mark = mark.replace("20 0 R", "11 0 R");
                let mut doc = two_pages(rotation, &[&mark, form]);
                let mut annotations = first_annotations(&doc);
                annotations.array_delete(1).expect("only the annotation");
                assert_looks_the_same(&mut doc, &format!("mark {at} turned by {rotation}"));
                assert!(kinds(&doc, 0).is_empty());
            }

            let mut doc = two_pages(rotation, &marks);
            // The form is an object of the file, not an annotation.
            let mut annotations = first_annotations(&doc);
            annotations.array_delete(10).expect("only annotations");
            assert_looks_the_same(&mut doc, &format!("all turned by {rotation}"));
            assert!(kinds(&doc, 0).is_empty());
            let (bytes, _) = saved_again(&doc);
            assert!(
                !bytes.windows(13).any(|window| window == b"the note says"),
                "the words of a note are not on the page, and not left in the file"
            );
        }
    }

    const SQUARE: &str =
        "<< /Type /Annot /Subtype /Square /Rect [120 80 160 110] /C [0 0 1] /IC [1 0 0] >>";

    #[test]
    fn content_that_leaves_its_state_open_or_closes_too_many_does_not_move_marks() {
        for content in [
            "0.24 0 0 0.24 0 0 cm q 0.8 1 0.8 rg 0 0 900 600 re f",
            "q q 1 0 0 1 50 50 cm 0 0 10 10 re W n",
            "q Q Q Q 0.5 0 0 0.5 30 0 cm 0.8 1 0.8 rg 0 0 300 200 re f",
            // Open marked content in a layer that is off would hide what comes after.
            "0.8 1 0.8 rg 0 0 50 50 re f /OC /Off BDC 0 0 20 20 re f",
            // Cut off within a string or a dictionary, before and after the data of an image, and
            // in a path that would clip what comes after.
            "0.8 1 0.8 rg 0 0 50 50 re f BT (Hel",
            "0.8 1 0.8 rg 0 0 50 50 re f BT <48 65",
            "0.24 0 0 0.24 0 0 cm 0.8 1 0.8 rg 0 0 50 50 re f /P <</MCID 0",
            "0.24 0 0 0.24 0 0 cm 0.8 1 0.8 rg 0 0 50 50 re f /P <</MCID",
            "0.24 0 0 0.24 0 0 cm 0.8 1 0.8 rg 0 0 50 50 re f /P <</A <</B",
            "0.24 0 0 0.24 0 0 cm 0.8 1 0.8 rg 0 0 50 50 re f /P <<",
            "0.24 0 0 0.24 0 0 cm 0.8 1 0.8 rg 0 0 50 50 re f BI /W 9",
            "0.24 0 0 0.24 0 0 cm 0.8 1 0.8 rg 0 0 50 50 re f BI /W",
            "0.8 1 0.8 rg 0 0 50 50 re f q BI /W 1 /H 1 /BPC 8 /CS /G ID a",
            "0.8 1 0.8 rg 0 0 50 50 re f 0 0 20 20 re W*",
        ] {
            let mut doc = pages_with("", content, ["/Annots [10 0 R]", ""], &[SQUARE]);
            let mut resources = doc.doc.find_page(0).unwrap();
            resources = resources
                .get_dict_inheritable("Resources")
                .unwrap()
                .unwrap();
            let mut properties = doc.doc.new_dict().unwrap();
            let layer = doc.doc.new_indirect(9, 0).unwrap();
            properties.dict_put("Off", layer).unwrap();
            resources.dict_put("Properties", properties).unwrap();
            assert_looks_the_same(&mut doc, content);
        }
    }

    #[test]
    fn a_page_too_damaged_to_draw_more_keeps_its_annotations() {
        let green = "0.8 1 0.8 rg 0 0 50 50 re f";
        // MuPDF gives up a page after a hundred errors, which a few do not reach.
        let some = format!("{green} {}", "xx ".repeat(20));
        let mut doc = pages_with("", &some, ["/Annots [10 0 R]", ""], &[SQUARE]);
        assert_looks_the_same(&mut doc, "some errors");
        for content in [
            format!("{green} {}", "xx ".repeat(120)),
            // What is missing of an image is taken from what follows.
            format!("{green} BI /W 99 /H 99 /BPC 8 /CS /G ID abc"),
        ] {
            let mut doc = pages_with("", &content, ["/Annots [10 0 R]", ""], &[SQUARE]);
            assert!(matches!(
                doc.flatten_annotations(),
                Err(EngineError::EditNotVerified(_))
            ));
        }
    }

    #[test]
    fn what_was_looked_for_is_not_left_on_the_page() {
        let mut doc = two_pages(0, &[SQUARE]);
        doc.flatten_annotations().expect("flatten");
        let contents = doc.doc.find_page(0).unwrap().get_dict("Contents");
        let mut all = Vec::new();
        for part in contents.unwrap().unwrap().array_iter().unwrap() {
            all.extend(part.unwrap().read_stream().unwrap());
        }
        let all = String::from_utf8(all).unwrap();
        assert!(all.ends_with(" Do Q\n"), "{all}");
        assert!(!all.contains("654321"), "{all}");
    }

    #[test]
    fn marks_are_where_the_page_shows_them_with_a_crop_box_or_a_unit_of_its_own() {
        for both in [
            "/CropBox [60 40 260 180]",
            "/CropBox [60 40 260 180] /Rotate 90",
            "/UserUnit 2",
            "/MediaBox [-100 -50 200 150] /UserUnit 1.5 /Rotate 270",
        ] {
            let note = "<< /Type /Annot /Subtype /Text /Rect [90 60 110 80] /F 28 /C [1 1 0] >>";
            let content = "0.8 1 0.8 rg 0 0 300 200 re f";
            let list = ["/Annots [10 0 R 11 0 R]", ""];
            let mut doc = pages_with(both, content, list, &[SQUARE, note]);
            assert_looks_the_same(&mut doc, both);
        }
    }

    #[test]
    fn annotations_written_in_the_page_itself_go_or_stay_as_the_others() {
        let list = "/Annots [<< /Type /Annot /Subtype /Square /Rect [120 80 160 110] \
                    /C [0 0 1] /IC [1 0 0] >> \
                    << /Type /Annot /Subtype /FileAttachment /Rect [10 0 30 20] \
                    /FS << /F (a.txt) >> >> \
                    << /Type /Annot /Subtype /Redact /Rect [70 0 90 20] \
                    /QuadPoints [70 20 90 20 70 0 90 0] >> \
                    << /Type /Annot /Subtype /Square /Rect [160 0 180 20] /C [1 0 0] /F 2 >>]";
        let mut doc = pages_with("", "", [list, ""], &[]);
        assert_looks_the_same(&mut doc, "direct annotations");
        assert_eq!(kinds(&doc, 0), ["FileAttachment", "Redact", "Square"]);
    }

    #[test]
    fn an_annotation_or_a_list_of_two_pages_is_flattened_on_both() {
        for own in [
            ["/Annots [10 0 R]", "/Annots [10 0 R]"],
            ["/Annots 11 0 R", "/Annots 11 0 R"],
        ] {
            let mut doc = pages_with("", "", own, &[SQUARE, "[10 0 R]"]);
            let before = [0, 1].map(|page| picture(&doc, page));
            doc.flatten_annotations().expect("flatten");
            for (page, before) in before.iter().enumerate() {
                assert!(kinds(&doc, page as i32).is_empty());
                assert_eq!(difference(before, &picture(&doc, page as u32)), 0);
            }
        }
    }

    #[test]
    fn states_and_opacity_are_kept() {
        let form = |color: &str| {
            let drawn = format!("{color} rg 0 0 40 30 re f");
            format!(
                "<< /BBox [0 0 40 30] /Length {} >>\nstream\n{drawn}\nendstream",
                drawn.len()
            )
        };
        let objects = [
            "<< /Type /Annot /Subtype /Stamp /Rect [20 20 60 50] /AS /On \
             /AP << /N << /On 11 0 R /Off 12 0 R >> >> >>",
            &form("1 0 0"),
            &form("0 0 1"),
            "<< /Type /Annot /Subtype /Square /Rect [120 80 160 110] /C [0 0 1] /IC [1 0 0] \
             /CA 0.4 >>",
        ];
        let mut doc = pages_with("", "", ["/Annots [10 0 R 13 0 R]", ""], &objects);
        assert_looks_the_same(&mut doc, "a state and opacity");
        assert!(kinds(&doc, 0).is_empty());
    }

    #[test]
    fn an_appearance_that_is_no_form_is_left_alone() {
        let image = "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 \
                     /ColorSpace /DeviceGray /Length 1 >>\nstream\n0\nendstream";
        let stamp = "<< /Type /Annot /Subtype /Stamp /Rect [20 20 60 50] /AP << /N 11 0 R >> >>";
        let list = ["/Annots [10 0 R 12 0 R]", ""];
        let mut doc = pages_with("", "", list, &[stamp, image, SQUARE]);
        doc.flatten_annotations().expect("flatten");
        assert_eq!(kinds(&doc, 0), ["Stamp"]);
        let image = doc.doc.new_indirect(11, 0).unwrap();
        let kind = image.get_dict("Subtype").unwrap().unwrap();
        assert_eq!(kind.as_name().unwrap(), b"Image");
    }

    #[test]
    fn links_fields_redactions_attachments_media_and_what_is_hidden_stay() {
        let kept = [
            "<< /Type /Annot /Subtype /Link /Rect [0 0 20 20] /Border [0 0 1] >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [30 0 60 20] >>",
            "<< /Type /Annot /Subtype /Redact /Rect [70 0 90 20] /QuadPoints [70 20 90 20 70 0 90 0] >>",
            "<< /Type /Annot /Subtype /FileAttachment /Rect [100 0 120 20] /FS << /F (a.txt) >> >>",
            "<< /Type /Annot /Subtype /Sound /Rect [130 0 150 20] >>",
            "<< /Type /Annot /Subtype /Square /Rect [160 0 180 20] /C [1 0 0] /F 2 >>",
            "<< /Type /Annot /Subtype /Square /Rect [190 0 210 20] /C [1 0 0] /F 32 >>",
        ];
        let square = "<< /Type /Annot /Subtype /Square /Rect [20 80 60 110] /C [0 0 1] >>";
        let mut with_mark = kept.to_vec();
        with_mark.insert(3, square);
        let mut doc = two_pages(0, &with_mark);
        let before = picture(&doc, 0);
        doc.flatten_annotations().expect("flatten");
        let expected = [
            "Link",
            "Widget",
            "Redact",
            "FileAttachment",
            "Sound",
            "Square",
            "Square",
        ];
        assert_eq!(kinds(&doc, 0), expected);
        assert_eq!(difference(&before, &picture(&doc, 0)), 0);
        assert_eq!(kinds(&saved_again(&doc).1, 0), expected);

        // With nothing else there is nothing to do, and nothing is done.
        let mut doc = two_pages(0, &kept);
        assert!(matches!(
            doc.flatten_annotations(),
            Err(EngineError::InvalidEdit(_))
        ));
        assert_eq!(kinds(&doc, 0), expected);
    }

    #[test]
    fn a_mark_in_a_layer_stays_in_it() {
        let mark = "<< /Type /Annot /Subtype /Square /Rect [20 80 60 110] /C [0 0 1] \
                    /IC [1 0 0] /OC 9 0 R >>";
        let mut doc = two_pages(0, &[mark]);
        let hidden = picture(&doc, 0);
        assert_eq!(hidden, picture(&doc, 1), "the layer is off");
        doc.flatten_annotations().expect("flatten");
        assert!(kinds(&doc, 0).is_empty());
        assert_eq!(picture(&doc, 0), hidden);
        doc.toggle_layer(0).expect("show the layer");
        let differ = difference(&picture(&doc, 0), &hidden);
        assert!(differ > 1000, "{differ}");
    }

    #[test]
    fn replies_and_pop_up_windows_go_with_their_mark() {
        let marks = [
            "<< /Type /Annot /Subtype /Square /Rect [20 80 60 110] /C [0 0 1] /Popup 11 0 R \
             /Contents (First words) >>",
            "<< /Type /Annot /Subtype /Popup /Rect [100 80 200 110] /Parent 10 0 R >>",
            "<< /Type /Annot /Subtype /Text /Rect [20 80 40 100] /IRT 10 0 R /F 28 \
             /Contents (Second words) >>",
            // To an annotation that stays: it stays too.
            "<< /Type /Annot /Subtype /Square /Rect [70 80 90 110] /F 2 >>",
            "<< /Type /Annot /Subtype /Text /Rect [70 80 90 100] /IRT 13 0 R /F 28 \
             /Contents (Third words) >>",
            // Known by what it is the window of: the annotation does not name it.
            "<< /Type /Annot /Subtype /Circle /Rect [120 80 160 110] /C [0 0 1] >>",
            "<< /Type /Annot /Subtype /Popup /Rect [100 120 200 150] /Parent 15 0 R \
             /Contents (Fourth words) >>",
            "<< /Type /Annot /Subtype /Popup /Rect [100 120 200 150] /Parent 13 0 R >>",
            // Names an attachment as its window.
            "<< /Type /Annot /Subtype /Circle /Rect [170 80 200 110] /C [0 0 1] /Popup 19 0 R >>",
            "<< /Type /Annot /Subtype /FileAttachment /Rect [210 80 230 100] \
             /FS << /F (a.txt) >> >>",
        ];
        let mut doc = two_pages(0, &marks);
        let before = picture(&doc, 0);
        doc.flatten_annotations().expect("flatten");
        assert_eq!(
            kinds(&doc, 0),
            ["Square", "Text", "Popup", "FileAttachment"]
        );
        assert_eq!(difference(&before, &picture(&doc, 0)), 0);
        let (bytes, _) = saved_again(&doc);
        let has = |words: &[u8]| bytes.windows(words.len()).any(|window| window == words);
        assert!(!has(b"First words") && !has(b"Second words") && has(b"Third words"));
        assert!(!has(b"Fourth words"));
    }

    #[test]
    fn what_is_flattened_is_in_no_other_page_and_stays_when_more_is_flattened_later() {
        let square = "<< /Type /Annot /Subtype /Square /Rect [20 80 60 110] /C [0 0 1] \
                      /IC [1 0 0] >>";
        let mut doc = two_pages(0, &[square]);
        doc.flatten_annotations().expect("flatten");
        for x in [200.0, 230.0, 260.0] {
            let forms = |page| {
                let page = doc.doc.find_page(page).unwrap();
                let resources = page.get_dict_inheritable("Resources").unwrap().unwrap();
                let forms = resources.get_dict("XObject").unwrap();
                forms.map_or(0, |forms| forms.dict_len().unwrap())
            };
            assert!(forms(0) > 0);
            assert_eq!(forms(1), 0);
            let before = picture(&doc, 0);
            // Object numbers are given anew when the document is saved.
            doc = saved_again(&doc).1;
            doc.add_note(0, ipc_contract::types::Point { x, y: 50.0 }, "note")
                .expect("note");
            let with_note = picture(&doc, 0);
            assert_ne!(before, with_note);
            doc.flatten_annotations().expect("flatten again");
            assert_eq!(difference(&with_note, &picture(&doc, 0)), 0);
        }
    }

    #[test]
    fn a_signed_document_is_refused() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/signed.pdf");
        let mut doc = PdfDocument::from_bytes(&std::fs::read(path).unwrap()).expect("open");
        doc.add_note(0, ipc_contract::types::Point { x: 50.0, y: 50.0 }, "note")
            .expect("note");
        assert!(matches!(
            doc.flatten_annotations(),
            Err(EngineError::Signed)
        ));
    }
}
