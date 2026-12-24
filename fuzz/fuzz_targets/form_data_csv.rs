//! Importing form data from an untrusted file (B9-05, #905, ADR 0042): the CSV reader and the undoing of
//! the formula guard (ADR 0043).
#![no_main]

mod form_data;

use ipc_contract::form_data::FormDataFormat;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    form_data::import(FormDataFormat::Csv, data);
});
