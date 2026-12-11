//! Proof-of-concept offline PDF/A-2b converter and self-checker (Issue #595).
//!
//! Reads a PDF, applies the PDF/A-2b transformations currently achievable in the worker
//! (removing encryption, active content, attachments, external streams, LZW, `/Interpolate`,
//! invalid `/Info`/XMP, adding sRGB `OutputIntent` and `pdfaid` XMP metadata), writes the
//! result, and inspects the written output bytes against PDF/A-2b rules.
//!
//! Non-embedded fonts are NOT substituted from system fonts; they are reported as failed
//! items in the self-check so the gap analysis is explicit.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use ipc_contract::types::SanitizeOptions;
use mupdf::pdf::{Encryption, PdfDocument as MuPdfDocument, PdfObject, PdfWriteOptions};
use mupdf::{Buffer, Document};
use pdf_worker::engine::PdfDocument as WorkerDocument;

const PDFA_ID_NS: &str = "http://www.aiim.org/pdfa/ns/id/";
const STANDARD_BLEND_MODES: [&[u8]; 17] = [
    b"Normal",
    b"Compatible",
    b"Multiply",
    b"Screen",
    b"Overlay",
    b"Darken",
    b"Lighten",
    b"ColorDodge",
    b"ColorBurn",
    b"HardLight",
    b"SoftLight",
    b"Difference",
    b"Exclusion",
    b"Hue",
    b"Saturation",
    b"Color",
    b"Luminosity",
];
const ALLOWED_NAMED_ACTIONS: [&[u8]; 4] = [b"NextPage", b"PrevPage", b"FirstPage", b"LastPage"];
const ALLOWED_ACTION_TYPES: [&[u8]; 5] = [b"GoTo", b"GoToR", b"Thread", b"URI", b"Named"];

#[derive(Debug, Default)]
struct InfoSnapshot {
    title: Option<String>,
    author: Option<String>,
    subject: Option<String>,
    keywords: Option<String>,
    creator: Option<String>,
    producer: Option<String>,
    creation_date_iso: Option<String>,
    mod_date_iso: Option<String>,
    creation_date_pdf: Option<String>,
    mod_date_pdf: Option<String>,
}

#[derive(Debug)]
struct CheckItem {
    name: &'static str,
    passed: bool,
    detail: String,
}

#[derive(Debug)]
struct CliArgs {
    input: PathBuf,
    output: PathBuf,
    password: Option<String>,
    icc_path: Option<PathBuf>,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let icc_bytes = load_icc_profile(args.icc_path.as_deref())?;
    let input_bytes = fs::read(&args.input)
        .map_err(|e| format!("failed to read {}: {e}", args.input.display()))?;

    let (output_bytes, notes) =
        convert_to_pdfa_2b(&input_bytes, args.password.as_deref(), &icc_bytes)?;

    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    fs::write(&args.output, &output_bytes)
        .map_err(|e| format!("failed to write {}: {e}", args.output.display()))?;

    let reloaded = fs::read(&args.output)
        .map_err(|e| format!("failed to re-read {}: {e}", args.output.display()))?;
    let checks = self_check_pdfa_2b(&reloaded)?;

    println!(
        "Input:  {} ({} bytes)",
        args.input.display(),
        input_bytes.len()
    );
    println!(
        "Output: {} ({} bytes)",
        args.output.display(),
        reloaded.len()
    );
    for note in notes {
        println!("Note:   {note}");
    }
    let mut all_passed = true;
    for item in &checks {
        let status = if item.passed { "PASS" } else { "FAIL" };
        if !item.passed {
            all_passed = false;
        }
        println!("  [{status}] {}: {}", item.name, item.detail);
    }
    println!(
        "Overall self-check: {}",
        if all_passed {
            "ALL PASSED"
        } else {
            "FAILED (gaps remain)"
        }
    );
    Ok(())
}

fn parse_args() -> Result<CliArgs, String> {
    let mut positional = Vec::new();
    let mut password = None;
    let mut icc_path = None;
    let mut iter = env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--password" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--password requires a value".to_string())?;
                password = Some(val);
            }
            "--icc" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--icc requires a path".to_string())?;
                icc_path = Some(PathBuf::from(val));
            }
            "--help" | "-h" => {
                return Err(
                    "usage: pdfa_poc <input.pdf> <output.pdf> [--password <pwd>] [--icc <rgb.icc>]"
                        .to_string(),
                );
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}"));
            }
            _ => positional.push(PathBuf::from(arg)),
        }
    }
    if positional.len() != 2 {
        return Err(
            "usage: pdfa_poc <input.pdf> <output.pdf> [--password <pwd>] [--icc <rgb.icc>]"
                .to_string(),
        );
    }
    Ok(CliArgs {
        input: positional.remove(0),
        output: positional.remove(0),
        password,
        icc_path,
    })
}

fn load_icc_profile(explicit: Option<&Path>) -> Result<Vec<u8>, String> {
    if let Some(path) = explicit {
        return fs::read(path)
            .map_err(|e| format!("failed to read ICC profile {}: {e}", path.display()));
    }
    if let Ok(env_path) = env::var("PDFA_ICC_PATH")
        && !env_path.is_empty()
    {
        return fs::read(&env_path)
            .map_err(|e| format!("failed to read PDFA_ICC_PATH {env_path}: {e}"));
    }
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".cargo")))
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")));
    if let Some(home) = cargo_home {
        let checkouts = home.join("git").join("checkouts");
        if let Ok(entries) = fs::read_dir(&checkouts) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if !name.to_string_lossy().starts_with("mupdf-rs-") {
                    continue;
                }
                if let Ok(revs) = fs::read_dir(entry.path()) {
                    for rev in revs.flatten() {
                        let candidate = rev
                            .path()
                            .join("mupdf-sys")
                            .join("mupdf")
                            .join("resources")
                            .join("icc")
                            .join("rgb.icc");
                        if candidate.is_file() {
                            return fs::read(&candidate).map_err(|e| {
                                format!("failed to read {}: {e}", candidate.display())
                            });
                        }
                    }
                }
            }
        }
    }
    Err("could not locate MuPDF rgb.icc; pass --icc <path> or set PDFA_ICC_PATH".to_string())
}

fn convert_to_pdfa_2b(
    input_bytes: &[u8],
    password: Option<&str>,
    icc_bytes: &[u8],
) -> Result<(Vec<u8>, Vec<String>), String> {
    let mut notes = Vec::new();

    // 1. Open and decrypt if encrypted.
    let opened = WorkerDocument::open(input_bytes, password)
        .map_err(|e| format!("failed to open input PDF: {e}"))?;
    if opened.is_signed() {
        return Err(
            "signed PDFs cannot be rewritten to PDF/A without invalidating signatures".into(),
        );
    }
    let plain_bytes = if opened.is_encrypted() {
        let pwd = password.ok_or_else(|| {
            "encrypted input requires --password (owner password when restricted)".to_string()
        })?;
        let mut out = Vec::new();
        opened
            .decrypted_copy(pwd, &mut out)
            .map_err(|e| format!("failed to decrypt input PDF: {e}"))?;
        notes.push("Decrypted input document (removed /Encrypt).".to_string());
        out
    } else {
        input_bytes.to_vec()
    };

    // 2. Capture standard /Info metadata before sanitization strips /Info.
    let info_snapshot = {
        let raw = MuPdfDocument::from_bytes(&plain_bytes)
            .map_err(|e| format!("mupdf reopen failed: {e}"))?;
        extract_info_snapshot(&raw)?
    };

    // 3. Use worker's existing sanitize pipeline for active content, attachments, XFA, rich media,
    //    and object-level private metadata (/Metadata, /PieceInfo, /Thumb, /LastModified, /Info).
    let worker_doc = WorkerDocument::from_bytes(&plain_bytes)
        .map_err(|e| format!("failed to reopen plain PDF: {e}"))?;
    let doc_id: [u8; 16] = [
        0x50, 0x44, 0x46, 0x41, 0x32, 0x42, 0x50, 0x4f, 0x43, 0x30, 0x30, 0x30, 0x30, 0x35, 0x39,
        0x35,
    ];
    let sanitize_opts = SanitizeOptions {
        actions: true,
        keep_web_links: true,
        attachments: true,
        form_scripts: true,
        xfa: true,
        rich_media: true,
        hidden_data: true,
        ..SanitizeOptions::default()
    };
    let mut sanitized_bytes = Vec::new();
    let (_, sanitize_report) = worker_doc
        .sanitized_copy(&doc_id, sanitize_opts, &mut sanitized_bytes)
        .map_err(|e| format!("sanitized_copy failed: {e}"))?;
    notes.push(format!(
        "Sanitized: actions={}, links={}, attachments={}, form_scripts={}, xfa={}, rich_media={}, hidden_data={}",
        sanitize_report.actions,
        sanitize_report.links,
        sanitize_report.attachments,
        sanitize_report.form_scripts,
        sanitize_report.xfa,
        sanitize_report.rich_media,
        sanitize_report.hidden_data
    ));

    // 4. Open sanitized bytes in MuPdfDocument for PDF/A-2b structural rewrites.
    let mut doc = MuPdfDocument::from_bytes(&sanitized_bytes)
        .map_err(|e| format!("failed to load sanitized PDF: {e}"))?;

    let extra_actions = remove_remaining_forbidden_actions(&doc)?;
    if extra_actions > 0 {
        notes.push(format!(
            "Removed {extra_actions} additional action(s) disallowed by PDF/A-2b."
        ));
    }

    let interp_removed = remove_image_interpolate(&doc)?;
    if interp_removed > 0 {
        notes.push(format!(
            "Removed /Interpolate from {interp_removed} image(s)."
        ));
    }

    let lzw_rewritten = rewrite_lzw_streams(&doc)?;
    if lzw_rewritten > 0 {
        notes.push(format!(
            "Decoded {lzw_rewritten} LZWDecode stream(s) for Flate re-compression."
        ));
    }

    let tr_removed = remove_disallowed_extgstate_entries(&doc)?;
    if tr_removed > 0 {
        notes.push(format!(
            "Removed {tr_removed} disallowed ExtGState transfer/halftone entries."
        ));
    }

    clean_acroform_and_annot_flags(&mut doc)?;
    add_srgb_output_intent(&mut doc, icc_bytes)?;
    write_synced_info_and_xmp(&mut doc, &info_snapshot)?;
    ensure_trailer_id(&mut doc, &doc_id)?;

    // 5. Write final PDF with garbage collection, Flate compression, and no encryption.
    // Note: MuPDF keeps /Type /Metadata /Subtype /XML uncompressed automatically in pdf-write.c.
    let mut write_opts = PdfWriteOptions::default();
    write_opts.set_garbage_level(3);
    write_opts.set_compress(true);
    write_opts.set_compress_images(true);
    write_opts.set_compress_fonts(true);
    write_opts.set_encryption(Encryption::None);

    let mut out = Vec::new();
    doc.write_to_with_options(&mut out, write_opts)
        .map_err(|e| format!("failed to write final PDF/A candidate: {e}"))?;

    Ok((out, notes))
}

fn extract_info_snapshot(doc: &MuPdfDocument) -> Result<InfoSnapshot, String> {
    let mut snap = InfoSnapshot::default();
    let trailer = doc.trailer().map_err(|e| e.to_string())?;
    let Some(info) = trailer.get_dict("Info").map_err(|e| e.to_string())? else {
        return Ok(snap);
    };
    if !info.is_dict().unwrap_or(false) {
        return Ok(snap);
    }
    snap.title = read_pdf_string(&info, "Title");
    snap.author = read_pdf_string(&info, "Author");
    snap.subject = read_pdf_string(&info, "Subject");
    snap.keywords = read_pdf_string(&info, "Keywords");
    snap.creator = read_pdf_string(&info, "Creator");
    snap.producer = read_pdf_string(&info, "Producer");
    if let Some(raw) = read_pdf_string(&info, "CreationDate")
        && let Some(iso) = pdf_date_to_iso8601(&raw)
    {
        snap.creation_date_pdf = Some(raw);
        snap.creation_date_iso = Some(iso);
    }
    if let Some(raw) = read_pdf_string(&info, "ModDate")
        && let Some(iso) = pdf_date_to_iso8601(&raw)
    {
        snap.mod_date_pdf = Some(raw);
        snap.mod_date_iso = Some(iso);
    }
    Ok(snap)
}

fn read_pdf_string(dict: &PdfObject, key: &str) -> Option<String> {
    let obj = dict.get_dict(key).ok().flatten()?;
    if !obj.is_string().ok()? {
        return None;
    }
    let s = obj.as_string().ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn pdf_date_to_iso8601(raw: &str) -> Option<String> {
    let s = raw.strip_prefix("D:").unwrap_or(raw).trim();
    if s.len() < 4 || !s.bytes().take(4).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year = &s[0..4];
    let rest = &s[4..];
    let (month, rest) = take_2_digits_or(rest, "01");
    let (day, rest) = take_2_digits_or(rest, "01");
    let (hour, rest) = take_2_digits_or(rest, "00");
    let (min, rest) = take_2_digits_or(rest, "00");
    let (sec, rest) = take_2_digits_or(rest, "00");
    let tz = if rest.is_empty() || rest.starts_with('Z') {
        "Z".to_string()
    } else if (rest.starts_with('+') || rest.starts_with('-')) && rest.len() >= 3 {
        let sign = &rest[0..1];
        let digits: String = rest[1..].chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 4 {
            format!("{sign}{}:{}", &digits[0..2], &digits[2..4])
        } else if digits.len() >= 2 {
            format!("{sign}{}:00", &digits[0..2])
        } else {
            "Z".to_string()
        }
    } else {
        "Z".to_string()
    };
    Some(format!("{year}-{month}-{day}T{hour}:{min}:{sec}{tz}"))
}

fn take_2_digits_or<'a>(s: &'a str, default: &'a str) -> (&'a str, &'a str) {
    if s.len() >= 2 && s.as_bytes()[0].is_ascii_digit() && s.as_bytes()[1].is_ascii_digit() {
        (&s[0..2], &s[2..])
    } else {
        (default, s)
    }
}

fn walk_all_dicts(
    doc: &MuPdfDocument,
    mut f: impl FnMut(&mut PdfObject) -> Result<(), String>,
) -> Result<(), String> {
    let xref_len = doc.xref_len().map_err(|e| e.to_string())?;
    for num in 1..xref_len {
        let Ok(num_i32) = i32::try_from(num) else {
            break;
        };
        let Some(root) = doc.xref_object(num_i32).map_err(|e| e.to_string())? else {
            continue;
        };
        let mut stack = vec![root];
        while let Some(mut obj) = stack.pop() {
            if obj.is_dict().unwrap_or(false) {
                f(&mut obj)?;
                let len = obj.dict_len().map_err(|e| e.to_string())?;
                for idx in 0..len {
                    if let Ok(Some(val)) = obj.get_dict_val(idx as i32)
                        && !val.is_indirect().unwrap_or(true)
                        && (val.is_dict().unwrap_or(false) || val.is_array().unwrap_or(false))
                    {
                        stack.push(val);
                    }
                }
            } else if obj.is_array().unwrap_or(false) {
                let len = obj.len().map_err(|e| e.to_string())?;
                for idx in 0..len {
                    if let Ok(Some(val)) = obj.get_array(idx as i32)
                        && !val.is_indirect().unwrap_or(true)
                        && (val.is_dict().unwrap_or(false) || val.is_array().unwrap_or(false))
                    {
                        stack.push(val);
                    }
                }
            }
        }
    }
    Ok(())
}

fn is_allowed_pdfa_action(action: &PdfObject, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    if !action.is_dict().unwrap_or(false) {
        return true;
    }
    if action.get_dict("JS").ok().flatten().is_some() {
        return false;
    }
    let Some(s_obj) = action.get_dict("S").ok().flatten() else {
        return false;
    };
    let Ok(s_name) = s_obj.as_name() else {
        return false;
    };
    if !ALLOWED_ACTION_TYPES.contains(&s_name.as_slice()) {
        return false;
    }
    if s_name.as_slice() == b"Named" {
        let Some(n_obj) = action.get_dict("N").ok().flatten() else {
            return false;
        };
        let Ok(n_name) = n_obj.as_name() else {
            return false;
        };
        if !ALLOWED_NAMED_ACTIONS.contains(&n_name.as_slice()) {
            return false;
        }
    }
    if let Some(next) = action.get_dict("Next").ok().flatten() {
        if next.is_dict().unwrap_or(false) && !is_allowed_pdfa_action(&next, depth + 1) {
            return false;
        }
        if next.is_array().unwrap_or(false) {
            for idx in 0..next.len().unwrap_or(0) {
                if let Ok(Some(sub)) = next.get_array(idx as i32)
                    && !is_allowed_pdfa_action(&sub, depth + 1)
                {
                    return false;
                }
            }
        }
    }
    true
}

fn remove_remaining_forbidden_actions(doc: &MuPdfDocument) -> Result<u32, String> {
    let mut removed = 0u32;
    let mut catalog = doc.catalog().map_err(|e| e.to_string())?;
    if let Some(oa) = catalog.get_dict("OpenAction").map_err(|e| e.to_string())?
        && oa.is_dict().unwrap_or(false)
        && !is_allowed_pdfa_action(&oa, 0)
    {
        catalog
            .dict_delete("OpenAction")
            .map_err(|e| e.to_string())?;
        removed += 1;
    }

    walk_all_dicts(doc, |dict| {
        if dict.get_dict("AA").ok().flatten().is_some() {
            dict.dict_delete("AA").map_err(|e| e.to_string())?;
            removed += 1;
        }
        if let Some(action) = dict.get_dict("A").ok().flatten()
            && !is_allowed_pdfa_action(&action, 0)
        {
            dict.dict_delete("A").map_err(|e| e.to_string())?;
            removed += 1;
        }
        Ok(())
    })?;
    Ok(removed)
}

fn remove_image_interpolate(doc: &MuPdfDocument) -> Result<u32, String> {
    let mut removed = 0u32;
    walk_all_dicts(doc, |dict| {
        if name_eq(dict, "Subtype", b"Image")
            && dict.get_dict("Interpolate").ok().flatten().is_some()
        {
            dict.dict_delete("Interpolate").map_err(|e| e.to_string())?;
            removed += 1;
        }
        Ok(())
    })?;
    Ok(removed)
}

fn stream_has_lzw(dict: &PdfObject) -> bool {
    let Some(filter) = dict.get_dict("Filter").ok().flatten() else {
        return false;
    };
    if let Ok(name) = filter.as_name() {
        return name == b"LZWDecode" || name == b"LZW";
    }
    if filter.is_array().unwrap_or(false) {
        for idx in 0..filter.len().unwrap_or(0) {
            if let Ok(Some(item)) = filter.get_array(idx as i32)
                && let Ok(name) = item.as_name()
                && (name == b"LZWDecode" || name == b"LZW")
            {
                return true;
            }
        }
    }
    false
}

fn rewrite_lzw_streams(doc: &MuPdfDocument) -> Result<u32, String> {
    let mut count = 0u32;
    let xref_len = doc.xref_len().map_err(|e| e.to_string())?;
    for num in 1..xref_len {
        let Ok(num_i32) = i32::try_from(num) else {
            break;
        };
        let Some(mut obj) = doc.xref_object(num_i32).map_err(|e| e.to_string())? else {
            continue;
        };
        if !obj.is_stream().unwrap_or(false) || !stream_has_lzw(&obj) {
            continue;
        }
        let decoded = obj.read_stream().map_err(|e| e.to_string())?;
        obj.dict_delete("Filter").map_err(|e| e.to_string())?;
        obj.dict_delete("DecodeParms").map_err(|e| e.to_string())?;
        let buf = Buffer::from_bytes(&decoded).map_err(|e| e.to_string())?;
        obj.write_stream_buffer(&buf).map_err(|e| e.to_string())?;
        count += 1;
    }
    Ok(count)
}

fn remove_disallowed_extgstate_entries(doc: &MuPdfDocument) -> Result<u32, String> {
    let mut removed = 0u32;
    walk_all_dicts(doc, |dict| {
        if name_eq(dict, "Type", b"ExtGState") {
            for key in ["TR", "TR2", "HTP"] {
                if dict.get_dict(key).ok().flatten().is_some() {
                    dict.dict_delete(key).map_err(|e| e.to_string())?;
                    removed += 1;
                }
            }
        }
        Ok(())
    })?;
    Ok(removed)
}

fn clean_acroform_and_annot_flags(doc: &mut MuPdfDocument) -> Result<(), String> {
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    if let Some(mut acroform) = catalog.get_dict("AcroForm").map_err(|e| e.to_string())?
        && acroform.is_dict().unwrap_or(false)
    {
        acroform
            .dict_delete("NeedAppearances")
            .map_err(|e| e.to_string())?;
    }
    for page_idx in 0..doc.page_count().map_err(|e| e.to_string())? {
        let page = doc.find_page(page_idx).map_err(|e| e.to_string())?;
        let Some(annots) = page.get_dict("Annots").map_err(|e| e.to_string())? else {
            continue;
        };
        if !annots.is_array().unwrap_or(false) {
            continue;
        }
        for idx in 0..annots.len().map_err(|e| e.to_string())? {
            let Some(mut annot) = annots.get_array(idx as i32).map_err(|e| e.to_string())? else {
                continue;
            };
            if let Some(flags_obj) = annot.get_dict("F").map_err(|e| e.to_string())?
                && let Ok(flags) = flags_obj.as_int()
            {
                // Clear Invisible (bit 0 / val 1), Hidden (bit 1 / val 2), NoView (bit 5 / val 32), ToggleNoView (bit 8 / val 256).
                let forbidden_mask = 1 | 2 | 32 | 256;
                if flags & forbidden_mask != 0 {
                    let cleaned = flags & !forbidden_mask;
                    annot
                        .dict_put("F", PdfObject::new_int(cleaned).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        // Synthesize missing /AP appearance streams for annotations and widgets.
        if let Ok(mut pdf_page) = doc.load_pdf_page(page_idx) {
            let mut annots: Vec<_> = pdf_page.annotations().collect();
            for annot in &mut annots {
                let _ = annot.update();
            }
            drop(annots);
            let mut widgets: Vec<_> = pdf_page.widgets().collect();
            for widget in &mut widgets {
                let _ = widget.update();
            }
            drop(widgets);
            let _ = pdf_page.update();
        }
    }
    Ok(())
}

fn add_srgb_output_intent(doc: &mut MuPdfDocument, icc_bytes: &[u8]) -> Result<(), String> {
    let mut icc_dict = doc.new_dict().map_err(|e| e.to_string())?;
    icc_dict
        .dict_put("N", doc.new_int(3).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    icc_dict
        .dict_put(
            "Alternate",
            doc.new_name("DeviceRGB").map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;

    let icc_buf = Buffer::from_bytes(icc_bytes).map_err(|e| e.to_string())?;
    let icc_stream = doc
        .add_stream(&icc_buf, Some(&icc_dict), true)
        .map_err(|e| e.to_string())?;

    let mut oi = doc.new_dict().map_err(|e| e.to_string())?;
    oi.dict_put(
        "Type",
        doc.new_name("OutputIntent").map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    oi.dict_put("S", doc.new_name("GTS_PDFA1").map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    oi.dict_put(
        "OutputConditionIdentifier",
        doc.new_string("sRGB").map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    oi.dict_put(
        "RegistryName",
        doc.new_string("http://www.color.org")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    oi.dict_put(
        "Info",
        doc.new_string("Artifex Software sRGB ICC Profile")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    oi.dict_put("DestOutputProfile", icc_stream)
        .map_err(|e| e.to_string())?;

    let oi_obj = doc.add_object(&oi).map_err(|e| e.to_string())?;
    let mut intents = doc.new_array().map_err(|e| e.to_string())?;
    intents.array_push(oi_obj).map_err(|e| e.to_string())?;

    let mut catalog = doc.catalog().map_err(|e| e.to_string())?;
    catalog
        .dict_put("OutputIntents", intents)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn write_synced_info_and_xmp(doc: &mut MuPdfDocument, snap: &InfoSnapshot) -> Result<(), String> {
    let mut trailer = doc.trailer().map_err(|e| e.to_string())?;
    let has_any_info = snap.title.is_some()
        || snap.author.is_some()
        || snap.subject.is_some()
        || snap.keywords.is_some()
        || snap.creator.is_some()
        || snap.producer.is_some()
        || snap.creation_date_pdf.is_some()
        || snap.mod_date_pdf.is_some();

    if has_any_info {
        let mut info = doc.new_dict().map_err(|e| e.to_string())?;
        if let Some(v) = &snap.title {
            info.dict_put("Title", doc.new_string(v).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        if let Some(v) = &snap.author {
            info.dict_put("Author", doc.new_string(v).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        if let Some(v) = &snap.subject {
            info.dict_put("Subject", doc.new_string(v).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        if let Some(v) = &snap.keywords {
            info.dict_put("Keywords", doc.new_string(v).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        if let Some(v) = &snap.creator {
            info.dict_put("Creator", doc.new_string(v).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        if let Some(v) = &snap.producer {
            info.dict_put("Producer", doc.new_string(v).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        if let Some(v) = &snap.creation_date_pdf {
            info.dict_put(
                "CreationDate",
                doc.new_string(v).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }
        if let Some(v) = &snap.mod_date_pdf {
            info.dict_put("ModDate", doc.new_string(v).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        }
        let info_obj = doc.add_object(&info).map_err(|e| e.to_string())?;
        trailer
            .dict_put("Info", info_obj)
            .map_err(|e| e.to_string())?;
    } else {
        trailer.dict_delete("Info").map_err(|e| e.to_string())?;
    }

    let xmp_xml = build_pdfa_2b_xmp(snap);
    let mut meta_dict = doc.new_dict().map_err(|e| e.to_string())?;
    meta_dict
        .dict_put("Type", doc.new_name("Metadata").map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    meta_dict
        .dict_put("Subtype", doc.new_name("XML").map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let xmp_buf = Buffer::from_bytes(xmp_xml.as_bytes()).map_err(|e| e.to_string())?;
    let meta_stream = doc
        .add_stream(&xmp_buf, Some(&meta_dict), false)
        .map_err(|e| e.to_string())?;

    let mut catalog = doc.catalog().map_err(|e| e.to_string())?;
    catalog
        .dict_put("Metadata", meta_stream)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn build_pdfa_2b_xmp(snap: &InfoSnapshot) -> String {
    let mut dc_fields = String::new();
    if let Some(title) = &snap.title {
        dc_fields.push_str(&format!(
            "      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:title>\n",
            xml_escape(title)
        ));
    }
    if let Some(author) = &snap.author {
        dc_fields.push_str(&format!(
            "      <dc:creator><rdf:Seq><rdf:li>{}</rdf:li></rdf:Seq></dc:creator>\n",
            xml_escape(author)
        ));
    }
    if let Some(subject) = &snap.subject {
        dc_fields.push_str(&format!(
            "      <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:description>\n",
            xml_escape(subject)
        ));
    }
    let mut xmp_fields = String::new();
    if let Some(creator) = &snap.creator {
        xmp_fields.push_str(&format!(
            "      <xmp:CreatorTool>{}</xmp:CreatorTool>\n",
            xml_escape(creator)
        ));
    }
    if let Some(cdate) = &snap.creation_date_iso {
        xmp_fields.push_str(&format!(
            "      <xmp:CreateDate>{}</xmp:CreateDate>\n",
            xml_escape(cdate)
        ));
    }
    if let Some(mdate) = &snap.mod_date_iso {
        xmp_fields.push_str(&format!(
            "      <xmp:ModifyDate>{}</xmp:ModifyDate>\n",
            xml_escape(mdate)
        ));
    }
    let mut pdf_fields = String::new();
    if let Some(keywords) = &snap.keywords {
        pdf_fields.push_str(&format!(
            "      <pdf:Keywords>{}</pdf:Keywords>\n",
            xml_escape(keywords)
        ));
    }
    if let Some(producer) = &snap.producer {
        pdf_fields.push_str(&format!(
            "      <pdf:Producer>{}</pdf:Producer>\n",
            xml_escape(producer)
        ));
    }

    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
           <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
             <rdf:Description rdf:about=\"\"\n\
                 xmlns:pdfaid=\"{PDFA_ID_NS}\"\n\
                 xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
                 xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n\
                 xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\">\n\
               <pdfaid:part>2</pdfaid:part>\n\
               <pdfaid:conformance>B</pdfaid:conformance>\n\
         {dc_fields}{xmp_fields}{pdf_fields}\
             </rdf:Description>\n\
           </rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end=\"w\"?>\n"
    )
}

fn ensure_trailer_id(doc: &mut MuPdfDocument, id: &[u8; 16]) -> Result<(), String> {
    let mut trailer = doc.trailer().map_err(|e| e.to_string())?;
    let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
    let mut arr = doc.new_array().map_err(|e| e.to_string())?;
    arr.array_push(doc.new_string(&hex).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    arr.array_push(doc.new_string(&hex).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    trailer.dict_put("ID", arr).map_err(|e| e.to_string())?;
    Ok(())
}

fn name_eq(dict: &PdfObject, key: &str, expected: &[u8]) -> bool {
    dict.get_dict(key)
        .ok()
        .flatten()
        .and_then(|v| v.as_name().ok())
        .is_some_and(|n| n == expected)
}

fn self_check_pdfa_2b(bytes: &[u8]) -> Result<Vec<CheckItem>, String> {
    let mut items = Vec::new();

    // 1. Header, binary comment, %%EOF, xref, /ID
    items.push(check_file_structure(bytes));

    let doc = MuPdfDocument::from_bytes(bytes).map_err(|e| format!("reopen output failed: {e}"))?;
    // Ensure MuPDF opens cleanly without needing authentication.
    let raw_doc = Document::from_bytes(bytes, "application/pdf").map_err(|e| e.to_string())?;
    let needs_pw = raw_doc.needs_password().unwrap_or(true);
    drop(raw_doc);

    // 2. Encryption
    let has_encrypt = doc
        .trailer()
        .ok()
        .and_then(|t| t.get_dict("Encrypt").ok().flatten())
        .is_some();
    let has_id = doc
        .trailer()
        .ok()
        .and_then(|t| t.get_dict("ID").ok().flatten())
        .is_some_and(|arr| arr.is_array().unwrap_or(false) && arr.len().unwrap_or(0) == 2);
    items.push(CheckItem {
        name: "No encryption & trailer /ID",
        passed: !has_encrypt && !needs_pw && has_id,
        detail: format!("has_encrypt={has_encrypt}, needs_password={needs_pw}, has_id={has_id}"),
    });

    // 3. Fonts embedded (including pages, Form XObjects, Annotation APs, Patterns)
    items.push(check_fonts_embedded(&doc)?);

    // 4. OutputIntent & ICC profile + ColorSpaces
    items.push(check_output_intent_and_colors(&doc)?);

    // 5. XMP Metadata & pdfaid
    items.push(check_xmp_metadata(&doc)?);

    // 6. Info vs XMP consistency
    items.push(check_info_xmp_consistency(&doc)?);

    // 7. No JavaScript or forbidden actions
    items.push(check_actions(&doc)?);

    // 8. No external references & no embedded files
    items.push(check_external_and_embedded(&doc)?);

    // 9. No LZWDecode
    items.push(check_no_lzw(&doc)?);

    // 10. No /Interpolate true
    items.push(check_no_interpolate(&doc)?);

    // 11. Transparency & blend modes
    items.push(check_transparency(&doc)?);

    // 12. Annotations & AcroForm
    items.push(check_annotations_and_acroform(&doc)?);

    Ok(items)
}

fn check_file_structure(bytes: &[u8]) -> CheckItem {
    let first_nl = bytes
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(bytes.len());
    let header = String::from_utf8_lossy(&bytes[..first_nl])
        .trim_end_matches('\r')
        .to_string();
    let valid_ver = header.starts_with("%PDF-1.")
        && header.len() >= 8
        && matches!(header.as_bytes()[7], b'0'..=b'7');

    let mut binary_comment_ok = false;
    if first_nl + 1 < bytes.len() {
        let rest = &bytes[first_nl + 1..];
        let second_nl = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
        let line2 = &rest[..second_nl];
        if line2.starts_with(b"%") {
            let high_bytes = line2[1..].iter().filter(|&&b| b >= 0x80).count();
            binary_comment_ok = high_bytes >= 4;
        }
    }

    let trimmed_end = bytes
        .iter()
        .rposition(|&b| b != b'\r' && b != b'\n' && b != b' ')
        .map(|pos| &bytes[..=pos])
        .unwrap_or(b"");
    let eof_ok = trimmed_end.ends_with(b"%%EOF");
    let has_xref = bytes.windows(4).any(|w| w == b"xref");

    let passed = valid_ver && binary_comment_ok && eof_ok && has_xref;
    CheckItem {
        name: "File structure (header, binary comment, xref, %%EOF)",
        passed,
        detail: format!(
            "header={header}, binary_comment_4bytes={binary_comment_ok}, has_xref={has_xref}, ends_with_eof={eof_ok}"
        ),
    }
}

fn check_fonts_embedded(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    #[derive(Default)]
    struct FontCheckState {
        seen_res: HashSet<i32>,
        seen_xobj: HashSet<i32>,
        seen_fonts: HashSet<i32>,
        total_fonts: usize,
        missing: Vec<String>,
        subset_tag_notes: Vec<String>,
    }

    fn inspect_font(font: &PdfObject, state: &mut FontCheckState) {
        if let Ok(id) = font.as_indirect()
            && id > 0
            && !state.seen_fonts.insert(id)
        {
            return;
        }
        state.total_fonts += 1;
        let subtype = font
            .get_dict("Subtype")
            .ok()
            .flatten()
            .and_then(|s| s.as_name().ok())
            .map(|n| String::from_utf8_lossy(&n).into_owned())
            .unwrap_or_else(|| "Unknown".to_string());
        let name = font
            .get_dict("BaseFont")
            .ok()
            .flatten()
            .and_then(|b| b.as_name().ok())
            .map(|n| String::from_utf8_lossy(&n).into_owned())
            .unwrap_or_else(|| "Unnamed".to_string());

        if subtype == "Type3" {
            let has_procs = font.get_dict("CharProcs").ok().flatten().is_some();
            if !has_procs {
                state
                    .missing
                    .push(format!("{name} (Type3 without CharProcs)"));
            }
            return;
        }

        let descriptor = if subtype == "Type0" {
            font.get_dict("DescendantFonts")
                .ok()
                .flatten()
                .and_then(|arr| arr.get_array(0).ok().flatten())
                .and_then(|d| d.get_dict("FontDescriptor").ok().flatten())
        } else {
            font.get_dict("FontDescriptor").ok().flatten()
        };

        let embedded = descriptor.as_ref().is_some_and(|desc| {
            ["FontFile", "FontFile2", "FontFile3"]
                .iter()
                .any(|k| desc.get_dict(*k).ok().flatten().is_some())
        });
        if !embedded {
            state.missing.push(format!("{name} ({subtype})"));
        } else if let Some(desc) = descriptor {
            let has_cidset = desc.get_dict("CIDSet").ok().flatten().is_some();
            let has_charset = desc.get_dict("CharSet").ok().flatten().is_some();
            if has_cidset || has_charset {
                state.subset_tag_notes.push(format!(
                    "{name}: has {}{} (completeness unchecked in POC)",
                    if has_cidset { "CIDSet" } else { "" },
                    if has_charset { "CharSet" } else { "" }
                ));
            }
        }
    }

    fn walk_resources(res: &PdfObject, depth: usize, state: &mut FontCheckState) {
        if depth > 32 {
            return;
        }
        if let Ok(id) = res.as_indirect()
            && id > 0
            && !state.seen_res.insert(id)
        {
            return;
        }
        if let Ok(Some(fonts)) = res.get_dict("Font")
            && let Ok(iter) = fonts.dict_iter()
        {
            for (_, font) in iter.flatten() {
                inspect_font(&font, state);
            }
        }
        if let Ok(Some(xobjs)) = res.get_dict("XObject")
            && let Ok(iter) = xobjs.dict_iter()
        {
            for (_, xobj) in iter.flatten() {
                if !name_eq(&xobj, "Subtype", b"Form") {
                    continue;
                }
                if let Ok(id) = xobj.as_indirect()
                    && id > 0
                    && !state.seen_xobj.insert(id)
                {
                    continue;
                }
                if let Ok(Some(sub_res)) = xobj.get_dict("Resources") {
                    walk_resources(&sub_res, depth + 1, state);
                }
            }
        }
        if let Ok(Some(pats)) = res.get_dict("Pattern")
            && let Ok(iter) = pats.dict_iter()
        {
            for (_, pat) in iter.flatten() {
                if let Ok(Some(sub_res)) = pat.get_dict("Resources") {
                    walk_resources(&sub_res, depth + 1, state);
                }
            }
        }
    }

    let mut state = FontCheckState::default();
    for page_idx in 0..doc.page_count().map_err(|e| e.to_string())? {
        let page = doc.find_page(page_idx).map_err(|e| e.to_string())?;
        if let Ok(Some(res)) = page.get_dict_inheritable("Resources") {
            walk_resources(&res, 0, &mut state);
        }
        if let Ok(Some(annots)) = page.get_dict("Annots")
            && annots.is_array().unwrap_or(false)
        {
            for idx in 0..annots.len().unwrap_or(0) {
                let Some(annot) = annots.get_array(idx as i32).ok().flatten() else {
                    continue;
                };
                if let Ok(Some(ap)) = annot.get_dict("AP")
                    && let Ok(iter) = ap.dict_iter()
                {
                    for (_, stream_or_dict) in iter.flatten() {
                        if let Ok(Some(sub_res)) = stream_or_dict.get_dict("Resources") {
                            walk_resources(&sub_res, 0, &mut state);
                        } else if stream_or_dict.is_dict().unwrap_or(false)
                            && let Ok(sub_iter) = stream_or_dict.dict_iter()
                        {
                            for (_, sub_stream) in sub_iter.flatten() {
                                if let Ok(Some(sub_res)) = sub_stream.get_dict("Resources") {
                                    walk_resources(&sub_res, 0, &mut state);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let passed = state.missing.is_empty();
    let detail = if passed {
        format!("{} font(s) checked, all embedded", state.total_fonts)
    } else {
        format!(
            "{} font(s) checked; NOT embedded: [{}]",
            state.total_fonts,
            state.missing.join(", ")
        )
    };
    let detail = if state.subset_tag_notes.is_empty() {
        detail
    } else {
        format!("{detail}; {}", state.subset_tag_notes.join("; "))
    };
    Ok(CheckItem {
        name: "All fonts embedded",
        passed,
        detail,
    })
}

fn check_output_intent_and_colors(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    let mut pdfa_intents = 0usize;
    let mut oi_n: Option<i32> = None;
    let mut icc_ok = false;

    if let Some(intents) = catalog
        .get_dict("OutputIntents")
        .map_err(|e| e.to_string())?
        && intents.is_array().unwrap_or(false)
    {
        for idx in 0..intents.len().unwrap_or(0) {
            let Some(oi) = intents.get_array(idx as i32).ok().flatten() else {
                continue;
            };
            if name_eq(&oi, "S", b"GTS_PDFA1") {
                pdfa_intents += 1;
                if let Some(profile) = oi.get_dict("DestOutputProfile").ok().flatten()
                    && profile.is_stream().unwrap_or(false)
                {
                    oi_n = profile
                        .get_dict("N")
                        .ok()
                        .flatten()
                        .and_then(|n| n.as_int().ok());
                    if let Ok(icc) = profile.read_stream() {
                        icc_ok = icc.len() >= 128 && &icc[36..40] == b"acsp";
                    }
                }
            }
        }
    }

    // Check DeviceCMYK / DeviceRGB / DeviceGray usage across ColorSpace entries.
    let mut used_device = BTreeSet::new();
    walk_all_dicts(doc, |dict| {
        if let Some(cs) = dict.get_dict("ColorSpace").ok().flatten() {
            collect_device_cs(&cs, &mut used_device);
        }
        Ok(())
    })?;

    let cs_compatible = match oi_n {
        Some(3) => !used_device.contains("DeviceCMYK"),
        Some(4) => !used_device.contains("DeviceRGB"),
        Some(1) => !used_device.contains("DeviceRGB") && !used_device.contains("DeviceCMYK"),
        _ => false,
    };

    let passed = pdfa_intents == 1 && icc_ok && cs_compatible;
    Ok(CheckItem {
        name: "OutputIntent & ICC profile",
        passed,
        detail: format!(
            "pdfa_intents={pdfa_intents}, icc_valid={icc_ok}, oi_N={oi_n:?}, device_cs={used_device:?}, cs_compatible={cs_compatible}"
        ),
    })
}

fn collect_device_cs(cs: &PdfObject, out: &mut BTreeSet<&'static str>) {
    if let Ok(name) = cs.as_name() {
        match name.as_slice() {
            b"DeviceRGB" => {
                out.insert("DeviceRGB");
            }
            b"DeviceCMYK" => {
                out.insert("DeviceCMYK");
            }
            b"DeviceGray" => {
                out.insert("DeviceGray");
            }
            _ => {}
        }
    } else if cs.is_dict().unwrap_or(false)
        && let Ok(iter) = cs.dict_iter()
    {
        for (_, val) in iter.flatten() {
            collect_device_cs(&val, out);
        }
    } else if cs.is_array().unwrap_or(false)
        && let Ok(Some(first)) = cs.get_array(0)
        && let Ok(name) = first.as_name()
        && matches!(name.as_slice(), b"Indexed" | b"Separation" | b"DeviceN")
        && let Ok(Some(base)) = cs.get_array(if name == b"Indexed" { 1 } else { 2 })
    {
        collect_device_cs(&base, out);
    }
}

fn check_xmp_metadata(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    let Some(meta) = catalog.get_dict("Metadata").map_err(|e| e.to_string())? else {
        return Ok(CheckItem {
            name: "XMP metadata & pdfaid",
            passed: false,
            detail: "Catalog has no /Metadata stream".to_string(),
        });
    };
    let is_meta_type = name_eq(&meta, "Type", b"Metadata") && name_eq(&meta, "Subtype", b"XML");
    let uncompressed = meta.get_dict("Filter").ok().flatten().is_none();
    let raw = meta.read_stream().unwrap_or_default();
    let xml = String::from_utf8(raw).ok();
    let has_pdfaid = xml.as_ref().is_some_and(|s| {
        s.contains(PDFA_ID_NS)
            && s.contains("<pdfaid:part>2</pdfaid:part>")
            && s.contains("<pdfaid:conformance>B</pdfaid:conformance>")
    });

    // Check no compressed object-level Metadata streams remain.
    let mut compressed_obj_meta = 0usize;
    walk_all_dicts(doc, |dict| {
        if let Some(m) = dict.get_dict("Metadata").ok().flatten()
            && m.is_stream().unwrap_or(false)
            && m.get_dict("Filter").ok().flatten().is_some()
        {
            compressed_obj_meta += 1;
        }
        Ok(())
    })?;

    let passed = is_meta_type && uncompressed && has_pdfaid && compressed_obj_meta == 0;
    Ok(CheckItem {
        name: "XMP metadata & pdfaid",
        passed,
        detail: format!(
            "type_xml={is_meta_type}, uncompressed={uncompressed}, pdfaid_2B={has_pdfaid}, compressed_obj_meta={compressed_obj_meta}"
        ),
    })
}

fn check_info_xmp_consistency(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let trailer = doc.trailer().map_err(|e| e.to_string())?;
    let Some(info) = trailer.get_dict("Info").map_err(|e| e.to_string())? else {
        return Ok(CheckItem {
            name: "Document /Info vs XMP consistency",
            passed: true,
            detail: "No /Info dictionary (consistent)".to_string(),
        });
    };
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    let xmp_xml = catalog
        .get_dict("Metadata")
        .ok()
        .flatten()
        .and_then(|m| m.read_stream().ok())
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();

    let mut unknown_keys = Vec::new();
    let mut mismatches = Vec::new();
    let standard = BTreeMap::from([
        ("Title", "dc:title"),
        ("Author", "dc:creator"),
        ("Subject", "dc:description"),
        ("Keywords", "pdf:Keywords"),
        ("Creator", "xmp:CreatorTool"),
        ("Producer", "pdf:Producer"),
        ("CreationDate", "xmp:CreateDate"),
        ("ModDate", "xmp:ModifyDate"),
    ]);

    if let Ok(iter) = info.dict_iter() {
        for (k, v) in iter.flatten() {
            let key = String::from_utf8_lossy(&k.as_name().unwrap_or_default()).into_owned();
            if let Some(xmp_tag) = standard.get(key.as_str()) {
                let raw_val = v.as_string().unwrap_or_default();
                let expected = if key == "CreationDate" || key == "ModDate" {
                    pdf_date_to_iso8601(&raw_val).unwrap_or(raw_val)
                } else {
                    raw_val
                };
                if !xmp_xml.contains(xmp_tag) || !xmp_xml.contains(&xml_escape(&expected)) {
                    mismatches.push(format!("{key} vs {xmp_tag}"));
                }
            } else {
                unknown_keys.push(key);
            }
        }
    }

    let passed = unknown_keys.is_empty() && mismatches.is_empty();
    Ok(CheckItem {
        name: "Document /Info vs XMP consistency",
        passed,
        detail: if passed {
            "/Info keys match Catalog XMP".to_string()
        } else {
            format!("unknown_keys={unknown_keys:?}, mismatches={mismatches:?}")
        },
    })
}

fn check_actions(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let mut violations = Vec::new();
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    if let Some(names) = catalog.get_dict("Names").ok().flatten()
        && names.get_dict("JavaScript").ok().flatten().is_some()
    {
        violations.push("/Names/JavaScript".to_string());
    }
    if let Some(oa) = catalog.get_dict("OpenAction").ok().flatten()
        && oa.is_dict().unwrap_or(false)
        && !is_allowed_pdfa_action(&oa, 0)
    {
        violations.push("/OpenAction".to_string());
    }
    if let Some(acro) = catalog.get_dict("AcroForm").ok().flatten()
        && acro.get_dict("CO").ok().flatten().is_some()
    {
        violations.push("/AcroForm/CO".to_string());
    }
    walk_all_dicts(doc, |dict| {
        if dict.get_dict("AA").ok().flatten().is_some() {
            violations.push("/AA".to_string());
        }
        if dict.get_dict("JS").ok().flatten().is_some() {
            violations.push("/JS".to_string());
        }
        if let Some(a) = dict.get_dict("A").ok().flatten()
            && !is_allowed_pdfa_action(&a, 0)
        {
            let s = a
                .get_dict("S")
                .ok()
                .flatten()
                .and_then(|o| o.as_name().ok())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_else(|| "unknown".to_string());
            violations.push(format!("forbidden /A /S /{s}"));
        }
        Ok(())
    })?;

    Ok(CheckItem {
        name: "No JavaScript or forbidden actions",
        passed: violations.is_empty(),
        detail: if violations.is_empty() {
            "None found".to_string()
        } else {
            violations.join(", ")
        },
    })
}

fn check_external_and_embedded(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let mut violations = Vec::new();
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    if let Some(names) = catalog.get_dict("Names").ok().flatten()
        && names.get_dict("EmbeddedFiles").ok().flatten().is_some()
    {
        violations.push("/Names/EmbeddedFiles".to_string());
    }
    if catalog.get_dict("AF").ok().flatten().is_some() {
        violations.push("/Catalog/AF".to_string());
    }
    walk_all_dicts(doc, |dict| {
        if name_eq(dict, "Subtype", b"FileAttachment") {
            violations.push("/FileAttachment".to_string());
        }
        if dict.get_dict("EF").ok().flatten().is_some() {
            violations.push("/EF".to_string());
        }
        if dict.get_dict("OPI").ok().flatten().is_some() {
            violations.push("/OPI".to_string());
        }
        if dict.get_dict("Ref").ok().flatten().is_some() {
            violations.push("/Ref".to_string());
        }
        if dict.is_stream().unwrap_or(false)
            && (dict.get_dict("F").ok().flatten().is_some()
                || dict.get_dict("FFilter").ok().flatten().is_some()
                || dict.get_dict("FDecodeParms").ok().flatten().is_some())
        {
            violations.push("external stream /F".to_string());
        }
        Ok(())
    })?;

    Ok(CheckItem {
        name: "No external refs or non-PDF/A embedded files",
        passed: violations.is_empty(),
        detail: if violations.is_empty() {
            "None found".to_string()
        } else {
            violations.join(", ")
        },
    })
}

fn check_no_lzw(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let mut lzw_streams = 0usize;
    let xref_len = doc.xref_len().map_err(|e| e.to_string())?;
    for num in 1..xref_len {
        let Ok(num_i32) = i32::try_from(num) else {
            break;
        };
        if let Some(obj) = doc.xref_object(num_i32).map_err(|e| e.to_string())?
            && obj.is_stream().unwrap_or(false)
            && stream_has_lzw(&obj)
        {
            lzw_streams += 1;
        }
    }
    Ok(CheckItem {
        name: "No LZWDecode streams",
        passed: lzw_streams == 0,
        detail: format!("lzw_streams={lzw_streams}"),
    })
}

fn check_no_interpolate(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let mut bad_images = 0usize;
    walk_all_dicts(doc, |dict| {
        if name_eq(dict, "Subtype", b"Image")
            && let Some(interp) = dict.get_dict("Interpolate").ok().flatten()
            && interp.as_bool().unwrap_or(false)
        {
            bad_images += 1;
        }
        Ok(())
    })?;
    Ok(CheckItem {
        name: "No /Interpolate true on images",
        passed: bad_images == 0,
        detail: format!("images_with_interpolate_true={bad_images}"),
    })
}

fn check_transparency(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let mut issues = Vec::new();
    let mut uses_transparency = false;
    walk_all_dicts(doc, |dict| {
        if name_eq(dict, "Type", b"ExtGState") {
            if let Some(bm) = dict.get_dict("BM").ok().flatten() {
                if let Ok(name) = bm.as_name() {
                    if !STANDARD_BLEND_MODES.contains(&name.as_slice()) {
                        issues.push(format!(
                            "non-standard BM {}",
                            String::from_utf8_lossy(&name)
                        ));
                    }
                    if name != b"Normal" && name != b"Compatible" {
                        uses_transparency = true;
                    }
                } else if bm.is_array().unwrap_or(false) {
                    uses_transparency = true;
                    for idx in 0..bm.len().unwrap_or(0) {
                        if let Ok(Some(item)) = bm.get_array(idx as i32)
                            && let Ok(name) = item.as_name()
                            && !STANDARD_BLEND_MODES.contains(&name.as_slice())
                        {
                            issues.push(format!(
                                "non-standard BM {}",
                                String::from_utf8_lossy(&name)
                            ));
                        }
                    }
                }
            }
            for k in ["ca", "CA"] {
                if let Some(v) = dict.get_dict(k).ok().flatten()
                    && let Ok(f) = v.as_float()
                    && (f - 1.0).abs() > f32::EPSILON
                {
                    uses_transparency = true;
                }
            }
            if let Some(sm) = dict.get_dict("SMask").ok().flatten()
                && sm.as_name().ok().as_deref() != Some(b"None")
            {
                uses_transparency = true;
                if sm.is_dict().unwrap_or(false)
                    && let Some(g) = sm.get_dict("G").ok().flatten()
                {
                    let ok = g
                        .get_dict("Group")
                        .ok()
                        .flatten()
                        .is_some_and(|grp| name_eq(&grp, "S", b"Transparency"));
                    if !ok {
                        issues.push("SMask /G lacks /Group /S /Transparency".to_string());
                    }
                }
            }
            if dict.get_dict("TR").ok().flatten().is_some() {
                issues.push("ExtGState has /TR".to_string());
            }
            if let Some(tr2) = dict.get_dict("TR2").ok().flatten()
                && tr2.as_name().ok().as_deref() != Some(b"Default")
            {
                issues.push("ExtGState has non-Default /TR2".to_string());
            }
        }
        Ok(())
    })?;

    Ok(CheckItem {
        name: "Transparency & blend modes",
        passed: issues.is_empty(),
        detail: if issues.is_empty() {
            format!("Compliant (uses_transparency={uses_transparency})")
        } else {
            issues.join(", ")
        },
    })
}

fn check_annotations_and_acroform(doc: &MuPdfDocument) -> Result<CheckItem, String> {
    let mut issues = Vec::new();
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    if let Some(acro) = catalog.get_dict("AcroForm").ok().flatten() {
        if let Some(na) = acro.get_dict("NeedAppearances").ok().flatten()
            && na.as_bool().unwrap_or(false)
        {
            issues.push("/AcroForm/NeedAppearances is true".to_string());
        }
        if acro.get_dict("XFA").ok().flatten().is_some() {
            issues.push("/AcroForm/XFA present".to_string());
        }
    }

    for page_idx in 0..doc.page_count().map_err(|e| e.to_string())? {
        let page = doc.find_page(page_idx).map_err(|e| e.to_string())?;
        let Some(annots) = page.get_dict("Annots").ok().flatten() else {
            continue;
        };
        if !annots.is_array().unwrap_or(false) {
            continue;
        }
        for idx in 0..annots.len().unwrap_or(0) {
            let Some(annot) = annots.get_array(idx as i32).ok().flatten() else {
                continue;
            };
            let subtype = annot
                .get_dict("Subtype")
                .ok()
                .flatten()
                .and_then(|s| s.as_name().ok())
                .unwrap_or_default();
            if matches!(
                subtype.as_slice(),
                b"RichMedia" | b"Screen" | b"Movie" | b"Sound" | b"3D"
            ) {
                issues.push(format!(
                    "page {} forbidden annot subtype {}",
                    page_idx + 1,
                    String::from_utf8_lossy(&subtype)
                ));
            }
            if let Some(flags_obj) = annot.get_dict("F").ok().flatten()
                && let Ok(flags) = flags_obj.as_int()
                && flags & (1 | 2 | 32 | 256) != 0
            {
                issues.push(format!(
                    "page {} annot has forbidden flags {flags}",
                    page_idx + 1
                ));
            }
            if subtype != b"Popup" && subtype != b"Link" {
                let has_ap_n = annot
                    .get_dict("AP")
                    .ok()
                    .flatten()
                    .and_then(|ap| ap.get_dict("N").ok().flatten())
                    .is_some();
                if !has_ap_n {
                    issues.push(format!(
                        "page {} {} annot missing /AP /N",
                        page_idx + 1,
                        String::from_utf8_lossy(&subtype)
                    ));
                }
            }
        }
    }

    Ok(CheckItem {
        name: "Annotations & AcroForm",
        passed: issues.is_empty(),
        detail: if issues.is_empty() {
            "Compliant".to_string()
        } else {
            issues.join("; ")
        },
    })
}
