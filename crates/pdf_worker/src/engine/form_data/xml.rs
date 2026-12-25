//! Strict readers for form data in XFDF and in the XML of Acrobat's "Export Data" (B9-05, #905,
//! ADR 0042), under the rules ADR 0033 made for XFDF: UTF-8 only, no `<!DOCTYPE>`, only the five
//! predefined entities and character references, well-formed XML 1.0, and at most `MAX_XFDF_DEPTH`
//! elements inside one another. In XFDF only `<f>` and `<fields>` are read; `<annots>` and all
//! else is stepped over.

#![forbid(unsafe_code)]

use ipc_contract::limits::{MAX_FIELD_VALUE_BYTES, MAX_XFDF_DEPTH};
use ipc_contract::types::{FormDataRefusalReason as Refusal, XfdfRefusalReason};
use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::reader::NsReader;

use super::super::xfdf_import::{
    check_declaration, map_xml_err, resolve_general_ref, validate_xml_chars,
};
use super::{Collector, FormDataFile, utf8_text};

const XFDF_NAMESPACE: &str = "http://ns.adobe.com/xfdf/";
/// Where the XML of form data keeps a name that is no element name (`xfdf:original`).
const ORIGINAL_NAMESPACE: &str = "http://ns.adobe.com/xfdf-transition/";

/// Most attributes of one element: an element of form data has one or two, and looking for two
/// of the same name compares each with all before it.
const MAX_ATTRIBUTES: usize = 64;

/// Most bytes of a value kept while it is read: what is cut off later (a carriage return before
/// each line feed) at most doubles it.
const MAX_RAW_VALUE_BYTES: usize = 2 * MAX_FIELD_VALUE_BYTES as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    /// `<xfdf><fields><field name="…"><value>…</value></field></fields></xfdf>`
    Xfdf,
    /// `<fields><Name>…</Name></fields>`
    Data,
}

/// A field being read.
#[derive(Debug, Default)]
struct Field {
    /// Its full name; `None` if it cannot be one of the document's.
    name: Option<String>,
    value: String,
    /// XFDF: how many `<value>` it has. XML: whether another field is inside it.
    values: usize,
    parent: bool,
    /// XFDF: it has a rich text value, which is not read.
    rich: bool,
    /// Part of its value is not read: an element in a `<value>`, or in XML text after a field
    /// inside. The rest alone would say something else.
    partial: bool,
}

enum Element {
    Xfdf,
    Fields,
    Field(Field),
    Value,
    /// Stepped over, with all that is in it.
    Ignored,
}

struct State {
    dialect: Dialect,
    open: Vec<Element>,
    fields: Collector,
    source: Option<String>,
}

/// `result` of a check shared with the import of annotations, with its reason as one of ours.
fn shared<T>(result: Result<T, XfdfRefusalReason>) -> Result<T, Refusal> {
    result.map_err(|reason| match reason {
        XfdfRefusalReason::UnsupportedEncoding => Refusal::UnsupportedEncoding,
        XfdfRefusalReason::DocTypeForbidden => Refusal::DocTypeForbidden,
        XfdfRefusalReason::EntityForbidden => Refusal::EntityForbidden,
        XfdfRefusalReason::DepthExceeded => Refusal::DepthExceeded,
        XfdfRefusalReason::NotXfdf => Refusal::NotFormData,
        _ => Refusal::Malformed,
    })
}

/// Reads the names and values of the fields in the file `raw`.
pub(super) fn read(raw: &[u8], dialect: Dialect) -> Result<FormDataFile, Refusal> {
    let mut reader = NsReader::from_str(utf8_text(raw)?);
    {
        let config = reader.config_mut();
        config.check_comments = true;
        config.check_end_names = true;
        config.allow_unmatched_ends = false;
        config.allow_dangling_amp = false;
        config.trim_text(false);
        config.expand_empty_elements = false;
    }
    let mut state = State {
        dialect,
        open: Vec::new(),
        fields: Collector::default(),
        source: None,
    };
    let mut seen_declaration = false;
    let mut seen_root = false;

    loop {
        let event = shared(reader.read_event().map_err(map_xml_err))?;
        match event {
            Event::Decl(declaration) => {
                if seen_root || seen_declaration {
                    return Err(Refusal::Malformed);
                }
                seen_declaration = true;
                shared(check_declaration(&declaration))?;
            }
            Event::DocType(_) => return Err(Refusal::DocTypeForbidden),
            Event::PI(instruction) => shared(validate_xml_chars(instruction.as_ref()))?,
            Event::Comment(comment) => shared(validate_xml_chars(comment.as_ref()))?,
            Event::Text(text) => {
                let text: &str = text.as_ref();
                shared(validate_xml_chars(text))?;
                if state.open.is_empty() && !is_blank(text) {
                    return Err(Refusal::Malformed);
                }
                state.text(text)?;
            }
            Event::CData(text) => {
                let text: &str = text.as_ref();
                shared(validate_xml_chars(text))?;
                if state.open.is_empty() {
                    return Err(Refusal::Malformed);
                }
                state.text(text)?;
            }
            Event::GeneralRef(reference) => {
                let c = shared(resolve_general_ref(&reference))?;
                if state.open.is_empty() {
                    return Err(Refusal::Malformed);
                }
                state.text(c.encode_utf8(&mut [0; 4]))?;
            }
            // A second root element.
            Event::Start(_) | Event::Empty(_) if state.open.is_empty() && seen_root => {
                return Err(Refusal::Malformed);
            }
            Event::Start(element) => {
                seen_root = true;
                state.start(&reader, &element)?;
            }
            Event::Empty(element) => {
                seen_root = true;
                state.start(&reader, &element)?;
                state.end()?;
            }
            // That it closes the element it should is quick-xml's to check.
            Event::End(_) => state.end()?,
            Event::Eof => {
                if !seen_root || !state.open.is_empty() {
                    return Err(Refusal::Malformed);
                }
                break;
            }
        }
    }

    Ok(FormDataFile {
        fields: state.fields.finish(),
        source: state.source,
        ignored: 0,
    })
}

/// Whether `text` is nothing but the white space of XML.
fn is_blank(text: &str) -> bool {
    text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

impl State {
    fn start(&mut self, reader: &NsReader<&[u8]>, element: &BytesStart<'_>) -> Result<(), Refusal> {
        if self.open.len() == MAX_XFDF_DEPTH {
            return Err(Refusal::DepthExceeded);
        }
        let qualified = element.name();
        shared(validate_xml_chars(qualified.as_ref()))?;
        let (namespace, local) = reader.resolver().resolve_element(qualified);
        let own = match namespace {
            ResolveResult::Unbound => true,
            ResolveResult::Bound(Namespace(name)) => {
                self.dialect == Dialect::Xfdf && name == XFDF_NAMESPACE
            }
            ResolveResult::Unknown(_) => return Err(Refusal::Malformed),
        };
        let local: &str = local.as_ref();
        // Every attribute is checked, whether or not the import reads the element.
        let wanted = match (self.dialect, local) {
            (Dialect::Data, _) => (Some(ORIGINAL_NAMESPACE), "original"),
            (Dialect::Xfdf, "f") => (None, "href"),
            (Dialect::Xfdf, _) => (None, "name"),
        };
        let attribute = attribute(reader, element, wanted)?;

        if let [.., Element::Field(field), Element::Value] = self.open.as_mut_slice() {
            field.partial = true;
        }
        let next = match (self.open.last_mut(), self.dialect) {
            (None, Dialect::Xfdf) if own && local == "xfdf" => Element::Xfdf,
            (None, Dialect::Data) if own && local == "fields" => Element::Fields,
            (None, _) => return Err(Refusal::NotFormData),
            (Some(Element::Xfdf), _) if own && local == "fields" => Element::Fields,
            (Some(Element::Xfdf), _) if own && local == "f" => {
                if self.source.is_none() {
                    self.source = attribute;
                }
                Element::Ignored
            }
            (Some(Element::Fields), Dialect::Xfdf) if own && local == "field" => {
                let name = attribute.unwrap_or_default();
                Element::Field(self.fields.field("", &name)?)
            }
            (Some(Element::Field(parent)), Dialect::Xfdf) if own && local == "field" => {
                let name = attribute.unwrap_or_default();
                Element::Field(match &parent.name {
                    Some(parent) => self.fields.field(parent, &name)?,
                    None => Field::default(),
                })
            }
            (Some(Element::Field(field)), Dialect::Xfdf) if own && local == "value" => {
                field.values += 1;
                Element::Value
            }
            (Some(Element::Field(field)), Dialect::Xfdf) if own && local == "value-richtext" => {
                field.rich = true;
                Element::Ignored
            }
            (Some(Element::Fields), Dialect::Data) => {
                let name = attribute.as_deref().unwrap_or(qualified.as_ref());
                Element::Field(self.fields.field("", name)?)
            }
            (Some(Element::Field(parent)), Dialect::Data) => {
                parent.parent = true;
                let name = attribute.as_deref().unwrap_or(qualified.as_ref());
                Element::Field(match &parent.name {
                    Some(parent) => self.fields.field(parent, name)?,
                    None => Field::default(),
                })
            }
            _ => Element::Ignored,
        };
        self.open.push(next);
        Ok(())
    }

    fn end(&mut self) -> Result<(), Refusal> {
        let Some(Element::Field(field)) = self.open.pop() else {
            return Ok(());
        };
        let value = match self.dialect {
            _ if field.partial => None,
            Dialect::Xfdf => match field.values {
                0 if !field.rich => return Ok(()),
                1 => Some(field.value),
                // Several choices of a list, or only rich text.
                _ => None,
            },
            // The text before the first field inside, less the line end the export puts there:
            // a field that has others inside seldom has a value of its own.
            Dialect::Data if field.parent => {
                if field.value.trim().is_empty() {
                    return Ok(());
                }
                let value = field.value.strip_suffix('\n').unwrap_or(&field.value);
                Some(value.to_owned())
            }
            Dialect::Data => Some(field.value),
        };
        self.fields.push(field.name, value)
    }

    /// Adds `text` to the value it is part of, if it is part of one.
    fn text(&mut self, text: &str) -> Result<(), Refusal> {
        let field = match (self.open.as_mut_slice(), self.dialect) {
            ([.., Element::Field(field), Element::Value], Dialect::Xfdf) => field,
            ([.., Element::Field(field)], Dialect::Data) if field.parent => {
                field.partial |= !is_blank(text);
                return Ok(());
            }
            ([.., Element::Field(field)], Dialect::Data) => field,
            _ => return Ok(()),
        };
        // Of several values none is used: see `end`.
        if field.values > 1 {
            return Ok(());
        }
        if field.value.len() + text.len() > MAX_RAW_VALUE_BYTES {
            return Err(Refusal::ValueTooLong);
        }
        field.value.push_str(text);
        Ok(())
    }
}

impl Collector {
    fn field(&mut self, parent: &str, partial: &str) -> Result<Field, Refusal> {
        Ok(Field {
            name: self.name(parent, partial)?,
            ..Field::default()
        })
    }
}

/// The value of the attribute `(namespace, name)` of `element`, if it has it; all its attributes
/// are checked.
fn attribute(
    reader: &NsReader<&[u8]>,
    element: &BytesStart<'_>,
    (namespace, name): (Option<&str>, &str),
) -> Result<Option<String>, Refusal> {
    let mut found = None;
    for (index, attribute) in element.attributes().with_checks(true).enumerate() {
        if index == MAX_ATTRIBUTES {
            return Err(Refusal::TooMuchData);
        }
        let attribute = attribute.map_err(|_| Refusal::Malformed)?;
        shared(validate_xml_chars(attribute.key.as_ref()))?;
        let value = shared(
            attribute
                .normalized_value(XmlVersion::Explicit1_0)
                .map_err(map_xml_err),
        )?;
        shared(validate_xml_chars(&value))?;
        let (bound, local) = reader.resolver().resolve_attribute(attribute.key);
        let same = match bound {
            ResolveResult::Unbound => namespace.is_none(),
            ResolveResult::Bound(Namespace(bound)) => namespace == Some(bound),
            ResolveResult::Unknown(_) => return Err(Refusal::Malformed),
        };
        if same && local.as_ref() == name {
            found = Some(value.into_owned());
        }
    }
    Ok(found)
}
