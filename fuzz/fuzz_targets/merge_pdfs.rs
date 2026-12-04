//! Merging multiple untrusted PDFs into a new file with a rebuilt outline (B5-03, #440,
//! ADR 0032). The sandbox contains a crash (ADR 0008), but it does not replace finding it.
//!
//! Input layout:
//! - byte 0: flags
//!   - bit 0: 0 = add one bookmark per source, 1 = keep sources' outlines at top level
//!   - bit 1: 1 = write a sensitive document identifier in `/Info`
//!   - bit 2: 1 = split a second time for 3 sources when the payload is long enough
//! - bytes 1..5 (optional u32 little-endian): byte length of the first PDF slice. When valid and
//!   smaller than the remaining payload, the payload is split into 2 (or 3) PDFs; otherwise the
//!   remaining bytes are prepared once and merged with a copy of themselves so even single-PDF
//!   inputs exercise the full merge, outline rebuild, write and reopen path.
#![no_main]

use ipc_contract::limits::{MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS};
use libfuzzer_sys::fuzz_target;
use pdf_worker::engine::{
    EngineError, PdfDocument, PreparedMergeSource, SourceOutlineInput, build_merged_outline,
};

fn prepare(bytes: &[u8]) -> Option<PreparedMergeSource> {
    match PdfDocument::prepare_merge_source(bytes, None) {
        Ok(prepared) => Some(prepared),
        Err(EngineError::Encrypted) => PdfDocument::prepare_merge_source(bytes, Some("user"))
            .or_else(|_| PdfDocument::prepare_merge_source(bytes, Some("owner")))
            .ok(),
        Err(_) => None,
    }
}

fn split_chunks<'a>(rest: &'a [u8], want_three: bool) -> Vec<&'a [u8]> {
    if rest.len() >= 5 {
        let len1 = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let body = &rest[4..];
        if len1 > 0 && len1 < body.len() {
            let first = &body[..len1];
            let tail = &body[len1..];
            if want_three && tail.len() >= 5 {
                let len2 = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as usize;
                let tail_body = &tail[4..];
                if len2 > 0 && len2 < tail_body.len() {
                    return vec![first, &tail_body[..len2], &tail_body[len2..]];
                }
            }
            return vec![first, tail];
        }
    }
    vec![rest]
}

fuzz_target!(|data: &[u8]| {
    let Some((&flags, rest)) = data.split_first() else {
        return;
    };
    if rest.is_empty() {
        return;
    }

    let include_source_bookmark = (flags & 1) == 0;
    let identifier = ((flags & 2) != 0).then_some([0x42u8; 16]);
    let want_three = (flags & 4) != 0;

    let chunks = split_chunks(rest, want_three);
    let mut prepared: Vec<PreparedMergeSource> = Vec::with_capacity(chunks.len().max(2));
    for chunk in chunks {
        if let Some(source) = prepare(chunk) {
            prepared.push(source);
        }
    }
    if prepared.is_empty() {
        return;
    }

    // Build source indices: if only one chunk parsed as a valid PDF, merge it with itself so
    // page-offset shifting and multi-source outline rebuilding are still exercised.
    let order: Vec<usize> = if prepared.len() == 1 {
        vec![0, 0]
    } else {
        (0..prepared.len()).collect()
    };

    let Ok(mut target) = PdfDocument::new_blank() else {
        return;
    };

    let mut offsets: Vec<(usize, u32)> = Vec::with_capacity(order.len());
    for &idx in &order {
        let Ok(start_page) = target.page_count() else {
            return;
        };
        if target
            .insert_pages(start_page, &prepared[idx].source.bytes, &[])
            .is_err()
        {
            return;
        }
        offsets.push((idx, start_page));
    }

    let titles: Vec<String> = (0..offsets.len())
        .map(|i| format!("Source {}", i + 1))
        .collect();
    let inputs: Vec<SourceOutlineInput<'_>> = offsets
        .iter()
        .enumerate()
        .map(|(i, &(idx, start_page))| SourceOutlineInput {
            title: &titles[i],
            start_page,
            page_count: prepared[idx].source.pages,
            outline: &prepared[idx].outline,
        })
        .collect();
    let outline = build_merged_outline(&inputs, include_source_bookmark, "(Untitled)");
    if target.write_outline(&outline).is_err() {
        return;
    }

    let mut out = Vec::new();
    if target.write_merged(identifier.as_ref(), &mut out).is_err() {
        return;
    }

    let Ok(reopened) = PdfDocument::from_bytes(&out) else {
        return;
    };
    let _ = reopened.page_count();
    let _ = reopened.outline(MAX_OUTLINE_ITEMS as usize, MAX_OUTLINE_DEPTH);
    let _ = reopened.page_size(0);
});
