//! A strict reader for form data in CSV (B9-05, #905, ADR 0042 and ADR 0043): RFC 4180 in UTF-8,
//! a row of field names and exactly one row of values.

#![forbid(unsafe_code)]

use std::iter::Peekable;
use std::str::Chars;

use ipc_contract::form_data::unguard_csv_cell;
use ipc_contract::limits::MAX_FORM_DATA_FIELDS;
use ipc_contract::types::FormDataRefusalReason as Refusal;

use super::{Collector, FormDataFile, utf8_text};

/// Reads the names and values of the fields in the CSV file `raw`.
pub(super) fn read(raw: &[u8]) -> Result<FormDataFile, Refusal> {
    let mut chars = utf8_text(raw)?.chars().peekable();
    let names = row(&mut chars)?.ok_or(Refusal::NotOneRow)?;
    let values = row(&mut chars)?.ok_or(Refusal::NotOneRow)?;
    if chars.peek().is_some() {
        return Err(Refusal::NotOneRow);
    }
    if names.len() != values.len() {
        return Err(Refusal::UnevenRows);
    }

    let mut fields = Collector::default();
    for (name, value) in names.iter().zip(values) {
        // The guard against formulas comes off first (ADR 0043).
        let name = fields.name("", unguard_csv_cell(name))?;
        fields.push(name, Some(unguard_csv_cell(&value).to_owned()))?;
    }
    Ok(FormDataFile {
        fields: fields.finish(),
        source: None,
        ignored: 0,
    })
}

/// The cells of the next row, with its line end read too; `None` at the end of the file.
fn row(chars: &mut Peekable<Chars<'_>>) -> Result<Option<Vec<String>>, Refusal> {
    if chars.peek().is_none() {
        return Ok(None);
    }
    let mut cells = Vec::new();
    loop {
        if cells.len() == MAX_FORM_DATA_FIELDS as usize {
            return Err(Refusal::TooManyFields);
        }
        cells.push(cell(chars)?);
        match chars.next() {
            Some(',') => {}
            None | Some('\n') => return Ok(Some(cells)),
            Some('\r') if chars.next() == Some('\n') => return Ok(Some(cells)),
            // A line end that is none, or something after a closing quote.
            Some(_) => return Err(Refusal::Malformed),
        }
    }
}

fn cell(chars: &mut Peekable<Chars<'_>>) -> Result<String, Refusal> {
    let mut out = String::new();
    if chars.next_if_eq(&'"').is_none() {
        while let Some(c) = chars.next_if(|c| !matches!(c, ',' | '\r' | '\n')) {
            if c == '"' {
                return Err(Refusal::Malformed);
            }
            out.push(c);
        }
        return Ok(out);
    }
    loop {
        match chars.next() {
            Some('"') if chars.next_if_eq(&'"').is_none() => return Ok(out),
            Some(c) => out.push(c),
            None => return Err(Refusal::Malformed),
        }
    }
}
