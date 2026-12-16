//! Scanned page decoding, metadata stripping, thumbnail rendering, and PDF assembly
//! (B7-07, #689, ADR 0031).
//!
//! Scanner drivers are untrusted input sources: raw image bytes (JPEG, TIFF, BMP, or PNG) are
//! decoded exclusively in this sandboxed worker, never in the main process or WebView.
//! - JPEG images are cleaned via [`crate::jpeg::clean`] (stripping EXIF, XMP, IPTC, comments,
//!   JFIF thumbnails, and trailing bytes while preserving color segments and orientation) and
//!   embedded without re-encoding.
//! - Other raster formats (TIFF, BMP, PNG) are decoded to raw pixels and rebuilt via
//!   `Image::from_pixmap` so no tags or text chunks survive, and Flate-compressed when written.
//! - Pixel bounds use `MAX_PIXELS` (64 MP, allowing A4 at 600 dpi ≈ 34.8 MP), never
//!   `MAX_RASTER_PIXELS` (16.78 MP).
//! - Output PDFs carry no `/Info` dictionary and no `/Producer`.

use std::borrow::Cow;
use std::io::Write;

use ipc_contract::limits::{
    MAX_DOCUMENT_BYTES, MAX_SCAN_DPI, MAX_SCAN_PAGE_BYTES, MAX_SCAN_PAGES,
    MAX_SCAN_THUMBNAIL_PNG_BYTES, MAX_SCAN_THUMBNAIL_SIDE_PX, MAX_SOURCE_BYTES, MIN_SCAN_DPI,
};
use ipc_contract::types::Rotation;
use mupdf::pdf::{
    InsertImageOptions, InsertPdfOptions, PageImageSource, PdfDocument as MuPdfDocument,
    PdfWriteOptions,
};
use mupdf::{Colorspace, Document, Image, ImageFormat, Matrix, Rect, Size};

use super::{Created, EngineError, write_at_most, write_limited};
use crate::jpeg;

/// Same 64-megapixel ceiling as `create.rs` (A4 at 600 dpi is ~34.8 MP, well within 64 MP).
const MAX_PIXELS: u64 = 64_000_000;
/// Maximum width or height of a scanned image in pixels.
const MAX_SIDE: u32 = 65_535;
/// Page sizing clamps matching `create.rs` (A3 = 1190 pt covers A4, Letter, Legal, A3).
const LONGEST_SIDE_PT: f32 = 1190.0;
const SHORTEST_LONGEST_SIDE_PT: f32 = 144.0;
const DEFAULT_DPI: f32 = 96.0;

/// One decoded, metadata-stripped scanned page ready to be kept until final PDF assembly.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedScanPage {
    /// Clean, compressed single-page PDF bytes (<= `MAX_SCAN_PAGE_BYTES`).
    pub pdf_bytes: Vec<u8>,
    /// Displayed page width in PDF points (after any EXIF orientation turn).
    pub width_pt: f32,
    /// Displayed page height in PDF points (after any EXIF orientation turn).
    pub height_pt: f32,
    /// Worker-rendered opaque PNG thumbnail (<= `MAX_SCAN_THUMBNAIL_PNG_BYTES`).
    pub thumbnail_png: Vec<u8>,
    pub thumbnail_width: u32,
    pub thumbnail_height: u32,
}

/// Decodes one scanned image `bytes` into a clean single-page PDF and a PNG thumbnail.
///
/// When `dpi` is `Some((x, y))`, those scanner-reported resolutions (in `MIN_SCAN_DPI..=MAX_SCAN_DPI`)
/// size the page; otherwise the image header's own resolution is used (falling back to 96 dpi).
pub fn build_scan_page(
    bytes: &[u8],
    dpi: Option<(u32, u32)>,
) -> Result<PreparedScanPage, EngineError> {
    if bytes.is_empty() {
        return Err(EngineError::InvalidSource("empty scanned image"));
    }
    if bytes.len() > MAX_SCAN_PAGE_BYTES {
        return Err(EngineError::PictureTooLarge);
    }
    if let Some((x, y)) = dpi
        && (!(MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&x)
            || !(MIN_SCAN_DPI..=MAX_SCAN_DPI).contains(&y))
    {
        return Err(EngineError::InvalidEdit("scan dpi out of range"));
    }

    let (data, orientation): (Cow<[u8]>, u8) = match jpeg::clean(bytes) {
        Some(cleaned) => (Cow::Owned(cleaned.bytes), cleaned.orientation),
        None => (Cow::Borrowed(bytes), 1),
    };
    if let Some((w, h)) = header_dimensions(&data) {
        check_dimensions(w, h)?;
    }
    let is_jpeg = matches!(data, Cow::Owned(_));
    let invalid = |_| EngineError::InvalidSource("not a picture MuPDF reads");
    let picture = Image::from_bytes(&data).map_err(invalid)?;
    let (width, height) = (picture.width(), picture.height());
    check_dimensions(width, height)?;

    let (x_dpi, y_dpi) = match dpi {
        Some((x, y)) => (x as f32, y as f32),
        None => {
            let (ix, iy) = picture.resolution();
            let valid = |v: i32| {
                if (1..=10_000).contains(&v) {
                    v as f32
                } else {
                    DEFAULT_DPI
                }
            };
            (valid(ix), valid(iy))
        }
    };

    // Non-JPEG images are decoded to raw pixels so no TIFF tags, BMP headers, or PNG chunks
    // survive into the PDF; MuPDF Flate-compresses them when writing.
    let picture = if is_jpeg {
        picture
    } else {
        let pixmap = picture.to_pixmap().map_err(invalid)?;
        Image::from_pixmap(&pixmap).map_err(invalid)?
    };

    let (mut page_width, mut page_height) =
        (width as f32 * 72.0 / x_dpi, height as f32 * 72.0 / y_dpi);
    let (mut turned_width, mut turned_height) = if matches!(orientation, 5..=8) {
        (page_height, page_width)
    } else {
        (page_width, page_height)
    };
    let longest = turned_width.max(turned_height);
    let scale = if longest > LONGEST_SIDE_PT {
        LONGEST_SIDE_PT / longest
    } else if longest < SHORTEST_LONGEST_SIDE_PT {
        SHORTEST_LONGEST_SIDE_PT / longest
    } else {
        1.0
    };
    page_width *= scale;
    page_height *= scale;
    turned_width *= scale;
    turned_height *= scale;

    let rotation = match orientation {
        3 | 4 => 180,
        5 | 6 => 90,
        7 | 8 => 270,
        _ => 0,
    };

    let mut pdf = MuPdfDocument::new();
    let mut page = pdf.new_page(Size {
        width: page_width,
        height: page_height,
    })?;
    page.insert_image(
        &mut pdf,
        Rect {
            x0: 0.0,
            y0: 0.0,
            x1: page_width,
            y1: page_height,
        },
        PageImageSource::Image(&picture),
        InsertImageOptions::default(),
    )?;
    if rotation != 0 {
        page.set_rotation(rotation)?;
    }
    strip_info(&pdf)?;

    let mut options = PdfWriteOptions::default();
    options.set_garbage(true);
    options.set_compress(true);
    options.set_compress_images(true);
    let mut pdf_bytes = Vec::new();
    let written = write_limited(&pdf, &mut pdf_bytes, options)?;
    if written as usize > MAX_SCAN_PAGE_BYTES || pdf_bytes.len() > MAX_SCAN_PAGE_BYTES {
        return Err(EngineError::PictureTooLarge);
    }

    let (thumbnail_png, thumbnail_width, thumbnail_height) =
        render_thumbnail(&pdf_bytes, turned_width, turned_height)?;

    Ok(PreparedScanPage {
        pdf_bytes,
        width_pt: turned_width,
        height_pt: turned_height,
        thumbnail_png,
        thumbnail_width,
        thumbnail_height,
    })
}

/// Renders page 0 of the clean single-page PDF into an opaque RGB PNG thumbnail fitting inside
/// `MAX_SCAN_THUMBNAIL_SIDE_PX` and `MAX_SCAN_THUMBNAIL_PNG_BYTES`.
fn render_thumbnail(
    pdf_bytes: &[u8],
    width_pt: f32,
    height_pt: f32,
) -> Result<(Vec<u8>, u32, u32), EngineError> {
    let doc = Document::from_bytes(pdf_bytes, ".pdf")?;
    let page = doc.load_page(0)?;
    let longest_pt = width_pt.max(height_pt).max(1.0);
    let mut scale = (MAX_SCAN_THUMBNAIL_SIDE_PX as f32 / longest_pt).clamp(0.01, 4.0);
    // Guard against rounding pushing a side over MAX_SCAN_THUMBNAIL_SIDE_PX.
    if (longest_pt * scale).ceil() as u32 > MAX_SCAN_THUMBNAIL_SIDE_PX {
        scale = (MAX_SCAN_THUMBNAIL_SIDE_PX as f32 - 0.5) / longest_pt;
    }
    let matrix = Matrix::new_scale(scale, scale);
    let mut pixmap = page.to_pixmap(&matrix, &Colorspace::device_rgb(), false, false)?;
    while pixmap.width().max(pixmap.height()) > MAX_SCAN_THUMBNAIL_SIDE_PX {
        pixmap.shrink(1)?;
    }
    loop {
        let mut png = Vec::new();
        pixmap.write_to(&mut png, ImageFormat::PNG)?;
        if png.len() <= MAX_SCAN_THUMBNAIL_PNG_BYTES {
            let w = pixmap.width();
            let h = pixmap.height();
            if w == 0 || h == 0 {
                return Err(EngineError::NoArea);
            }
            return Ok((png, w, h));
        }
        if pixmap.width().max(pixmap.height()) < 16 {
            return Err(EngineError::PictureTooLarge);
        }
        pixmap.shrink(1)?;
    }
}

/// Removes `/Info` from trailer and catalog so MuPDF leaves no metadata or `/Producer`.
fn strip_info(pdf: &MuPdfDocument) -> Result<(), EngineError> {
    let mut trailer = pdf.trailer()?;
    trailer.dict_delete("Info")?;
    let mut catalog = pdf.catalog()?;
    catalog.dict_delete("Info")?;
    Ok(())
}

/// Checks image pixel dimensions against `MAX_SIDE` and `MAX_PIXELS` (64 MP; never
/// `MAX_RASTER_PIXELS`).
fn check_dimensions(width: u32, height: u32) -> Result<(), EngineError> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(EngineError::PictureTooLarge);
    }
    Ok(())
}

/// Reads declared `(width, height)` from a PNG IHDR chunk or a BMP BITMAPINFOHEADER before MuPDF
/// touches the bytes, so dimension bombs are rejected immediately as `PictureTooLarge`.
fn header_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
        if dib_size >= 40 {
            let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
            let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
            return Some((w.unsigned_abs(), h.unsigned_abs()));
        }
    }
    None
}

/// Assembles clean single-page scanned PDFs into one final PDF document.
#[derive(Default)]
pub struct ScanPdfAssembler {
    pdf: Option<MuPdfDocument>,
    pages: u32,
}

impl ScanPdfAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a single-page PDF (`pdf_bytes`) with an additional clockwise `rotation`.
    pub fn append(&mut self, pdf_bytes: &[u8], rotation: Rotation) -> Result<u32, EngineError> {
        if self.pages as usize >= MAX_SCAN_PAGES {
            return Err(EngineError::TooManyPages);
        }
        if pdf_bytes.is_empty()
            || pdf_bytes.len() > MAX_SCAN_PAGE_BYTES
            || !pdf_bytes.starts_with(b"%PDF-")
        {
            return Err(EngineError::InvalidSource("invalid scanned page PDF"));
        }
        let one = MuPdfDocument::from_bytes(pdf_bytes)
            .map_err(|_| EngineError::InvalidSource("cannot read scanned page PDF"))?;
        if one.page_count()? != 1 {
            return Err(EngineError::InvalidSource(
                "scanned page PDF must have exactly one page",
            ));
        }
        if rotation != Rotation::None {
            let mut page = one.load_pdf_page(0)?;
            let existing = page.rotation()?;
            let combined = (existing + i32::from(rotation.degrees())).rem_euclid(360);
            page.set_rotation(combined)?;
        }
        match self.pdf.as_mut() {
            None => self.pdf = Some(one),
            Some(doc) => {
                doc.insert_pdf(&one, InsertPdfOptions::default())?;
            }
        }
        self.pages += 1;
        Ok(self.pages)
    }

    /// Writes the assembled PDF to `out` without `/Info` or `/Producer`.
    pub fn finish(self, out: &mut impl Write) -> Result<Created, EngineError> {
        self.finish_with_limit(out, MAX_DOCUMENT_BYTES)
    }

    /// Assembles the scanned pages into in-memory PDF bytes capped at `MAX_SOURCE_BYTES` (64 MiB),
    /// without `/Info` or `/Producer`, for insertion into an open document (B7-07, #689, ADR 0031).
    pub fn finish_source(self) -> Result<(Vec<u8>, u32), EngineError> {
        let mut bytes = Vec::new();
        let created = self.finish_with_limit(&mut bytes, MAX_SOURCE_BYTES as u64)?;
        Ok((bytes, created.pages))
    }

    fn finish_with_limit(self, out: &mut impl Write, limit: u64) -> Result<Created, EngineError> {
        let pdf = self
            .pdf
            .ok_or(EngineError::InvalidEdit("no scanned pages to write"))?;
        strip_info(&pdf)?;
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        options.set_compress(true);
        options.set_compress_images(true);
        options.set_compress_fonts(true);
        let bytes = write_at_most(&pdf, out, options, limit)?;
        Ok(Created {
            bytes,
            pages: self.pages,
        })
    }
}

#[cfg(test)]
mod tests {
    use ipc_contract::validate::stamp_png_size;

    use super::*;
    use crate::engine::PdfDocument as Engine;

    fn corpus(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn jpeg_with_exif_becomes_clean_single_page_pdf_and_thumbnail() {
        let jpeg = corpus("images/stamp-exif.jpg");
        assert!(contains(&jpeg, b"Canon EOS 5D Mark IV"));

        let prepared = build_scan_page(&jpeg, Some((300, 300))).expect("build scan page");
        assert!(prepared.pdf_bytes.starts_with(b"%PDF-"));
        assert!(!contains(&prepared.pdf_bytes, b"/Info"));
        assert!(!contains(&prepared.pdf_bytes, b"/Producer"));
        assert!(!contains(&prepared.pdf_bytes, b"Canon"));
        assert!(!contains(&prepared.pdf_bytes, b"Exif"));
        assert!(!contains(&prepared.thumbnail_png, b"Canon"));
        let (tw, th) = stamp_png_size(&prepared.thumbnail_png).expect("valid thumbnail png");
        assert_eq!(
            (tw, th),
            (prepared.thumbnail_width, prepared.thumbnail_height)
        );
        assert!(tw <= MAX_SCAN_THUMBNAIL_SIDE_PX && th <= MAX_SCAN_THUMBNAIL_SIDE_PX);

        // Assemble two pages with rotation on the second page.
        let mut assembler = ScanPdfAssembler::new();
        assert_eq!(
            assembler
                .append(&prepared.pdf_bytes, Rotation::None)
                .unwrap(),
            1
        );
        assert_eq!(
            assembler
                .append(&prepared.pdf_bytes, Rotation::Cw90)
                .unwrap(),
            2
        );
        let mut out = Vec::new();
        let created = assembler.finish(&mut out).expect("finish");
        assert_eq!(created.pages, 2);
        assert_eq!(created.bytes, out.len() as u64);
        assert!(!contains(&out, b"/Info"));
        assert!(!contains(&out, b"/Producer"));

        let reopened = Engine::from_bytes(&out).expect("reopen assembled PDF");
        assert_eq!(reopened.page_count().unwrap(), 2);
        let (w0, h0) = reopened.page_size(0).unwrap();
        let (w1, h1) = reopened.page_size(1).unwrap();
        assert!((w0 - h1).abs() < 1.0 && (h0 - w1).abs() < 1.0);
    }

    #[test]
    fn broken_empty_and_oversized_images_are_rejected() {
        assert!(build_scan_page(&[], None).is_err());
        assert!(build_scan_page(b"not an image", None).is_err());
        assert!(matches!(
            build_scan_page(&corpus("images/stamp-huge-dimensions.png"), None),
            Err(EngineError::PictureTooLarge)
        ));
        assert!(build_scan_page(&corpus("images/stamp-exif.jpg"), Some((10, 10))).is_err());
    }
}
