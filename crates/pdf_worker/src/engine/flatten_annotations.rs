//! Flattening annotations (B12-01, docs/architecture/annotations.md): what they draw becomes page
//! content, and they are taken out, so nobody can move, change or delete them any more.
//!
//! Only what is a mark on the page and shown there is flattened. MuPDF's own way
//! (`PdfDocument::bake`) takes every annotation but links and fields: a redaction mark would be
//! a mere drawing that nobody can apply any more, an attachment could not be opened, and a hidden
//! annotation would be gone without a word. It also draws into what pages share, shows what a
//! layer hides, and turns the icon of a note with the page.

use std::collections::HashSet;

use mupdf::pdf::{AnnotationFlags, PdfAnnotation, PdfAnnotationType, PdfObject};
use mupdf::{Buffer, Matrix, Rect};

use super::annotations::{collect_reply_descendants, hidden_replies};
use super::edit_text::writable_resources;
use super::page_overlay::attach_forms_to_page;
use super::{EngineError, PdfDocument};

/// The start of the names the appearances have in the resources of a page.
const NAME: &str = "PdfReaderFlattened";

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
        let mut gone = HashSet::new();
        for index in 0..self.page_count()? {
            self.flatten_annotations_of(index, &mut gone)?;
        }
        if gone.is_empty() {
            return Err(EngineError::InvalidEdit("no annotation to flatten"));
        }
        self.clear_text_cache();
        crate::unlink::unlink(&self.doc, &gone)
    }

    /// As `flatten_annotations`, for page `index`; adds the numbers of what it took out to `gone`.
    fn flatten_annotations_of(
        &mut self,
        index: u32,
        gone: &mut HashSet<i32>,
    ) -> Result<(), EngineError> {
        let mut page = self.pdf_page(index)?;
        // Replies and review states are not drawn: they go with what they are about.
        let hidden = hidden_replies(&page)?;
        let mut marks = Vec::new();
        for annotation in page.annotations() {
            let number = annotation.xref()?;
            if is_mark(annotation.r#type()?) && is_shown(&annotation)? && !hidden.contains(&number)
            {
                marks.push((number, annotation));
            }
        }
        let rotation = page.rotation()?.rem_euclid(360);
        // What is drawn: a form, and its matrix on the page.
        let mut drawn = Vec::new();
        let mut flattened = Vec::new();
        for (number, mut annotation) in marks {
            let Some(form) = appearance(&mut annotation)? else {
                continue;
            };
            let Some(matrix) = placement(&annotation, &form, rotation)? else {
                continue;
            };
            let form = match annotation.object().get_dict("OC")? {
                Some(layer) => self.in_layer(form, layer)?,
                None => form,
            };
            drawn.push((form, matrix));
            flattened.push(number);
        }
        if flattened.is_empty() {
            return Ok(());
        }

        let mut out = collect_reply_descendants(&page, &flattened)?;
        let annotations: Vec<_> = page.annotations().collect();
        for annotation in &annotations {
            if annotation.r#type()? == PdfAnnotationType::Popup
                && let Some(parent) = annotation.object().get_dict("Parent")?
                && parent.is_indirect()?
                && out.contains(&parent.as_indirect()?)
            {
                out.insert(annotation.xref()?);
            }
        }
        for annotation in annotations {
            let number = annotation.xref()?;
            if out.contains(&number) {
                self.redaction_groups.by_xref.remove(&number);
                page.delete_annotation(annotation)?;
            }
        }
        gone.extend(out);

        let mut object = page.object();
        let names = self.free_names(&mut object, drawn.len())?;
        let forms: Vec<_> = names
            .iter()
            .zip(&drawn)
            .map(|(name, (form, matrix))| (name.as_str(), form, matrix))
            .collect();
        attach_forms_to_page(&mut self.doc, &mut object, &forms)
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

/// The form `annotation` is drawn with. One the file has is used as it is; without one, MuPDF
/// draws the annotation itself, and that becomes its appearance.
fn appearance(annotation: &mut PdfAnnotation) -> Result<Option<PdfObject>, EngineError> {
    if let Some(form) = normal_appearance(&annotation.object())? {
        return Ok(Some(form));
    }
    // Setting anything asks MuPDF for an appearance that is kept, not only one to show.
    let flags = annotation.flags()?;
    annotation.set_flags(flags)?;
    annotation.update()?;
    normal_appearance(&annotation.object())
}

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
    let Some(mut form) = form else {
        return Ok(None);
    };
    if !form.is_stream()? {
        return Ok(None);
    }
    // An appearance may leave these out; a form drawn by a page may not.
    form.dict_put("Type", PdfObject::new_name("XObject")?)?;
    form.dict_put("Subtype", PdfObject::new_name("Form")?)?;
    Ok(Some(form))
}

/// The matrix that puts `form` where the page shows `annotation`, as MuPDF's
/// `pdf_annot_transform`: into its rectangle, and upright on a page turned by `rotation` when the
/// annotation does not turn with it. None when it has no size: nothing is drawn then.
fn placement(
    annotation: &PdfAnnotation,
    form: &PdfObject,
    rotation: i32,
) -> Result<Option<Matrix>, EngineError> {
    let bbox = transformed(rect_of(form.get_dict("BBox")?.as_ref())?, &matrix_of(form)?);
    let (width, height) = (bbox.x1 - bbox.x0, bbox.y1 - bbox.y0);
    let rect = annotation.display_rect()?;
    let (across, up) = ((rect.x1 - rect.x0) / width, (rect.y1 - rect.y0) / height);
    if !(across.is_finite() && up.is_finite() && across > 0.0 && up > 0.0) {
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
        let first = format!(
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Annots [{}] >>",
            numbers.join(" ")
        );
        let pages = format!(
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 200] \
             /Rotate {rotation} /Resources 7 0 R >>"
        );
        // Ends in a state of its own: what comes after must not be drawn in it.
        let content = "0.5 0 0 0.5 20 20 cm 0.8 1 0.8 rg 0 0 300 200 re f";
        let content = format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        );
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [9 0 R] /D << /OFF [9 0 R] \
             /Order [9 0 R] >> >> >>",
            &pages,
            &first,
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>",
            "[6 0 R]",
            &content,
            "<< /ProcSet [/PDF] >>",
            NOTHING,
            "<< /Type /OCG /Name (Layer) >>",
        ];
        objects.extend(annotations);
        PdfDocument::from_bytes(&build_pdf(&objects)).expect("open")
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

    /// The part of the bytes of two pictures of the same size that differ by more than a shade.
    fn difference(one: &[u8], other: &[u8]) -> f64 {
        assert_eq!(one.len(), other.len());
        let differ = one
            .iter()
            .zip(other)
            .filter(|(one, other)| one.abs_diff(**other) > 32)
            .count();
        differ as f64 / one.len() as f64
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
            let mut doc = two_pages(rotation, &marks);
            // The form is an object of the file, not an annotation.
            let mut annotations = doc
                .doc
                .find_page(0)
                .unwrap()
                .get_dict("Annots")
                .unwrap()
                .unwrap();
            annotations.array_delete(10).expect("only annotations");
            let (before, other) = (picture(&doc, 0), picture(&doc, 1));
            assert!(difference(&before, &other) > 0.03, "the marks are seen");
            doc.flatten_annotations().expect("flatten");
            assert!(kinds(&doc, 0).is_empty());
            let (bytes, again) = saved_again(&doc);
            for doc in [&doc, &again] {
                let after = picture(doc, 0);
                let differ = difference(&before, &after);
                assert!(differ < 0.002, "{rotation}: {differ}");
                // The page that shares its content has nothing of it.
                assert_eq!(picture(doc, 1), other);
            }
            assert!(
                !bytes.windows(13).any(|window| window == b"the note says"),
                "the words of a note are not on the page, and not left in the file"
            );
        }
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
        assert!(difference(&before, &picture(&doc, 0)) < 0.002);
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
        assert!(differ > 0.01, "{differ}");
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
        ];
        let mut doc = two_pages(0, &marks);
        let before = picture(&doc, 0);
        doc.flatten_annotations().expect("flatten");
        assert_eq!(kinds(&doc, 0), ["Square", "Text"]);
        assert!(difference(&before, &picture(&doc, 0)) < 0.002);
        let (bytes, _) = saved_again(&doc);
        let has = |words: &[u8]| bytes.windows(words.len()).any(|window| window == words);
        assert!(!has(b"First words") && !has(b"Second words") && has(b"Third words"));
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
            assert!(difference(&with_note, &picture(&doc, 0)) < 0.002);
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
