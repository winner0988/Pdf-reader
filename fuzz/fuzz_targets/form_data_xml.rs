//! Importing form data from an untrusted file (B9-05, #905, ADR 0042): the XML rules of ADR 0033, for XFDF
//! and for the XML of Acrobat.
#![no_main]

mod form_data;

use ipc_contract::form_data::FormDataFormat;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    form_data::import(FormDataFormat::Xfdf, data);
    form_data::import(FormDataFormat::Xml, data);
});
