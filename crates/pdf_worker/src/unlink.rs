//! Cuts what still points to pages removed from a document (B2-05, ADR 0013).
//!
//! MuPDF removes a page from the page tree only. Outline entries, links, named destinations, an
//! open action or the structure tree may still point to it, and anything pointed to is kept when
//! the file is rewritten: the removed page, its content included, would still be in the file.
//! So every such reference becomes `null`. The entry or link itself stays, but goes nowhere, as
//! one to a missing page does in any reader; a rewrite then leaves the page out.

use std::collections::HashSet;

use mupdf::pdf::{PdfDocument, PdfObject};

use crate::engine::EngineError;

/// Most dictionaries and arrays looked at, as for the privacy export; a document needing more is
/// refused rather than left half done.
const MAX_NODES: usize = 20_000_000;

/// Most values in them that are looked at for references to missing objects, before the first edit
/// of every document: about two seconds.
const MAX_VALUES: usize = 20_000_000;

/// Replaces every reference to one of the objects numbered `removed` with `null`, in every
/// object of `doc` and the dictionaries and arrays written directly inside each.
pub fn unlink(doc: &PdfDocument, removed: &HashSet<i32>) -> Result<(), EngineError> {
    if removed.is_empty() {
        return Ok(());
    }
    let objects = (1..doc.xref_len()?)
        .filter_map(|number| doc.xref_object(index_i32(number)).transpose())
        .map(|object| object.map_err(EngineError::from));
    cut_references(objects, usize::MAX, |number| removed.contains(&number))
}

/// Replaces every reference to an object that `doc` does not have, past the end of its table of
/// objects, with `null`, which is what such a reference means (#1026). New objects are numbered
/// from there: the next one made would be taken for the one that is missing, and a page of a file
/// that was cut short would show what was added to another.
///
/// An object that cannot be read is passed over, and so is what is left of a document with more
/// than `MAX_NODES` or `MAX_VALUES`: it is edited as before.
pub fn unlink_missing(doc: &PdfDocument) -> Result<(), EngineError> {
    let end = index_i32(doc.xref_len()?);
    let objects = std::iter::once(doc.trailer().ok())
        .chain((1..end).map(|number| doc.xref_object(number).ok().flatten()))
        .flatten()
        .map(Ok);
    match cut_references(objects, MAX_VALUES, |number| number >= end) {
        Err(EngineError::TooComplex) => Ok(()),
        done => done,
    }
}

/// Replaces the references in `objects`, and in the dictionaries and arrays written directly
/// inside each, whose number is one that `goes`, with `null`. Stops at `MAX_NODES` of those, and
/// once they have more than `max_values` values.
fn cut_references(
    objects: impl Iterator<Item = Result<PdfObject, EngineError>>,
    max_values: usize,
    goes: impl Fn(i32) -> bool,
) -> Result<(), EngineError> {
    let (mut nodes, mut values) = (0usize, 0usize);
    for object in objects {
        let mut pending = vec![object?];
        while let Some(mut node) = pending.pop() {
            nodes += 1;
            if nodes > MAX_NODES {
                return Err(EngineError::TooComplex);
            }
            // One of the two is 0.
            values += node.len().unwrap_or(0) + node.dict_len().unwrap_or(0);
            if values > max_values {
                return Err(EngineError::TooComplex);
            }
            if node.is_dict()? {
                // Keys first: changing an entry while going through them by index is not safe.
                let mut cut = Vec::new();
                for index in 0..node.dict_len()? {
                    let (Some(key), Some(value)) = (
                        node.get_dict_key(index_i32(index))?,
                        node.get_dict_val(index_i32(index))?,
                    ) else {
                        continue;
                    };
                    if points_to(&value, &goes)? {
                        cut.push(key);
                    } else {
                        push_direct(&mut pending, value)?;
                    }
                }
                for key in cut {
                    node.dict_put(key, PdfObject::new_null())?;
                }
            } else if node.is_array()? {
                for index in 0..node.len()? {
                    let Some(value) = node.get_array(index_i32(index))? else {
                        continue;
                    };
                    if points_to(&value, &goes)? {
                        node.array_put(index_i32(index), PdfObject::new_null())?;
                    } else {
                        push_direct(&mut pending, value)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn index_i32(index: usize) -> i32 {
    i32::try_from(index).unwrap_or(i32::MAX)
}

/// Whether `value` is a reference to an object that `goes`.
fn points_to(value: &PdfObject, goes: impl Fn(i32) -> bool) -> Result<bool, EngineError> {
    Ok(value.is_indirect()? && goes(value.as_indirect()?))
}

/// Queues a dictionary or array written directly inside another; references are skipped.
fn push_direct(pending: &mut Vec<PdfObject>, value: PdfObject) -> Result<(), EngineError> {
    if !value.is_indirect()? && (value.is_dict()? || value.is_array()?) {
        pending.push(value);
    }
    Ok(())
}
