//! An Excel workbook (.xlsx) of the tables of some pages (#964,
//! docs/architecture/xlsx-export.md): a sheet for each table the Word export would find
//! (`docx/layout.rs`), with its merged cells, the widths of its columns and what is in its cells.
//!
//! What a cell says comes from a document nobody vouches for, and a spreadsheet can compute. So
//! nothing is written that does: no formula (`<f>`), link, macro, name or reference to another
//! file. Text goes into the shared strings, which Excel never reads as a formula, and only what
//! can be nothing but a number is one ([`number`]). As in the Word export, nothing says who made
//! the file, with what, or when, and the same pages give the same bytes.
//!
//! Every limit is an error: nothing of a table that was found is left out. What is found is another
//! matter. A table without borders is told by how its text stands, so all or some of its rows may be
//! missed, and the text around tables and the pictures in them are not written. The export dialog
//! says so.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write;

use ipc_contract::worker::SheetNames;

use super::docx::{
    MAX_TABLE_CELLS, MAX_TABLE_COLS, MAX_TABLE_ROWS, TableGrid, XML_HEADER, escape, page_size,
    page_tables,
};
use super::{EngineError, PdfDocument};
use crate::zip::Archive;

/// The most the workbook may take once written, in bytes.
pub const MAX_XLSX_BYTES: usize = 64 * 1024 * 1024;
/// The most tables, a sheet each. Excel has no limit but memory.
const MAX_SHEETS: usize = 1_000;
/// What Excel allows: characters (UTF-16 units) and line breaks in a cell, characters in the name of
/// a sheet, rows and columns.
const MAX_CELL_CHARS: usize = 32_767;
const MAX_CELL_BREAKS: usize = 253;
const MAX_SHEET_NAME_CHARS: usize = 31;
const EXCEL_ROWS: usize = 1_048_576;
const EXCEL_COLS: usize = 16_384;
/// A table has far fewer rows and columns than a sheet may.
const _: () = assert!(MAX_TABLE_ROWS <= EXCEL_ROWS && MAX_TABLE_COLS <= EXCEL_COLS);
/// Excel keeps 15 digits of a number, and changes the rest to 0.
const MAX_DIGITS: usize = 15;

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const RELATIONSHIPS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PACKAGE: &str = "http://schemas.openxmlformats.org/package/2006";

/// The formats of the cells in `STYLES` (its `cellXfs`, counted from 0).
const STYLE_TEXT: u32 = 1;
/// Text that would be a formula if it were typed: Excel keeps it text when the cell is edited too.
const STYLE_QUOTED: u32 = 2;
/// A number as Excel shows it itself, and with two decimals (`1.10`), commas (`1,234`) or both, in
/// the formats 2, 3 and 4 that every spreadsheet has.
const STYLE_NUMBER: u32 = 3;
const STYLE_DECIMALS: u32 = 4;
const STYLE_COMMAS: u32 = 5;
const STYLE_COMMAS_DECIMALS: u32 = 6;
const STYLE_LONG: u32 = 7;
/// Digits of a whole number from which on it has `STYLE_LONG`: Excel's general format shows one of
/// 12 as `1.23457E+11`.
const LONG_DIGITS: usize = 11;

/// The standard font of Excel, and lines that wrap and begin at the top of the cell.
const STYLES: &str = "<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
<fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/><family val=\"2\"/></font></fonts>\
<fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills>\
<borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
<cellXfs count=\"8\">\
<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>\
<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyAlignment=\"1\"><alignment vertical=\"top\" wrapText=\"1\"/></xf>\
<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" quotePrefix=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\" wrapText=\"1\"/></xf>\
<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyAlignment=\"1\"><alignment vertical=\"top\"/></xf>\
<xf numFmtId=\"2\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\"/></xf>\
<xf numFmtId=\"3\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\"/></xf>\
<xf numFmtId=\"4\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\"/></xf>\
<xf numFmtId=\"1\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\" applyAlignment=\"1\"><alignment vertical=\"top\"/></xf>\
</cellXfs>\
<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles>\
</styleSheet>";

/// `text` as the number it is, the way XML writes one, or nothing if it could be anything else.
/// `1234.5`, `1,234` and `-12` are numbers. A leading zero (a phone or article number), a sign other
/// than `-`, a percentage, a currency, a date, or more digits than Excel keeps is text. So is a
/// number that ends in 0 behind the point, unless it has two decimals: its style, which is given
/// too, shows these, and Excel would leave out the 0 of `1.5000`, which says how exact it is.
fn number(text: &str) -> Option<(String, u32)> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text),
    };
    let (whole, fraction) = match rest.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (rest, None),
    };
    if fraction.is_some_and(|fraction| !digits(fraction) || fraction.len() > MAX_DIGITS) {
        return None;
    }
    let mut groups = whole.split(',');
    let first = groups.next().filter(|first| digits(first))?;
    let mut value = first.to_owned();
    for group in groups {
        if first.len() > 3 || group.len() != 3 || !digits(group) {
            return None;
        }
        value.push_str(group);
    }
    if value.len() > 1 && value.starts_with('0') {
        return None;
    }
    let all = format!("{value}{}", fraction.unwrap_or_default());
    let significant = all.trim_start_matches('0').len();
    // Excel has no -0.
    if significant > MAX_DIGITS || (significant == 0 && !sign.is_empty()) {
        return None;
    }
    let style = match (whole.contains(','), fraction) {
        (false, Some(fraction)) if fraction.len() == 2 => STYLE_DECIMALS,
        (true, Some(fraction)) if fraction.len() == 2 => STYLE_COMMAS_DECIMALS,
        (_, Some(fraction)) if fraction.ends_with('0') => return None,
        (true, None) => STYLE_COMMAS,
        (false, None) if value.len() >= LONG_DIGITS => STYLE_LONG,
        _ => STYLE_NUMBER,
    };
    if let Some(fraction) = fraction {
        let _ = write!(value, ".{fraction}");
    }
    Some((format!("{sign}{value}"), style))
}

/// Whether Excel would take `text` for a formula if it were typed.
fn looks_like_a_formula(text: &str) -> bool {
    text.starts_with(['=', '+', '-', '@'])
}

/// `text` for a shared string. In one, `_x0041_` means the character with that code. So what XML
/// cannot hold is written that way (the text of a page has none of it, see `docx::is_kept`), and an
/// underscore that begins such a sequence in the text itself is too.
fn write_text(text: &str, into: &mut String) {
    let mut done = 0;
    for (at, c) in text.char_indices() {
        let coded = match c {
            '\n' => false,
            '_' => (text.as_bytes().get(at + 1..at + 7)).is_some_and(|code| {
                matches!(code[0], b'x' | b'X')
                    && code[1..5].iter().all(u8::is_ascii_hexdigit)
                    && code[5] == b'_'
            }),
            '\u{FFFE}' | '\u{FFFF}' => true,
            c => c.is_control(),
        };
        if coded {
            escape(&text[done..at], into);
            let _ = write!(into, "_x{:04X}_", u32::from(c));
            done = at + c.len_utf8();
        }
    }
    escape(&text[done..], into);
}

/// The letters of column `col` (0 is A).
fn column(col: usize) -> String {
    let mut letters = Vec::new();
    let mut left = col + 1;
    while left > 0 {
        letters.push(b'A' + ((left - 1) % 26) as u8);
        left = (left - 1) / 26;
    }
    letters.iter().rev().map(|&b| char::from(b)).collect()
}

fn cell_name(row: usize, col: usize) -> String {
    format!("{}{}", column(col), row + 1)
}

/// `points` as the width of a column: in digits of the standard font, 7 pixels each, without the 5
/// pixels around them.
fn column_width(points: f32) -> f64 {
    let width = (f64::from(points) * 96.0 / 72.0 - 5.0) / 7.0;
    if width.is_finite() {
        width.clamp(1.0, 255.0)
    } else {
        8.43
    }
}

/// The name of the sheet of a table on page `page` (counted from 1), the `part`-th one if the page
/// has several.
fn sheet_name(names: &SheetNames, page: u32, part: Option<usize>) -> String {
    let name = format!("{}{page}{}", names.before, names.after);
    match part {
        Some(part) => format!("{name} ({part})"),
        None => name,
    }
}

struct Sheet {
    name: String,
    xml: String,
}

/// A workbook being made.
struct Workbook {
    /// The most bytes it may take.
    limit: usize,
    sheets: Vec<Sheet>,
    /// The number of each text in `shared`, which has each one once.
    numbers: HashMap<String, usize>,
    shared: String,
    /// How many cells have text.
    text_cells: usize,
    /// The bytes of the sheets.
    bytes: usize,
}

impl Workbook {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            sheets: Vec::new(),
            numbers: HashMap::new(),
            shared: String::new(),
            text_cells: 0,
            bytes: 0,
        }
    }

    /// Adds a sheet with `table`. An error leaves the workbook unusable.
    fn add(&mut self, name: String, table: &TableGrid) -> Result<(), EngineError> {
        let (rows, cols) = (table.row_count, table.col_widths_pt.len());
        if self.sheets.len() >= MAX_SHEETS
            || name.encode_utf16().count() > MAX_SHEET_NAME_CHARS
            || rows > MAX_TABLE_ROWS
            || cols > MAX_TABLE_COLS
            || rows * cols > MAX_TABLE_CELLS
        {
            return Err(EngineError::OutputTooLarge);
        }
        let mut xml = String::from(XML_HEADER);
        let _ = write!(
            xml,
            "<worksheet xmlns=\"{MAIN}\"><dimension ref=\"A1:{}\"/><cols>",
            cell_name(rows.max(1) - 1, cols.max(1) - 1)
        );
        // A number wider than its column would be `####`; the letters on the page can be smaller.
        let mut numbers = vec![0; cols];
        for cell in table.cells.iter().filter(|cell| cell.col_span == 1) {
            if cell.one_piece && number(&cell.text).is_some() {
                numbers[cell.col] = numbers[cell.col].max(cell.text.len());
            }
        }
        for (col, &points) in table.col_widths_pt.iter().enumerate() {
            let _ = write!(
                xml,
                "<col min=\"{0}\" max=\"{0}\" width=\"{1:.2}\" customWidth=\"1\"/>",
                col + 1,
                column_width(points).max(numbers[col] as f64 + 1.0)
            );
        }
        xml.push_str("</cols><sheetData>");
        let mut merged = Vec::new();
        let mut cells = table.cells.iter().peekable();
        for row in 0..rows {
            let _ = write!(xml, "<row r=\"{}\">", row + 1);
            while let Some(cell) = cells.next_if(|cell| cell.row == row) {
                let name = cell_name(row, cell.col);
                if cell.row_span > 1 || cell.col_span > 1 {
                    let last = cell_name(row + cell.row_span - 1, cell.col + cell.col_span - 1);
                    merged.push(format!("{name}:{last}"));
                }
                if cell.text.is_empty() {
                    continue;
                }
                if let Some((value, style)) = number(&cell.text).filter(|_| cell.one_piece) {
                    let _ = write!(xml, "<c r=\"{name}\" s=\"{style}\"><v>{value}</v></c>");
                } else {
                    let style = if looks_like_a_formula(&cell.text) {
                        STYLE_QUOTED
                    } else {
                        STYLE_TEXT
                    };
                    let text = self.text(&cell.text)?;
                    let _ = write!(
                        xml,
                        "<c r=\"{name}\" s=\"{style}\" t=\"s\"><v>{text}</v></c>"
                    );
                }
            }
            xml.push_str("</row>");
        }
        debug_assert!(cells.next().is_none(), "the cells are in order");
        xml.push_str("</sheetData>");
        if !merged.is_empty() {
            let _ = write!(xml, "<mergeCells count=\"{}\">", merged.len());
            for range in &merged {
                let _ = write!(xml, "<mergeCell ref=\"{range}\"/>");
            }
            xml.push_str("</mergeCells>");
        }
        xml.push_str("</worksheet>");
        self.bytes += xml.len();
        self.sheets.push(Sheet { name, xml });
        if self.bytes + self.shared.len() > self.limit {
            return Err(EngineError::OutputTooLarge);
        }
        Ok(())
    }

    /// The number of the shared string `text`.
    fn text(&mut self, text: &str) -> Result<usize, EngineError> {
        if text.encode_utf16().count() > MAX_CELL_CHARS
            || text.matches('\n').count() > MAX_CELL_BREAKS
        {
            return Err(EngineError::OutputTooLarge);
        }
        self.text_cells += 1;
        if let Some(&number) = self.numbers.get(text) {
            return Ok(number);
        }
        self.shared.push_str("<si><t xml:space=\"preserve\">");
        write_text(text, &mut self.shared);
        self.shared.push_str("</t></si>");
        // Here too: a table can have far more text than a workbook may.
        if self.bytes + self.shared.len() > self.limit {
            return Err(EngineError::OutputTooLarge);
        }
        let number = self.numbers.len();
        self.numbers.insert(text.to_owned(), number);
        Ok(number)
    }

    /// The file.
    fn finish(self) -> Result<Vec<u8>, EngineError> {
        let mut types = format!(
            "{XML_HEADER}<Types xmlns=\"{PACKAGE}/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>"
        );
        let mut override_type = |part: &str, kind: &str| {
            let _ = write!(
                types,
                "<Override PartName=\"/xl/{part}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.{kind}+xml\"/>"
            );
        };
        override_type("workbook", "sheet.main");
        override_type("styles", "styles");
        override_type("sharedStrings", "sharedStrings");
        let mut workbook =
            format!("{XML_HEADER}<workbook xmlns=\"{MAIN}\" xmlns:r=\"{RELATIONSHIPS}\"><sheets>");
        let mut relationships =
            format!("{XML_HEADER}<Relationships xmlns=\"{PACKAGE}/relationships\">");
        let mut relationship = |id: usize, kind: &str, target: &str| {
            let _ = write!(
                relationships,
                "<Relationship Id=\"rId{id}\" Type=\"{RELATIONSHIPS}/{kind}\" Target=\"{target}.xml\"/>"
            );
        };
        for (index, sheet) in self.sheets.iter().enumerate() {
            let id = index + 1;
            override_type(&format!("worksheets/sheet{id}"), "worksheet");
            relationship(id, "worksheet", &format!("worksheets/sheet{id}"));
            workbook.push_str("<sheet name=\"");
            escape(&sheet.name, &mut workbook);
            let _ = write!(workbook, "\" sheetId=\"{id}\" r:id=\"rId{id}\"/>");
        }
        let count = self.sheets.len();
        relationship(count + 1, "styles", "styles");
        relationship(count + 2, "sharedStrings", "sharedStrings");
        types.push_str("</Types>");
        workbook.push_str("</sheets></workbook>");
        relationships.push_str("</Relationships>");
        let root = format!(
            "{XML_HEADER}<Relationships xmlns=\"{PACKAGE}/relationships\">\
<Relationship Id=\"rId1\" Type=\"{RELATIONSHIPS}/officeDocument\" Target=\"xl/workbook.xml\"/>\
</Relationships>"
        );
        let shared = format!(
            "{XML_HEADER}<sst xmlns=\"{MAIN}\" count=\"{}\" uniqueCount=\"{}\">{}</sst>",
            self.text_cells,
            self.numbers.len(),
            self.shared
        );

        let mut archive = Archive::new(self.limit);
        let mut add = |name: &str, xml: &str| {
            (archive.add(name, xml.as_bytes())).map_err(|_| EngineError::OutputTooLarge)
        };
        add("[Content_Types].xml", &types)?;
        add("_rels/.rels", &root)?;
        add("xl/workbook.xml", &workbook)?;
        add("xl/_rels/workbook.xml.rels", &relationships)?;
        add("xl/styles.xml", &format!("{XML_HEADER}{STYLES}"))?;
        add("xl/sharedStrings.xml", &shared)?;
        for (index, sheet) in self.sheets.iter().enumerate() {
            add(&format!("xl/worksheets/sheet{}.xml", index + 1), &sheet.xml)?;
        }
        archive.finish().map_err(|_| EngineError::OutputTooLarge)
    }
}

impl PdfDocument {
    /// Writes to `out` an Excel workbook of the tables of `pages` (0-based, no repeats), in the
    /// order given and from the top of each page to its end: a sheet each, named with `names`. Fails with `NoTables` if there is none, and if a page or a table is beyond a limit;
    /// nothing is written then. Returns the bytes written.
    pub fn xlsx(
        &self,
        pages: &[u32],
        names: &SheetNames,
        out: &mut impl Write,
    ) -> Result<u64, EngineError> {
        self.check_exported_pages(pages)?;
        let mut workbook = Workbook::new(MAX_XLSX_BYTES);
        for &index in pages {
            let page = self.load_page(index)?;
            let (width, height) = page_size(&page)?;
            let tables = page_tables(&page, width, height)?;
            for (number, table) in tables.iter().enumerate() {
                let part = (tables.len() > 1).then_some(number + 1);
                workbook.add(sheet_name(names, index + 1, part), table)?;
            }
        }
        if workbook.sheets.is_empty() {
            return Err(EngineError::NoTables);
        }
        let bytes = workbook.finish()?;
        out.write_all(&bytes).map_err(EngineError::Write)?;
        Ok(bytes.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use quick_xml::events::Event;

    use super::*;
    use crate::engine::docx::GridCell;
    use crate::engine::docx::tests::{pdf_of, pdf_with_fonts};
    use crate::zip;

    fn chinese() -> SheetNames {
        SheetNames {
            before: "第 ".into(),
            after: " 頁".into(),
        }
    }

    fn english() -> SheetNames {
        SheetNames {
            before: "Page ".into(),
            after: String::new(),
        }
    }

    fn corpus(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn export(pdf: &[u8], pages: &[u32], names: &SheetNames) -> Result<Vec<u8>, EngineError> {
        let mut out = Vec::new();
        let result = PdfDocument::from_bytes(pdf)
            .expect("open")
            .xlsx(pages, names, &mut out);
        match result {
            Ok(written) => {
                assert_eq!(written, out.len() as u64);
                Ok(out)
            }
            Err(error) => {
                assert!(out.is_empty(), "nothing is written with an error");
                Err(error)
            }
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Value {
        Number(f64),
        /// The text, and whether it is marked as one that is not a formula.
        Text(String, bool),
    }

    #[derive(Debug, Default)]
    struct ReadSheet {
        name: String,
        widths: Vec<f64>,
        rows: usize,
        merges: Vec<String>,
        cells: BTreeMap<String, Value>,
    }

    impl ReadSheet {
        /// The text of the cell `name`; panics if it is not text.
        fn text(&self, name: &str) -> &str {
            match self.cells.get(name) {
                Some(Value::Text(text, _)) => text,
                other => panic!("{name} is {other:?}"),
            }
        }

        /// The places each merge covers, and that no two cover the same one.
        fn check_merges(&self) {
            let mut covered = BTreeSet::new();
            for range in &self.merges {
                let (first, last) = range.split_once(':').expect("a range");
                let ((row0, col0), (row1, col1)) = (place(first), place(last));
                assert!(row1 >= row0 && col1 >= col0 && (row1, col1) != (row0, col0));
                assert!(row1 < self.rows && col1 < self.widths.len(), "{range}");
                for row in row0..=row1 {
                    for col in col0..=col1 {
                        assert!(covered.insert((row, col)), "{range} overlaps another merge");
                        if (row, col) != (row0, col0) {
                            let name = cell_name(row, col);
                            assert!(!self.cells.contains_key(&name), "{name} is hidden");
                        }
                    }
                }
            }
        }
    }

    /// The row and column of a cell, from its name.
    fn place(name: &str) -> (usize, usize) {
        let digits = name.find(|c: char| c.is_ascii_digit()).expect("a row");
        let col = name[..digits]
            .bytes()
            .fold(0, |col, letter| col * 26 + usize::from(letter - b'A') + 1);
        (name[digits..].parse::<usize>().expect("a row") - 1, col - 1)
    }

    /// The elements of `xml`: name, attributes and the text directly in each, in the order they
    /// begin. The parser refuses XML that is not well formed.
    fn elements(xml: &[u8]) -> Vec<(String, BTreeMap<String, String>, String)> {
        let xml = std::str::from_utf8(xml).expect("UTF-8");
        assert!(
            xml.chars()
                .all(|c| c == '\n' || !(c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}'))),
            "a character XML cannot hold"
        );
        let mut reader = quick_xml::Reader::from_str(xml);
        let mut found: Vec<(String, BTreeMap<String, String>, String)> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        loop {
            let event = reader.read_event().expect("well formed");
            match &event {
                Event::Eof => break,
                Event::Start(tag) | Event::Empty(tag) => {
                    let attributes = tag.attributes().map(|attribute| {
                        let attribute = attribute.expect("an attribute");
                        (
                            attribute.key.as_ref().to_owned(),
                            attribute.value.into_owned(),
                        )
                    });
                    if matches!(event, Event::Start(_)) {
                        open.push(found.len());
                    }
                    found.push((
                        tag.name().as_ref().to_owned(),
                        attributes.collect(),
                        String::new(),
                    ));
                }
                Event::End(_) => {
                    open.pop();
                }
                Event::Text(text) => {
                    if let Some(&at) = open.last() {
                        found[at].2.push_str(text);
                    }
                }
                Event::GeneralRef(name) => {
                    let c = match &**name {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        other => panic!("&{other};"),
                    };
                    found[*open.last().expect("in an element")].2.push(c);
                }
                Event::Decl(_) => {}
                other => panic!("{other:?}"),
            }
        }
        assert!(open.is_empty());
        found
    }

    /// What Excel reads in a shared string.
    fn decoded(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find("_x") {
            let code = (rest.get(at + 2..at + 6))
                .filter(|_| rest[at + 6..].starts_with('_'))
                .and_then(|code| u32::from_str_radix(code, 16).ok())
                .and_then(char::from_u32);
            out.push_str(&rest[..at]);
            match code {
                Some(c) => {
                    out.push(c);
                    rest = &rest[at + 7..];
                }
                None => {
                    out.push_str("_x");
                    rest = &rest[at + 2..];
                }
            }
        }
        out + rest
    }

    /// Reads a workbook back the way its parts say, and checks what holds for every one.
    fn read_back(bytes: &[u8]) -> Vec<ReadSheet> {
        let files: BTreeMap<String, Vec<u8>> = zip::read(bytes).into_iter().collect();
        let listed: Vec<_> = elements(&files["[Content_Types].xml"])
            .into_iter()
            .filter(|(name, ..)| name == "Override")
            .map(|(_, attributes, _)| attributes["PartName"][1..].to_owned())
            .collect();
        let parts: Vec<_> = files
            .keys()
            .filter(|name| name.starts_with("xl/"))
            .collect();
        for part in &parts {
            assert!(
                listed.contains(part) || part.ends_with(".rels"),
                "{part} has a type"
            );
        }
        assert_eq!(
            listed.len() + 3,
            files.len(),
            "nothing but the parts of a workbook"
        );
        for (name, data) in &files {
            for (tag, attributes, _) in elements(data) {
                assert!(
                    ![
                        "f",
                        "hyperlink",
                        "hyperlinks",
                        "definedName",
                        "externalReference",
                        "oleObject"
                    ]
                    .contains(&tag.as_str()),
                    "<{tag}> in {name}"
                );
                assert!(
                    !attributes.contains_key("TargetMode"),
                    "a link out of the file"
                );
            }
            let text = String::from_utf8_lossy(data).to_lowercase();
            for word in [
                "creator",
                "created",
                "modified",
                "docprops",
                "application>",
                "vba",
            ] {
                assert!(!text.contains(word), "{word} in {name}");
            }
        }

        let quoted: Vec<bool> = elements(&files["xl/styles.xml"])
            .into_iter()
            .skip_while(|(name, ..)| name != "cellXfs")
            .take_while(|(name, ..)| name != "cellStyles")
            .filter(|(name, ..)| name == "xf")
            .map(|(_, attributes, _)| attributes.contains_key("quotePrefix"))
            .collect();
        let shared = elements(&files["xl/sharedStrings.xml"]);
        let strings: Vec<_> = (shared.iter())
            .filter(|(name, ..)| name == "t")
            .map(|(.., text)| decoded(text))
            .collect();
        assert_eq!(shared[0].1["uniqueCount"], strings.len().to_string());
        let targets: BTreeMap<_, _> = elements(&files["xl/_rels/workbook.xml.rels"])
            .into_iter()
            .filter(|(name, ..)| name == "Relationship")
            .map(|(_, mut a, _)| (a.remove("Id").unwrap(), a.remove("Target").unwrap()))
            .collect();

        let mut sheets = Vec::new();
        let mut uses = 0;
        for (_, attributes, _) in elements(&files["xl/workbook.xml"])
            .into_iter()
            .filter(|(name, ..)| name == "sheet")
        {
            let mut sheet = ReadSheet {
                name: attributes["name"].clone(),
                ..ReadSheet::default()
            };
            assert!(sheet.name.encode_utf16().count() <= MAX_SHEET_NAME_CHARS);
            assert!(!sheet.name.contains([':', '\\', '/', '?', '*', '[', ']']));
            let xml = elements(&files[&format!("xl/{}", targets[&attributes["r:id"]])]);
            let mut cell = None;
            for (name, attributes, text) in xml {
                match name.as_str() {
                    "col" => sheet.widths.push(attributes["width"].parse().unwrap()),
                    "row" => {
                        sheet.rows += 1;
                        assert_eq!(attributes["r"], sheet.rows.to_string());
                    }
                    "mergeCell" => sheet.merges.push(attributes["ref"].clone()),
                    "c" => cell = Some(attributes),
                    "v" => {
                        let cell = cell.take().expect("in a cell");
                        let style: usize = cell["s"].parse().unwrap();
                        let value = match cell.get("t").map(String::as_str) {
                            Some("s") => {
                                uses += 1;
                                let text = &strings[text.parse::<usize>().unwrap()];
                                Value::Text(text.clone(), quoted[style])
                            }
                            None => Value::Number(text.parse().unwrap()),
                            other => panic!("{other:?}"),
                        };
                        assert_eq!(place(&cell["r"]).0 + 1, sheet.rows);
                        let before = sheet.cells.insert(cell["r"].clone(), value);
                        assert!(before.is_none(), "a cell twice");
                    }
                    _ => {}
                }
            }
            assert!(
                sheets
                    .iter()
                    .all(|other: &ReadSheet| other.name != sheet.name)
            );
            sheet.check_merges();
            sheets.push(sheet);
        }
        assert_eq!(shared[0].1["count"], uses.to_string());
        sheets
    }

    /// The lines of a grid at `xs` and `ys` (from the top down), and `texts`: column, row, and what
    /// is shown there.
    fn grid(xs: &[u32], ys: &[u32], texts: &[(usize, usize, &str)]) -> String {
        let mut content = String::from("0.75 w 0 0 0 RG\n");
        for y in ys {
            let _ = writeln!(content, "{} {y} m {} {y} l S", xs[0], xs[xs.len() - 1]);
        }
        for x in xs {
            let _ = writeln!(content, "{x} {} m {x} {} l S", ys[0], ys[ys.len() - 1]);
        }
        for (col, row, show) in texts {
            let (x, y) = (xs[*col] + 6, ys[*row] - 14);
            let _ = writeln!(content, "BT /F1 10 Tf {x} {y} Td {show} ET");
        }
        content
    }

    fn text(value: &str) -> Value {
        Value::Text(value.to_owned(), false)
    }

    #[test]
    fn the_tables_come_back_with_their_words_merges_and_numbers() {
        let bytes = export(&corpus("docx-bordered-table.pdf"), &[0, 1], &chinese()).unwrap();
        let sheets = read_back(&bytes);
        let names: Vec<_> = sheets.iter().map(|sheet| sheet.name.as_str()).collect();
        assert_eq!(names, ["第 1 頁", "第 2 頁"]);

        let expenses = &sheets[0];
        assert_eq!((expenses.rows, expenses.widths.len()), (5, 4));
        assert_eq!(expenses.merges, ["A5:C5"]);
        let expected = [
            ("A1", text("Item")),
            ("B1", text("Category")),
            ("C1", text("Qty")),
            ("D1", text("Amount")),
            ("A2", text("Cloud Compute Nodes (Annual Reserve)")),
            ("B2", text("Infrastructure")),
            ("C2", Value::Number(4.0)),
            ("D2", text("$3,200")),
            ("A3", text("Code Signing Cert")),
            ("B3", text("Security")),
            ("C3", Value::Number(1.0)),
            ("D3", text("$450")),
            ("A4", text("Hardware Test Rig")),
            ("B4", text("QA Lab")),
            ("C4", Value::Number(2.0)),
            ("D4", text("$1,200")),
            ("A5", text("Total Approved Budget")),
            ("D5", text("$4,850")),
        ]
        .map(|(name, value)| (name.to_owned(), value));
        assert_eq!(expenses.cells, BTreeMap::from(expected));
        // As wide as on the page: 168, 110, 80 and 110 points.
        assert_eq!(expenses.widths, [31.29, 20.24, 14.52, 20.24]);

        let roster = &sheets[1];
        assert_eq!(roster.merges, ["A2:A3"]);
        assert_eq!(roster.text("A2"), "APAC");
        assert_eq!(roster.text("B3"), "Tokyo");
        assert_eq!(roster.text("A4"), "EMEA");
    }

    #[test]
    fn a_table_without_lines_is_a_sheet_and_the_text_around_it_is_not() {
        let pdf = corpus("docx-borderless-table.pdf");
        let sheets = read_back(&export(&pdf, &[0], &english()).unwrap());
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].name, "Page 1");
        assert_eq!((sheets[0].rows, sheets[0].widths.len()), (5, 4));
        assert_eq!(sheets[0].text("A1"), "Hostname");
        let all = format!("{:?}", sheets[0].cells);
        assert!(
            all.contains("worker-01") && !all.contains("No Borders"),
            "{all}"
        );
    }

    #[test]
    fn mupdf_reads_the_words_of_the_workbook_too() {
        let bytes = export(&corpus("docx-bordered-table.pdf"), &[0, 1], &english()).unwrap();
        let read = mupdf::Document::from_bytes(
            &bytes,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        )
        .expect("MuPDF opens it");
        let mut words = String::new();
        for number in 0..read.page_count().unwrap() {
            let page = read.load_page(number).unwrap();
            let text = page.to_text_page(mupdf::TextPageFlags::empty()).unwrap();
            words.push_str(&text.to_text().unwrap());
        }
        for word in ["Infrastructure", "$3,200", "Frankfurt"] {
            assert!(words.contains(word), "{word} is not in {words}");
        }
    }

    #[test]
    fn only_what_can_be_nothing_else_is_a_number() {
        for (shown, value) in [
            ("0", ("0", STYLE_NUMBER)),
            ("7", ("7", STYLE_NUMBER)),
            ("1234.5", ("1234.5", STYLE_NUMBER)),
            ("1,234", ("1234", STYLE_COMMAS)),
            ("-12", ("-12", STYLE_NUMBER)),
            ("1.10", ("1.10", STYLE_DECIMALS)),
            ("-1,234,567.80", ("-1234567.80", STYLE_COMMAS_DECIMALS)),
            ("0.05", ("0.05", STYLE_DECIMALS)),
            ("1.005", ("1.005", STYLE_NUMBER)),
            ("1234567890", ("1234567890", STYLE_NUMBER)),
            ("12345678901", ("12345678901", STYLE_LONG)),
            ("-123456789012", ("-123456789012", STYLE_LONG)),
            ("123456789012345", ("123456789012345", STYLE_LONG)),
            ("123,456,789,012", ("123456789012", STYLE_COMMAS)),
            ("0.000000000000012", ("0.000000000000012", STYLE_NUMBER)),
        ] {
            let found = number(shown);
            let found = found
                .as_ref()
                .map(|(value, style)| (value.as_str(), *style));
            assert_eq!(found, Some(value), "{shown}");
        }
        for shown in [
            // Leading zeros: phone and article numbers.
            "007",
            "0912345678",
            "-01",
            "00.5",
            "0,123",
            // More digits than Excel keeps, or a number too small for its digits to be told apart.
            "1234567890123456",
            "1234567890.123456",
            "0.0000000000000001",
            // Zeros that say how exact the number is.
            "0.0",
            "5.0",
            "1.500",
            "1,234.0",
            // Dates, times, percentages, currencies, units.
            "2026-12-26",
            "12/26",
            "26.12.2026",
            "12:30",
            "50%",
            "$5",
            "NT$1,234",
            "5 kg",
            "5元",
            // Signs and notations.
            "+5",
            "--5",
            "-",
            "-0",
            "-0.00",
            "(5)",
            "5-",
            "\u{2212}5",
            "\u{2010}5",
            "1e5",
            "1E5",
            "0x10",
            "NaN",
            "inf",
            "Infinity",
            // Separators that are not the ones of thousands.
            "1,23",
            "12,34",
            "1,2345",
            "1234,567",
            ",123",
            "1,",
            "1,,234",
            "1.",
            ".5",
            "1.2.3",
            "1.234,5",
            "1 234",
            "1'234",
            "1.5,000",
            // Other digits, and more than one number.
            "\u{FF11}\u{FF12}",
            "\u{0661}",
            "\u{00BD}",
            "1\n2",
            " 1",
            "",
        ] {
            assert_eq!(number(shown), None, "{shown:?}");
        }
    }

    #[test]
    fn text_that_looks_like_a_formula_is_text() {
        let shown = [
            "=1+1",
            "=HYPERLINK(\"http://example.invalid\",\"x\")",
            "+886 2 1234",
            "-A1",
            "@SUM(A1)",
            "=cmd|'/c calc'!A0",
        ];
        let escaped = shown.map(|text| {
            let text = text.replace('(', "\\(").replace(')', "\\)");
            format!("({text}) Tj")
        });
        let texts: Vec<_> = (0..6)
            .map(|n| (n % 2, n / 2, escaped[n].as_str()))
            .collect();
        let content = grid(&[72, 320, 560], &[700, 670, 640, 610], &texts);
        let sheets =
            read_back(&export(&pdf_of(&[(612, 792, &content)]), &[0], &chinese()).unwrap());
        for (n, text) in shown.iter().enumerate() {
            let name = cell_name(n / 2, n % 2);
            assert_eq!(
                sheets[0].cells[&name],
                // The apostrophe of a standard font is a curly one.
                Value::Text(text.replace('\'', "\u{2019}"), true),
                "{name}"
            );
        }
    }

    #[test]
    fn markup_and_escapes_in_the_text_are_text() {
        let texts = [
            (0, 0, "(a<b>&\"c\"'d') Tj"),
            (1, 0, "(</t></si><f>1</f>) Tj"),
            (0, 1, "(_x0041_x0042_) Tj"),
            (1, 1, "(a_x_b _x12_ _X00e9_) Tj"),
        ];
        let content = grid(&[72, 320, 560], &[700, 670, 640], &texts);
        let sheets =
            read_back(&export(&pdf_of(&[(612, 792, &content)]), &[0], &chinese()).unwrap());
        assert_eq!(sheets[0].text("A1"), "a<b>&\"c\"\u{2019}d\u{2019}");
        assert_eq!(sheets[0].text("B1"), "</t></si><f>1</f>");
        assert_eq!(sheets[0].text("A2"), "_x0041_x0042_");
        let mut written = String::new();
        write_text("_X00e9_", &mut written);
        assert_eq!(written, "_x005F_X00e9_");
        assert_eq!(sheets[0].text("B2"), "a_x_b _x12_ _X00e9_");
    }

    /// A PDF of one page, `content`, whose font F1 says of its letters A, B and C that they are a
    /// soft hyphen, a control character and U+FFFF.
    fn pdf_with_odd_letters(content: &str) -> Vec<u8> {
        pdf_with_letters(content, &["00AD", "0001", "FFFF"])
    }

    /// A PDF of one page, `content`, whose font F1 says of its letters from A on that they are
    /// `letters`, in UTF-16.
    fn pdf_with_letters(content: &str, letters: &[&str]) -> Vec<u8> {
        let pairs: String = (letters.iter().zip(0x41..))
            .map(|(letter, code)| format!(" <{code:02X}> <{letter}>"))
            .collect();
        let map = format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
/CMapName /Odd def /CMapType 2 def\n\
1 begincodespacerange <00> <FF> endcodespacerange\n\
{} beginbfchar{pairs} endbfchar\n\
endcmap end end",
            letters.len()
        );
        let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
        pdf_with_fonts(
            &[
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R >>".into(),
                font.into(),
                font.into(),
                format!("<< /Length {} >>\nstream\n{map}\nendstream", map.len()),
            ],
            &[(612, 792, content)],
        )
    }

    #[test]
    fn what_xml_cannot_hold_is_not_in_the_file() {
        let texts = [(0, 0, "(xByCz) Tj"), (1, 1, "(17) Tj")];
        let content = grid(&[72, 320, 560], &[700, 670, 640], &texts);
        let bytes = export(&pdf_with_odd_letters(&content), &[0], &chinese()).unwrap();
        // MuPDF takes the font's own letter for the control character. For U+FFFF there is a letter
        // on the page that the file does not tell.
        assert_eq!(read_back(&bytes)[0].text("A1"), "xBy\u{FFFD}z");

        // Were one to get here all the same, it is written the way Excel writes it.
        let odd = "a\u{1}b\u{B}\r\u{FFFF}c";
        let bytes = workbook_of(&[one_cell(odd)]).unwrap().finish().unwrap();
        assert_eq!(read_back(&bytes)[0].text("A1"), odd);
    }

    #[test]
    fn a_minus_that_is_a_soft_hyphen_in_the_file_is_not_lost() {
        let texts = [(0, 0, "(A12) Tj"), (1, 1, "(17) Tj")];
        let content = grid(&[72, 320, 560], &[700, 670, 640], &texts);
        let bytes = export(&pdf_with_odd_letters(&content), &[0], &chinese()).unwrap();
        let sheet = &read_back(&bytes)[0];
        assert_eq!(sheet.text("A1"), "\u{2010}12");
        assert_eq!(sheet.cells["B2"], Value::Number(17.0));
    }

    #[test]
    fn a_letter_the_file_does_not_tell_never_leaves_a_number_behind() {
        let letters = [
            "FFFF", "FFFE", "FEFF", "200B", "200E", "202E", "2063", "D83D",
        ];
        for (n, letter) in letters.iter().enumerate() {
            let odd = char::from(b'A' + n as u8);
            let last = format!("(12{odd}) Tj");
            let first = format!("({odd}12) Tj");
            // Drawn almost without a width: it is not shown, and still the number is none.
            let narrow = format!("(1) Tj 0.01 Tz ({odd}) Tj 100 Tz (2) Tj");
            let texts = [
                (0, 0, last.as_str()),
                (1, 0, first.as_str()),
                (0, 1, narrow.as_str()),
                (1, 1, "(12) Tj"),
            ];
            let content = grid(&[72, 320, 560], &[700, 670, 640], &texts);
            let pdf = pdf_with_letters(&content, &letters);
            let sheet = &read_back(&export(&pdf, &[0], &chinese()).unwrap())[0];
            assert_eq!(sheet.cells["A1"], text("12\u{FFFD}"), "{letter}");
            assert_eq!(sheet.cells["B1"], text("\u{FFFD}12"), "{letter}");
            assert_eq!(sheet.cells["A2"], text("12"), "{letter}");
            assert_eq!(sheet.cells["B2"], Value::Number(12.0));
        }
    }

    #[test]
    fn a_number_with_a_raised_or_nearly_as_large_one_behind_it_is_text() {
        for show in [
            "(123) Tj 4 Ts (4) Tj",
            "(123) Tj -2 Ts (4) Tj",
            "(123) Tj 1 Ts (4) Tj",
            "(123) Tj /F1 9.8 Tf (4) Tj",
        ] {
            let texts = [(0, 0, show), (1, 1, "(1234) Tj")];
            let content = grid(&[72, 320, 560], &[700, 670, 640], &texts);
            let pdf = pdf_of(&[(612, 792, &content)]);
            let sheet = &read_back(&export(&pdf, &[0], &chinese()).unwrap())[0];
            assert!(
                matches!(sheet.cells["A1"], Value::Text(..)),
                "{show}: {:?}",
                sheet.cells
            );
            assert_eq!(sheet.cells["B2"], Value::Number(1234.0));
        }
    }

    /// A grid with borders at 60, 120, 180 and 240, and `show` in its first row from `x` on.
    fn over_a_border(x: f32, show: &str) -> ReadSheet {
        let mut content = grid(&[60, 120, 180, 240], &[720, 700, 680], &[(2, 1, "(z) Tj")]);
        let _ = writeln!(content, "BT /F1 10 Tf {x} 706 Td {show} ET");
        let pdf = pdf_of(&[(612, 792, &content)]);
        read_back(&export(&pdf, &[0], &chinese()).unwrap()).remove(0)
    }

    #[test]
    fn numbers_close_to_a_border_on_both_sides_are_two() {
        // A digit is 5.56 points wide.
        for gap in [0.5, 1.0, 1.5, 2.0, 3.0, 6.0, 10.0, 16.0] {
            let show = format!("[(1234) {} (567)] TJ", -gap * 100.0);
            let sheet = over_a_border(120.0 - gap / 2.0 - 4.0 * 5.56, &show);
            assert_eq!(sheet.cells["A1"], Value::Number(1234.0), "{gap}");
            assert_eq!(sheet.cells["B1"], Value::Number(567.0), "{gap}");
        }
    }

    #[test]
    fn a_letter_that_is_not_shown_does_not_join_the_cells_at_a_border() {
        for letter in ["200B", "FEFF", "200E", "202E"] {
            // Drawn almost without a width: the first of the second cell, the last of the first
            // cell, and on the border.
            for (show, first, second) in [
                (
                    "[(1234) -400] TJ 0.01 Tz (A) Tj 100 Tz (567) Tj",
                    Value::Number(1234.0),
                    text("567"),
                ),
                (
                    "(1234) Tj 0.01 Tz (A) Tj 100 Tz [-400 (567)] TJ",
                    text("1234"),
                    Value::Number(567.0),
                ),
                (
                    "[(1234) -200] TJ 0.01 Tz (A) Tj 100 Tz [-200 (567)] TJ",
                    Value::Number(1234.0),
                    text("567"),
                ),
            ] {
                let mut content = grid(&[60, 120, 180, 240], &[720, 700, 680], &[(2, 1, "(z) Tj")]);
                let x = 118.0 - 4.0 * 5.56;
                let _ = writeln!(content, "BT /F1 10 Tf {x} 706 Td {show} ET");
                let pdf = pdf_with_letters(&content, &[letter]);
                let sheet = &read_back(&export(&pdf, &[0], &chinese()).unwrap())[0];
                assert_eq!(sheet.cells.get("A1"), Some(&first), "{letter}: {show}");
                assert_eq!(sheet.cells.get("B1"), Some(&second), "{letter}: {show}");
            }
        }
    }

    #[test]
    fn a_number_that_goes_over_a_border_is_whole_and_text() {
        for (x, show) in [
            // No space at the border, which is in a digit or between two.
            (100.0, "(1234567) Tj"),
            (120.0 - 4.0 * 5.56, "(1234567) Tj"),
            // As much of it as between the other digits.
            (120.0 - 4.0 * 6.36 + 0.4, "0.8 Tc (1234567) Tj"),
        ] {
            let sheet = over_a_border(x, show);
            let whole: Vec<_> = sheet.cells.values().collect();
            assert_eq!(whole, [&text("1234567"), &text("z")], "{show}");
        }
    }

    #[test]
    fn the_zeros_behind_the_point_are_kept() {
        let texts = [
            (0, 0, "(1.10) Tj"),
            (1, 0, "(1,234.50) Tj"),
            (0, 1, "(1,234) Tj"),
            (1, 1, "(1.500) Tj"),
        ];
        let content = grid(&[72, 320, 560], &[700, 670, 640], &texts);
        let bytes = export(&pdf_of(&[(612, 792, &content)]), &[0], &chinese()).unwrap();
        let sheet = &read_back(&bytes)[0];
        assert_eq!(sheet.cells["A1"], Value::Number(1.1));
        assert_eq!(sheet.cells["B1"], Value::Number(1234.5));
        assert_eq!(sheet.text("B2"), "1.500");
        let xml = String::from_utf8_lossy(&bytes);
        for cell in [
            "<c r=\"A1\" s=\"4\"><v>1.10</v>",
            "<c r=\"B1\" s=\"6\"><v>1234.50</v>",
            "<c r=\"A2\" s=\"5\"><v>1234</v>",
        ] {
            assert!(xml.contains(cell), "{cell}");
        }
        // The formats `0.00`, `#,##0`, `#,##0.00` and `0`, which have these numbers everywhere.
        let formats: Vec<String> = elements(format!("{XML_HEADER}{STYLES}").as_bytes())
            .into_iter()
            .filter(|(name, attributes, _)| name == "xf" && attributes.contains_key("xfId"))
            .map(|(_, attributes, _)| attributes["numFmtId"].clone())
            .collect();
        assert_eq!(formats, ["0", "0", "0", "0", "2", "3", "4", "1"]);
    }

    #[test]
    fn a_number_is_not_wider_than_its_column() {
        // The columns are too narrow for these in Excel's letters.
        let small = |show: &str| format!("/F1 5 Tf ({show}) Tj");
        let shown = ["123456789012345", "1,234,567.80", "Long words", "12"].map(small);
        let texts: Vec<_> = (shown.iter().enumerate())
            .map(|(col, show)| (col, 0, show.as_str()))
            .collect();
        let content = grid(&[72, 128, 184, 240, 296], &[700, 670, 640], &texts);
        let bytes = export(&pdf_of(&[(612, 792, &content)]), &[0], &chinese()).unwrap();
        let sheet = &read_back(&bytes)[0];
        assert_eq!(sheet.cells["A1"], Value::Number(123_456_789_012_345.0));
        assert_eq!(sheet.cells["B1"], Value::Number(1_234_567.8));
        // The others are as wide as on the page, 56 points.
        assert_eq!(sheet.widths, [16.0, 13.0, 9.95, 9.95]);
    }

    /// Text at `(x, y, text)`, 10 points high.
    fn lines(texts: &[(f32, f32, &str)]) -> String {
        let mut content = String::new();
        for (x, y, text) in texts {
            let _ = writeln!(content, "BT /F1 10 Tf {x} {y} Td ({text}) Tj ET");
        }
        content
    }

    /// Rows of a table without borders, 16 points apart from `y` down, at 60, 200 and 400.
    fn rows(y: f32, rows: &[[&str; 3]]) -> String {
        let mut texts = Vec::new();
        for (n, row) in rows.iter().enumerate() {
            for (x, text) in [60.0, 200.0, 400.0].into_iter().zip(row) {
                if !text.is_empty() {
                    texts.push((x, y - 16.0 * n as f32, *text));
                }
            }
        }
        lines(&texts)
    }

    fn sheets_of(content: &str) -> Vec<ReadSheet> {
        read_back(&export(&pdf_of(&[(612, 792, content)]), &[0], &chinese()).unwrap())
    }

    const PLACES: [[&str; 3]; 4] = [
        ["Region", "City", "Sales"],
        ["Asia", "Tokyo", "5"],
        ["Asia", "Taipei", "6"],
        ["EU", "Paris", "7"],
    ];

    #[test]
    fn lines_with_one_piece_are_rows_of_a_table_without_borders() {
        let sheets = sheets_of(&rows(
            700.0,
            &[
                ["Item", "Description", "Qty"],
                ["Bolt", "Steel bolt long", "5"],
                ["Nut", "Steel nut size", "6"],
                ["Gear", "Large gear with a", "7"],
                ["", "very long name", ""],
                ["Cog", "Small cog", "8"],
                ["Pin", "Small pin", "9"],
                ["SECTION TWO", "", ""],
                ["Rod", "Thin rod", "10"],
                ["", "", "45"],
                ["SUBTOTAL", "", ""],
            ],
        ));
        assert_eq!(sheets.len(), 1);
        let sheet = &sheets[0];
        assert_eq!((sheet.rows, sheet.widths.len()), (11, 3));
        assert_eq!(sheet.text("B5"), "very long name");
        assert_eq!(sheet.text("A8"), "SECTION TWO");
        assert_eq!(sheet.cells["C10"], Value::Number(45.0));
        assert_eq!(sheet.text("A11"), "SUBTOTAL");
        assert_eq!(sheet.cells.len(), 7 * 3 + 4);
        assert_eq!(sheet.merges, [""; 0]);
    }

    #[test]
    fn a_line_over_several_columns_is_a_merged_cell() {
        let mut table = PLACES.to_vec();
        table.push(["All the other places of the region", "", ""]);
        table.push(["EU", "Rome", "8"]);
        table.push(["EU", "Bonn", "9"]);
        table.push(["The sum of all places of the region", "", ""]);
        let sheets = sheets_of(&rows(700.0, &table));
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].merges, ["A5:B5", "A8:B8"]);
        assert_eq!(sheets[0].text("A8"), "The sum of all places of the region");
        assert_eq!(sheets[0].cells["C7"], Value::Number(9.0));
    }

    #[test]
    fn totals_with_only_some_of_the_columns_are_in_the_table() {
        let mut table = PLACES.to_vec();
        table.push(["", "(no tax)", ""]);
        table.push(["", "Subtotal", "18"]);
        table.push(["Other costs", "", ""]);
        table.push(["Total", "", "18"]);
        let sheets = sheets_of(&rows(700.0, &table));
        assert_eq!(sheets.len(), 1);
        assert_eq!((sheets[0].rows, sheets[0].widths.len()), (8, 3));
        assert_eq!(sheets[0].text("B6"), "Subtotal");
        assert_eq!(sheets[0].text("A8"), "Total");
        assert_eq!(sheets[0].cells["C8"], Value::Number(18.0));
        assert_eq!(sheets[0].cells.len(), 12 + 6);

        // Above the table: two lines, neither with all the columns of the other.
        let mut table = vec![
            ["", "Where", "Sum"],
            ["2026", "", ""],
            ["Part", "", "Net"],
            ["All", "", ""],
        ];
        table.extend(PLACES);
        let sheets = sheets_of(&rows(700.0, &table));
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].rows, 8);
        assert_eq!(
            (sheets[0].text("B1"), sheets[0].text("C3")),
            ("Where", "Net")
        );

        // The name is just before the sum and in no column, next to the rows or after a line.
        for (y, cell) in [(636.0, "5"), (620.0, "6")] {
            let mut texts = vec![(340.0, y, "Total"), (400.0, y, "18")];
            if y < 636.0 {
                texts.push((60.0, 636.0, "Other costs"));
            }
            let sheets = sheets_of(&(rows(700.0, &PLACES) + &lines(&texts)));
            assert_eq!(sheets.len(), 1);
            assert_eq!(sheets[0].text(&format!("B{cell}")), "Total");
            assert_eq!(sheets[0].cells[&format!("C{cell}")], Value::Number(18.0));
        }
    }

    #[test]
    fn a_line_that_does_not_stand_in_the_columns_does_not_lose_the_table() {
        // The name of the total goes over the second column, which is empty there.
        let mut table = PLACES.to_vec();
        table.push(["The sum of all places of the region", "", "18"]);
        let total = rows(700.0, &table);
        let sheets = sheets_of(&total);
        assert_eq!(sheets.len(), 1);
        assert_eq!((sheets[0].rows, sheets[0].widths.len()), (5, 3));
        assert_eq!(sheets[0].merges, ["A5:B5"]);
        assert_eq!(sheets[0].text("A5"), "The sum of all places of the region");
        assert_eq!(sheets[0].cells["C5"], Value::Number(18.0));
        assert_eq!(sheets[0].text("B4"), "Paris");

        // Not only on a page where nothing else is a table, which would be an error.
        let above = grid(&[60, 160, 260], &[780, 756, 732], &[(0, 0, "(Box) Tj")]);
        let sheets = sheets_of(&(above + &total));
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[1].rows, 5);

        // A head in the middle of two columns.
        let head = lines(&[
            (60.0, 716.0, "Place"),
            (265.0, 716.0, "The city and what it sold"),
        ]);
        let sheets = sheets_of(&(head + &rows(700.0, &PLACES)));
        assert_eq!(sheets.len(), 1);
        assert_eq!((sheets[0].rows, sheets[0].text("A1")), (5, "Place"));
        assert!(
            (sheets[0].cells.values()).any(|value| *value == text("The city and what it sold"))
        );

        // Pieces under the same column are in one cell, and none is lost.
        let odd = lines(&[
            (60.0, 636.0, "The sum of all places of"),
            (200.0, 636.0, "the region"),
            (270.0, 636.0, "and more"),
            (400.0, 636.0, "18"),
        ]);
        let sheets = sheets_of(&(rows(700.0, &PLACES) + &odd));
        let last: String = (sheets[0].cells.iter())
            .filter(|(name, _)| name.ends_with('5'))
            .map(|(_, value)| format!("{value:?}"))
            .collect();
        for words in ["The sum of all places of", "the region", "and more", "18"] {
            assert!(last.contains(words), "{words}: {last}");
        }
    }

    #[test]
    fn as_many_lines_out_of_the_columns_as_in_them_are_no_table() {
        let wide = ["The sum of all places of the region", "", "18"];
        let mut table = PLACES[..3].to_vec();
        table.extend([wide, wide]);
        assert_eq!(sheets_of(&rows(700.0, &table))[0].rows, 5);
        table.push(wide);
        assert!(matches!(
            export(
                &pdf_of(&[(612, 792, &rows(700.0, &table))]),
                &[0],
                &chinese()
            ),
            Err(EngineError::NoTables)
        ));
    }

    #[test]
    fn the_text_around_a_table_without_borders_is_not_in_it() {
        let long = "This paragraph is next to the table and goes on over all of its columns, so it is text.";
        for around in [
            // Below, as near as a row: one line, two, and two that end before the last column.
            vec![(60.0, 636.0, long)],
            vec![(60.0, 636.0, long), (60.0, 624.0, "It ends here.")],
            vec![
                (60.0, 636.0, "A narrow paragraph that ends before the last"),
                (60.0, 624.0, "column begins has several lines of text."),
            ],
            // A line that stands in the first column, but too far away.
            vec![(60.0, 626.0, "A note.")],
            // Near, but not at a column.
            vec![(40.0, 636.0, "A note.")],
            // Above, the end of a paragraph.
            vec![(60.0, 728.0, long), (60.0, 716.0, "It ends here.")],
        ] {
            let content = rows(700.0, &PLACES) + &lines(&around);
            let sheets = sheets_of(&content);
            assert_eq!(sheets.len(), 1, "{around:?}");
            assert_eq!(sheets[0].rows, 4, "{around:?}");
            assert_eq!(sheets[0].cells.len(), 12, "{around:?}");
        }
        // The other side of these: a word in a column, as near as a row.
        for (text, cell) in [((60.0, 636.0), "A5"), ((200.0, 636.0), "B5")] {
            let content = rows(700.0, &PLACES) + &lines(&[(text.0, text.1, "Note")]);
            assert_eq!(sheets_of(&content)[0].text(cell), "Note");
        }
        // A second line of the head, above the first.
        let content = rows(700.0, &PLACES) + &lines(&[(400.0, 712.0, "Net")]);
        let sheet = &sheets_of(&content)[0];
        assert_eq!((sheet.text("C1"), sheet.text("A2")), ("Net", "Region"));
    }

    #[test]
    fn tables_with_other_columns_or_a_paragraph_between_them_stay_apart() {
        let other = lines(&[
            (110.0, 620.0, "Name"),
            (300.0, 620.0, "Age"),
            (110.0, 604.0, "Ann"),
            (300.0, 604.0, "31"),
            (110.0, 588.0, "Bob"),
            (300.0, 588.0, "42"),
        ]);
        let sheets =
            sheets_of(&(rows(700.0, &PLACES) + &lines(&[(60.0, 636.0, "Total")]) + &other));
        assert_eq!(sheets.len(), 2);
        assert_eq!((sheets[0].rows, sheets[1].rows), (5, 3));

        let paragraph =
            "A paragraph between two tables with the same columns, over all of the columns.";
        let between = lines(&[(60.0, 636.0, paragraph), (60.0, 622.0, paragraph)]);
        let sheets = sheets_of(&(rows(700.0, &PLACES) + &between + &rows(606.0, &PLACES)));
        assert_eq!(sheets.len(), 2);
        assert_eq!((sheets[0].rows, sheets[1].rows), (4, 4));
    }

    #[test]
    fn a_table_with_borders_and_one_row_or_column_is_a_sheet() {
        let content = grid(&[72, 172, 272], &[720, 696, 672], &[(0, 0, "(Full) Tj")])
            + &grid(
                &[72, 172, 272],
                &[600, 576],
                &[(0, 0, "(Left) Tj"), (1, 0, "(5) Tj")],
            )
            + &grid(
                &[72, 272],
                &[500, 476, 452],
                &[(0, 0, "(Upper) Tj"), (0, 1, "(Lower) Tj")],
            )
            // One box is no table, and neither is a frame round the page.
            + &grid(&[400, 500], &[500, 476], &[(0, 0, "(Box) Tj")])
            + &grid(&[20, 590], &[780, 740, 20], &[(0, 0, "(Frame) Tj")]);
        let sheets = sheets_of(&content);
        assert_eq!(sheets.len(), 3);
        assert_eq!(sheets[1].text("A1"), "Left");
        assert_eq!(sheets[1].cells["B1"], Value::Number(5.0));
        assert_eq!((sheets[1].rows, sheets[1].widths.len()), (1, 2));
        assert_eq!(
            (sheets[2].text("A1"), sheets[2].text("A2")),
            ("Upper", "Lower")
        );
    }

    #[test]
    fn borders_drawn_cell_by_cell_hold_together_without_a_line_across() {
        // In the first two rows, the left cell goes over two rows and columns, and the right one
        // over two rows: no line across is at 710, where the lines down are in two pieces.
        let segments = |pieces: &[(u32, u32, u32, u32)]| {
            let mut content = String::from("0.75 w 0 0 0 RG\n");
            for (x0, y0, x1, y1) in pieces {
                let _ = writeln!(content, "{x0} {y0} m {x1} {y1} l S");
            }
            content
        };
        let texts = lines(&[
            (66.0, 720.0, "Both"),
            (306.0, 720.0, "Right"),
            (66.0, 666.0, "One"),
            (186.0, 666.0, "Two"),
            (306.0, 666.0, "3"),
            (66.0, 636.0, "Four"),
        ]);
        let across = [
            (60, 740, 300, 740),
            (300, 740, 420, 740),
            (60, 680, 420, 680),
            (60, 650, 420, 650),
            (60, 620, 420, 620),
        ];
        for cut in [710, 708, 712] {
            // The lines down end at 710, and go on there or two points away.
            let mut down = Vec::new();
            for x in [60, 300, 420] {
                down.extend([(x, 740, x, 710), (x, cut, x, 680), (x, 680, x, 620)]);
            }
            down.push((180, 680, 180, 620));
            let sheets = sheets_of(&(segments(&across) + &segments(&down) + &texts));
            assert_eq!(sheets.len(), 1, "{cut}");
            let sheet = &sheets[0];
            assert_eq!((sheet.rows, sheet.widths.len()), (3, 3), "{cut}");
            assert_eq!(sheet.merges, ["A1:B1"], "{cut}");
            assert_eq!((sheet.text("A1"), sheet.text("C1")), ("Both", "Right"));
            assert_eq!(sheet.cells["C2"], Value::Number(3.0));
        }

        // The same with rows and columns the other way round: no line down is at 180.
        let mut pieces = vec![
            (60, 740, 60, 620),
            (300, 740, 300, 620),
            (420, 740, 420, 620),
        ];
        for y in [740, 680, 620] {
            pieces.extend([(60, y, 180, y), (180, y, 300, y), (300, y, 420, y)]);
        }
        let sheets = sheets_of(&(segments(&pieces) + &texts));
        assert_eq!(sheets.len(), 1);
        assert_eq!((sheets[0].rows, sheets[0].widths.len()), (2, 2));

        // Two tables one below the other stay two.
        let two = grid(&[60, 160, 260], &[740, 716, 692], &[(0, 0, "(Up) Tj")])
            + &grid(&[60, 160, 260], &[682, 658, 634], &[(0, 0, "(Down) Tj")]);
        assert_eq!(sheets_of(&two).len(), 2);
    }

    #[test]
    fn a_table_without_borders_in_a_box_is_not_one_cell() {
        let content =
            grid(&[40, 560], &[760, 730, 620], &[(0, 0, "(Title) Tj")]) + &rows(700.0, &PLACES);
        let sheets = sheets_of(&content);
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[0].text("A1"), "Title");
        assert_eq!(sheets[1].text("B3"), "Taipei");
    }

    #[test]
    fn columns_without_an_outer_border_are_in_the_table() {
        // Lines across from 72 to 522, and only two down, between the columns.
        let mut content = String::from("0.75 w 0 0 0 RG\n");
        for y in [700, 670, 640] {
            let _ = writeln!(content, "72 {y} m 522 {y} l S");
        }
        for x in [222, 372] {
            let _ = writeln!(content, "{x} 700 m {x} 640 l S");
        }
        content += &lines(&[
            (78.0, 684.0, "First"),
            (228.0, 684.0, "Second"),
            (378.0, 684.0, "Third"),
            (78.0, 654.0, "1"),
            (228.0, 654.0, "2"),
            (378.0, 654.0, "3"),
        ]);
        let sheet = &sheets_of(&content)[0];
        assert_eq!((sheet.rows, sheet.widths.len()), (2, 3));
        assert_eq!((sheet.text("A1"), sheet.text("C1")), ("First", "Third"));
        assert_eq!(sheet.cells["C2"], Value::Number(3.0));
    }

    #[test]
    fn tables_beside_each_other_go_from_left_to_right() {
        let right = grid(&[320, 420, 520], &[720, 696, 672], &[(0, 0, "(Right) Tj")]);
        let left = grid(&[72, 172, 272], &[720, 696, 672], &[(0, 0, "(Left) Tj")]);
        let sheets = sheets_of(&(right + &left));
        assert_eq!(
            (sheets[0].text("A1"), sheets[1].text("A1")),
            ("Left", "Right")
        );
    }

    #[test]
    fn a_page_with_more_text_than_is_looked_at_is_an_error() {
        let mut content = grid(&[72, 222, 372], &[780, 760, 740], &[(0, 0, "(T) Tj")]);
        for n in 0..4_100 {
            let (x, y) = (5 + 20 * (n % 30), 700.0 - 3.2 * (n / 30) as f32);
            let _ = writeln!(content, "BT /F1 2 Tf {x} {y} Td (k) Tj ET");
        }
        assert!(matches!(
            export(&pdf_of(&[(612, 792, &content)]), &[0], &chinese()),
            Err(EngineError::TablesTooComplex)
        ));
    }

    #[test]
    fn a_number_with_a_smaller_one_behind_it_is_text() {
        let texts = [(0, 0, "(123) Tj /F1 6 Tf 4 Ts (4) Tj"), (1, 1, "(123) Tj")];
        let content = grid(&[72, 320, 560], &[700, 670, 640], &texts);
        let pdf = pdf_of(&[(612, 792, &content)]);
        let sheet = &read_back(&export(&pdf, &[0], &chinese()).unwrap())[0];
        assert!(sheet.text("A1").starts_with("123"), "{:?}", sheet.cells);
        assert_eq!(sheet.cells["B2"], Value::Number(123.0));
    }

    #[test]
    fn several_tables_of_a_page_are_numbered_from_the_top_and_pages_are_in_the_order_asked() {
        let lower = grid(
            &[72, 222, 372],
            &[540, 516, 492],
            &[(0, 0, "(LowerTable) Tj")],
        );
        let upper = grid(
            &[72, 222, 372],
            &[720, 696, 672],
            &[(0, 0, "(UpperTable) Tj")],
        );
        let both = format!("{lower}{upper}");
        let pdf = pdf_of(&[
            (612, 792, &both),
            (612, 792, "BT /F1 12 Tf 72 700 Td (No table here) Tj ET"),
            (612, 792, &upper),
        ]);
        let sheets = read_back(&export(&pdf, &[2, 1, 0], &chinese()).unwrap());
        let found: Vec<_> = (sheets.iter())
            .map(|sheet| (sheet.name.as_str(), sheet.text("A1")))
            .collect();
        assert_eq!(
            found,
            [
                ("第 3 頁", "UpperTable"),
                ("第 1 頁 (1)", "UpperTable"),
                ("第 1 頁 (2)", "LowerTable"),
            ]
        );
        let sheets = read_back(&export(&pdf, &[0], &english()).unwrap());
        assert_eq!(sheets[1].name, "Page 1 (2)");
    }

    #[test]
    fn pages_without_tables_have_no_workbook() {
        for name in [
            "docx-two-column.pdf",
            "mixed-text-zh-en.pdf",
            "image-only.pdf",
        ] {
            assert!(
                matches!(
                    export(&corpus(name), &[0], &chinese()),
                    Err(EngineError::NoTables)
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn a_page_that_is_too_much_to_look_at_is_an_error_and_not_left_out() {
        let xs: Vec<u32> = (0..=MAX_TABLE_COLS as u32 + 1)
            .map(|n| 40 + n * 16)
            .collect();
        let wide = grid(&xs, &[700, 680, 660], &[(0, 0, "(W) Tj")]);
        let table = grid(&[72, 222, 372], &[720, 696, 672], &[(0, 0, "(T) Tj")]);
        let pdf = pdf_of(&[(612, 792, &table), (612, 792, &wide)]);
        assert!(export(&pdf, &[0], &chinese()).is_ok());
        assert!(matches!(
            export(&pdf, &[0, 1], &chinese()),
            Err(EngineError::TablesTooComplex)
        ));
    }

    #[test]
    fn what_is_not_a_request_for_pages_is_refused() {
        let pdf = corpus("docx-bordered-table.pdf");
        for pages in [&[][..], &[0, 0][..]] {
            assert!(matches!(
                export(&pdf, pages, &chinese()),
                Err(EngineError::InvalidEdit(_))
            ));
        }
        assert!(matches!(
            export(&pdf, &[0, 2], &chinese()),
            Err(EngineError::PageOutOfRange(2))
        ));
    }

    #[test]
    fn the_same_pages_give_the_same_bytes() {
        let pdf = corpus("docx-bordered-table.pdf");
        let first = export(&pdf, &[0, 1], &chinese()).unwrap();
        for _ in 0..3 {
            assert!(export(&pdf, &[0, 1], &chinese()).unwrap() == first);
        }
    }

    fn table(rows: usize, cols: usize, texts: &[&str]) -> TableGrid {
        TableGrid {
            col_widths_pt: vec![60.0; cols],
            row_count: rows,
            cells: (texts.iter().enumerate())
                .map(|(n, text)| GridCell {
                    row: n / cols,
                    col: n % cols,
                    row_span: 1,
                    col_span: 1,
                    text: (*text).to_owned(),
                    one_piece: true,
                })
                .collect(),
        }
    }

    fn one_cell(text: &str) -> TableGrid {
        table(1, 1, &[text])
    }

    fn workbook_of(tables: &[TableGrid]) -> Result<Workbook, EngineError> {
        let mut workbook = Workbook::new(MAX_XLSX_BYTES);
        for (n, table) in tables.iter().enumerate() {
            workbook.add(sheet_name(&chinese(), n as u32 + 1, None), table)?;
        }
        Ok(workbook)
    }

    fn is_too_large<T>(result: Result<T, EngineError>) -> bool {
        matches!(result, Err(EngineError::OutputTooLarge))
    }

    #[test]
    fn beyond_each_limit_is_an_error() {
        // Characters in a cell, as Excel counts them: a letter beyond U+FFFF is two.
        let full = "x".repeat(MAX_CELL_CHARS);
        let bytes = workbook_of(&[one_cell(&full)]).unwrap().finish().unwrap();
        assert_eq!(read_back(&bytes)[0].text("A1"), full);
        assert!(is_too_large(workbook_of(&[one_cell(&format!("{full}x"))])));
        let pairs = "\u{20000}".repeat(MAX_CELL_CHARS / 2);
        assert!(workbook_of(&[one_cell(&pairs)]).is_ok());
        assert!(is_too_large(workbook_of(&[one_cell(&format!(
            "{pairs}\u{20000}"
        ))])));
        // Lines.
        let lines = "x\n".repeat(MAX_CELL_BREAKS) + "x";
        assert!(workbook_of(&[one_cell(&lines)]).is_ok());
        assert!(is_too_large(workbook_of(&[one_cell(&format!(
            "{lines}\nx"
        ))])));
        // Rows, columns and cells.
        assert!(workbook_of(&[table(MAX_TABLE_ROWS, 1, &["x"])]).is_ok());
        assert!(is_too_large(workbook_of(&[table(
            MAX_TABLE_ROWS + 1,
            1,
            &["x"]
        )])));
        assert!(workbook_of(&[table(1, MAX_TABLE_COLS, &["x"])]).is_ok());
        assert!(is_too_large(workbook_of(&[table(
            1,
            MAX_TABLE_COLS + 1,
            &["x"]
        )])));
        assert!(is_too_large(workbook_of(&[table(100, 21, &["x"])])));
        // Sheets.
        let mut workbook = Workbook::new(MAX_XLSX_BYTES);
        for n in 1..=MAX_SHEETS {
            let name = sheet_name(&chinese(), n as u32, None);
            workbook.add(name, &one_cell("x")).unwrap();
        }
        assert!(is_too_large(
            workbook.add("one more".into(), &one_cell("x"))
        ));
        // The name of a sheet, which the highest page there can be keeps to.
        let mut workbook = Workbook::new(MAX_XLSX_BYTES);
        for names in [&chinese(), &english()] {
            let name = sheet_name(names, u32::MAX, Some(MAX_SHEETS));
            assert!(workbook.add(name, &one_cell("x")).is_ok());
        }
        assert!(is_too_large(workbook.add("x".repeat(32), &one_cell("x"))));
    }

    #[test]
    fn a_workbook_beyond_its_size_is_an_error_while_it_is_made_and_when_it_is_done() {
        let mut small = Workbook::new(4_000);
        assert!(small.add("a".into(), &one_cell(&"x".repeat(100))).is_ok());
        assert!(is_too_large(
            small.add("b".into(), &one_cell(&"y".repeat(4_000)))
        ));
        // It ends at the cell that is too much, not at the end of the table.
        let texts: Vec<String> = (0..100).map(|n| format!("{n:0>1000}")).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let mut small = Workbook::new(4_000);
        assert!(is_too_large(small.add("a".into(), &table(100, 1, &texts))));
        assert!(small.shared.len() < 6_000, "{}", small.shared.len());
        // The sheets fit, but not with the parts around them.
        let mut tight = Workbook::new(1_000);
        tight.add("a".into(), &one_cell("x")).unwrap();
        assert!(is_too_large(tight.finish()));
    }

    #[test]
    fn a_text_in_many_cells_is_in_the_file_once() {
        let workbook = workbook_of(&[table(2, 2, &["x", "y", "x", "x"])]).unwrap();
        assert_eq!(workbook.shared.matches("<si>").count(), 2);
        let sheets = read_back(&workbook.finish().unwrap());
        assert_eq!(sheets[0].text("B1"), "y");
        assert_eq!(sheets[0].text("B2"), "x");
    }

    #[test]
    fn columns_have_the_letters_of_excel() {
        for (col, letters) in [(0, "A"), (25, "Z"), (26, "AA"), (701, "ZZ"), (702, "AAA")] {
            assert_eq!(column(col), letters);
            assert_eq!(place(&cell_name(4, col)), (4, col));
        }
        assert_eq!(column(EXCEL_COLS - 1), "XFD");
    }

    #[test]
    fn a_column_is_never_wider_or_narrower_than_excel_takes() {
        for (points, width) in [(0.0, 1.0), (54.0, 9.571), (1e9, 255.0), (f32::NAN, 8.43)] {
            assert!((column_width(points) - width).abs() < 0.001, "{points}");
        }
    }

    /// Every sample of the corpus that has tables gives a workbook that holds together (merges that
    /// overlap, a part that is not listed and the like fail in `read_back`).
    #[test]
    fn the_workbook_of_every_sample_holds_together() {
        let folder =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus/benign");
        let mut with_tables = 0;
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "pdf") {
                continue;
            }
            let Ok(document) = PdfDocument::from_bytes(&std::fs::read(&path).unwrap()) else {
                continue;
            };
            let pages: Vec<u32> = (0..document.page_count().unwrap()).collect();
            let mut out = Vec::new();
            match document.xlsx(&pages, &chinese(), &mut out) {
                Ok(_) => {
                    with_tables += 1;
                    assert!(!read_back(&out).is_empty());
                }
                Err(EngineError::NoTables) => {}
                Err(error) => panic!("{}: {error}", path.display()),
            }
        }
        assert!(with_tables >= 2, "{with_tables}");
    }
}
