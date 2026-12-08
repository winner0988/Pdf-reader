//! The fork's wrappers for showing and hiding layers (#442) and for leaving an annotation out of
//! the drawing (#445, ADR 0035), on the corpus's layer samples:
//! `PdfDocument::count_layer_config_ui`, `layer_config_ui_info` and `toggle_layer_config_ui`, and
//! `PdfAnnotation::set_hidden_for_editing` and `is_hidden_for_editing`. No worker request uses
//! them yet; the worker and the UI come with #442 and #445. Both change only MuPDF's memory: the
//! saved file keeps the layers and the annotation as they were.

use std::path::Path;

use mupdf::color::AnnotationColor;
use mupdf::pdf::{LayerConfigUiEntry, LayerConfigUiType, PdfDocument, PdfPage};
use mupdf::{Colorspace, Error, Matrix, Rect};

const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

fn corpus(name: &str) -> PdfDocument {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    PdfDocument::from_bytes(&bytes).expect("open")
}

fn reopen(doc: &PdfDocument) -> PdfDocument {
    let mut saved = Vec::new();
    doc.write_to(&mut saved).expect("save");
    PdfDocument::from_bytes(&saved).expect("reopen")
}

/// The colour of the page at `(x, y)` (72 dpi, from the top left), annotations included.
fn colour_at(page: &PdfPage, x: i32, y: i32) -> [u8; 3] {
    let pixmap = page
        .to_pixmap(&Matrix::IDENTITY, &Colorspace::device_rgb(), false, true)
        .expect("render");
    let pixel = pixmap.pixel(x, y).expect("pixel");
    pixel.components().try_into().expect("RGB")
}

/// The colour at the centre of the 200 pt square that the layer samples put in their layer
/// (`100 300 200 200 re` on a 612 x 792 page).
fn layer_square(doc: &PdfDocument) -> [u8; 3] {
    colour_at(&doc.load_pdf_page(0).expect("page"), 200, 792 - 400)
}

fn checkbox(text: &str, selected: bool) -> LayerConfigUiEntry {
    LayerConfigUiEntry {
        text: text.to_owned(),
        depth: 0,
        kind: LayerConfigUiType::Checkbox,
        selected,
        locked: false,
    }
}

fn assert_out_of_range<T: std::fmt::Debug>(result: Result<T, Error>) {
    assert!(
        matches!(&result, Err(Error::InvalidArgument(message)) if message.contains("out of range")),
        "expected an out-of-range error, got {result:?}"
    );
}

#[test]
fn toggling_the_layer_of_each_sample_shows_or_hides_its_square() {
    for (name, layer, shown_at_first, colour) in [
        ("benign/layers-hidden.pdf", "Hidden Layer", false, RED),
        ("benign/layers-visible.pdf", "Visible Layer", true, BLUE),
        ("benign/layers-base-off.pdf", "Base Off Layer", false, RED),
    ] {
        let mut doc = corpus(name);
        let square = |shown: bool| if shown { colour } else { WHITE };

        assert_eq!(doc.count_layer_config_ui().unwrap(), 1, "{name}");
        assert_eq!(
            doc.layer_config_ui_info(0).unwrap(),
            checkbox(layer, shown_at_first),
            "{name}"
        );
        assert_eq!(layer_square(&doc), square(shown_at_first), "{name}");

        doc.toggle_layer_config_ui(0).unwrap();
        assert_eq!(
            doc.layer_config_ui_info(0).unwrap(),
            checkbox(layer, !shown_at_first),
            "{name}"
        );
        assert_eq!(layer_square(&doc), square(!shown_at_first), "{name}");

        // The one entry is the only index there is.
        assert_out_of_range(doc.layer_config_ui_info(1));
        assert_out_of_range(doc.toggle_layer_config_ui(1));
        assert_eq!(layer_square(&doc), square(!shown_at_first), "{name}");

        // Only MuPDF's memory changed: nothing to save, and a saved copy has the file's state.
        assert!(!doc.has_unsaved_changes(), "{name}");
        let saved = reopen(&doc);
        assert_eq!(
            saved.layer_config_ui_info(0).unwrap(),
            checkbox(layer, shown_at_first),
            "{name}"
        );
        assert_eq!(layer_square(&saved), square(shown_at_first), "{name}");
    }
}

#[test]
fn a_document_without_layers_has_no_layer_entries() {
    let mut doc = corpus("benign/single-page.pdf");
    assert_eq!(doc.count_layer_config_ui().unwrap(), 0);
    assert_out_of_range(doc.layer_config_ui_info(0));
    assert_out_of_range(doc.toggle_layer_config_ui(0));
}

#[test]
fn an_annotation_hidden_for_editing_is_not_drawn_and_not_saved() {
    let doc = corpus("benign/layers-visible.pdf");
    let mut page = doc.load_pdf_page(0).expect("page");
    // Above the layer's square and to the right of the line of text.
    let mut square = page
        .add_square_annotation(Rect::new(400.0, 100.0, 500.0, 200.0))
        .expect("square");
    square
        .set_interior_color(AnnotationColor::Rgb {
            red: 1.0,
            green: 0.0,
            blue: 0.0,
        })
        .expect("colour");
    square.update().expect("appearance");
    let bounds = square.bounds().expect("bounds");
    let (x, y) = (
        ((bounds.x0 + bounds.x1) / 2.0) as i32,
        ((bounds.y0 + bounds.y1) / 2.0) as i32,
    );
    assert_eq!(colour_at(&page, x, y), RED);
    assert!(!square.is_hidden_for_editing().unwrap());

    square.set_hidden_for_editing(true).expect("hide");
    assert!(square.is_hidden_for_editing().unwrap());
    assert_eq!(colour_at(&page, x, y), WHITE);
    // The rest of the page draws as before.
    assert_eq!(layer_square(&doc), BLUE);

    // The flag is not in the file: a saved copy draws the annotation.
    let saved = reopen(&doc);
    let saved_page = saved.load_pdf_page(0).expect("page");
    let saved_annots: Vec<_> = saved_page.annotations().collect();
    assert_eq!(saved_annots.len(), 1);
    assert!(!saved_annots[0].is_hidden_for_editing().unwrap());
    assert_eq!(colour_at(&saved_page, x, y), RED);

    square.set_hidden_for_editing(false).expect("show");
    assert_eq!(colour_at(&page, x, y), RED);
}
