//! A small, strict reader for FDF files (B9-05, #905, ADR 0042).
//!
//! It knows only what form data needs: indirect objects, dictionaries, arrays, names, strings,
//! numbers, booleans, `null`, and references to objects of the same file. From the trailer's
//! `/Root` it goes to `/FDF`, and reads `/F` and `/Fields` (`/T`, `/V`, `/Kids`). Scripts, actions,
//! annotations, embedded files and pages are stepped over and counted, never kept. A stream, an
//! encrypted file, a reference that leads nowhere or in a circle, and anything that is not PDF
//! syntax refuse the whole file.
//!
//! Nothing here calls itself: values and fields inside one another are kept on a stack that is at
//! most `MAX_FDF_DEPTH` deep, and what is kept is bounded by `MAX_FDF_OBJECTS`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use ipc_contract::limits::{MAX_FDF_DEPTH, MAX_FDF_OBJECTS, MAX_FORM_DATA_TOTAL_BYTES};
use ipc_contract::types::FormDataRefusalReason as Refusal;

use super::{Collector, FormDataFile};

/// The number and generation of an indirect object.
type ObjectId = (u32, u32);

/// The dictionary keys the import looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Root,
    Fdf,
    Fields,
    Kids,
    T,
    V,
    F,
    Uf,
}

impl Key {
    /// Whether an array or dictionary under this key is looked into. A name (`/T`) never is one;
    /// a value (`/V`) that is one cannot be filled in.
    fn has_parts(self) -> bool {
        !matches!(self, Key::T | Key::V)
    }
}

/// What a dictionary key means to the import.
enum KeyKind {
    Read(Key),
    /// Never read, only counted (ADR 0042).
    Counted,
    /// `/Encoding`: counted too, but strings that depend on it cannot be trusted.
    Encoding,
    Encrypt,
    Other,
}

fn key_kind(name: &[u8]) -> KeyKind {
    match name {
        b"Root" => KeyKind::Read(Key::Root),
        b"FDF" => KeyKind::Read(Key::Fdf),
        b"Fields" => KeyKind::Read(Key::Fields),
        b"Kids" => KeyKind::Read(Key::Kids),
        b"T" => KeyKind::Read(Key::T),
        b"V" => KeyKind::Read(Key::V),
        b"F" => KeyKind::Read(Key::F),
        b"UF" => KeyKind::Read(Key::Uf),
        b"JavaScript" | b"A" | b"AA" | b"EmbeddedFDFs" | b"Annots" | b"Pages" | b"Status"
        | b"Target" | b"Differences" => KeyKind::Counted,
        b"Encoding" => KeyKind::Encoding,
        b"Encrypt" => KeyKind::Encrypt,
        _ => KeyKind::Other,
    }
}

#[derive(Debug, Default)]
struct Dict {
    entries: Vec<(Key, Value)>,
    /// How many keys it has that are never read.
    counted: u32,
    encoding: bool,
}

impl Dict {
    fn get(&self, key: Key) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(found, _)| *found == key)
            .map(|(_, value)| value)
    }
}

#[derive(Debug, Default)]
struct Array {
    /// Its dictionaries and references.
    items: Vec<Value>,
    /// It has something else too, so it is no list of fields.
    mixed: bool,
}

#[derive(Debug)]
enum Value {
    Null,
    Name(Vec<u8>),
    Text(Vec<u8>),
    Array(Array),
    Dict(Dict),
    Reference(ObjectId),
    /// A number, a boolean, or an array or dictionary the import does not look into.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    DictOpen,
    DictClose,
    ArrayOpen,
    ArrayClose,
    /// What follows the `/`.
    Name(&'a [u8]),
    /// What is between the parentheses.
    Literal(&'a [u8]),
    /// What is between `<` and `>`.
    Hex(&'a [u8]),
    Number(&'a [u8]),
    Word(&'a [u8]),
    End,
}

fn is_space(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

struct Lexer<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// Steps over white space and comments.
    fn skip_space(&mut self) {
        while let Some(byte) = self.peek() {
            if is_space(byte) {
                self.at += 1;
            } else if byte == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.at += 1;
                }
            } else {
                return;
            }
        }
    }

    /// The run of ordinary characters from here on.
    fn regular(&mut self) -> &'a [u8] {
        let start = self.at;
        while self
            .peek()
            .is_some_and(|byte| !is_space(byte) && !is_delimiter(byte))
        {
            self.at += 1;
        }
        &self.bytes[start..self.at]
    }

    fn token(&mut self) -> Result<Token<'a>, Refusal> {
        self.skip_space();
        let Some(byte) = self.peek() else {
            return Ok(Token::End);
        };
        let second = self.bytes.get(self.at + 1).copied();
        match byte {
            b'<' if second == Some(b'<') => {
                self.at += 2;
                Ok(Token::DictOpen)
            }
            b'>' if second == Some(b'>') => {
                self.at += 2;
                Ok(Token::DictClose)
            }
            b'<' => {
                self.at += 1;
                self.hex()
            }
            b'(' => {
                self.at += 1;
                self.literal()
            }
            b'[' => {
                self.at += 1;
                Ok(Token::ArrayOpen)
            }
            b']' => {
                self.at += 1;
                Ok(Token::ArrayClose)
            }
            b'/' => {
                self.at += 1;
                Ok(Token::Name(self.regular()))
            }
            b'>' | b')' | b'{' | b'}' => Err(Refusal::Malformed),
            b'+' | b'-' | b'.' | b'0'..=b'9' => {
                let run = self.regular();
                let digits = run
                    .strip_prefix(b"+")
                    .or(run.strip_prefix(b"-"))
                    .unwrap_or(run);
                let points = digits.iter().filter(|&&b| b == b'.').count();
                let numeric = digits.iter().all(|b| b.is_ascii_digit() || *b == b'.');
                if !numeric || points > 1 || digits.len() == points {
                    return Err(Refusal::Malformed);
                }
                Ok(Token::Number(run))
            }
            _ => Ok(Token::Word(self.regular())),
        }
    }

    fn hex(&mut self) -> Result<Token<'a>, Refusal> {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if byte == b'>' {
                let content = &self.bytes[start..self.at];
                self.at += 1;
                return Ok(Token::Hex(content));
            }
            if !byte.is_ascii_hexdigit() && !is_space(byte) {
                return Err(Refusal::Malformed);
            }
            self.at += 1;
        }
        Err(Refusal::Malformed)
    }

    fn literal(&mut self) -> Result<Token<'a>, Refusal> {
        let start = self.at;
        let mut open = 1usize;
        while let Some(byte) = self.peek() {
            match byte {
                // The character after it, whatever it is, opens and closes nothing.
                b'\\' => self.at += 1,
                b'(' => open += 1,
                b')' => {
                    open -= 1;
                    if open == 0 {
                        let content = &self.bytes[start..self.at];
                        self.at += 1;
                        return Ok(Token::Literal(content));
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
        Err(Refusal::Malformed)
    }

    /// The object a reference names, if `number` is followed by a generation and `R`; else
    /// nothing is read.
    fn reference(&mut self, number: &[u8]) -> Result<Option<ObjectId>, Refusal> {
        let Some(number) = whole(number) else {
            return Ok(None);
        };
        let back = self.at;
        self.skip_space();
        if self.peek().is_some_and(|byte| byte.is_ascii_digit())
            && let Token::Number(generation) = self.token()?
            && let Some(generation) = whole(generation)
        {
            self.skip_space();
            if self.peek() == Some(b'R') && self.regular() == b"R" {
                return Ok(Some((number, generation)));
            }
        }
        self.at = back;
        Ok(None)
    }
}

/// A number without sign or decimal point.
fn whole(digits: &[u8]) -> Option<u32> {
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

/// The bytes of a name, with `#XX` undone.
fn name_bytes(raw: &[u8]) -> Result<Vec<u8>, Refusal> {
    let mut out = Vec::with_capacity(raw.len());
    let mut rest = raw.iter().copied();
    while let Some(byte) = rest.next() {
        if byte != b'#' {
            out.push(byte);
            continue;
        }
        let digits = (
            rest.next().and_then(hex_digit),
            rest.next().and_then(hex_digit),
        );
        let (Some(high), Some(low)) = digits else {
            return Err(Refusal::Malformed);
        };
        out.push(high << 4 | low);
    }
    Ok(out)
}

/// The bytes of `<…>`; a missing last digit is 0. The lexer let only digits and spaces through.
fn hex_bytes(raw: &[u8]) -> Vec<u8> {
    let digits: Vec<u8> = raw.iter().copied().filter_map(hex_digit).collect();
    digits
        .chunks(2)
        .map(|pair| pair[0] << 4 | pair.get(1).copied().unwrap_or(0))
        .collect()
}

/// The bytes of `(…)`, with escapes undone and every line end as one line feed.
fn literal_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut at = 0;
    while let Some(&byte) = raw.get(at) {
        at += 1;
        match byte {
            b'\r' => {
                if raw.get(at) == Some(&b'\n') {
                    at += 1;
                }
                out.push(b'\n');
            }
            b'\\' => {
                let Some(&escaped) = raw.get(at) else { break };
                at += 1;
                match escaped {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0C),
                    // A line that goes on.
                    b'\n' => {}
                    b'\r' => {
                        if raw.get(at) == Some(&b'\n') {
                            at += 1;
                        }
                    }
                    b'0'..=b'7' => {
                        let mut code = u32::from(escaped - b'0');
                        for _ in 0..2 {
                            let Some(&digit @ b'0'..=b'7') = raw.get(at) else {
                                break;
                            };
                            code = code * 8 + u32::from(digit - b'0');
                            at += 1;
                        }
                        // High-order overflow is ignored (ISO 32000-1, 7.3.4.2).
                        out.push((code & 0xFF) as u8);
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// What PDFDocEncoding has at the bytes that are not Latin-1 (ISO 32000-1, D.2).
fn pdf_doc_char(byte: u8) -> Option<char> {
    const LOW: [char; 8] = [
        '\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}',
        '\u{02DC}',
    ];
    const HIGH: [char; 31] = [
        '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}',
        '\u{2044}', '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}',
        '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}',
        '\u{0141}', '\u{0152}', '\u{0160}', '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}',
        '\u{0153}', '\u{0161}', '\u{017E}',
    ];
    match byte {
        0x18..=0x1F => Some(LOW[usize::from(byte - 0x18)]),
        0x80..=0x9E => Some(HIGH[usize::from(byte - 0x80)]),
        0x7F | 0x9F | 0xAD => None,
        0xA0 => Some('\u{20AC}'),
        other => Some(char::from(other)),
    }
}

/// The text of a string: UTF-16BE with a byte order mark, or else PDFDocEncoding. `None` if it is
/// neither, or if the file says that its strings are in another encoding and this one depends on
/// it: filling in the wrong letters is worse than none.
fn text(bytes: &[u8], other_encoding: bool) -> Option<String> {
    if let Some(units) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (units, rest) = units.as_chunks::<2>();
        if !rest.is_empty() {
            return None;
        }
        let units = units.iter().map(|pair| u16::from_be_bytes(*pair));
        return char::decode_utf16(units).collect::<Result<_, _>>().ok();
    }
    let marked = bytes.starts_with(&[0xEF, 0xBB, 0xBF]) || bytes.starts_with(&[0xFF, 0xFE]);
    if marked || (other_encoding && !bytes.is_ascii()) {
        return None;
    }
    bytes.iter().map(|&byte| pdf_doc_char(byte)).collect()
}

/// An array or dictionary being read; one that is not `kept` is only stepped over.
enum Open {
    Array {
        array: Array,
        kept: bool,
    },
    Dict {
        dict: Dict,
        /// The key whose value comes next: `Some(None)` for one that is not read.
        key: Option<Option<Key>>,
        kept: bool,
    },
}

struct Reader<'a> {
    lexer: Lexer<'a>,
    objects: HashMap<ObjectId, Value>,
    trailer: Option<Dict>,
    kept: usize,
}

impl<'a> Reader<'a> {
    fn keep_one(&mut self) -> Result<(), Refusal> {
        self.kept += 1;
        if self.kept > MAX_FDF_OBJECTS {
            return Err(Refusal::TooMuchData);
        }
        Ok(())
    }

    /// Reads the whole file: its objects and its one trailer.
    fn file(&mut self) -> Result<(), Refusal> {
        loop {
            match self.lexer.token()? {
                Token::End => return Ok(()),
                // Objects after the trailer would be a changed file: one set of objects only.
                Token::Number(number) if self.trailer.is_none() => self.object(number)?,
                Token::Word(b"xref") if self.trailer.is_none() => {
                    // Nothing needs the table: objects are found by reading the file.
                    loop {
                        match self.lexer.token()? {
                            Token::Number(_) | Token::Word(b"f" | b"n") => {}
                            Token::Word(b"trailer") => break self.trailer()?,
                            _ => return Err(Refusal::Malformed),
                        }
                    }
                }
                Token::Word(b"trailer") if self.trailer.is_none() => self.trailer()?,
                Token::Word(b"startxref") if self.trailer.is_some() => {
                    let Token::Number(_) = self.lexer.token()? else {
                        return Err(Refusal::Malformed);
                    };
                }
                _ => return Err(Refusal::Malformed),
            }
        }
    }

    fn object(&mut self, number: &[u8]) -> Result<(), Refusal> {
        let Token::Number(generation) = self.lexer.token()? else {
            return Err(Refusal::Malformed);
        };
        let (Some(number), Some(generation)) = (whole(number), whole(generation)) else {
            return Err(Refusal::Malformed);
        };
        if self.lexer.token()? != Token::Word(b"obj") {
            return Err(Refusal::Malformed);
        }
        let value = self.value()?;
        match self.lexer.token()? {
            Token::Word(b"endobj") => {}
            Token::Word(b"stream") => return Err(Refusal::StreamForbidden),
            _ => return Err(Refusal::Malformed),
        }
        self.keep_one()?;
        match self.objects.insert((number, generation), value) {
            None => Ok(()),
            Some(_) => Err(Refusal::Malformed),
        }
    }

    fn trailer(&mut self) -> Result<(), Refusal> {
        let Value::Dict(dict) = self.value()? else {
            return Err(Refusal::Malformed);
        };
        self.trailer = Some(dict);
        Ok(())
    }

    /// Reads one value, with all that is in it.
    fn value(&mut self) -> Result<Value, Refusal> {
        let mut open: Vec<Open> = Vec::new();
        loop {
            // In a dictionary, a key comes first, or its end.
            let wants_key = matches!(open.last(), Some(Open::Dict { key: None, .. }));
            let token = self.lexer.token()?;
            let done = if wants_key {
                match token {
                    Token::Name(raw) => {
                        if let Some(Open::Dict { dict, key, kept }) = open.last_mut() {
                            *key = Some(if *kept { read_key(dict, raw)? } else { None });
                        }
                        continue;
                    }
                    Token::DictClose => close(open.pop()),
                    _ => return Err(Refusal::Malformed),
                }
            } else {
                // Whether the import looks at the value that comes now, and into it.
                let (kept, parts) = match open.last() {
                    None => (true, true),
                    Some(Open::Array { kept, .. }) => (*kept, *kept),
                    Some(Open::Dict { key, kept, .. }) => match key {
                        Some(Some(key)) => (*kept, *kept && key.has_parts()),
                        _ => (false, false),
                    },
                };
                match token {
                    Token::DictOpen | Token::ArrayOpen => {
                        if open.len() == MAX_FDF_DEPTH {
                            return Err(Refusal::DepthExceeded);
                        }
                        open.push(if token == Token::DictOpen {
                            Open::Dict {
                                dict: Dict::default(),
                                key: None,
                                kept: parts,
                            }
                        } else {
                            Open::Array {
                                array: Array::default(),
                                kept: parts,
                            }
                        });
                        continue;
                    }
                    Token::ArrayClose if matches!(open.last(), Some(Open::Array { .. })) => {
                        close(open.pop())
                    }
                    Token::Name(raw) if kept => Value::Name(name_bytes(raw)?),
                    Token::Literal(raw) if kept => Value::Text(literal_bytes(raw)),
                    Token::Hex(raw) if kept => Value::Text(hex_bytes(raw)),
                    Token::Name(_) | Token::Literal(_) | Token::Hex(_) => Value::Other,
                    Token::Number(number) => match self.lexer.reference(number)? {
                        Some(id) if kept => Value::Reference(id),
                        _ => Value::Other,
                    },
                    Token::Word(b"null") => Value::Null,
                    Token::Word(b"true" | b"false") => Value::Other,
                    _ => return Err(Refusal::Malformed),
                }
            };
            match open.last_mut() {
                None => return Ok(done),
                Some(Open::Array { array, kept: true }) => match done {
                    Value::Dict(_) | Value::Reference(_) => {
                        array.items.push(done);
                        self.keep_one()?;
                    }
                    _ => array.mixed = true,
                },
                Some(Open::Array { .. }) => {}
                Some(Open::Dict { dict, key, .. }) => {
                    if let Some(Some(key)) = key.take() {
                        dict.entries.push((key, done));
                        self.keep_one()?;
                    }
                }
            }
        }
    }

    /// What `value` is, after following references, and the object it is, if it is one.
    fn resolve<'v>(
        &'v self,
        mut value: &'v Value,
    ) -> Result<(&'v Value, Option<ObjectId>), Refusal> {
        let mut id = None;
        for _ in 0..MAX_FDF_DEPTH {
            let Value::Reference(next) = value else {
                return Ok((value, id));
            };
            id = Some(*next);
            value = self.objects.get(next).ok_or(Refusal::BrokenReference)?;
        }
        Err(Refusal::BrokenReference)
    }

    fn get<'v>(&'v self, dict: &'v Dict, key: Key) -> Result<Option<&'v Value>, Refusal> {
        match dict.get(key) {
            Some(value) => Ok(Some(self.resolve(value)?.0)),
            None => Ok(None),
        }
    }
}

/// What the key `raw` of `dict` is to the import: the key if its value is read.
fn read_key(dict: &mut Dict, raw: &[u8]) -> Result<Option<Key>, Refusal> {
    match key_kind(&name_bytes(raw)?) {
        KeyKind::Read(key) if dict.get(key).is_some() => Err(Refusal::Malformed),
        KeyKind::Read(key) => Ok(Some(key)),
        KeyKind::Counted => {
            dict.counted = dict.counted.saturating_add(1);
            Ok(None)
        }
        KeyKind::Encoding => {
            dict.counted = dict.counted.saturating_add(1);
            dict.encoding = true;
            Ok(None)
        }
        KeyKind::Encrypt => Err(Refusal::Encrypted),
        KeyKind::Other => Ok(None),
    }
}

fn close(open: Option<Open>) -> Value {
    match open {
        Some(Open::Array { array, kept: true }) => Value::Array(array),
        Some(Open::Dict {
            dict, kept: true, ..
        }) => Value::Dict(dict),
        _ => Value::Other,
    }
}

/// Turns the strings and names of a file into text. One that many fields refer to is read again
/// for each, whatever comes of it, so the size of the file alone does not bound the work.
struct TextRead {
    other_encoding: bool,
    /// How many bytes were read.
    bytes: usize,
}

impl TextRead {
    fn count(&mut self, bytes: &[u8]) -> Result<(), Refusal> {
        self.bytes = self.bytes.saturating_add(bytes.len());
        if self.bytes > MAX_FORM_DATA_TOTAL_BYTES {
            return Err(Refusal::TooMuchData);
        }
        Ok(())
    }

    fn string(&mut self, bytes: &[u8]) -> Result<Option<String>, Refusal> {
        self.count(bytes)?;
        Ok(text(bytes, self.other_encoding))
    }

    fn name(&mut self, bytes: &[u8]) -> Result<Option<String>, Refusal> {
        self.count(bytes)?;
        Ok(std::str::from_utf8(bytes).ok().map(str::to_owned))
    }
}

/// The fields of one `/Fields` or `/Kids`, and how far they are read.
struct Level<'v> {
    items: std::slice::Iter<'v, Value>,
    /// The full name of the field they belong to; `None` if it cannot be one of the document's.
    parent: Option<String>,
}

/// Reads the names and values of the fields in the FDF file `raw`.
pub(super) fn read(raw: &[u8]) -> Result<FormDataFile, Refusal> {
    if !raw.starts_with(b"%FDF-1.") {
        return Err(Refusal::NotFormData);
    }
    let mut reader = Reader {
        lexer: Lexer { bytes: raw, at: 0 },
        objects: HashMap::new(),
        trailer: None,
        kept: 0,
    };
    reader.file()?;
    let trailer = reader.trailer.as_ref().ok_or(Refusal::Malformed)?;
    let Some(Value::Dict(root)) = reader.get(trailer, Key::Root)? else {
        return Err(Refusal::Malformed);
    };
    let Some(Value::Dict(fdf)) = reader.get(root, Key::Fdf)? else {
        return Err(Refusal::NotFormData);
    };

    let mut ignored = fdf.counted;
    let mut fields = Collector::default();
    let mut read = TextRead {
        other_encoding: fdf.encoding,
        bytes: 0,
    };

    let source = match reader.get(fdf, Key::F)? {
        Some(Value::Text(bytes)) => read.string(bytes)?,
        Some(Value::Dict(file)) => {
            let named = match reader.get(file, Key::Uf)? {
                None => reader.get(file, Key::F)?,
                found => found,
            };
            match named {
                Some(Value::Text(bytes)) => read.string(bytes)?,
                _ => None,
            }
        }
        _ => None,
    };

    // A field or list of fields met a second time would be one inside itself, or a file that
    // names the same field again and again.
    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut levels: Vec<Level<'_>> = Vec::new();
    if let Some(list) = fdf.get(Key::Fields) {
        levels.push(Level {
            items: list_of(&reader, list, &mut seen)?,
            parent: Some(String::new()),
        });
    }
    while let Some(level) = levels.last_mut() {
        let Some(item) = level.items.next() else {
            levels.pop();
            continue;
        };
        let (value, id) = reader.resolve(item)?;
        if id.is_some_and(|id| !seen.insert(id)) {
            return Err(Refusal::BrokenReference);
        }
        let Value::Dict(field) = value else {
            return Err(Refusal::Malformed);
        };
        ignored = ignored.saturating_add(field.counted);

        let partial = match reader.get(field, Key::T)? {
            None | Some(Value::Null) => Some(String::new()),
            Some(Value::Text(bytes)) => read.string(bytes)?,
            Some(_) => return Err(Refusal::Malformed),
        };
        let name = match (&level.parent, partial) {
            (Some(parent), Some(partial)) => fields.name(parent, &partial)?,
            _ => None,
        };
        match reader.get(field, Key::V)? {
            None | Some(Value::Null) => {}
            Some(value) => {
                let value = match value {
                    Value::Text(bytes) => read.string(bytes)?,
                    Value::Name(bytes) => read.name(bytes)?,
                    // Several choices at once, a number, a stream of rich text…
                    _ => None,
                };
                fields.push(name.clone(), value)?;
            }
        }
        match field.get(Key::Kids) {
            None => {}
            Some(kids) => {
                if levels.len() == MAX_FDF_DEPTH {
                    return Err(Refusal::DepthExceeded);
                }
                let items = list_of(&reader, kids, &mut seen)?;
                levels.push(Level {
                    items,
                    parent: name,
                });
            }
        }
    }

    Ok(FormDataFile {
        fields: fields.finish(),
        source,
        ignored,
    })
}

/// The fields of the array `value` is, which no other field has.
fn list_of<'v>(
    reader: &'v Reader<'_>,
    value: &'v Value,
    seen: &mut HashSet<ObjectId>,
) -> Result<std::slice::Iter<'v, Value>, Refusal> {
    let (value, id) = reader.resolve(value)?;
    if id.is_some_and(|id| !seen.insert(id)) {
        return Err(Refusal::BrokenReference);
    }
    match value {
        Value::Array(array) if !array.mixed => Ok(array.items.iter()),
        Value::Null => Ok([].iter()),
        _ => Err(Refusal::Malformed),
    }
}
