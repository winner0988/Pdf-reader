//! Shared by the targets that import form data from an untrusted file (B9-05, #905, ADR 0042).
use ipc_contract::form_data::FormDataFormat;
use ipc_contract::validate::Validate;
use ipc_contract::worker::ParsedFormDataOutcome;
use pdf_worker::engine::PdfDocument;

/// A form with a field of every kind; the files in `tests/corpus/form-data/` name its fields.
const FORM: &[u8] = include_bytes!("../../../tests/corpus/benign/form-data-export.pdf");

/// Reads `data` as a file of `format`. What it has for the form has to be valid IPC and to go in
/// as it is: the user is told how many fields will be filled in before that happens. The filled
/// in form is saved, opened again and drawn.
pub fn import(format: FormDataFormat, data: &[u8]) {
    let Ok(mut document) = PdfDocument::from_bytes(FORM) else {
        return;
    };
    let Ok(outcome) = document.parse_form_data(format, data) else {
        return;
    };
    assert!(
        outcome.validate().is_ok(),
        "parse_form_data produced an outcome that failed IPC Validate"
    );
    let ParsedFormDataOutcome::Parsed(parsed) = outcome else {
        return;
    };
    if parsed.fields.is_empty() {
        return;
    }
    document
        .import_form_data(&parsed.fields)
        .expect("checked values go in");
    let mut saved = Vec::new();
    if document.save_checked(&mut saved).is_ok() {
        if let Ok(again) = PdfDocument::from_bytes(&saved) {
            let _ = again.render(0, 0.25, 0);
        }
    }
}
