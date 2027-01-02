//! Serializing exported form field values into FDF, XFDF, XML, and CSV (B9-05, #905, ADR 0042).
//!
//! Pure formatting with no I/O and no `unsafe`. The main process calls these functions on
//! validated [`ExportedFormData`] produced by the document's sandboxed worker; keeping them here
//! also allows `pdf_worker` integration tests to verify every format with MuPDF and `quick-xml`
//! without adding dependencies to the main process.
//!
//! Privacy guarantees (ADR 0042):
//! - Only the base file name (never a directory path) is written into FDF `/F` and XFDF `<f href>`.
//! - No `/ID`, `<ids>`, author, timestamps, actions, or scripts are ever written.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::text::is_invisible_format;
use crate::types::FieldKind;
use crate::worker::ExportedFormData;

/// File format of form data, exported or imported (B9-05, #905, ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FormDataFormat {
    /// Forms Data Format (`%FDF-1.2`, `.fdf`).
    Fdf,
    /// XML Forms Data Format (ISO 19444-1, `.xfdf`).
    Xfdf,
    /// Acrobat "Export Data" XML (`.xml`).
    Xml,
    /// Comma-Separated Values (RFC 4180, UTF-8 with BOM, `.csv`).
    Csv,
}

impl FormDataFormat {
    /// Resolves the export format from the chosen file's extension, falling back to the 1-based
    /// save-dialog filter index (`1 = FDF`, `2 = XFDF`, `3 = XML`, `4 = CSV`).
    pub fn from_path_or_filter(path: &Path, filter_index: u32) -> Self {
        Self::from_extension(path).unwrap_or(match filter_index {
            2 => Self::Xfdf,
            3 => Self::Xml,
            4 => Self::Csv,
            _ => Self::Fdf,
        })
    }

    /// The format the extension of `path` names, in any letter case.
    pub fn from_extension(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        [
            ("fdf", Self::Fdf),
            ("xfdf", Self::Xfdf),
            ("xml", Self::Xml),
            ("csv", Self::Csv),
        ]
        .into_iter()
        .find(|(name, _)| ext.eq_ignore_ascii_case(name))
        .map(|(_, format)| format)
    }
}

/// Serializes `data` into the requested `format`. `file_name` is reduced to its base file name
/// (never a path) for FDF `/F` and XFDF `<f href>`.
pub fn serialize(data: &ExportedFormData, file_name: &str, format: FormDataFormat) -> Vec<u8> {
    match format {
        FormDataFormat::Fdf => to_fdf(data, file_name),
        FormDataFormat::Xfdf => to_xfdf(data, file_name),
        FormDataFormat::Xml => to_xml(data),
        FormDataFormat::Csv => to_csv(data),
    }
}

/// One node in the `.`-delimited field hierarchy shared by FDF, XFDF, and XML.
struct FieldNode<'a> {
    segment: &'a str,
    value: Option<(FieldKind, &'a str)>,
    kids: Vec<FieldNode<'a>>,
}

fn build_tree(data: &ExportedFormData) -> Vec<FieldNode<'_>> {
    let mut roots: Vec<FieldNode<'_>> = Vec::new();
    for field in &data.fields {
        let mut segments = field.name.split('.').filter(|s| !s.is_empty());
        let Some(first) = segments.next() else {
            continue;
        };
        let mut current = find_or_insert(&mut roots, first);
        for seg in segments {
            current = find_or_insert(&mut current.kids, seg);
        }
        current.value = Some((field.kind, field.value.as_str()));
    }
    roots
}

fn find_or_insert<'a, 'b>(
    nodes: &'b mut Vec<FieldNode<'a>>,
    segment: &'a str,
) -> &'b mut FieldNode<'a> {
    if let Some(pos) = nodes.iter().position(|n| n.segment == segment) {
        return &mut nodes[pos];
    }
    nodes.push(FieldNode {
        segment,
        value: None,
        kids: Vec::new(),
    });
    nodes.last_mut().expect("just pushed")
}

/// Strips directory components, control characters, and invisible formatting characters from
/// `file_name` so only a clean base file name is written into FDF `/F` or XFDF `<f href>`.
fn base_file_name(file_name: &str) -> String {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    base.chars()
        .filter(|&c| !c.is_control() && !is_invisible_format(c))
        .collect()
}

/// Formats `data` as `%FDF-1.2` (ADR 0042).
///
/// - Strings (`/T`, `/F`, and text/choice `/V`) are encoded as UTF-16BE with BOM hex strings
///   (`<FEFF...>`).
/// - Check box and radio button `/V` values are PDF Name objects with `#XX` escaping for
///   delimiters, `#`, and bytes outside printable ASCII (`0x21..=0x7E`).
/// - Hierarchical names (split on `.`) become nested `/Kids [...]` arrays.
/// - Contains no `/ID`, author, timestamps, actions, or scripts.
pub fn to_fdf(data: &ExportedFormData, file_name: &str) -> Vec<u8> {
    let tree = build_tree(data);
    let base = base_file_name(file_name);

    let mut out = String::new();
    out.push_str("%FDF-1.2\n");
    out.push_str("1 0 obj\n");
    out.push_str("<< /FDF << /Fields [\n");
    for node in &tree {
        write_fdf_node(&mut out, node);
    }
    out.push(']');
    if !base.is_empty() {
        out.push_str(" /F ");
        write_pdf_utf16be_hex(&mut out, &base);
    }
    out.push_str(" >> >>\n");
    out.push_str("endobj\n");
    out.push_str("trailer\n");
    out.push_str("<< /Root 1 0 R >>\n");
    out.push_str("%%EOF\n");
    out.into_bytes()
}

fn write_fdf_node(out: &mut String, node: &FieldNode<'_>) {
    out.push_str("<< /T ");
    write_pdf_utf16be_hex(out, node.segment);
    if let Some((kind, value)) = node.value {
        out.push_str(" /V ");
        match kind {
            FieldKind::Checkbox | FieldKind::Radio => write_pdf_name(out, value),
            FieldKind::Text | FieldKind::Combo | FieldKind::List => {
                write_pdf_utf16be_hex(out, value);
            }
        }
    }
    if !node.kids.is_empty() {
        out.push_str(" /Kids [\n");
        for kid in &node.kids {
            write_fdf_node(out, kid);
        }
        out.push(']');
    }
    out.push_str(" >>\n");
}

fn write_pdf_utf16be_hex(out: &mut String, text: &str) {
    out.push_str("<FEFF");
    for unit in text.encode_utf16() {
        let _ = write!(out, "{unit:04X}");
    }
    out.push('>');
}

fn write_pdf_name(out: &mut String, name: &str) {
    out.push('/');
    for byte in name.bytes() {
        let needs_escape = !(0x21..=0x7E).contains(&byte)
            || matches!(
                byte,
                b'#' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
            );
        if needs_escape {
            let _ = write!(out, "#{byte:02X}");
        } else {
            out.push(char::from(byte));
        }
    }
}

/// Drops characters disallowed in XML 1.0 and normalizes CRLF/CR to LF.
fn clean_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\u{0000}'..='\u{0008}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000E}'..='\u{001F}'
            | '\u{FFFE}'
            | '\u{FFFF}' => {}
            valid => out.push(valid),
        }
    }
    out
}

fn escape_xml_attr(s: &str) -> String {
    let cleaned = clean_xml_text(s);
    let mut out = String::with_capacity(cleaned.len());
    for c in cleaned.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_xml_text(s: &str) -> String {
    let cleaned = clean_xml_text(s);
    let mut out = String::with_capacity(cleaned.len());
    for c in cleaned.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// Formats `data` as ISO 19444-1 XFDF (`<xfdf xmlns="http://ns.adobe.com/xfdf/">`, UTF-8 without
/// BOM, ADR 0042).
///
/// Contains `<f href="base_name"/>` and hierarchical `<fields><field name="..."><value>...</value>`,
/// with no `<ids>`, `<annots>`, paths, author, or timestamps.
pub fn to_xfdf(data: &ExportedFormData, file_name: &str) -> Vec<u8> {
    let tree = build_tree(data);
    let base = base_file_name(file_name);

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<xfdf xmlns=\"http://ns.adobe.com/xfdf/\" xml:space=\"preserve\">\n");
    if !base.is_empty() {
        out.push_str("<f href=\"");
        out.push_str(&escape_xml_attr(&base));
        out.push_str("\"/>\n");
    }
    out.push_str("<fields>\n");
    for node in &tree {
        write_xfdf_node(&mut out, node);
    }
    out.push_str("</fields>\n");
    out.push_str("</xfdf>\n");
    out.into_bytes()
}

fn write_xfdf_node(out: &mut String, node: &FieldNode<'_>) {
    out.push_str("<field name=\"");
    out.push_str(&escape_xml_attr(node.segment));
    out.push_str("\">");
    if let Some((_, value)) = node.value {
        out.push_str("<value>");
        out.push_str(&escape_xml_text(value));
        out.push_str("</value>");
    }
    if !node.kids.is_empty() {
        out.push('\n');
        for kid in &node.kids {
            write_xfdf_node(out, kid);
        }
    }
    out.push_str("</field>\n");
}

/// Whether `c` is a valid XML 1.0 Fifth Edition `NameStartChar` excluding `:` (NCName start).
fn is_xml_ncname_start(c: char) -> bool {
    c.is_ascii_alphabetic()
        || c == '_'
        || matches!(
            c,
            '\u{00C0}'..='\u{00D6}'
                | '\u{00D8}'..='\u{00F6}'
                | '\u{00F8}'..='\u{02FF}'
                | '\u{0370}'..='\u{037D}'
                | '\u{037F}'..='\u{1FFF}'
                | '\u{200C}'..='\u{200D}'
                | '\u{2070}'..='\u{218F}'
                | '\u{2C00}'..='\u{2FEF}'
                | '\u{3001}'..='\u{D7FF}'
                | '\u{F900}'..='\u{FDCF}'
                | '\u{FDF0}'..='\u{FFFD}'
                | '\u{10000}'..='\u{EFFFF}'
        )
}

/// Whether `c` is a valid XML 1.0 Fifth Edition `NameChar` excluding `:` (NCName character).
fn is_xml_ncname_char(c: char) -> bool {
    is_xml_ncname_start(c)
        || c == '-'
        || c == '.'
        || c.is_ascii_digit()
        || c == '\u{00B7}'
        || matches!(c, '\u{0300}'..='\u{036F}' | '\u{203F}'..='\u{2040}')
}

fn starts_with_xml_reserved(s: &str) -> bool {
    s.len() >= 3 && s.as_bytes()[..3].eq_ignore_ascii_case(b"xml")
}

/// Converts a PDF field name segment into a valid XML 1.0 NCName element tag (ADR 0042).
///
/// Rules:
/// 1. If `segment` is already a non-empty XML 1.0 NCName (no `:`) and does not start with
///    `xml` (case-insensitive), it is returned unchanged with `rewritten = false`.
/// 2. Otherwise, every character that is not a valid XML 1.0 NCName character (including spaces,
///    punctuation such as `/`, `[`, `]`, `<`, `&`, and `:`) is replaced by `_`. If the result is
///    empty, does not start with a valid XML NCName start character (e.g. starts with a digit or
///    `-`), or starts with `xml` (case-insensitive), a leading `_` is prepended. Returns
///    `(tag, true)`, and the caller writes the original segment in `xfdf:original="..."`.
pub fn xml_element_name(segment: &str) -> (String, bool) {
    let cleaned = clean_xml_text(segment);
    let mut chars = cleaned.chars();
    let is_valid = matches!(chars.next(), Some(first) if is_xml_ncname_start(first))
        && chars.all(is_xml_ncname_char)
        && !starts_with_xml_reserved(&cleaned);
    if is_valid && cleaned == segment {
        return (cleaned, false);
    }
    let mut rewritten = String::with_capacity(cleaned.len() + 1);
    for c in cleaned.chars() {
        if is_xml_ncname_char(c) {
            rewritten.push(c);
        } else {
            rewritten.push('_');
        }
    }
    let needs_prefix = rewritten
        .chars()
        .next()
        .is_none_or(|first| !is_xml_ncname_start(first))
        || starts_with_xml_reserved(&rewritten);
    if needs_prefix {
        rewritten.insert(0, '_');
    }
    (rewritten, true)
}

/// Formats `data` as Acrobat "Export Data" XML (UTF-8 without BOM, ADR 0042).
///
/// Each `.`-delimited segment becomes a nested element under `<fields>`. When a segment is not a
/// valid XML NCName, the element name is rewritten by [`xml_element_name`] and the exact original
/// segment is preserved in `xfdf:original="..."` (namespace
/// `http://ns.adobe.com/xfdf-transition/`).
pub fn to_xml(data: &ExportedFormData) -> Vec<u8> {
    let tree = build_tree(data);

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(
        "<fields xmlns:xfdf=\"http://ns.adobe.com/xfdf-transition/\" xml:space=\"preserve\">\n",
    );
    for node in &tree {
        write_xml_node(&mut out, node);
    }
    out.push_str("</fields>\n");
    out.into_bytes()
}

fn write_xml_node(out: &mut String, node: &FieldNode<'_>) {
    let (tag, rewritten) = xml_element_name(node.segment);
    out.push('<');
    out.push_str(&tag);
    if rewritten {
        out.push_str(" xfdf:original=\"");
        out.push_str(&escape_xml_attr(node.segment));
        out.push('"');
    }
    out.push('>');
    if let Some((_, value)) = node.value {
        out.push_str(&escape_xml_text(value));
    }
    if !node.kids.is_empty() {
        out.push('\n');
        for kid in &node.kids {
            write_xml_node(out, kid);
        }
    }
    out.push_str("</");
    out.push_str(&tag);
    out.push_str(">\n");
}

/// Leading characters that spreadsheets interpret as formula or command starters (ADR 0043).
const CSV_FORMULA_TRIGGERS: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];

/// Returns `true` when `cell` starts with a spreadsheet formula trigger character, or with one or
/// more `'` characters followed by a trigger character (ADR 0043).
fn needs_csv_formula_guard(cell: &str) -> bool {
    cell.trim_start_matches('\'')
        .starts_with(CSV_FORMULA_TRIGGERS)
}

/// Guards a CSV cell against spreadsheet formula injection by prepending a single `'` when it
/// starts with `=`, `+`, `-`, `@`, Tab (`\t`), or CR (`\r`), or when it starts with one or more
/// `'` followed by one of those trigger characters so the guard is reversible (ADR 0043).
///
/// Applied to both header names and field values before RFC 4180 quoting.
pub fn guard_csv_cell(cell: &str) -> Cow<'_, str> {
    if needs_csv_formula_guard(cell) {
        let mut guarded = String::with_capacity(cell.len() + 1);
        guarded.push('\'');
        guarded.push_str(cell);
        Cow::Owned(guarded)
    } else {
        Cow::Borrowed(cell)
    }
}

/// Reverses [`guard_csv_cell`] by stripping one leading `'` from cells that start with one or more
/// `'` followed by a spreadsheet formula trigger (`=`, `+`, `-`, `@`, Tab, or CR), leaving all
/// other cells unchanged (ADR 0043).
///
/// Used by CSV form-data import (the second PR for #905).
pub fn unguard_csv_cell(cell: &str) -> &str {
    if cell.starts_with('\'') && needs_csv_formula_guard(cell) {
        &cell[1..]
    } else {
        cell
    }
}

/// Formats `data` as RFC 4180 CSV in UTF-8 with BOM (so Excel displays CJK correctly, ADR 0042).
///
/// Row 1 holds the fully qualified field names; row 2 holds their values. Every cell passes
/// through [`guard_csv_cell`] before RFC 4180 quoting so spreadsheets do not treat exported cells
/// as formulas (ADR 0043).
pub fn to_csv(data: &ExportedFormData) -> Vec<u8> {
    let mut out = String::from("\u{FEFF}");
    for (idx, field) in data.fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_csv_cell(&mut out, &field.name);
    }
    out.push_str("\r\n");
    for (idx, field) in data.fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_csv_cell(&mut out, &field.value);
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn write_csv_cell(out: &mut String, value: &str) {
    let guarded = guard_csv_cell(value);
    let needs_quotes = guarded.contains([',', '"', '\r', '\n']);
    if !needs_quotes {
        out.push_str(&guarded);
        return;
    }
    out.push('"');
    for c in guarded.chars() {
        if c == '"' {
            out.push_str("\"\"");
        } else {
            out.push(c);
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::ExportedFormField;

    /// Strict RFC 4180 CSV parser used to verify CSV round-tripping in tests.
    fn parse_rfc4180_csv(bytes: &[u8]) -> Result<Vec<Vec<String>>, String> {
        let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        let text = text
            .strip_prefix('\u{FEFF}')
            .ok_or_else(|| "missing UTF-8 BOM".to_owned())?;
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut chars = text.chars().peekable();
        loop {
            if chars.peek().is_none() {
                if !row.is_empty() {
                    rows.push(row);
                }
                break;
            }
            let cell = if chars.peek() == Some(&'"') {
                chars.next();
                let mut val = String::new();
                loop {
                    match chars.next() {
                        Some('"') => {
                            if chars.peek() == Some(&'"') {
                                chars.next();
                                val.push('"');
                            } else {
                                break;
                            }
                        }
                        Some(c) => val.push(c),
                        None => return Err("unterminated quoted CSV field".to_owned()),
                    }
                }
                val
            } else {
                let mut val = String::new();
                while let Some(&c) = chars.peek() {
                    if matches!(c, ',' | '\r' | '\n') {
                        break;
                    }
                    if c == '"' {
                        return Err("unexpected quote in unquoted CSV field".to_owned());
                    }
                    val.push(c);
                    chars.next();
                }
                val
            };
            row.push(cell);
            match chars.peek() {
                Some(&',') => {
                    chars.next();
                }
                Some(&'\r') => {
                    chars.next();
                    if chars.next() != Some('\n') {
                        return Err("expected CRLF in CSV".to_owned());
                    }
                    rows.push(std::mem::take(&mut row));
                }
                Some(&'\n') => {
                    chars.next();
                    rows.push(std::mem::take(&mut row));
                }
                None => {
                    rows.push(std::mem::take(&mut row));
                    break;
                }
                Some(other) => return Err(format!("unexpected char after CSV field: {other:?}")),
            }
        }
        Ok(rows)
    }

    fn sample_data() -> ExportedFormData {
        ExportedFormData {
            fields: vec![
                ExportedFormField {
                    name: "name".to_owned(),
                    kind: FieldKind::Text,
                    value: "林小明 <\"A\" & 'B'> )\\".to_owned(),
                },
                ExportedFormField {
                    name: "notes".to_owned(),
                    kind: FieldKind::Text,
                    value: "line 1\nline 2, \"quoted\"".to_owned(),
                },
                ExportedFormField {
                    name: "agree".to_owned(),
                    kind: FieldKind::Checkbox,
                    value: "Yes #1 (OK)".to_owned(),
                },
                ExportedFormField {
                    name: "size".to_owned(),
                    kind: FieldKind::Radio,
                    value: "Medium".to_owned(),
                },
                ExportedFormField {
                    name: "person.中文欄位".to_owned(),
                    kind: FieldKind::Text,
                    value: "臺北市".to_owned(),
                },
                ExportedFormField {
                    name: "person.1st addr/zip".to_owned(),
                    kind: FieldKind::Combo,
                    value: "TW".to_owned(),
                },
                ExportedFormField {
                    name: "xmlField".to_owned(),
                    kind: FieldKind::List,
                    value: "banana".to_owned(),
                },
            ],
            truncated: false,
            several_choices: 0,
        }
    }

    #[test]
    fn format_resolution_prefers_extension_and_falls_back_to_filter_index() {
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("out.xfdf"), 1),
            FormDataFormat::Xfdf
        );
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("OUT.XML"), 1),
            FormDataFormat::Xml
        );
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("out.csv"), 1),
            FormDataFormat::Csv
        );
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("out.fdf"), 4),
            FormDataFormat::Fdf
        );
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("out"), 1),
            FormDataFormat::Fdf
        );
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("out"), 2),
            FormDataFormat::Xfdf
        );
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("out"), 3),
            FormDataFormat::Xml
        );
        assert_eq!(
            FormDataFormat::from_path_or_filter(Path::new("out"), 4),
            FormDataFormat::Csv
        );
    }

    #[test]
    fn fdf_uses_utf16be_hex_names_hierarchy_and_omits_paths_and_ids() {
        let data = sample_data();
        let bytes = to_fdf(&data, r"C:\Users\SecretUser\Documents\申請表 (1).pdf");
        let text = std::str::from_utf8(&bytes).expect("FDF must be pure ASCII UTF-8");

        assert!(text.starts_with("%FDF-1.2\n1 0 obj\n<< /FDF << /Fields [\n"));
        assert!(text.ends_with("endobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n"));
        // Checkbox / radio values are PDF names with #XX escaping for spaces, #, parentheses.
        assert!(text.contains("/V /Yes#20#231#20#28OK#29"));
        assert!(text.contains("/V /Medium"));
        // Hierarchical /Kids for `person.*`.
        assert!(text.contains("/Kids [\n"));
        // Privacy: no directory path, no /ID, no /JavaScript, no /A, no /AA.
        assert!(!text.contains("SecretUser"));
        assert!(!text.contains("/ID"));
        assert!(!text.contains("/JavaScript"));
        assert!(!text.contains("/AA"));
        // /F contains only base filename encoded in UTF-16BE hex.
        let mut expected_f = String::from("/F ");
        write_pdf_utf16be_hex(&mut expected_f, "申請表 (1).pdf");
        assert!(text.contains(&expected_f));
    }

    #[test]
    fn xfdf_escapes_all_special_chars_builds_hierarchy_and_omits_private_data() {
        let data = sample_data();
        let bytes = to_xfdf(&data, r"C:\Users\SecretUser\form & <1>.pdf");
        let text = std::str::from_utf8(&bytes).expect("XFDF is UTF-8");

        assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(text.contains("<xfdf xmlns=\"http://ns.adobe.com/xfdf/\" xml:space=\"preserve\">"));
        assert!(text.contains("<f href=\"form &amp; &lt;1&gt;.pdf\"/>"));
        assert!(text.contains(
            "<field name=\"name\"><value>林小明 &lt;\"A\" &amp; 'B'&gt; )\\</value></field>"
        ));
        assert!(
            text.contains(
                "<field name=\"notes\"><value>line 1\nline 2, \"quoted\"</value></field>"
            )
        );
        assert!(text.contains("<field name=\"person\">\n<field name=\"中文欄位\"><value>臺北市</value></field>\n<field name=\"1st addr/zip\"><value>TW</value></field>\n</field>"));
        assert!(!text.contains("SecretUser"));
        assert!(!text.contains("<ids"));
        assert!(!text.contains("<annots"));
    }

    #[test]
    fn xml_rewrites_invalid_element_names_and_preserves_original_attribute() {
        assert_eq!(xml_element_name("name"), ("name".to_owned(), false));
        assert_eq!(xml_element_name("中文欄位"), ("中文欄位".to_owned(), false));
        assert_eq!(
            xml_element_name("1st addr/zip"),
            ("_1st_addr_zip".to_owned(), true)
        );
        assert_eq!(xml_element_name("xmlField"), ("_xmlField".to_owned(), true));
        assert_eq!(xml_element_name("a:b<c>&d"), ("a_b_c__d".to_owned(), true));
        assert_eq!(xml_element_name("-dash"), ("_-dash".to_owned(), true));

        let data = sample_data();
        let bytes = to_xml(&data);
        let text = std::str::from_utf8(&bytes).expect("XML is UTF-8");
        assert!(text.contains("<中文欄位>臺北市</中文欄位>"));
        assert!(text.contains("<_1st_addr_zip xfdf:original=\"1st addr/zip\">TW</_1st_addr_zip>"));
        assert!(text.contains("<_xmlField xfdf:original=\"xmlField\">banana</_xmlField>"));
        assert!(!text.contains("<ids"));
        assert!(!text.contains("<f "));
    }

    #[test]
    fn csv_has_utf8_bom_and_roundtrips_with_rfc4180_parser() {
        let data = sample_data();
        let bytes = to_csv(&data);
        assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));

        let rows = parse_rfc4180_csv(&bytes).expect("valid RFC 4180 CSV");
        assert_eq!(rows.len(), 2);
        let expected_names: Vec<String> = data.fields.iter().map(|f| f.name.clone()).collect();
        let expected_values: Vec<String> = data.fields.iter().map(|f| f.value.clone()).collect();
        assert_eq!(rows[0], expected_names);
        assert_eq!(rows[1], expected_values);
    }

    #[test]
    fn csv_guards_every_formula_trigger_in_names_and_values() {
        // Explicit trigger list independent of production constant so negative control fails if
        // any trigger is removed from CSV_FORMULA_TRIGGERS (ADR 0043).
        const TRIGGERS: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];
        for ch in TRIGGERS {
            let name = format!("{ch}name");
            let value = format!("{ch}1+1");
            let data = ExportedFormData {
                fields: vec![ExportedFormField {
                    name: name.clone(),
                    kind: FieldKind::Text,
                    value: value.clone(),
                }],
                truncated: false,
                several_choices: 0,
            };
            let bytes = to_csv(&data);
            let rows = parse_rfc4180_csv(&bytes).expect("valid RFC 4180 CSV");
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0], vec![format!("'{name}")]);
            assert_eq!(rows[1], vec![format!("'{value}")]);
            assert_eq!(unguard_csv_cell(&rows[0][0]), name);
            assert_eq!(unguard_csv_cell(&rows[1][0]), value);
        }
    }

    #[test]
    fn csv_leaves_non_triggers_unchanged_and_guards_apostrophe_prefixed_triggers() {
        let unchanged = [
            "", "a=b", "'Tis", "1-2", "中文", "\n=1", "\nhello", "＝1", "|cmd", "%foo", "'", "'''",
            "''Tis",
        ];
        for s in unchanged {
            assert!(
                matches!(guard_csv_cell(s), Cow::Borrowed(b) if b == s),
                "expected {s:?} to remain borrowed unchanged"
            );
            assert_eq!(unguard_csv_cell(s), s);

            let as_val = ExportedFormData {
                fields: vec![ExportedFormField {
                    name: "f".to_owned(),
                    kind: FieldKind::Text,
                    value: s.to_owned(),
                }],
                truncated: false,
                several_choices: 0,
            };
            let rows = parse_rfc4180_csv(&to_csv(&as_val)).expect("valid CSV");
            assert_eq!(rows, vec![vec!["f"], vec![s]]);

            let as_name = ExportedFormData {
                fields: vec![ExportedFormField {
                    name: s.to_owned(),
                    kind: FieldKind::Text,
                    value: "v".to_owned(),
                }],
                truncated: false,
                several_choices: 0,
            };
            let rows = parse_rfc4180_csv(&to_csv(&as_name)).expect("valid CSV");
            assert_eq!(rows, vec![vec![s], vec!["v"]]);
        }

        let apostrophe_cases = [("'=1", "''=1"), ("''+x", "'''+x")];
        for (input, expected) in apostrophe_cases {
            assert_eq!(guard_csv_cell(input).as_ref(), expected);
            assert_eq!(unguard_csv_cell(expected), input);

            let data = ExportedFormData {
                fields: vec![ExportedFormField {
                    name: input.to_owned(),
                    kind: FieldKind::Text,
                    value: input.to_owned(),
                }],
                truncated: false,
                several_choices: 0,
            };
            let rows = parse_rfc4180_csv(&to_csv(&data)).expect("valid CSV");
            assert_eq!(rows, vec![vec![expected], vec![expected]]);
            assert_eq!(unguard_csv_cell(&rows[0][0]), input);
            assert_eq!(unguard_csv_cell(&rows[1][0]), input);
        }
    }

    #[test]
    fn csv_formula_guard_exhaustive_up_to_length_four() {
        const TRIGGERS: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];
        const ALPHABET: [char; 11] = ['\'', '=', '+', '-', '@', '\t', '\r', 'a', ',', '"', '\n'];

        fn check_cell(raw: &str, roundtripped: &str) {
            assert_eq!(
                unguard_csv_cell(roundtripped),
                raw,
                "unguard must invert guard for {raw:?} (got {roundtripped:?})"
            );
            assert!(
                !roundtripped.starts_with(TRIGGERS),
                "guarded cell must not start with a trigger for {raw:?} (got {roundtripped:?})"
            );
            assert!(
                roundtripped == raw || roundtripped.strip_prefix('\'') == Some(raw),
                "guarded cell must equal raw or '\\'' + raw for {raw:?} (got {roundtripped:?})"
            );
        }

        fn visit(buf: &mut String, remaining: usize, count: &mut usize) {
            if remaining == 0 {
                *count += 1;

                let as_value = ExportedFormData {
                    fields: vec![ExportedFormField {
                        name: "f".to_owned(),
                        kind: FieldKind::Text,
                        value: buf.clone(),
                    }],
                    truncated: false,
                    several_choices: 0,
                };
                let rows = parse_rfc4180_csv(&to_csv(&as_value)).expect("valid CSV as value");
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0], vec!["f"]);
                assert_eq!(rows[1].len(), 1);
                check_cell(buf, &rows[1][0]);

                let as_name = ExportedFormData {
                    fields: vec![ExportedFormField {
                        name: buf.clone(),
                        kind: FieldKind::Text,
                        value: "v".to_owned(),
                    }],
                    truncated: false,
                    several_choices: 0,
                };
                let rows = parse_rfc4180_csv(&to_csv(&as_name)).expect("valid CSV as name");
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].len(), 1);
                assert_eq!(rows[1], vec!["v"]);
                check_cell(buf, &rows[0][0]);
                return;
            }
            for ch in ALPHABET {
                buf.push(ch);
                visit(buf, remaining - 1, count);
                buf.pop();
            }
        }

        let mut buf = String::with_capacity(4);
        let mut count = 0usize;
        for len in 0..=4 {
            visit(&mut buf, len, &mut count);
        }
        assert_eq!(count, 1 + 11 + 121 + 1_331 + 14_641);
    }
}
