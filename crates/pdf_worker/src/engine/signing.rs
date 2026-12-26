//! Signing a document (B3-06, ADR 0020, docs/architecture/signing.md): the worker's part. It
//! appends to the file a signature field whose signature dictionary keeps room for the signature
//! and has a `/ByteRange` that covers every other byte; the main process signs those bytes and
//! writes the signature into the room. No key, password or certificate ever comes here: the
//! worker only lays out what the main process then signs.

use std::io::Write;
use std::ops::Range;

use ipc_contract::limits::{
    MAX_SIGNATURE_TEXT_BYTES, MAX_SIGNING_REASON_BYTES, MAX_STAMP_SIDE_PX, SIGNATURE_RESERVE_BYTES,
};
use ipc_contract::types::{PageCorner, Rgb};
use ipc_contract::validate::{check_signing_text, stamp_png_size};
use ipc_contract::worker::{
    ExistingFieldSignature, NewSignature, SignatureTarget, SigningTime, VisibleSignature,
};
use mupdf::pdf::{PdfObject, PdfWriteOptions};
use mupdf::{Buffer, Image};

use super::stamp_image::png_is_whole;
use super::text_box::pdf::utf16_hex;
use super::text_box::{TextBoxFont, line_form};
use super::{EngineError, PdfDocument, write_limited};

/// What each number of `/ByteRange` is while the copy is written: as wide as any offset in a
/// document can be, so that the real ones, known once it is written, fit in its place.
const BYTE_RANGE_PLACEHOLDER: i32 = i32::MAX;

/// A visible signature's box, in points: its size, and how far it is from the page's edges.
const BOX_WIDTH_PT: f32 = 216.0;
const BOX_HEIGHT_PT: f32 = 54.0;
/// Larger box when a saved signature picture accompanies the text (#744): side-by-side on wide
/// boxes, or taller with the picture stacked above the text on narrow pages.
const BOX_PIC_WIDTH_PT: f32 = 252.0;
const BOX_PIC_HEIGHT_PT: f32 = 72.0;
const BOX_PIC_STACKED_WIDTH_THRESHOLD_PT: f32 = 180.0;
const BOX_PIC_STACKED_WIDTH_PT: f32 = 144.0;
const BOX_PIC_STACKED_HEIGHT_PT: f32 = 108.0;
const PIC_GAP_PT: f32 = 6.0;
const MARGIN_PT: f32 = 36.0;
/// How large the words in the box are, and how far from its edges.
const TEXT_SIZE_PT: f32 = 9.0;
const PADDING_PT: f32 = 4.0;
/// The room between two lines that stand side by side in a flat field.
const SIDE_GAP_PT: f32 = 6.0;
/// An existing field with a shorter side than this has no room for letters anybody can read (they
/// would be under 4 points): the signature is seen on no page.
pub(super) const LEAST_FIELD_SIDE_PT: f32 = 8.0;
/// Most lines in the box (the signer, the date, the reason), and the longest one, in UTF-8 bytes.
const MAX_LINES: usize = 3;
const MAX_LINE_BYTES: u32 = 512;
/// The font of the words: the one the worker carries for Chinese, which has Latin letters too.
const FONT_NAME: &str = "Droid Sans Fallback";
const BLACK: Rgb = Rgb { r: 0, g: 0, b: 0 };

/// Where the signature goes in the copy that [`prepare_signature`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedSignature {
    /// How long the copy is.
    pub bytes: u64,
    /// Where `/Contents` starts (its `<`) and where it ends (after its `>`).
    pub contents_start: u64,
    pub contents_end: u64,
}

/// Writes to `out` the PDF file `bytes` with a signature field appended by an incremental update
/// (ADR 0020): first the file's own bytes, unchanged, then the field, its widget (on the page of
/// a visible signature, with its box; otherwise on the first page, with no area), and its
/// signature dictionary, which says `signature` and keeps room for the signature in hexadecimal
/// zeros. `/ByteRange` covers every byte of the copy but that room. `bytes` is the file the
/// document was opened from or last saved to, opened again here on its own: the open document is
/// not touched.
///
/// Refused:
/// - for an encrypted document (`NotAllowed`, or `Encrypted` when it needs a password to open);
/// - for one certified to allow no change, not even another signature (DocMDP `/P` 1:
///   `NotAllowed`);
/// - when certifying (`signature.certify.is_some()`), for a document that already has any signed
///   signature field or `/Perms /DocMDP` (`NotAllowed`, ISO 32000-2 §12.8.2.2);
/// - for a file MuPDF had to repair to open it (`NotAppendable`): its own bytes cannot be kept as
///   they are.
pub fn prepare_signature(
    bytes: &[u8],
    signature: &NewSignature,
    out: &mut impl Write,
) -> Result<PreparedSignature, EngineError> {
    check(signature)?;
    let mut document = PdfDocument::open(bytes, None)?;
    if document.is_encrypted() {
        return Err(EngineError::NotAllowed(
            "an encrypted document is not signed",
        ));
    }
    let existing = document.signature_fields()?;
    if existing
        .fields
        .iter()
        .any(|field| field.certification == Some(1))
    {
        return Err(EngineError::NotAllowed(
            "the document is certified to allow no change",
        ));
    }
    if signature.certify.is_some() {
        if existing.has_doc_mdp
            || existing
                .fields
                .iter()
                .any(|field| field.certification.is_some())
        {
            return Err(EngineError::NotAllowed("the document is already certified"));
        }
        if !existing.fields.is_empty() || existing.truncated {
            return Err(EngineError::NotAllowed(
                "a certified signature must be the first signature in the document",
            ));
        }
    }
    if !document.doc.can_be_saved_incrementally() {
        return Err(EngineError::NotAppendable);
    }
    document.place_signature(signature)?;

    let mut options = PdfWriteOptions::default();
    options.set_incremental(true);
    let mut copy = Vec::new();
    write_limited(&document.doc, &mut copy, options)?;
    let prepared = fill_byte_range(&mut copy, bytes.len())?;
    out.write_all(&copy).map_err(EngineError::Write)?;
    Ok(prepared)
}

/// What the main process sent is what a signature can say.
fn check(signature: &NewSignature) -> Result<(), EngineError> {
    let invalid = |_| EngineError::InvalidEdit("what the signature says");
    check_signing_text("signer", &signature.signer, MAX_SIGNATURE_TEXT_BYTES).map_err(invalid)?;
    if let Some(reason) = &signature.reason {
        check_signing_text("signing reason", reason, MAX_SIGNING_REASON_BYTES).map_err(invalid)?;
    }
    let SigningTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        utc_offset_minutes,
    } = signature.time;
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
        || utc_offset_minutes.abs() > 14 * 60
    {
        return Err(EngineError::InvalidEdit("the time of the signature"));
    }
    let (lines, picture): (&[String], Option<&[u8]>) = match &signature.target {
        SignatureTarget::Invisible => (&[], None),
        SignatureTarget::Corner(visible) => {
            if visible.lines.is_empty() || visible.lines.len() > MAX_LINES {
                return Err(EngineError::InvalidEdit("the lines of a visible signature"));
            }
            (&visible.lines, visible.picture.as_deref())
        }
        SignatureTarget::ExistingField(existing) => {
            if existing.field == 0 {
                return Err(EngineError::InvalidEdit("the signature field"));
            }
            if existing.lines.is_empty() || existing.lines.len() > MAX_LINES {
                return Err(EngineError::InvalidEdit("the lines of a visible signature"));
            }
            (&existing.lines, existing.picture.as_deref())
        }
    };
    if let Some(png) = picture {
        stamp_png_size(png)
            .map_err(|_| EngineError::InvalidPicture("not a usable signature picture"))?;
        if !png_is_whole(png) {
            return Err(EngineError::InvalidPicture("the PNG is cut short"));
        }
    }
    for line in lines {
        check_signing_text("signature line", line, MAX_LINE_BYTES).map_err(invalid)?;
    }
    Ok(())
}

/// `time` as PDF writes a date (ISO 32000-1, 7.9.4): `D:YYYYMMDDHHmmSS` and the time zone.
fn pdf_date(time: &SigningTime) -> String {
    let zone = match time.utc_offset_minutes {
        0 => "Z".to_owned(),
        offset => format!(
            "{}{:02}'{:02}'",
            if offset < 0 { '-' } else { '+' },
            offset.unsigned_abs() / 60,
            offset.unsigned_abs() % 60,
        ),
    };
    format!(
        "D:{:04}{:02}{:02}{:02}{:02}{:02}{zone}",
        time.year, time.month, time.day, time.hour, time.minute, time.second
    )
}

impl PdfDocument {
    /// Places `signature` either in a new signature field or into an existing empty signature
    /// field (B3-06, B9-02).
    fn place_signature(&mut self, signature: &NewSignature) -> Result<(), EngineError> {
        match &signature.target {
            SignatureTarget::Invisible => self.add_signature_field(signature, None),
            SignatureTarget::Corner(visible) => self.add_signature_field(signature, Some(visible)),
            SignatureTarget::ExistingField(existing) => {
                self.sign_existing_field(signature, existing)
            }
        }
    }

    /// Creates and adds the `/Type /Sig` indirect signature dictionary with placeholder
    /// `/ByteRange` and `/Contents`.
    fn create_signature_value(
        &mut self,
        signature: &NewSignature,
    ) -> Result<PdfObject, EngineError> {
        let reason = signature
            .reason
            .as_deref()
            .map(|reason| format!(" /Reason {}", utf16_hex(reason)))
            .unwrap_or_default();
        // DocMDP signature reference dictionary (ISO 32000-2 §12.8.2.2) when certifying.
        let reference = signature
            .certify
            .map(|level| {
                format!(
                    " /Reference [<< /Type /SigRef /TransformMethod /DocMDP \
                     /TransformParams << /Type /TransformParams /P {} /V /1.2 >> >>]",
                    level.pdf_permission()
                )
            })
            .unwrap_or_default();
        let value = self.doc.new_object_from_str(&format!(
            "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
             /Name {} /M ({}){reason}{reference} \
             /ByteRange [0 {BYTE_RANGE_PLACEHOLDER} {BYTE_RANGE_PLACEHOLDER} {BYTE_RANGE_PLACEHOLDER}] \
             /Contents <{}> >>",
            utf16_hex(&signature.signer),
            pdf_date(&signature.time),
            "0".repeat(2 * SIGNATURE_RESERVE_BYTES as usize),
        ))?;
        Ok(self.doc.add_object(&value)?)
    }

    /// Signs into an existing empty signature field already in the document (B9-02, #902).
    /// Re-validates `existing.field` from the file before mutating anything; modifies only that
    /// field's `/V`, its widget's `/AP` (when visible), and `/AcroForm /SigFlags`.
    fn sign_existing_field(
        &mut self,
        signature: &NewSignature,
        existing: &ExistingFieldSignature,
    ) -> Result<(), EngineError> {
        let mut target = self
            .find_usable_empty_signature_field(existing.field)?
            .ok_or(EngineError::InvalidEdit(
                "the signature field is not available",
            ))?;
        let appearance = if target.visible {
            let pdf_rect = target.pdf_rect.ok_or(EngineError::NoArea)?;
            let form = self.existing_field_appearance(
                target.page_index,
                pdf_rect,
                &existing.lines,
                existing.picture.as_deref(),
            )?;
            Some(
                self.doc
                    .new_object_from_str(&format!("<< /N {} 0 R >>", form.as_indirect()?))?,
            )
        } else {
            None
        };
        let value = self.create_signature_value(signature)?;
        if signature.certify.is_some() {
            self.point_perms_at(&value)?;
        }
        target.field_obj.dict_put("V", value)?;
        if let Some(ap) = appearance {
            target.widget_obj.dict_put("AP", ap)?;
        }
        let mut form = self
            .doc
            .catalog()?
            .get_dict("AcroForm")?
            .filter(|form| form.is_dict().unwrap_or(false))
            .ok_or(EngineError::InvalidEdit("the document's form"))?;
        let flags = match form.get_dict("SigFlags")? {
            Some(flags) if flags.is_int()? => flags.as_int()?,
            _ => 0,
        };
        form.dict_put("SigFlags", self.doc.new_int(flags | 3)?)?;
        Ok(())
    }

    /// Adds a new signature field of `signature`, with its widget and its signature dictionary.
    fn add_signature_field(
        &mut self,
        signature: &NewSignature,
        visible: Option<&VisibleSignature>,
    ) -> Result<(), EngineError> {
        let value = self.create_signature_value(signature)?;

        let page_index = visible.map_or(0, |visible| visible.page_index);
        if page_index >= self.page_count()? {
            return Err(EngineError::PageOutOfRange(page_index));
        }
        let (mut page, inverse) = self.page_to_pdf(page_index)?;
        let (rect, appearance) = match visible {
            Some(visible) => {
                let (rect, form) = self.signature_box(visible, inverse)?;
                (rect, format!(" /AP << /N {} 0 R >>", form.as_indirect()?))
            }
            None => ([0.0; 4], String::new()),
        };
        let name = self.free_signature_name()?;
        // Printed with the page, and locked: the field cannot be changed or deleted.
        let field = self.doc.new_object_from_str(&format!(
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T ({name}) /V {} 0 R /F 132 /P {} 0 R \
             /Rect [{:.3} {:.3} {:.3} {:.3}]{appearance} >>",
            value.as_indirect()?,
            page.as_indirect()?,
            rect[0],
            rect[1],
            rect[2],
            rect[3],
        ))?;
        let field = self.doc.add_object(&field)?;
        match page.get_dict("Annots")? {
            Some(mut annots) if annots.is_array()? => annots.array_push(field.try_clone()?)?,
            _ => {
                let mut annots = self.doc.new_array()?;
                annots.array_push(field.try_clone()?)?;
                page.dict_put("Annots", annots)?;
            }
        }

        let mut catalog = self.doc.catalog()?;
        let mut form = match catalog.get_dict("AcroForm")? {
            Some(form) if form.is_dict()? => form,
            _ => {
                catalog.dict_put("AcroForm", self.doc.new_dict()?)?;
                catalog
                    .get_dict("AcroForm")?
                    .ok_or(EngineError::InvalidEdit("the document's form"))?
            }
        };
        match form.get_dict("Fields")? {
            Some(mut fields) if fields.is_array()? => fields.array_push(field)?,
            _ => {
                let mut fields = self.doc.new_array()?;
                fields.array_push(field)?;
                form.dict_put("Fields", fields)?;
            }
        }
        // SignaturesExist and AppendOnly (ISO 32000-1, 12.7.2): a reader keeps later changes to
        // incremental updates, so that the signature still holds for what it signed.
        let flags = match form.get_dict("SigFlags")? {
            Some(flags) if flags.is_int()? => flags.as_int()?,
            _ => 0,
        };
        form.dict_put("SigFlags", self.doc.new_int(flags | 3)?)?;
        if signature.certify.is_some() {
            self.point_perms_at(&value)?;
        }
        Ok(())
    }

    /// Certifies the document with the signature dictionary `value` (B9-03, ISO 32000-2
    /// §12.8.2.2): the Catalog's `/Perms /DocMDP` refers to it. Other entries of `/Perms` stay.
    fn point_perms_at(&self, value: &PdfObject) -> Result<(), EngineError> {
        if self.has_doc_mdp()? {
            return Err(EngineError::NotAllowed("the document is already certified"));
        }
        let mut catalog = self.doc.catalog()?;
        match catalog.get_dict("Perms")? {
            Some(mut perms) if perms.is_dict()? => {
                perms.dict_put("DocMDP", value.try_clone()?)?;
                if !perms.is_indirect()? {
                    // A direct /Perms dictionary lives inside the Catalog: writing it back
                    // marks the Catalog dirty so incremental save emits the updated Catalog.
                    catalog.dict_put("Perms", perms)?;
                }
            }
            _ => {
                let mut perms = self.doc.new_dict()?;
                perms.dict_put("DocMDP", value.try_clone()?)?;
                catalog.dict_put("Perms", perms)?;
            }
        }
        Ok(())
    }

    /// `Signature1`, or the first of `Signature2`, `Signature3`... that no field at the top of
    /// the form is called.
    fn free_signature_name(&self) -> Result<String, EngineError> {
        let mut taken = Vec::new();
        if let Some(form) = self.doc.catalog()?.get_dict("AcroForm")?
            && let Some(fields) = form.get_dict("Fields")?
            && fields.is_array()?
        {
            for index in 0..fields.len()?.min(super::MAX_FORM_FIELDS) {
                if let Some(field) = fields.get_array(index as i32)?
                    && let Some(name) = field.get_dict("T")?
                    && let Ok(name) = name.as_string()
                {
                    taken.push(name);
                }
            }
        }
        Ok((1..)
            .map(|number| format!("Signature{number}"))
            .find(|name| !taken.contains(name))
            .expect("some name is free"))
    }

    /// The box of a visible signature: where it goes (`/Rect`, PDF space) and its appearance, a
    /// form with a thin frame and `visible.lines`, set as a text box's words are (ADR 0018), each
    /// made smaller if it would not fit. It sits in a corner of the page as the page is shown,
    /// level as it is seen; on a small page it is smaller.
    fn signature_box(
        &mut self,
        visible: &VisibleSignature,
        inverse: mupdf::Matrix,
    ) -> Result<([f32; 4], PdfObject), EngineError> {
        let bounds = self.load_page(visible.page_index)?.bounds()?;
        let (page_width, page_height) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
        if !(page_width > 0.0 && page_height > 0.0) {
            return Err(EngineError::NoArea);
        }
        let (width, height) = if visible.picture.is_some() {
            let width = BOX_PIC_WIDTH_PT.min(page_width * 0.9);
            let target_height = if width < BOX_PIC_STACKED_WIDTH_THRESHOLD_PT {
                BOX_PIC_STACKED_HEIGHT_PT
            } else {
                BOX_PIC_HEIGHT_PT
            };
            (width, target_height.min(page_height * 0.9))
        } else {
            (
                BOX_WIDTH_PT.min(page_width * 0.9),
                BOX_HEIGHT_PT.min(page_height * 0.9),
            )
        };
        let margin_x = MARGIN_PT.min((page_width - width) / 2.0);
        let margin_y = MARGIN_PT.min((page_height - height) / 2.0);
        let x0 = match visible.corner {
            PageCorner::TopLeft | PageCorner::BottomLeft => bounds.x0 + margin_x,
            PageCorner::TopRight | PageCorner::BottomRight => bounds.x1 - margin_x - width,
        };
        let y0 = match visible.corner {
            PageCorner::TopLeft | PageCorner::TopRight => bounds.y0 + margin_y,
            PageCorner::BottomLeft | PageCorner::BottomRight => bounds.y1 - margin_y - height,
        };
        // Page space goes down from the top left corner of the page as it is shown; the form's
        // goes up from its bottom left corner. The form carries the turn only; where it goes is
        // the widget's `/Rect`.
        let at = mupdf::Rect {
            x0,
            y0,
            x1: x0 + width,
            y1: y0 + height,
        }
        .transform(&inverse);
        let mut turn = mupdf::Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 0.0);
        turn.concat(inverse);
        let (content, resources) = self.build_signature_content(
            (width, height),
            width < BOX_PIC_STACKED_WIDTH_THRESHOLD_PT,
            &visible.lines,
            visible.picture.as_deref(),
        )?;
        let form = self.doc.new_object_from_str(&format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 {width:.3} {height:.3}] \
             /Matrix [{:.5} {:.5} {:.5} {:.5} 0 0] /Resources << /XObject <<{resources} >> >> >>",
            turn.a, turn.b, turn.c, turn.d,
        ))?;
        let form =
            self.doc
                .add_stream(&Buffer::from_bytes(content.as_bytes())?, Some(&form), false)?;
        Ok(([at.x0, at.y0, at.x1, at.y1], form))
    }

    /// Builds an appearance stream Form XObject for an existing signature widget's `pdf_rect` on
    /// `page_index`: a box as large as the widget is displayed (its letters larger in a field larger
    /// than the box in a corner), upright according to the page's rotation (B9-02, #902, #941).
    fn existing_field_appearance(
        &mut self,
        page_index: u32,
        pdf_rect: mupdf::Rect,
        lines: &[String],
        picture: Option<&[u8]>,
    ) -> Result<PdfObject, EngineError> {
        let (page, inverse) = self.page_to_pdf(page_index)?;
        let ctm = page.page_ctm()?;
        let display = pdf_rect.transform(&ctm);
        let rect_w = (display.x1 - display.x0).abs();
        let rect_h = (display.y1 - display.y0).abs();
        if !(rect_w > 0.0 && rect_h > 0.0 && rect_w.is_finite() && rect_h.is_finite()) {
            return Err(EngineError::NoArea);
        }
        let stacked = rect_w < rect_h * 2.0;
        let (box_w, box_h) = if picture.is_some() {
            if stacked {
                (BOX_PIC_STACKED_WIDTH_PT, BOX_PIC_STACKED_HEIGHT_PT)
            } else {
                (BOX_PIC_WIDTH_PT, BOX_PIC_HEIGHT_PT)
            }
        } else {
            (BOX_WIDTH_PT, BOX_HEIGHT_PT)
        };
        let scale = (rect_w / box_w).min(rect_h / box_h).max(1.0);
        let (inner_content, resources) = self.build_signature_content(
            (rect_w / scale, rect_h / scale),
            stacked,
            lines,
            picture,
        )?;
        let content = format!("q {scale:.5} 0 0 {scale:.5} 0 0 cm\n{inner_content}Q\n");
        let mut turn = mupdf::Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 0.0);
        turn.concat(inverse);
        let form = self.doc.new_object_from_str(&format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 {rect_w:.3} {rect_h:.3}] \
             /Matrix [{:.5} {:.5} {:.5} {:.5} 0 0] /Resources << /XObject <<{resources} >> >> >>",
            turn.a, turn.b, turn.c, turn.d,
        ))?;
        let form =
            self.doc
                .add_stream(&Buffer::from_bytes(content.as_bytes())?, Some(&form), false)?;
        Ok(form)
    }

    /// Builds the PDF content stream commands and `/XObject` resources dictionary entries for a
    /// signature box of size `width` × `height` (in points, bottom-left origin). A picture is
    /// above the words if `stacked`, else left of them.
    fn build_signature_content(
        &mut self,
        (width, height): (f32, f32),
        stacked: bool,
        text_lines: &[String],
        picture: Option<&[u8]>,
    ) -> Result<(String, String), EngineError> {
        let decoded_picture = if let Some(png) = picture {
            stamp_png_size(png)
                .map_err(|_| EngineError::InvalidPicture("not a usable signature picture"))?;
            let pixmap = Image::from_bytes(png)
                .map_err(|_| EngineError::InvalidPicture("the picture cannot be read"))?
                .to_pixmap()
                .map_err(|_| EngineError::InvalidPicture("the picture cannot be read"))?;
            let (pw, ph) = (pixmap.width(), pixmap.height());
            if pw == 0 || ph == 0 || pw > MAX_STAMP_SIDE_PX || ph > MAX_STAMP_SIDE_PX {
                return Err(EngineError::InvalidPicture(
                    "picture dimensions out of range",
                ));
            }
            let usable = pixmap
                .color_space()
                .is_some_and(|space| space.is_gray() || space.is_rgb());
            if !usable {
                return Err(EngineError::InvalidPicture(
                    "the picture has unusable colors",
                ));
            }
            // Re-build from decoded pixels alone so no PNG metadata/EXIF chunks reach the PDF.
            let clean_image = Image::from_pixmap(&pixmap)?;
            let image_obj = self.doc.add_image(&clean_image)?;
            Some((image_obj, pw as f32, ph as f32))
        } else {
            None
        };

        let padding = PADDING_PT.min(width.min(height) / 10.0);
        let inner_w = (width - 2.0 * padding).max(1.0);
        let inner_h = (height - 2.0 * padding).max(1.0);
        let gap = PIC_GAP_PT.min((inner_w / 6.0).min(inner_h / 6.0)).max(1.0);
        let (img_draw, text_x, text_w, text_top, text_h) = match decoded_picture {
            Some((image_obj, pw, ph)) if stacked => {
                let pic_max_w = inner_w;
                let pic_max_h = ((inner_h - gap) * 0.45).max(1.0);
                let pic_scale = (pic_max_w / pw).min(pic_max_h / ph);
                let draw_w = pw * pic_scale;
                let draw_h = ph * pic_scale;
                let img_x = padding + (inner_w - draw_w) / 2.0;
                let img_y = height - padding - draw_h;
                let text_top = img_y - gap;
                (
                    Some((image_obj, draw_w, draw_h, img_x, img_y)),
                    padding,
                    inner_w,
                    text_top,
                    (text_top - padding).max(1.0),
                )
            }
            Some((image_obj, pw, ph)) => {
                let pic_max_w = ((inner_w - gap) * 0.40).max(1.0);
                let pic_max_h = inner_h;
                let pic_scale = (pic_max_w / pw).min(pic_max_h / ph);
                let draw_w = pw * pic_scale;
                let draw_h = ph * pic_scale;
                let img_x = padding;
                let img_y = padding + (inner_h - draw_h) / 2.0;
                let text_x = padding + draw_w + gap;
                (
                    Some((image_obj, draw_w, draw_h, img_x, img_y)),
                    text_x,
                    (inner_w - draw_w - gap).max(1.0),
                    height - padding,
                    inner_h,
                )
            }
            None => (None, padding, inner_w, height - padding, inner_h),
        };

        let font = mupdf_fonts_droid::find_by_name(FONT_NAME, false, false)
            .ok_or(EngineError::InvalidEdit("no font for the signature"))?;
        let font = TextBoxFont {
            bytes: font.data,
            face: 0,
            name: FONT_NAME,
        };
        let mut lines = Vec::new();
        for line in text_lines {
            let (form, line_width, line_height) =
                line_form(&mut self.doc, &font, line, TEXT_SIZE_PT, BLACK)?;
            lines.push((form, line_width, line_height));
        }
        let sizes: Vec<(f32, f32)> = lines.iter().map(|(_, wide, high)| (*wide, *high)).collect();
        let rows = rows_of(&sizes, text_w, text_h);

        let mut content = String::from("q 0.3 G 0.75 w 0.375 0.375 ");
        content.push_str(&format!(
            "{:.3} {:.3} re S Q\n",
            width - 0.75,
            height - 0.75
        ));
        let mut resources = String::new();
        if let Some((image_obj, draw_w, draw_h, img_x, img_y)) = img_draw {
            content.push_str(&format!(
                "q {draw_w:.5} 0 0 {draw_h:.5} {img_x:.3} {img_y:.3} cm /I Do Q\n"
            ));
            resources.push_str(&format!(" /I {} 0 R", image_obj.as_indirect()?));
        }
        let mut top = text_top;
        for (row, scale) in rows {
            top -= height_of_row(&sizes[row.clone()]) * scale;
            let mut left = text_x;
            for index in row {
                let (form, line_width, _) = &lines[index];
                content.push_str(&format!(
                    "q {scale:.5} 0 0 {scale:.5} {left:.3} {top:.3} cm /L{index} Do Q\n"
                ));
                resources.push_str(&format!(" /L{index} {} 0 R", form.as_indirect()?));
                left += (line_width + SIDE_GAP_PT) * scale;
            }
        }
        Ok((content, resources))
    }
}

fn height_of_row(lines: &[(f32, f32)]) -> f32 {
    lines.iter().map(|(_, high)| *high).fold(0.0, f32::max)
}

/// The rows that lines of the sizes `lines` (width and height) are set in within `width` × `height`,
/// from above, each with how much smaller it is: a row to a line, or lines side by side where the
/// smallest letters are clearly larger that way, as in a flat field (#941). There are at most
/// `MAX_LINES` lines.
fn rows_of(lines: &[(f32, f32)], width: f32, height: f32) -> Vec<(Range<usize>, f32)> {
    let mut best: (f32, Vec<(Range<usize>, f32)>) = (0.0, Vec::new());
    // Each bit joins a line to the one before it.
    for joined in 0..1_usize << lines.len().saturating_sub(1) {
        let mut rows: Vec<(Range<usize>, f32)> = Vec::new();
        for line in 0..lines.len() {
            match rows.last_mut() {
                Some((row, _)) if joined >> (line - 1) & 1 == 1 => row.end = line + 1,
                _ => rows.push((line..line + 1, 1.0)),
            }
        }
        for (row, scale) in &mut rows {
            let gaps = (row.len() - 1) as f32 * SIDE_GAP_PT;
            let wide = lines[row.clone()].iter().map(|(wide, _)| wide).sum::<f32>() + gaps;
            *scale = (width / wide).min(1.0);
        }
        // Rows that are too tall together are all made smaller.
        let tall: f32 = (rows.iter())
            .map(|(row, scale)| height_of_row(&lines[row.clone()]) * scale)
            .sum();
        let fit = (height / tall).min(1.0);
        rows.iter_mut().for_each(|(_, scale)| *scale *= fit);
        let smallest = rows.iter().map(|(_, scale)| *scale).fold(1.0, f32::min);
        if smallest > best.0 * 1.1 {
            best = (smallest, rows);
        }
    }
    best.1
}

/// Finds in `copy`, after the `original` bytes it starts with, the signature dictionary's room
/// (`/Contents`) and its `/ByteRange`, and writes into the latter the numbers that say every byte
/// but the room: as wide as the placeholder, with spaces after it. Each must be there exactly once.
fn fill_byte_range(copy: &mut [u8], original: usize) -> Result<PreparedSignature, EngineError> {
    let missing = || EngineError::InvalidEdit("the room for the signature in the copy");
    let mut room = Vec::with_capacity(2 * SIGNATURE_RESERVE_BYTES as usize + 2);
    room.push(b'<');
    room.resize(2 * SIGNATURE_RESERVE_BYTES as usize + 1, b'0');
    room.push(b'>');
    let start = find_once(copy, original, &room).ok_or_else(missing)?;
    let end = start + room.len();
    let placeholder =
        format!("[0 {BYTE_RANGE_PLACEHOLDER} {BYTE_RANGE_PLACEHOLDER} {BYTE_RANGE_PLACEHOLDER}]");
    let at = find_once(copy, original, placeholder.as_bytes()).ok_or_else(missing)?;
    let byte_range = format!("[0 {start} {end} {}]", copy.len() - end);
    if byte_range.len() > placeholder.len() {
        return Err(missing());
    }
    let filled = format!("{byte_range:<width$}", width = placeholder.len());
    copy[at..at + filled.len()].copy_from_slice(filled.as_bytes());
    Ok(PreparedSignature {
        bytes: copy.len() as u64,
        contents_start: start as u64,
        contents_end: end as u64,
    })
}

/// Where `needle` is in `haystack` from `from` on, if it is there exactly once.
fn find_once(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let first = needle.first()?;
    let mut found = None;
    let mut at = from;
    while let Some(offset) = haystack.get(at..)?.iter().position(|byte| byte == first) {
        let start = at + offset;
        if haystack.get(start..start + needle.len()) == Some(needle) {
            if found.is_some() {
                return None;
            }
            found = Some(start);
            at = start + needle.len();
        } else {
            at = start + 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::Certification;

    use super::*;
    use crate::engine::RenderedPage;

    fn corpus(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    const TIME: SigningTime = SigningTime {
        year: 2026,
        month: 10,
        day: 22,
        hour: 9,
        minute: 5,
        second: 7,
        utc_offset_minutes: 480,
    };

    fn invisible() -> NewSignature {
        NewSignature {
            signer: "王小明 Test Signer".to_owned(),
            reason: Some("同意本文件".to_owned()),
            time: TIME,
            target: SignatureTarget::Invisible,
            certify: None,
        }
    }

    fn visible(page_index: u32, corner: PageCorner) -> NewSignature {
        NewSignature {
            target: SignatureTarget::Corner(VisibleSignature {
                page_index,
                corner,
                lines: vec![
                    "數位簽署：王小明 Test Signer".to_owned(),
                    "日期：2026-10-22 09:05 UTC+08:00".to_owned(),
                    "原因：同意本文件".to_owned(),
                ],
                picture: None,
            }),
            ..invisible()
        }
    }

    fn visible_picture_mut(signature: &mut NewSignature) -> &mut Option<Vec<u8>> {
        match &mut signature.target {
            SignatureTarget::Corner(visible) => &mut visible.picture,
            SignatureTarget::ExistingField(existing) => &mut existing.picture,
            SignatureTarget::Invisible => panic!("invisible signature has no picture"),
        }
    }

    fn prepare(bytes: &[u8], signature: &NewSignature) -> (Vec<u8>, PreparedSignature) {
        let mut out = Vec::new();
        let prepared = prepare_signature(bytes, signature, &mut out).expect("prepared");
        assert_eq!(prepared.bytes, out.len() as u64);
        (out, prepared)
    }

    /// The four numbers of the copy's last `/ByteRange`, read back from its bytes.
    fn byte_range(copy: &[u8]) -> [u64; 4] {
        let key = b"/ByteRange";
        let at = copy
            .windows(key.len())
            .rposition(|window| window == key)
            .expect("a byte range");
        let rest = &copy[at + key.len()..];
        let open = rest.iter().position(|&b| b == b'[').unwrap();
        let close = rest.iter().position(|&b| b == b']').unwrap();
        let numbers: Vec<u64> = std::str::from_utf8(&rest[open + 1..close])
            .unwrap()
            .split_ascii_whitespace()
            .map(|number| number.parse().unwrap())
            .collect();
        numbers.try_into().expect("four numbers")
    }

    #[test]
    fn the_copy_is_the_file_then_a_field_with_room_for_the_signature_and_a_range_around_it() {
        let original = corpus("benign/single-page.pdf");
        let (copy, prepared) = prepare(&original, &invisible());
        assert!(
            copy.starts_with(&original),
            "appended, the file's bytes unchanged"
        );
        let (start, end) = (
            prepared.contents_start as usize,
            prepared.contents_end as usize,
        );
        assert!(start > original.len());
        assert_eq!(end - start, 2 * SIGNATURE_RESERVE_BYTES as usize + 2);
        assert_eq!(copy[start], b'<');
        assert_eq!(copy[end - 1], b'>');
        assert!(copy[start + 1..end - 1].iter().all(|&b| b == b'0'));
        assert_eq!(
            byte_range(&copy),
            [0, start as u64, end as u64, (copy.len() - end) as u64]
        );

        // Read back as a signature field, with what it says.
        let signed = PdfDocument::from_bytes(&copy).expect("the copy opens");
        let fields = signed.signature_fields().unwrap();
        assert_eq!(fields.fields.len(), 1);
        let field = &fields.fields[0];
        assert_eq!(field.name.as_deref(), Some("Signature1"));
        assert_eq!(
            field.sub_filter.as_deref(),
            Some(&b"adbe.pkcs7.detached"[..])
        );
        assert_eq!(
            field.claimed_time.as_deref(),
            Some("D:20261022090507+08'00'")
        );
        assert_eq!(
            field.byte_range,
            Some([0, start as i32, end as i32, (copy.len() - end) as i32])
        );
        assert_eq!(
            field.contents().map(|contents| contents.len()),
            Some(SIGNATURE_RESERVE_BYTES as usize)
        );
        assert_eq!(signed.page_count().unwrap(), 1);
        // The document itself has no field.
        let document = PdfDocument::from_bytes(&original).unwrap();
        assert!(document.signature_fields().unwrap().fields.is_empty());
    }

    #[test]
    fn an_invisible_signature_draws_nothing() {
        let original = corpus("benign/single-page.pdf");
        let (copy, _) = prepare(&original, &invisible());
        let before = PdfDocument::from_bytes(&original)
            .unwrap()
            .render(0, 0.5, 0)
            .unwrap();
        let after = PdfDocument::from_bytes(&copy)
            .unwrap()
            .render(0, 0.5, 0)
            .unwrap();
        assert_eq!(before.rgba, after.rgba);
    }

    /// The bounds of the dark pixels that the copy has and the original does not.
    fn drawn(before: &RenderedPage, after: &RenderedPage) -> (usize, usize, usize, usize) {
        let width = after.width as usize;
        let mut found = Vec::new();
        for (index, (old, new)) in before
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.rgba.as_chunks::<4>().0)
            .enumerate()
        {
            if old != new && new[0] < 128 {
                found.push((index % width, index / width));
            }
        }
        assert!(!found.is_empty(), "something is drawn");
        let xs = found.iter().map(|p| p.0);
        let ys = found.iter().map(|p| p.1);
        (
            xs.clone().min().unwrap(),
            ys.clone().min().unwrap(),
            xs.max().unwrap(),
            ys.max().unwrap(),
        )
    }

    #[test]
    fn a_visible_signature_is_a_box_in_the_corner_of_the_page_as_it_is_shown() {
        // The second page of rotated-page.pdf is turned (`/Rotate 90`).
        for (name, page, corner) in [
            ("benign/single-page.pdf", 0, PageCorner::BottomRight),
            ("benign/single-page.pdf", 0, PageCorner::TopLeft),
            ("benign/rotated-page.pdf", 1, PageCorner::BottomRight),
            ("benign/rotated-page.pdf", 1, PageCorner::TopRight),
        ] {
            let original = corpus(name);
            let document = PdfDocument::from_bytes(&original).unwrap();
            let (copy, _) = prepare(&original, &visible(page, corner));
            let signed = PdfDocument::from_bytes(&copy).unwrap();
            let before = document.render(page, 0.5, 0).unwrap();
            let after = signed.render(page, 0.5, 0).unwrap();
            let (x0, y0, x1, y1) = drawn(&before, &after);
            let (width, height) = (after.width as usize, after.height as usize);
            let right = matches!(corner, PageCorner::TopRight | PageCorner::BottomRight);
            let bottom = matches!(corner, PageCorner::BottomLeft | PageCorner::BottomRight);
            assert_eq!(
                x0 > width / 2,
                right,
                "{name} {corner:?}: {x0}..{x1} of {width}"
            );
            assert_eq!(
                y0 > height / 2,
                bottom,
                "{name} {corner:?}: {y0}..{y1} of {height}"
            );
            // Level as it is seen: wider than tall.
            assert!(x1 - x0 > 2 * (y1 - y0), "{name} {corner:?}");
        }
    }

    #[test]
    fn a_signed_document_gets_another_signature_with_a_name_of_its_own() {
        let original = corpus("benign/signed.pdf");
        let (copy, prepared) = prepare(&original, &invisible());
        assert!(copy.starts_with(&original));
        let fields = PdfDocument::from_bytes(&copy)
            .unwrap()
            .signature_fields()
            .unwrap()
            .fields;
        let names: Vec<_> = fields.iter().map(|field| field.name.clone()).collect();
        assert_eq!(
            names,
            [Some("Signature1".to_owned()), Some("Signature2".to_owned())]
        );
        assert_eq!(
            fields[1].byte_range.map(|range| range[1] as u64),
            Some(prepared.contents_start)
        );
    }

    #[test]
    fn what_cannot_be_signed_is_refused_and_writes_nothing() {
        for (name, signature) in [
            ("benign/signed-docmdp-p1.pdf", invisible()),
            ("benign/encrypted-aes256.pdf", invisible()),
            ("benign/restricted-no-modify.pdf", invisible()),
            ("malformed/truncated.pdf", invisible()),
            ("benign/single-page.pdf", visible(1, PageCorner::BottomLeft)),
            (
                "benign/single-page.pdf",
                NewSignature {
                    signer: "line\nbreak".to_owned(),
                    ..invisible()
                },
            ),
            (
                "benign/single-page.pdf",
                NewSignature {
                    time: SigningTime { month: 13, ..TIME },
                    ..invisible()
                },
            ),
            (
                "benign/single-page.pdf",
                NewSignature {
                    target: SignatureTarget::Corner(VisibleSignature {
                        page_index: 0,
                        corner: PageCorner::TopLeft,
                        lines: Vec::new(),
                        picture: None,
                    }),
                    ..invisible()
                },
            ),
        ] {
            let mut out = Vec::new();
            assert!(
                prepare_signature(&corpus(name), &signature, &mut out).is_err(),
                "{name} {signature:?}"
            );
            assert!(out.is_empty(), "{name}");
        }
    }

    #[test]
    fn a_date_says_its_time_zone() {
        assert_eq!(pdf_date(&TIME), "D:20261022090507+08'00'");
        let west = SigningTime {
            utc_offset_minutes: -210,
            ..TIME
        };
        assert_eq!(pdf_date(&west), "D:20261022090507-03'30'");
        let utc = SigningTime {
            utc_offset_minutes: 0,
            ..TIME
        };
        assert_eq!(pdf_date(&utc), "D:20261022090507Z");
    }

    #[test]
    fn a_needle_is_found_only_once_and_only_after_where_the_search_starts() {
        assert_eq!(find_once(b"ab<00>cd", 0, b"<00>"), Some(2));
        assert_eq!(find_once(b"<00><00>", 0, b"<00>"), None);
        assert_eq!(find_once(b"<00>x<00>", 1, b"<00>"), Some(5));
        assert_eq!(find_once(b"<0<00>", 0, b"<00>"), Some(2));
        assert_eq!(find_once(b"abc", 0, b"<00>"), None);
    }

    fn two_tone_png() -> Vec<u8> {
        super::super::stamp_image::prepare_stamp_picture(&corpus("images/stamp-exif.jpg"))
            .expect("test PNG")
            .png
    }

    fn narrow_single_page(width_pt: f32, height_pt: f32) -> Vec<u8> {
        let doc = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
        let page = doc.pdf_page(0).expect("page");
        let _ = page.object().dict_delete("CropBox");
        let mbox = doc
            .doc
            .new_object_from_str(&format!("[0 0 {width_pt:.3} {height_pt:.3}]"))
            .expect("mbox");
        page.object().dict_put("MediaBox", mbox).expect("put");
        let mut out = Vec::new();
        doc.save(&mut out).expect("save");
        out
    }

    #[test]
    fn a_visible_signature_with_a_picture_draws_it_left_of_text_in_every_corner_and_turned_page() {
        let png = two_tone_png();
        for (name, page, corner) in [
            ("benign/single-page.pdf", 0, PageCorner::TopLeft),
            ("benign/single-page.pdf", 0, PageCorner::TopRight),
            ("benign/single-page.pdf", 0, PageCorner::BottomLeft),
            ("benign/single-page.pdf", 0, PageCorner::BottomRight),
            ("benign/rotated-page.pdf", 1, PageCorner::TopLeft),
            ("benign/rotated-page.pdf", 1, PageCorner::TopRight),
            ("benign/rotated-page.pdf", 1, PageCorner::BottomLeft),
            ("benign/rotated-page.pdf", 1, PageCorner::BottomRight),
        ] {
            let original = corpus(name);
            let mut signature = visible(page, corner);
            *visible_picture_mut(&mut signature) = Some(png.clone());
            let (copy, _) = prepare(&original, &signature);
            assert!(copy.starts_with(&original), "{name} {corner:?}");

            let before = PdfDocument::from_bytes(&original)
                .unwrap()
                .render(page, 1.0, 0)
                .unwrap();
            let after = PdfDocument::from_bytes(&copy)
                .unwrap()
                .render(page, 1.0, 0)
                .unwrap();
            let width = after.width as usize;
            let height = after.height as usize;

            let mut changed = Vec::new();
            let mut red = Vec::new();
            let mut blue = Vec::new();
            for (index, (old, new)) in before
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(after.rgba.as_chunks::<4>().0)
                .enumerate()
            {
                if old != new {
                    let x = index % width;
                    let y = index / width;
                    changed.push((x, y));
                    let [r, g, b, _] = *new;
                    if r > g.saturating_add(50) && r > b.saturating_add(50) {
                        red.push((x, y));
                    } else if b > r.saturating_add(50) && b > g.saturating_add(50) {
                        blue.push((x, y));
                    }
                }
            }
            assert!(!red.is_empty(), "{name} {corner:?}: no red picture pixels");
            assert!(
                !blue.is_empty(),
                "{name} {corner:?}: no blue picture pixels"
            );

            let box_x0 = changed.iter().map(|p| p.0).min().unwrap();
            let box_y0 = changed.iter().map(|p| p.1).min().unwrap();
            let box_x1 = changed.iter().map(|p| p.0).max().unwrap();
            let box_y1 = changed.iter().map(|p| p.1).max().unwrap();
            let right = matches!(corner, PageCorner::TopRight | PageCorner::BottomRight);
            let bottom = matches!(corner, PageCorner::BottomLeft | PageCorner::BottomRight);
            assert_eq!(
                box_x0 > width / 2,
                right,
                "{name} {corner:?}: {box_x0}..{box_x1} of {width}"
            );
            assert_eq!(
                box_y0 > height / 2,
                bottom,
                "{name} {corner:?}: {box_y0}..{box_y1} of {height}"
            );
            assert!(
                box_x1 - box_x0 > box_y1 - box_y0,
                "{name} {corner:?}: upright wider than tall"
            );

            // Picture is upright (red top has smaller y than blue bottom).
            let red_max_y = red.iter().map(|p| p.1).max().unwrap();
            let blue_min_y = blue.iter().map(|p| p.1).min().unwrap();
            assert!(
                red_max_y < blue_min_y,
                "{name} {corner:?}: picture flipped red_y={red_max_y} blue_y={blue_min_y}"
            );

            // Dark text sits strictly to the right of the picture inside the box interior.
            let pic_max_x = red.iter().chain(&blue).map(|p| p.0).max().unwrap();
            let text_right = changed.iter().any(|&(x, y)| {
                x > pic_max_x + 2
                    && x < box_x1.saturating_sub(2)
                    && y > box_y0 + 2
                    && y < box_y1.saturating_sub(2)
                    && {
                        let start = (y * width + x) * 4;
                        let px = &after.rgba[start..start + 4];
                        px[0] < 100 && px[1] < 100 && px[2] < 100
                    }
            });
            assert!(
                text_right,
                "{name} {corner:?}: expected text right of picture max x {pic_max_x} in {box_x0}..{box_x1}"
            );
        }
    }

    #[test]
    fn a_visible_signature_picture_keeps_no_metadata_or_path_in_the_signed_copy() {
        let original = corpus("benign/single-page.pdf");
        let meta_png = corpus("images/stamp-metadata.png");
        assert!(
            meta_png.windows(b"eXIf".len()).any(|w| w == b"eXIf"),
            "test fixture has eXIf"
        );
        let mut signature = visible(0, PageCorner::BottomRight);
        *visible_picture_mut(&mut signature) = Some(meta_png);
        let (copy, _) = prepare(&original, &signature);
        let appended = &copy[original.len()..];
        assert!(
            appended
                .windows(b"/Subtype".len())
                .any(|w| w == b"/Subtype")
                && appended.windows(b"/Image".len()).any(|w| w == b"/Image"),
            "expected Image XObject in signed copy"
        );
        for secret in [
            &b"eXIf"[..],
            b"tEXt",
            b"Exif",
            b"Canon",
            b"Jane Q. Private-Author",
            b"/Metadata",
            b"Users",
            b".png",
        ] {
            assert!(
                !appended.windows(secret.len()).any(|w| w == secret),
                "unexpected {:?} in appended signed bytes",
                String::from_utf8_lossy(secret)
            );
        }
        let before = PdfDocument::from_bytes(&original)
            .unwrap()
            .render(0, 1.0, 0)
            .unwrap();
        let after = PdfDocument::from_bytes(&copy)
            .unwrap()
            .render(0, 1.0, 0)
            .unwrap();
        assert_ne!(before.rgba, after.rgba);
    }

    #[test]
    fn a_visible_signature_on_a_narrow_page_places_the_picture_above_the_text() {
        let original = narrow_single_page(150.0, 500.0);
        let mut signature = visible(0, PageCorner::BottomRight);
        *visible_picture_mut(&mut signature) = Some(two_tone_png());
        let (copy, _) = prepare(&original, &signature);

        let before = PdfDocument::from_bytes(&original)
            .unwrap()
            .render(0, 1.0, 0)
            .unwrap();
        let after = PdfDocument::from_bytes(&copy)
            .unwrap()
            .render(0, 1.0, 0)
            .unwrap();
        let width = after.width as usize;

        let mut changed = Vec::new();
        let mut pic_ys = Vec::new();
        let mut red_ys = Vec::new();
        let mut blue_ys = Vec::new();
        for (index, (old, new)) in before
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.rgba.as_chunks::<4>().0)
            .enumerate()
        {
            if old != new {
                let x = index % width;
                let y = index / width;
                changed.push((x, y));
                let [r, g, b, _] = *new;
                if r > g.saturating_add(50) && r > b.saturating_add(50) {
                    pic_ys.push(y);
                    red_ys.push(y);
                } else if b > r.saturating_add(50) && b > g.saturating_add(50) {
                    pic_ys.push(y);
                    blue_ys.push(y);
                }
            }
        }
        assert!(!red_ys.is_empty() && !blue_ys.is_empty());
        assert!(red_ys.iter().max().unwrap() < blue_ys.iter().min().unwrap());
        let pic_max_y = *pic_ys.iter().max().unwrap();
        let box_x0 = changed.iter().map(|p| p.0).min().unwrap();
        let box_x1 = changed.iter().map(|p| p.0).max().unwrap();
        let box_y1 = changed.iter().map(|p| p.1).max().unwrap();
        assert!(box_x1 - box_x0 <= 136, "fits inside 0.9 * 150");
        let text_below = changed.iter().any(|&(x, y)| {
            x > box_x0 + 2
                && x < box_x1.saturating_sub(2)
                && y > pic_max_y + 2
                && y < box_y1 - 2
                && {
                    let start = (y * width + x) * 4;
                    let px = &after.rgba[start..start + 4];
                    px[0] < 100 && px[1] < 100 && px[2] < 100
                }
        });
        assert!(text_below, "expected text below picture max y {pic_max_y}");
    }

    #[test]
    fn an_unusable_signature_picture_is_refused_and_writes_nothing() {
        let original = corpus("benign/single-page.pdf");
        let good = two_tone_png();
        let mut oversized = good.clone();
        oversized.resize(ipc_contract::limits::MAX_STAMP_PNG_BYTES + 1, 0);

        let mut wide = good[..24].to_vec();
        wide[16..20].copy_from_slice(&(ipc_contract::limits::MAX_STAMP_SIDE_PX + 1).to_be_bytes());
        let mut zero_dim = good[..24].to_vec();
        zero_dim[16..20].copy_from_slice(&0u32.to_be_bytes());
        let truncated = good[..24].to_vec();

        for bad in [b"not a png".to_vec(), oversized, wide, zero_dim, truncated] {
            let mut signature = visible(0, PageCorner::BottomRight);
            *visible_picture_mut(&mut signature) = Some(bad);
            let mut out = Vec::new();
            assert!(prepare_signature(&original, &signature, &mut out).is_err());
            assert!(out.is_empty());
        }
    }

    #[test]
    fn certifying_writes_docmdp_reference_and_catalog_perms_for_all_three_levels() {
        let original = corpus("benign/single-page.pdf");
        for (level, expected_p) in [
            (Certification::NoChanges, 1),
            (Certification::FillForms, 2),
            (Certification::FillFormsAndAnnotate, 3),
        ] {
            for make_visible in [false, true] {
                let mut signature = if make_visible {
                    visible(0, PageCorner::BottomRight)
                } else {
                    invisible()
                };
                signature.certify = Some(level);
                let (copy, prepared) = prepare(&original, &signature);
                assert!(
                    copy.starts_with(&original),
                    "original bytes untouched for {level:?}"
                );
                let (start, end) = (
                    prepared.contents_start as usize,
                    prepared.contents_end as usize,
                );
                assert_eq!(
                    byte_range(&copy),
                    [0, start as u64, end as u64, (copy.len() - end) as u64]
                );

                let signed = PdfDocument::from_bytes(&copy).expect("opens");
                assert!(signed.has_doc_mdp().unwrap());
                let fields = signed.signature_fields().unwrap();
                assert!(fields.has_doc_mdp);
                assert_eq!(fields.fields.len(), 1);
                assert_eq!(fields.fields[0].certification, Some(expected_p));

                let appended = &copy[original.len()..];
                // The whole reference, as ISO 32000-2 12.8.2.2 has it, however it is spaced.
                let written: String = String::from_utf8_lossy(appended)
                    .split_whitespace()
                    .collect();
                assert!(
                    written.contains(&format!(
                        "/Reference[<</Type/SigRef/TransformMethod/DocMDP/TransformParams\
                         <</Type/TransformParams/P{expected_p}/V/1.2>>>>]"
                    )),
                    "{level:?}"
                );
            }
        }
    }

    #[test]
    fn certifying_preserves_other_catalog_perms_entries_direct_and_indirect() {
        // First check the committed corpus sample whose Catalog carries `/Perms << /UR3 ... >>`.
        let corpus_ur3 = corpus("benign/perms-ur3.pdf");
        let mut sig = invisible();
        sig.certify = Some(Certification::FillForms);
        let (corpus_copy, _) = prepare(&corpus_ur3, &sig);
        assert!(corpus_copy.starts_with(&corpus_ur3));
        let signed = PdfDocument::from_bytes(&corpus_copy).unwrap();
        let fields = signed.signature_fields().unwrap();
        assert!(fields.has_doc_mdp);
        assert_eq!(fields.fields.len(), 1);
        assert_eq!(fields.fields[0].certification, Some(2));
        let perms = signed
            .doc
            .catalog()
            .unwrap()
            .get_dict("Perms")
            .unwrap()
            .expect("/Perms exists");
        assert!(perms.get_dict("UR3").unwrap().is_some());
        assert!(perms.get_dict("DocMDP").unwrap().is_some());

        // Test both direct `/Perms << /UR3 ... >>` (with an indirect `/AcroForm` so Catalog is
        // only dirtied through `/Perms`) and indirect `/Perms N 0 R`.
        for indirect_perms in [false, true] {
            let mut base = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).unwrap();
            let ur3 = base
                .doc
                .new_object_from_str(
                    "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
                     /Reference [<< /Type /SigRef /TransformMethod /UR3 \
                     /TransformParams << /Type /TransformParams /V /2.2 /Document [/FullSave] >> >>] >>",
                )
                .unwrap();
            let ur3 = base.doc.add_object(&ur3).unwrap();
            let mut perms = base.doc.new_dict().unwrap();
            perms.dict_put("UR3", ur3).unwrap();
            let perms_value = if indirect_perms {
                base.doc.add_object(&perms).unwrap()
            } else {
                perms
            };
            let mut catalog = base.doc.catalog().unwrap();
            catalog.dict_put("Perms", perms_value).unwrap();
            // Put an indirect empty AcroForm on the Catalog so updating AcroForm alone does not
            // dirty the Catalog object.
            let form = base.doc.new_object_from_str("<< /Fields [] >>").unwrap();
            let form = base.doc.add_object(&form).unwrap();
            catalog.dict_put("AcroForm", form).unwrap();

            let mut original = Vec::new();
            base.save(&mut original).unwrap();

            let mut signature = invisible();
            signature.certify = Some(Certification::FillForms);
            let (copy, _) = prepare(&original, &signature);
            assert!(copy.starts_with(&original));

            let signed = PdfDocument::from_bytes(&copy).unwrap();
            let fields = signed.signature_fields().unwrap();
            assert!(fields.has_doc_mdp);
            assert_eq!(fields.fields.len(), 1);
            assert_eq!(fields.fields[0].certification, Some(2));
            let perms = signed
                .doc
                .catalog()
                .unwrap()
                .get_dict("Perms")
                .unwrap()
                .expect("/Perms exists");
            assert!(
                perms.get_dict("UR3").unwrap().is_some(),
                "existing /UR3 preserved (indirect_perms={indirect_perms})"
            );
            assert!(
                perms.get_dict("DocMDP").unwrap().is_some(),
                "/DocMDP added (indirect_perms={indirect_perms})"
            );
        }
    }

    #[test]
    fn certifying_refuses_signed_or_already_certified_documents_and_writes_nothing() {
        let mut certify_p2 = invisible();
        certify_p2.certify = Some(Certification::FillForms);

        // Already has an ordinary signature.
        let mut out = Vec::new();
        assert!(matches!(
            prepare_signature(&corpus("benign/signed.pdf"), &certify_p2, &mut out),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(out.is_empty());

        // Already certified with /P 1.
        assert!(matches!(
            prepare_signature(
                &corpus("benign/signed-docmdp-p1.pdf"),
                &certify_p2,
                &mut out
            ),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(out.is_empty());

        // Already certified with /P 2: cannot certify again, CAN add an ordinary approval
        // signature, while /P 1 still refuses any further signature.
        let (p2_copy, _) = prepare(&corpus("benign/single-page.pdf"), &certify_p2);
        assert!(matches!(
            prepare_signature(&p2_copy, &certify_p2, &mut out),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(out.is_empty());

        let (p2_then_approval, _) = prepare(&p2_copy, &invisible());
        assert!(p2_then_approval.starts_with(&p2_copy));
        let fields = PdfDocument::from_bytes(&p2_then_approval)
            .unwrap()
            .signature_fields()
            .unwrap();
        assert_eq!(fields.fields.len(), 2);
        assert_eq!(fields.fields[0].certification, Some(2));
        assert_eq!(fields.fields[1].certification, None);

        let mut certify_p1 = invisible();
        certify_p1.certify = Some(Certification::NoChanges);
        let (p1_copy, _) = prepare(&corpus("benign/single-page.pdf"), &certify_p1);
        assert!(matches!(
            prepare_signature(&p1_copy, &invisible(), &mut out),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(out.is_empty());

        // Catalog already has /Perms /DocMDP even with no AcroForm signature fields.
        let mut base = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).unwrap();
        let dummy = base.doc.new_object_from_str("<< /Type /Sig >>").unwrap();
        let dummy = base.doc.add_object(&dummy).unwrap();
        let mut perms = base.doc.new_dict().unwrap();
        perms.dict_put("DocMDP", dummy).unwrap();
        base.doc
            .catalog()
            .unwrap()
            .dict_put("Perms", perms)
            .unwrap();
        let mut orphan_docmdp = Vec::new();
        base.save(&mut orphan_docmdp).unwrap();
        assert!(matches!(
            prepare_signature(&orphan_docmdp, &certify_p2, &mut out),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(out.is_empty());
    }

    #[test]
    fn a_docmdp_entry_that_refers_to_nothing_is_none() {
        let base = [
            "<< /Type /Catalog /Pages 2 0 R /Perms << /DocMDP ENTRY >> >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
            "null".to_owned(),
            "<< /Type /Sig >>".to_owned(),
        ];
        let mut certify = invisible();
        certify.certify = Some(Certification::FillForms);
        for (entry, certified) in [
            ("99 0 R", false),
            ("4 0 R", false),
            ("null", false),
            ("5 0 R", true),
            ("<< /Type /Sig >>", true),
        ] {
            let mut objects = base.to_vec();
            objects[0] = objects[0].replace("ENTRY", entry);
            let original = build_minimal_pdf(&objects);
            let document = PdfDocument::from_bytes(&original).unwrap();
            assert_eq!(document.has_doc_mdp().unwrap(), certified, "{entry}");
            let mut out = Vec::new();
            let prepared = prepare_signature(&original, &certify, &mut out);
            if certified {
                assert!(
                    matches!(prepared, Err(EngineError::NotAllowed(_))),
                    "{entry}"
                );
                assert!(out.is_empty());
                continue;
            }
            prepared.unwrap();
            let report = PdfDocument::from_bytes(&out)
                .unwrap()
                .signature_fields()
                .unwrap();
            assert!(report.has_doc_mdp, "{entry}");
            assert_eq!(report.fields[0].certification, Some(2), "{entry}");
        }
    }

    /// A page with an empty signature field (object 4) before `others` in the form's `/Fields`,
    /// and a signed one as object 5.
    fn form_with_a_signed_field(others: &str, more: &[String]) -> Vec<u8> {
        let mut objects = vec![
            format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R {others}] >> >>"),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R] >>".to_owned(),
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Empty) /Rect [72 72 200 120] >>"
                .to_owned(),
            "<< /FT /Sig /T (Signed) /V << /Type /Sig /SubFilter /adbe.pkcs7.detached \
             /ByteRange [0 1 2 3] /Contents <00> >> >>"
                .to_owned(),
        ];
        objects.extend(more.iter().cloned());
        build_minimal_pdf(&objects)
    }

    #[test]
    fn a_form_with_fields_that_are_not_looked_at_is_said_so_and_never_certified() {
        let text_fields = |count: usize| "<< /FT /Tx /T (t) >> ".repeat(count) + "5 0 R";
        let one_parent = |count: usize| {
            form_with_a_signed_field(
                "6 0 R",
                &[format!("<< /T (p) /Kids [{}] >>", text_fields(count))],
            )
        };
        // A signed field under `depth` parents of its own.
        let nested = |depth: usize| {
            let parents: Vec<String> = (0..depth)
                .map(|index| {
                    let kid = if index + 1 == depth { 5 } else { index + 7 };
                    format!("<< /T (p) /Kids [{kid} 0 R] >>")
                })
                .collect();
            form_with_a_signed_field("6 0 R", &parents)
        };
        for (what, original, all_seen) in [
            // The empty field, the text fields and the signed one.
            (
                "10000 fields",
                form_with_a_signed_field(&text_fields(9_998), &[]),
                true,
            ),
            (
                "10001 fields",
                form_with_a_signed_field(&text_fields(9_999), &[]),
                false,
            ),
            // The same under one parent, which is a field looked at too.
            ("9998 kids", one_parent(9_997), true),
            ("9999 kids", one_parent(9_998), false),
            ("64 deep", nested(64), true),
            ("65 deep", nested(65), false),
        ] {
            let document = PdfDocument::from_bytes(&original).unwrap();
            let report = document.signature_fields().unwrap();
            assert_eq!(report.truncated, !all_seen, "{what}");
            assert_eq!(report.fields.len(), usize::from(all_seen), "{what}");
            // The signature that is there makes it impossible, seen or not.
            for mut signature in [invisible(), existing_field(4)] {
                signature.certify = Some(Certification::FillForms);
                let mut out = Vec::new();
                assert!(
                    matches!(
                        prepare_signature(&original, &signature, &mut out),
                        Err(EngineError::NotAllowed(_))
                    ),
                    "{what}"
                );
                assert!(out.is_empty(), "{what}");
            }
        }
    }

    fn existing_field(field: u32) -> NewSignature {
        NewSignature {
            target: SignatureTarget::ExistingField(ExistingFieldSignature {
                field,
                lines: vec![
                    "數位簽署：王小明 Test Signer".to_owned(),
                    "日期：2026-10-22 09:05 UTC+08:00".to_owned(),
                    "原因：同意本文件".to_owned(),
                ],
                picture: None,
            }),
            ..invisible()
        }
    }

    fn build_minimal_pdf(objects: &[String]) -> Vec<u8> {
        let mut out = Vec::from(&b"%PDF-1.7\n"[..]);
        let mut offsets = Vec::with_capacity(objects.len());
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn empty_signature_fields_lists_and_classifies_corpus_samples() {
        use ipc_contract::types::SignatureFieldProblem;

        let doc = PdfDocument::from_bytes(&corpus("benign/signature-field-unsigned.pdf")).unwrap();
        let fields = doc.empty_signature_fields().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "ApplicantSig");
        assert_eq!(fields[0].page_index, 0);
        assert!(fields[0].visible);
        assert_eq!(fields[0].problem, None);

        let doc =
            PdfDocument::from_bytes(&corpus("benign/signature-fields-two-pages.pdf")).unwrap();
        let fields = doc.empty_signature_fields().unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(
            (fields[0].name.as_str(), fields[0].page_index),
            ("Page1Sig", 0)
        );
        assert_eq!(
            (fields[1].name.as_str(), fields[1].page_index),
            ("Page2Sig", 1)
        );

        let doc = PdfDocument::from_bytes(&corpus("benign/signature-field-hidden.pdf")).unwrap();
        let fields = doc.empty_signature_fields().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "HiddenSig");
        assert!(!fields[0].visible);
        assert_eq!(fields[0].problem, None);

        let doc = PdfDocument::from_bytes(&corpus("benign/signature-field-locked.pdf")).unwrap();
        let fields = doc.empty_signature_fields().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "LockedSig");
        assert_eq!(fields[0].problem, Some(SignatureFieldProblem::FieldLock));

        let doc =
            PdfDocument::from_bytes(&corpus("benign/signature-field-seed-value.pdf")).unwrap();
        let fields = doc.empty_signature_fields().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "SeedValueSig");
        assert_eq!(fields[0].problem, Some(SignatureFieldProblem::SeedValue));

        let doc = PdfDocument::from_bytes(&corpus(
            "benign/signature-fields-one-signed-one-unsigned.pdf",
        ))
        .unwrap();
        let fields = doc.empty_signature_fields().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "Countersignature");
        assert!(fields[0].visible);
        assert_eq!(fields[0].problem, None);

        // Non-signature form fields are not listed.
        let doc = PdfDocument::from_bytes(&corpus("benign/form-fields.pdf")).unwrap();
        assert!(doc.empty_signature_fields().unwrap().is_empty());
    }

    #[test]
    fn empty_signature_fields_orders_top_to_bottom_cleans_names_and_handles_edge_cases() {
        use ipc_contract::types::SignatureFieldProblem;

        // Object 1: Catalog, 2: Pages, 3: Page 1, 4: empty stream,
        // 5: BottomSig (y 100..150, listed first in /Fields),
        // 6: Parent group with /T (Sec1), 7: child TopSig with control/bidi chars (y 600..660),
        // 8: ZeroAreaSig (Rect 10 10 10 10 -> invisible),
        // 9: MultiWidget parent, 10 & 11: two widgets on page 1,
        // 12: OrphanSig (not in page /Annots -> omitted),
        // 13: NonSig text field (omitted).
        let pdf = build_minimal_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R 8 0 R 9 0 R 12 0 R 13 0 R] >> >>"
                .to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [5 0 R 7 0 R 8 0 R 10 0 R 11 0 R 13 0 R] >>"
                .to_owned(),
            "<< /Length 0 >>\nstream\n\nendstream".to_owned(),
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (BottomSig) /Rect [72 100 280 150] /F 4 /P 3 0 R >>"
                .to_owned(),
            "<< /FT /Sig /T (Sec1) /Kids [7 0 R] >>".to_owned(),
            "<< /Type /Annot /Subtype /Widget /T (Top\\nSig) /Parent 6 0 R /Rect [72 600 280 660] /F 4 /P 3 0 R >>"
                .to_owned(),
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (ZeroAreaSig) /Rect [10 10 10 10] /F 4 /P 3 0 R >>"
                .to_owned(),
            "<< /FT /Sig /T (MultiSig) /Kids [10 0 R 11 0 R] >>".to_owned(),
            "<< /Type /Annot /Subtype /Widget /Parent 9 0 R /Rect [72 300 280 350] /F 4 /P 3 0 R >>"
                .to_owned(),
            "<< /Type /Annot /Subtype /Widget /Parent 9 0 R /Rect [300 300 500 350] /F 4 /P 3 0 R >>"
                .to_owned(),
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (OrphanSig) /Rect [72 200 280 250] /F 4 /P 3 0 R >>"
                .to_owned(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (TextField) /Rect [72 400 280 430] /F 4 /P 3 0 R >>"
                .to_owned(),
        ]);

        let doc = PdfDocument::from_bytes(&pdf).unwrap();
        let fields = doc.empty_signature_fields().unwrap();
        let summary: Vec<(&str, bool, Option<SignatureFieldProblem>)> = fields
            .iter()
            .map(|f| (f.name.as_str(), f.visible, f.problem))
            .collect();
        // Ordered top-to-bottom on page 0 (PDF y=660 -> top, y=350 -> middle, y=150 -> lower, y=10 -> bottom).
        assert_eq!(
            summary,
            vec![
                ("Sec1.Top Sig", true, None),
                (
                    "MultiSig",
                    true,
                    Some(SignatureFieldProblem::MultipleWidgets)
                ),
                ("BottomSig", true, None),
                ("ZeroAreaSig", false, None),
            ]
        );
    }

    #[test]
    fn signing_an_existing_field_preserves_bytes_field_count_name_and_flags() {
        let original = corpus("benign/signature-field-unsigned.pdf");
        let before_doc = PdfDocument::from_bytes(&original).unwrap();
        let [empty] = &before_doc.empty_signature_fields().unwrap()[..] else {
            panic!("expected one empty field");
        };
        let field_num = empty.field;

        let (copy, prepared) = prepare(&original, &existing_field(field_num));
        assert!(copy.starts_with(&original), "original bytes unchanged");
        assert_eq!(
            byte_range(&copy),
            [
                0,
                prepared.contents_start,
                prepared.contents_end,
                copy.len() as u64 - prepared.contents_end,
            ]
        );

        let after_doc = PdfDocument::from_bytes(&copy).unwrap();
        assert!(after_doc.empty_signature_fields().unwrap().is_empty());
        let sigs = after_doc.signature_fields().unwrap().fields;
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].name.as_deref(), Some("ApplicantSig"));
        assert!(
            !copy
                .windows(b"Signature1".len())
                .any(|w| w == b"Signature1")
        );

        // Field count unchanged, SigFlags == 3, original /F == 4 preserved.
        let acro = after_doc
            .doc
            .catalog()
            .unwrap()
            .get_dict("AcroForm")
            .unwrap()
            .unwrap();
        assert_eq!(acro.get_dict("Fields").unwrap().unwrap().len().unwrap(), 1);
        assert_eq!(
            acro.get_dict("SigFlags")
                .unwrap()
                .unwrap()
                .as_int()
                .unwrap()
                & 3,
            3
        );
        let field_obj = acro
            .get_dict("Fields")
            .unwrap()
            .unwrap()
            .get_array(0)
            .unwrap()
            .unwrap();
        assert_eq!(
            field_obj.get_dict("F").unwrap().unwrap().as_int().unwrap(),
            4
        );

        // Visible appearance drawn inside widget's rect.
        let before_img = before_doc.render(0, 1.0, 0).unwrap();
        let after_img = after_doc.render(0, 1.0, 0).unwrap();
        let (x0, y0, x1, y1) = drawn(&before_img, &after_img);
        // Widget rect is PDF [72, 100, 320, 172] on Letter (height 792) -> display y 620..692, x 72..320.
        assert!(x0 >= 70 && x1 <= 322, "x {x0}..{x1}");
        assert!(y0 >= 618 && y1 <= 694, "y {y0}..{y1}");
    }

    #[test]
    fn signing_a_hidden_existing_field_draws_no_appearance() {
        let original = corpus("benign/signature-field-hidden.pdf");
        let before_doc = PdfDocument::from_bytes(&original).unwrap();
        let field_num = before_doc.empty_signature_fields().unwrap()[0].field;

        let mut sig = existing_field(field_num);
        *visible_picture_mut(&mut sig) = Some(two_tone_png());
        let (copy, _) = prepare(&original, &sig);
        assert!(copy.starts_with(&original));

        let after_doc = PdfDocument::from_bytes(&copy).unwrap();
        assert!(after_doc.empty_signature_fields().unwrap().is_empty());
        let sigs = after_doc.signature_fields().unwrap().fields;
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].name.as_deref(), Some("HiddenSig"));
        let acro = after_doc
            .doc
            .catalog()
            .unwrap()
            .get_dict("AcroForm")
            .unwrap()
            .unwrap();
        let field_obj = acro
            .get_dict("Fields")
            .unwrap()
            .unwrap()
            .get_array(0)
            .unwrap()
            .unwrap();
        assert!(field_obj.get_dict("AP").unwrap().is_none());
        assert_eq!(
            field_obj.get_dict("F").unwrap().unwrap().as_int().unwrap(),
            2
        );

        let before_img = before_doc.render(0, 1.0, 0).unwrap();
        let after_img = after_doc.render(0, 1.0, 0).unwrap();
        assert_eq!(before_img.rgba, after_img.rgba);
    }

    /// A page with one empty signature field of `width` × `height` points.
    fn field_of(width: f32, height: f32) -> Vec<u8> {
        build_minimal_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] >> >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [5 0 R] >>"
                .to_owned(),
            "<< /Length 0 >>\nstream\n\nendstream".to_owned(),
            format!(
                "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sig) /Rect [50 100 {} {}] /F 4 /P 3 0 R >>",
                50.0 + width,
                100.0 + height
            ),
        ])
    }

    /// The lines in the signed field of `field_of`: how large the letters are, in points, and where
    /// each line is in the field, from its bottom left corner.
    fn lines_in(signed: &[u8]) -> Vec<(f32, mupdf::Rect)> {
        let document = PdfDocument::from_bytes(signed).unwrap();
        let Some(look) = first_field(&document).get_dict("AP").unwrap() else {
            return Vec::new();
        };
        let form = look.get_dict("N").unwrap().unwrap();
        let forms = form.get_dict("Resources").unwrap().unwrap();
        let forms = forms.get_dict("XObject").unwrap().unwrap();
        let content = String::from_utf8(form.read_stream().unwrap()).unwrap();
        let numbers = |line: &str| -> Vec<f32> {
            line.split_whitespace()
                .filter_map(|word| word.parse().ok())
                .collect()
        };
        // "q scale 0 0 scale x y cm", for the whole and for each line.
        let whole = numbers(content.lines().next().unwrap())[0];
        content
            .lines()
            .filter_map(|line| Some((line, line.split_once(" cm /L")?.1)))
            .map(|(line, rest)| {
                let [scale, _, _, _, x, y] = numbers(line)[..] else {
                    panic!("{line}");
                };
                let name = format!("L{}", rest.split_whitespace().next().unwrap());
                let size = forms.get_dict(name.as_str()).unwrap().unwrap();
                let size = size.get_dict("BBox").unwrap().unwrap();
                let side = |at| size.get_array(at).unwrap().unwrap().as_float().unwrap() * scale;
                let place = mupdf::Rect {
                    x0: x * whole,
                    y0: y * whole,
                    x1: (x + side(2)) * whole,
                    y1: (y + side(3)) * whole,
                };
                (TEXT_SIZE_PT * scale * whole, place)
            })
            .collect()
    }

    #[test]
    fn the_words_in_a_flat_field_are_side_by_side_and_can_be_read() {
        let least = |width: f32, height: f32| {
            let original = field_of(width, height);
            let (copy, _) = prepare(&original, &existing_field(5));
            let lines = lines_in(&copy);
            assert_eq!(lines.len(), 3, "{width} x {height}");
            for (n, (_, line)) in lines.iter().enumerate() {
                let inside =
                    line.x0 >= 0.0 && line.y0 >= 0.0 && line.x1 <= width && line.y1 <= height;
                assert!(inside, "{line:?} in {width} x {height}");
                for (_, other) in &lines[n + 1..] {
                    let apart = other.x0 >= line.x1 || other.y1 <= line.y0 + 0.01;
                    assert!(apart, "{line:?} {other:?} in {width} x {height}");
                }
            }
            // It is drawn, over the width of the field.
            let render = |bytes: &[u8]| {
                let document = PdfDocument::from_bytes(bytes).unwrap();
                document.render(0, 1.0, 0).unwrap()
            };
            let (x0, _, x1, _) = drawn(&render(&original), &render(&copy));
            assert!(x0 <= 52 && x1 as f32 >= 48.0 + width, "{x0} {x1}");
            lines
                .iter()
                .map(|(size, _)| *size)
                .fold(f32::INFINITY, f32::min)
        };
        // As large as the box in a corner.
        let usual = least(BOX_WIDTH_PT, BOX_HEIGHT_PT);
        assert!(usual > 8.0, "{usual}");
        // One row, whose letters were 2.5 points.
        assert!(least(510.0, 15.0) > 6.0);
        // Two rows.
        assert!(least(300.0, 30.0) > 6.5);
        // Larger in a larger field, as before.
        let doubled = least(2.0 * BOX_WIDTH_PT, 2.0 * BOX_HEIGHT_PT);
        assert!((doubled / usual - 2.0).abs() < 0.01, "{doubled} {usual}");
    }

    #[test]
    fn a_flat_field_has_its_picture_left_of_the_words() {
        let original = field_of(510.0, 20.0);
        let mut signature = existing_field(5);
        *visible_picture_mut(&mut signature) = Some(two_tone_png());
        let (copy, _) = prepare(&original, &signature);
        let document = PdfDocument::from_bytes(&copy).unwrap();
        let page = document.render(0, 1.0, 0).unwrap();
        let red = page.rgba.as_chunks::<4>().0.iter().enumerate();
        let red = red
            .filter(|(_, [r, g, b, _])| *r > g.saturating_add(50) && *r > b.saturating_add(50))
            .map(|(index, _)| index % page.width as usize)
            .max()
            .expect("the picture is drawn");
        for (size, line) in lines_in(&copy) {
            assert!(size > 6.0, "{size}");
            assert!(50.0 + line.x0 > red as f32, "{line:?} {red}");
        }
    }

    #[test]
    fn a_field_too_small_for_letters_is_not_visible_and_has_no_appearance() {
        for (width, height, visible) in [
            (0.01, 0.01, false),
            (510.0, 7.9, false),
            (7.9, 200.0, false),
            (510.0, 8.1, true),
            (60.0, 20.0, true),
        ] {
            let original = field_of(width, height);
            let before = PdfDocument::from_bytes(&original).unwrap();
            let fields = before.empty_signature_fields().unwrap();
            assert_eq!(fields[0].visible, visible, "{width} x {height}");
            assert_eq!(fields[0].problem, None);
            let (copy, _) = prepare(&original, &existing_field(5));
            let lines = lines_in(&copy);
            assert_eq!(!lines.is_empty(), visible, "{width} x {height}");
        }
    }

    #[test]
    fn signing_an_existing_field_on_a_rotated_page_draws_upright_appearance() {
        // Page with /Rotate 90, MediaBox [0 0 612 792] -> displayed 792 wide x 612 tall.
        // PDF rect [100 100 172 352] has PDF width 72, height 252 -> displayed width 252, height 72 (landscape).
        let original = build_minimal_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] >> >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate 90 /Contents 4 0 R /Annots [5 0 R] >>"
                .to_owned(),
            "<< /Length 0 >>\nstream\n\nendstream".to_owned(),
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (RotatedSig) /Rect [100 100 172 352] /F 4 /P 3 0 R >>"
                .to_owned(),
        ]);
        let before_doc = PdfDocument::from_bytes(&original).unwrap();
        let field_num = before_doc.empty_signature_fields().unwrap()[0].field;

        let mut sig = existing_field(field_num);
        *visible_picture_mut(&mut sig) = Some(two_tone_png());
        let (copy, _) = prepare(&original, &sig);
        assert!(copy.starts_with(&original));

        let after_doc = PdfDocument::from_bytes(&copy).unwrap();
        let before_img = before_doc.render(0, 1.0, 0).unwrap();
        let after_img = after_doc.render(0, 1.0, 0).unwrap();
        let width = after_img.width as usize;

        let mut red_ys = Vec::new();
        let mut blue_ys = Vec::new();
        let mut changed = Vec::new();
        for (index, (old, new)) in before_img
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after_img.rgba.as_chunks::<4>().0)
            .enumerate()
        {
            if old != new {
                let x = index % width;
                let y = index / width;
                changed.push((x, y));
                let [r, g, b, _] = *new;
                if r > g.saturating_add(50) && r > b.saturating_add(50) {
                    red_ys.push(y);
                } else if b > r.saturating_add(50) && b > g.saturating_add(50) {
                    blue_ys.push(y);
                }
            }
        }
        assert!(!red_ys.is_empty() && !blue_ys.is_empty());
        // Upright: red top above blue bottom.
        assert!(red_ys.iter().max().unwrap() < blue_ys.iter().min().unwrap());
        let x0 = changed.iter().map(|p| p.0).min().unwrap();
        let x1 = changed.iter().map(|p| p.0).max().unwrap();
        let y0 = changed.iter().map(|p| p.1).min().unwrap();
        let y1 = changed.iter().map(|p| p.1).max().unwrap();
        assert!(
            x1 - x0 > 2 * (y1 - y0),
            "drawn landscape upright: {x0}..{x1} x {y0}..{y1}"
        );
    }

    #[test]
    fn signing_an_existing_field_refuses_bad_number_signed_locked_seed_or_multi_and_writes_nothing()
    {
        let empty = corpus("benign/signature-field-unsigned.pdf");
        for bad_num in [0, 1, 99999] {
            let mut out = Vec::new();
            assert!(prepare_signature(&empty, &existing_field(bad_num), &mut out).is_err());
            assert!(out.is_empty());
        }

        // Locked and seed-value fields are refused even when passed their real object numbers.
        for name in [
            "benign/signature-field-locked.pdf",
            "benign/signature-field-seed-value.pdf",
        ] {
            let bytes = corpus(name);
            let doc = PdfDocument::from_bytes(&bytes).unwrap();
            let num = doc.empty_signature_fields().unwrap()[0].field;
            let mut out = Vec::new();
            assert!(
                prepare_signature(&bytes, &existing_field(num), &mut out).is_err(),
                "{name}"
            );
            assert!(out.is_empty(), "{name}");
        }

        // Already-signed field object number is refused.
        let one_signed = corpus("benign/signature-fields-one-signed-one-unsigned.pdf");
        let doc = PdfDocument::from_bytes(&one_signed).unwrap();
        let acro = doc
            .doc
            .catalog()
            .unwrap()
            .get_dict("AcroForm")
            .unwrap()
            .unwrap();
        let signed_field_num = acro
            .get_dict("Fields")
            .unwrap()
            .unwrap()
            .get_array(0)
            .unwrap()
            .unwrap()
            .as_indirect()
            .unwrap() as u32;
        let mut out = Vec::new();
        assert!(
            prepare_signature(&one_signed, &existing_field(signed_field_num), &mut out).is_err()
        );
        assert!(out.is_empty());
    }

    /// The number of the object a dictionary entry of the Catalog's `/Perms` refers to.
    fn perms_entry(document: &PdfDocument, key: &str) -> Option<i32> {
        document
            .doc
            .catalog()
            .unwrap()
            .get_dict("Perms")
            .unwrap()
            .and_then(|perms| perms.get_dict(key).unwrap())
            .map(|entry| entry.as_indirect().unwrap())
    }

    /// The first field at the top of the document's form.
    fn first_field(document: &PdfDocument) -> PdfObject {
        document
            .doc
            .catalog()
            .unwrap()
            .get_dict("AcroForm")
            .unwrap()
            .unwrap()
            .get_dict("Fields")
            .unwrap()
            .unwrap()
            .get_array(0)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn certifying_into_an_existing_field_points_perms_at_that_fields_signature() {
        for (sample, name, visible) in [
            ("benign/signature-field-unsigned.pdf", "ApplicantSig", true),
            ("benign/signature-field-hidden.pdf", "HiddenSig", false),
        ] {
            let original = corpus(sample);
            let before = PdfDocument::from_bytes(&original).unwrap();
            let number = before.empty_signature_fields().unwrap()[0].field;
            for (level, expected_p) in [
                (Certification::NoChanges, 1),
                (Certification::FillForms, 2),
                (Certification::FillFormsAndAnnotate, 3),
            ] {
                let mut signature = existing_field(number);
                signature.certify = Some(level);
                let (copy, prepared) = prepare(&original, &signature);
                assert!(copy.starts_with(&original), "{sample} {level:?}");
                assert_eq!(
                    byte_range(&copy),
                    [
                        0,
                        prepared.contents_start,
                        prepared.contents_end,
                        copy.len() as u64 - prepared.contents_end,
                    ]
                );

                let signed = PdfDocument::from_bytes(&copy).unwrap();
                let report = signed.signature_fields().unwrap();
                assert!(report.has_doc_mdp, "{sample} {level:?}");
                let [only] = &report.fields[..] else {
                    panic!("{sample} {level:?}: one signature, no field of its own")
                };
                assert_eq!(only.name.as_deref(), Some(name));
                assert_eq!(only.certification, Some(expected_p));
                assert!(signed.empty_signature_fields().unwrap().is_empty());

                let field = first_field(&signed);
                assert_eq!(field.as_indirect().unwrap() as u32, number);
                let value = field.get_dict("V").unwrap().unwrap().as_indirect().unwrap();
                assert_eq!(perms_entry(&signed, "DocMDP"), Some(value));
                assert_eq!(field.get_dict("AP").unwrap().is_some(), visible);
            }
        }
    }

    #[test]
    fn certifying_into_an_existing_field_keeps_other_perms_entries() {
        for indirect in [false, true] {
            let mut base =
                PdfDocument::from_bytes(&corpus("benign/signature-field-unsigned.pdf")).unwrap();
            let other = base.doc.new_object_from_str("<< /Type /Sig >>").unwrap();
            let other = base.doc.add_object(&other).unwrap();
            let mut perms = base.doc.new_dict().unwrap();
            perms.dict_put("UR3", other).unwrap();
            let perms = if indirect {
                base.doc.add_object(&perms).unwrap()
            } else {
                perms
            };
            base.doc
                .catalog()
                .unwrap()
                .dict_put("Perms", perms)
                .unwrap();
            let mut original = Vec::new();
            base.save(&mut original).unwrap();

            let opened = PdfDocument::from_bytes(&original).unwrap();
            let other = perms_entry(&opened, "UR3");
            assert!(other.is_some());
            let number = opened.empty_signature_fields().unwrap()[0].field;
            let mut signature = existing_field(number);
            signature.certify = Some(Certification::FillForms);
            let (copy, _) = prepare(&original, &signature);

            let signed = PdfDocument::from_bytes(&copy).unwrap();
            assert_eq!(perms_entry(&signed, "UR3"), other, "indirect: {indirect}");
            let value = first_field(&signed).get_dict("V").unwrap().unwrap();
            assert_eq!(
                perms_entry(&signed, "DocMDP"),
                Some(value.as_indirect().unwrap()),
                "indirect: {indirect}"
            );
        }
    }

    #[test]
    fn only_a_first_signature_certifies_an_existing_field_and_later_ones_sign_the_rest() {
        let mut out = Vec::new();

        // Another field is signed already: the empty one is signed, not certified.
        let one_signed = corpus("benign/signature-fields-one-signed-one-unsigned.pdf");
        let number = PdfDocument::from_bytes(&one_signed)
            .unwrap()
            .empty_signature_fields()
            .unwrap()[0]
            .field;
        let mut certify = existing_field(number);
        certify.certify = Some(Certification::FillForms);
        assert!(matches!(
            prepare_signature(&one_signed, &certify, &mut out),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(out.is_empty());
        prepare(&one_signed, &existing_field(number));

        let original = corpus("benign/signature-fields-two-pages.pdf");
        let fields = PdfDocument::from_bytes(&original)
            .unwrap()
            .empty_signature_fields()
            .unwrap();
        let [first, second] = &fields[..] else {
            panic!("two empty fields")
        };
        for (level, expected_p) in [
            (Certification::FillForms, 2),
            (Certification::FillFormsAndAnnotate, 3),
        ] {
            let mut certify = existing_field(first.field);
            certify.certify = Some(level);
            let (certified, _) = prepare(&original, &certify);
            let document = PdfDocument::from_bytes(&certified).unwrap();
            let left = document.empty_signature_fields().unwrap();
            assert_eq!(left.len(), 1);
            assert_eq!(left[0].field, second.field);
            let certifying = perms_entry(&document, "DocMDP");

            // The other field cannot certify the document again, but it can be signed.
            let mut again = existing_field(second.field);
            again.certify = Some(level);
            assert!(matches!(
                prepare_signature(&certified, &again, &mut out),
                Err(EngineError::NotAllowed(_))
            ));
            assert!(out.is_empty());
            let (countersigned, _) = prepare(&certified, &existing_field(second.field));
            assert!(countersigned.starts_with(&certified));
            let document = PdfDocument::from_bytes(&countersigned).unwrap();
            assert_eq!(perms_entry(&document, "DocMDP"), certifying);
            let report = document.signature_fields().unwrap();
            let said: Vec<_> = report
                .fields
                .iter()
                .map(|field| (field.name.as_deref(), field.certification))
                .collect();
            assert_eq!(
                said,
                [
                    (Some("Page1Sig"), Some(expected_p)),
                    (Some("Page2Sig"), None)
                ]
            );
        }

        // Certified to allow no change: the other field stays empty.
        let mut certify = existing_field(first.field);
        certify.certify = Some(Certification::NoChanges);
        let (certified, _) = prepare(&original, &certify);
        assert!(matches!(
            prepare_signature(&certified, &existing_field(second.field), &mut out),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(out.is_empty());
    }
}
