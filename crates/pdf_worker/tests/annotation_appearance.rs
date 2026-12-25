//! The appearances MuPDF draws for annotations that have none are limited in detail by a build-time
//! patch of our mupdf-rs fork (#928, docs/architecture/mupdf-binding.md). This notices when a later
//! MuPDF or fork comes without the patch.

mod common;

use pdf_worker::engine::PdfDocument;

/// How many separate dark lines cross the middle of a comb text field with this many cells.
fn lines_across_comb_field(cells: u32) -> usize {
    let pdf = common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 12 Tf 0 g) >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 100] /Annots [4 0 R] >>".into(),
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (comb) /Ff 16777216 /MaxLen {cells} \
             /Rect [50 40 250 60] /F 4 /DA (/Helv 12 Tf 0 g) /MK << /BC [0] >> /BS << /W 1 >> >>"
        ),
    ]);
    let doc = PdfDocument::from_bytes(&pdf).expect("open");
    let page = doc.render(0, 1.0, 0).expect("render");
    let (width, row) = (page.width as usize, page.height as usize / 2);
    let dark: Vec<bool> = page.rgba[row * width * 4..][..width * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| pixel[0] < 200)
        .collect();
    dark.windows(2).filter(|pair| !pair[0] && pair[1]).count()
}

#[test]
fn a_comb_field_draws_its_dividers_up_to_the_limit() {
    // The two sides of the border, and the dividers between the cells.
    assert_eq!(lines_across_comb_field(10), 2 + 9);
    // Above the limit only the border is left. Without the limit the dividers fill the field, and
    // there is one line instead of two.
    assert_eq!(lines_across_comb_field(5000), 2);
}
