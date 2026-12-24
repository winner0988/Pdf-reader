//! What the readers of form data files take and refuse, without a document. How the fields are
//! filled in is tested in `tests/form_data_import.rs`.

use std::path::Path;

use ipc_contract::limits::{MAX_FDF_DEPTH, MAX_FDF_OBJECTS, MAX_XFDF_DEPTH};

use super::*;

const MAX_VALUE: usize = MAX_FIELD_VALUE_BYTES as usize;
const MAX_FIELDS: usize = MAX_FORM_DATA_FIELDS as usize;

type Fields = Vec<(Option<String>, Option<String>)>;

fn fields(format: FormDataFormat, raw: &[u8]) -> Result<Fields, Refusal> {
    read_file(format, raw).map(|file| {
        file.fields
            .into_iter()
            .map(|field| (field.name, field.value))
            .collect()
    })
}

fn one(name: &str, value: &str) -> Fields {
    vec![(Some(name.to_owned()), Some(value.to_owned()))]
}

/// An FDF file whose `/Fields` has `fields`, with `more` objects.
fn fdf(fields: &str, more: &str) -> Vec<u8> {
    format!(
        "%FDF-1.2\n1 0 obj\n<< /FDF << /Fields [{fields}] >> >>\nendobj\n{more}\
         trailer\n<< /Root 1 0 R >>\n%%EOF\n"
    )
    .into_bytes()
}

fn read_fdf(fields_in: &str) -> Result<Fields, Refusal> {
    fields(FormDataFormat::Fdf, &fdf(fields_in, ""))
}

/// The value `/V` is read as.
fn fdf_value(value: &[u8]) -> Option<String> {
    let mut raw = b"%FDF-1.2\n1 0 obj << /FDF << /Fields [ << /T (a) /V ".to_vec();
    raw.extend_from_slice(value);
    raw.extend_from_slice(b" >> ] >> >> endobj trailer << /Root 1 0 R >>");
    let mut found = fields(FormDataFormat::Fdf, &raw).unwrap_or_else(|reason| {
        panic!("{}: {reason:?}", String::from_utf8_lossy(value));
    });
    assert_eq!(found.len(), 1);
    found.remove(0).1
}

fn xfdf(fields: &str) -> String {
    format!(r#"<xfdf xmlns="http://ns.adobe.com/xfdf/"><fields>{fields}</fields></xfdf>"#)
}

fn read_xfdf(fields_in: &str) -> Result<Fields, Refusal> {
    fields(FormDataFormat::Xfdf, xfdf(fields_in).as_bytes())
}

fn read_xml(raw: &str) -> Result<Fields, Refusal> {
    fields(FormDataFormat::Xml, raw.as_bytes())
}

fn read_csv(raw: &str) -> Result<Fields, Refusal> {
    fields(FormDataFormat::Csv, raw.as_bytes())
}

#[test]
fn every_sample_of_the_corpus_is_taken_or_refused_as_the_manifest_says() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(corpus.join("manifest.json")).unwrap()).unwrap();
    let samples = manifest["formData"].as_array().unwrap();
    assert!(samples.len() > 20);
    for sample in samples {
        let path = Path::new(sample["path"].as_str().unwrap());
        let format = FormDataFormat::from_extension(path).unwrap();
        let outcome = read_file(format, &std::fs::read(corpus.join(path)).unwrap());
        let refused = match &outcome {
            Ok(file) => {
                assert!(!file.fields.is_empty(), "{}", path.display());
                serde_json::Value::Null
            }
            Err(reason) => serde_json::to_value(reason).unwrap(),
        };
        assert_eq!(refused, sample["refused"], "{}", path.display());
    }
}

#[test]
fn a_file_over_the_size_limit_is_refused_and_one_at_it_is_not() {
    let mut raw = b"a\nb".to_vec();
    raw.resize(MAX_FORM_DATA_BYTES, b' ');
    // Its value is too long, so it was read.
    assert_eq!(
        fields(FormDataFormat::Csv, &raw),
        Err(Refusal::ValueTooLong)
    );
    raw.push(b' ');
    assert_eq!(
        fields(FormDataFormat::Csv, &raw),
        Err(Refusal::TooLargeFile)
    );
}

#[test]
fn names_are_made_as_the_document_makes_them() {
    let name = |parent: &str, partial: &str| Collector::default().name(parent, partial).unwrap();
    assert_eq!(name("", "a").as_deref(), Some("a"));
    assert_eq!(name("a", "b.c").as_deref(), Some("a.b.c"));
    assert_eq!(name("a", "..b..").as_deref(), Some("a.b"));
    assert_eq!(name("a", "").as_deref(), Some("a"));
    let longest = "x".repeat(MAX_TEXT_BYTES as usize);
    assert_eq!(name("", &longest).as_deref(), Some(longest.as_str()));
    assert_eq!(name("", &format!("{longest}x")), None);
    assert_eq!(name("a", &longest[2..]).map(|name| name.len()), Some(1_024));
    assert_eq!(name("a", &longest[1..]), None);
}

#[test]
fn line_ends_and_tabs_are_as_the_app_has_them() {
    for (format, raw) in [
        (FormDataFormat::Csv, "a\r\n\"1\r\n2\r3\t4\"\r\n".to_owned()),
        (
            FormDataFormat::Xfdf,
            xfdf("<field name='a'><value>1\r\n2&#13;3\t4</value></field>"),
        ),
        (
            FormDataFormat::Xml,
            "<fields><a>1\r\n2&#xD;3\t4</a></fields>".to_owned(),
        ),
    ] {
        assert_eq!(fields(format, raw.as_bytes()), Ok(one("a", "1\n2\n3 4")));
    }
    assert_eq!(fdf_value(br"(1\r\n2\r3\t4)").as_deref(), Some("1\n2\n3 4"));
}

#[test]
fn limits_hold_for_every_format_at_the_limit_and_one_over() {
    // One field for each of `values`, with that value.
    let made = |format: FormDataFormat, values: &[&str]| -> Vec<u8> {
        let each = |item: fn(usize, &str) -> String| -> String {
            values
                .iter()
                .enumerate()
                .map(|(index, value)| item(index, value))
                .collect()
        };
        match format {
            FormDataFormat::Fdf => fdf(&each(|i, v| format!("<</T(f{i})/V({v})>>")), ""),
            FormDataFormat::Xfdf => xfdf(&each(|i, v| {
                format!("<field name='f{i}'><value>{v}</value></field>")
            }))
            .into_bytes(),
            FormDataFormat::Xml => format!(
                "<fields>{}</fields>",
                each(|i, v| format!("<f{i}>{v}</f{i}>"))
            )
            .into_bytes(),
            FormDataFormat::Csv => {
                let names: Vec<_> = (0..values.len()).map(|i| format!("f{i}")).collect();
                format!("{}\n{}", names.join(","), values.join(",")).into_bytes()
            }
        }
    };
    let longest = "v".repeat(MAX_VALUE);
    let too_long = "v".repeat(MAX_VALUE + 1);
    for format in [
        FormDataFormat::Fdf,
        FormDataFormat::Xfdf,
        FormDataFormat::Xml,
        FormDataFormat::Csv,
    ] {
        assert_eq!(
            fields(format, &made(format, &[&longest])),
            Ok(one("f0", &longest)),
            "{format:?}"
        );
        assert_eq!(
            fields(format, &made(format, &[&too_long])),
            Err(Refusal::ValueTooLong),
            "{format:?}"
        );
        let most = fields(format, &made(format, &vec!["v"; MAX_FIELDS])).unwrap();
        assert_eq!(most.len(), MAX_FIELDS, "{format:?}");
        assert_eq!(
            fields(format, &made(format, &vec!["v"; MAX_FIELDS + 1])),
            Err(Refusal::TooManyFields),
            "{format:?}"
        );
    }
}

#[test]
fn names_and_values_together_have_a_limit() {
    let mut fields = Collector::default();
    let value = "v".repeat(MAX_VALUE);
    // 1,023 names of two bytes, 1,023 values, and what is left for the last name and value.
    for index in 0..1_023u32 {
        let name = fields.name("", &format!("{index:04}")).unwrap();
        fields.push(name, Some(value.clone())).unwrap();
    }
    let left = MAX_FORM_DATA_TOTAL_BYTES - 1_023 * (4 + MAX_VALUE) - 1;
    let last = fields.name("", "x").unwrap();
    fields.push(last, Some("v".repeat(left))).unwrap();
    assert_eq!(fields.bytes, MAX_FORM_DATA_TOTAL_BYTES);
    assert_eq!(fields.name("", "y"), Err(Refusal::TooMuchData));
}

#[test]
fn the_same_full_name_twice_is_refused_however_it_is_written() {
    assert_eq!(
        read_fdf("<< /T (a.b) /V (1) >> << /T (a) /Kids [ << /T (b) /V (2) >> ] >>"),
        Err(Refusal::DuplicateField)
    );
    assert_eq!(
        read_xfdf(
            "<field name='a.b'><value>1</value></field>\
             <field name='a'><field name='b'><value>2</value></field></field>"
        ),
        Err(Refusal::DuplicateField)
    );
    assert_eq!(
        read_xml("<fields><a>1</a><a>2</a></fields>"),
        Err(Refusal::DuplicateField)
    );
    assert_eq!(read_csv("a.b,a..b\n1,2"), Err(Refusal::DuplicateField));
    // Without a value it is no field to fill in.
    assert_eq!(
        read_fdf("<< /T (a) >> << /T (a) /V (1) >>"),
        Ok(one("a", "1"))
    );
}

#[test]
fn fdf_strings_are_read_in_every_way_pdf_writes_them() {
    for (raw, expected) in [
        (&b"(plain)"[..], Some("plain")),
        (b"()", Some("")),
        (b"(a (nested (twice)) b)", Some("a (nested (twice)) b")),
        (br"(\( \) \\ \x)", Some(r"( ) \ x")),
        (br"(\101\60\7x)", Some("A0\u{7}x")),
        (br"(\1013 \53)", Some("A3 +")),
        (b"(one\\\ntwo\\\r\nthree)", Some("onetwothree")),
        (b"(one\r\ntwo\rthree\nfour)", Some("one\ntwo\nthree\nfour")),
        (b"<48 65 6C6C 6F>", Some("Hello")),
        (b"<414>", Some("A@")),
        (b"<>", Some("")),
        (b"<FEFF738B0041>", Some("\u{738B}A")),
        (b"<FEFFD83DDE00>", Some("\u{1F600}")),
        // Half a character, half a pair.
        (b"<FEFF738B00>", None),
        (b"<FEFFD83D>", None),
        // UTF-8 and UTF-16LE marks: not what the string would be read as.
        (b"<EFBBBF41>", None),
        (b"<FFFE4100>", None),
        // PDFDocEncoding is not Latin-1 here, and has nothing at 0x9F and 0xAD.
        (
            br"(\200\240\351\030\236)",
            Some("\u{2022}\u{20AC}\u{E9}\u{2D8}\u{17E}"),
        ),
        (br"(\237)", None),
        (br"(\255)", None),
        (b"/Yes", Some("Yes")),
        (b"/Option#20#231", Some("Option #1")),
        (b"/#E7#8E#8B", Some("\u{738B}")),
        (b"/#FF", None),
        // Nothing a field can be filled in with.
        (b"[ (a) (b) ]", None),
        (b"<< /S (a) >>", None),
        (b"12", None),
        (b"true", None),
    ] {
        assert_eq!(
            fdf_value(raw).as_deref(),
            expected,
            "{}",
            String::from_utf8_lossy(raw)
        );
    }
    assert_eq!(read_fdf("<< /T (a) /V null >>"), Ok(vec![]));
}

#[test]
fn fdf_strings_that_need_another_encoding_are_not_guessed() {
    let raw = b"%FDF-1.2\n1 0 obj << /FDF << /Encoding /Shift_JIS /Fields [ \
        << /T (a) /V (plain) >> << /T (b) /V (\x89\xA4) >> << /T (c) /V <FEFF738B> >> \
        << /T (\x89\xA4) /V (x) >> ] >> >> endobj trailer << /Root 1 0 R >>";
    let file = read_file(FormDataFormat::Fdf, raw).unwrap();
    assert_eq!(file.ignored, 1);
    let found: Vec<_> = file
        .fields
        .iter()
        .map(|field| (field.name.as_deref(), field.value.as_deref()))
        .collect();
    assert_eq!(
        found,
        [
            (Some("a"), Some("plain")),
            (Some("b"), None),
            (Some("c"), Some("\u{738B}")),
            (None, Some("x")),
        ]
    );
}

#[test]
fn fdf_reads_the_fields_through_references_and_the_file_name() {
    for (file_name, expected) in [
        ("(form.pdf)", Some("form.pdf")),
        (
            "<< /Type /Filespec /F (old.pdf) /UF <FEFF738B> >>",
            Some("\u{738B}"),
        ),
        ("<< /F (only.pdf) >>", Some("only.pdf")),
        ("3 0 R", Some("form.pdf")),
        ("12", None),
    ] {
        let raw = format!(
            "%FDF-1.4 trailer comment\n4 0 obj [ << /T (a) /Kids 5 0 R >> ] endobj\n\
             5 0 obj [ 6 0 R ] endobj\n6 0 obj << /T 7 0 R /V 8 0 R >> endobj\n\
             7 0 obj (b) endobj 8 0 obj 9 0 R endobj 9 0 obj /Yes endobj\n\
             3 0 obj (form.pdf) endobj\n1 0 obj << /FDF 2 0 R >> endobj\n\
             2 0 obj << /F {file_name} /Fields 4 0 R /ID [ <00> <01> ] >> endobj\n\
             xref\n0 2\n0000000000 65535 f \n0000000010 00000 n \n\
             trailer\n<< /Size 9 /Root 1 0 R >>\nstartxref\n0\n%%EOF"
        );
        let file = read_file(FormDataFormat::Fdf, raw.as_bytes()).unwrap();
        assert_eq!(file.source.as_deref(), expected, "{file_name}");
        assert_eq!(
            file.fields,
            [FileField {
                name: Some("a.b".to_owned()),
                value: Some("Yes".to_owned()),
            }]
        );
    }
}

#[test]
fn fdf_counts_what_it_never_reads() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus/form-data");
    let raw = std::fs::read(corpus.join("active-content.fdf")).unwrap();
    let file = read_file(FormDataFormat::Fdf, &raw).unwrap();
    assert_eq!(file.ignored, 5);
    assert_eq!(file.fields.len(), 1);

    let raw = b"%FDF-1.2\n1 0 obj << /FDF << /Status (x) /Target (y) /Annots [ 9 0 R ] \
        /Differences 9 0 R /Encoding /PDFDocEncoding /Fields [ ] >> >> endobj trailer << /Root 1 0 R >>";
    let file = read_file(FormDataFormat::Fdf, raw).unwrap();
    // The object they refer to does not exist, and nobody asks for it.
    assert_eq!((file.ignored, file.fields.len()), (5, 0));
}

#[test]
fn fdf_that_is_not_pdf_syntax_is_refused() {
    let good = "1 0 obj << /FDF << /Fields [ ] >> >> endobj trailer << /Root 1 0 R >>";
    assert_eq!(
        fields(FormDataFormat::Fdf, format!("%FDF-1.2\n{good}").as_bytes()),
        Ok(vec![])
    );
    for (body, expected) in [
        (String::new(), Refusal::Malformed),
        ("trailer << >>".to_owned(), Refusal::Malformed),
        (
            "trailer << /Root 1 0 R >>".to_owned(),
            Refusal::BrokenReference,
        ),
        ("trailer << /Root 12 >>".to_owned(), Refusal::Malformed),
        (
            "trailer << /Root << /Pages 1 >> >>".to_owned(),
            Refusal::NotFormData,
        ),
        (
            format!("{good} trailer << /Root 1 0 R >>"),
            Refusal::Malformed,
        ),
        (format!("{good} 2 0 obj null endobj"), Refusal::Malformed),
        (format!("{good} garbage"), Refusal::Malformed),
        (format!("1 0 obj null endobj {good}"), Refusal::Malformed),
        (good.replace(" endobj", ""), Refusal::Malformed),
        (good.replace("1 0 obj", "1 0 object"), Refusal::Malformed),
        (good.replace("1 0 obj", "-1 0 obj"), Refusal::Malformed),
        (
            good.replace("1 0 obj", "99999999999 0 obj"),
            Refusal::Malformed,
        ),
        (good.replace("[ ]", "[ "), Refusal::Malformed),
        (good.replace("[ ]", "[ >>"), Refusal::Malformed),
        (good.replace("[ ]", "] ["), Refusal::Malformed),
        (good.replace("[ ]", "[ (a) ]"), Refusal::Malformed),
        (good.replace("[ ]", "[ [ ] ]"), Refusal::Malformed),
        (good.replace("[ ]", "<< >>"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /Fields [ ]"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /F#69elds [ ]"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X } "), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X (open"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X <41"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X <4G>"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X 1.2.3"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X 1a"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X -"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /X maybe"), Refusal::Malformed),
        (good.replace("[ ]", "[ ] /#4 1"), Refusal::Malformed),
        (
            good.replace("[ ]", "[ << /T 12 /V (a) >> ]"),
            Refusal::Malformed,
        ),
        // Deep in something that is stepped over, too.
        (
            good.replace("[ ]", "[ ] /X << /Y [ << /Encrypt 1 0 >> ] "),
            Refusal::Malformed,
        ),
        (
            good.replace("[ ] >> >>", "[ ] /Encrypt 1 >> >>"),
            Refusal::Encrypted,
        ),
        (
            good.replace("endobj", "stream x endstream endobj"),
            Refusal::StreamForbidden,
        ),
    ] {
        assert_eq!(
            fields(FormDataFormat::Fdf, format!("%FDF-1.2\n{body}").as_bytes()),
            Err(expected),
            "{body}"
        );
    }
    for header in ["", " %FDF-1.2\n", "%fdf-1.2\n", "%FDF-2.0\n", "%PDF-1.7\n"] {
        assert_eq!(
            fields(FormDataFormat::Fdf, format!("{header}{good}").as_bytes()),
            Err(Refusal::NotFormData),
            "{header:?}"
        );
    }
}

#[test]
fn an_fdf_field_or_list_used_twice_is_refused() {
    for (fields_in, more) in [
        ("2 0 R 2 0 R", "2 0 obj << /T (a) >> endobj "),
        (
            "<< /T (a) /Kids 2 0 R >> << /T (b) /Kids 2 0 R >>",
            "2 0 obj [ ] endobj ",
        ),
        (
            "2 0 R",
            "2 0 obj << /T (a) /Kids [ 3 0 R ] >> endobj 3 0 obj << /T (b) /Kids [ 2 0 R ] >> endobj ",
        ),
        ("9 0 R", ""),
        ("<< /Kids 9 0 R >>", ""),
        ("2 1 R", "2 0 obj << /T (a) >> endobj "),
    ] {
        assert_eq!(
            fields(FormDataFormat::Fdf, &fdf(fields_in, more)),
            Err(Refusal::BrokenReference),
            "{fields_in} {more}"
        );
    }
}

#[test]
fn fdf_depth_and_objects_have_limits() {
    // Containers: an object's dictionary, `/FDF`, and `/Fields` are the first three.
    let nested = |depth: usize| {
        let inside = depth - 2;
        format!(
            "%FDF-1.2\n1 0 obj << /FDF << /X {}{} >> >> endobj trailer << /Root 1 0 R >>",
            "[".repeat(inside),
            "]".repeat(inside)
        )
    };
    assert_eq!(
        fields(FormDataFormat::Fdf, nested(MAX_FDF_DEPTH).as_bytes()),
        Ok(vec![])
    );
    assert_eq!(
        fields(FormDataFormat::Fdf, nested(MAX_FDF_DEPTH + 1).as_bytes()),
        Err(Refusal::DepthExceeded)
    );

    // Fields inside one another, each an object of its own.
    let chain = |depth: usize| {
        let more: String = (2..depth + 2)
            .map(|number| {
                let rest = if number == depth + 1 {
                    "/V (x)".to_owned()
                } else {
                    format!("/Kids [ {} 0 R ]", number + 1)
                };
                format!("{number} 0 obj << /T (a) {rest} >> endobj\n")
            })
            .collect();
        fields(FormDataFormat::Fdf, &fdf("2 0 R", &more))
    };
    assert_eq!(chain(MAX_FDF_DEPTH).unwrap().len(), 1);
    assert_eq!(chain(MAX_FDF_DEPTH + 1), Err(Refusal::DepthExceeded));

    // A chain of references.
    let references = |length: usize| {
        let more: String = (2..length + 1)
            .map(|number| format!("{number} 0 obj {} 0 R endobj\n", number + 1))
            .chain([format!("{} 0 obj (x) endobj\n", length + 1)])
            .collect();
        fields(FormDataFormat::Fdf, &fdf("<< /T (a) /V 2 0 R >>", &more))
    };
    assert_eq!(references(MAX_FDF_DEPTH - 1), Ok(one("a", "x")));
    assert_eq!(references(MAX_FDF_DEPTH), Err(Refusal::BrokenReference));

    // The object, `/FDF`, `/Fields` and `/Root` count too.
    let empty = |count: usize| read_fdf(&"<<>>".repeat(count));
    assert_eq!(empty(MAX_FDF_OBJECTS - 4), Ok(vec![]));
    assert_eq!(empty(MAX_FDF_OBJECTS - 3), Err(Refusal::TooMuchData));
}

#[test]
fn a_small_fdf_file_cannot_grow_when_read() {
    // One long value that many fields have.
    let shared = |count: usize| {
        let more = format!("2 0 obj ({}) endobj\n", "v".repeat(MAX_VALUE));
        let each: String = (0..count)
            .map(|index| format!("<< /T (f{index}) /V 2 0 R >>"))
            .collect();
        fields(FormDataFormat::Fdf, &fdf(&each, &more))
    };
    assert_eq!(shared(1_000).unwrap().len(), 1_000);
    assert_eq!(shared(1_024), Err(Refusal::TooMuchData));

    // A long name as the value of many fields, which is no text: read for each all the same.
    let shared = |count: usize| {
        let more = format!("2 0 obj /{}#FF endobj\n", "n".repeat(MAX_VALUE - 1));
        let each: String = (0..count)
            .map(|index| format!("<< /T (f{index}) /V 2 0 R >>"))
            .collect();
        fields(FormDataFormat::Fdf, &fdf(&each, &more))
    };
    let read = shared(1_000).unwrap();
    assert!(read.len() == 1_000 && read.iter().all(|(_, value)| value.is_none()));
    assert_eq!(shared(1_024), Err(Refusal::TooMuchData));

    // A long name in front of many fields without a value.
    let kids = format!(
        "<< /T ({}) /Kids [ {} ] >>",
        "n".repeat(1_000),
        "<< /T (a) >>".repeat(20_000)
    );
    assert_eq!(read_fdf(&kids), Err(Refusal::TooMuchData));

    // The same for XFDF, whose names are attributes.
    let kids = format!(
        "<field name='{}'>{}</field>",
        "n".repeat(1_000),
        "<field name='a'/>".repeat(20_000)
    );
    assert_eq!(read_xfdf(&kids), Err(Refusal::TooMuchData));
}

#[test]
fn xfdf_reads_only_the_fields_and_the_file_name() {
    let raw = "\u{FEFF}<?xml version='1.0' encoding='utf-8'?><!-- a --><?b c?>\
        <xfdf xmlns='http://ns.adobe.com/xfdf/' xmlns:o='http://example.invalid/'>\
        <f href='C:\\Users\\someone\\form.pdf'/><f href='other.pdf'/>\
        <fields><field name='a'><value>1 &lt;&#x738B;<![CDATA[<&]]></value></field>\
        <field name='b'><field name='c'><value></value></field><value>2</value></field>\
        <field name='d'/><field name='e'><value>x</value><value>y</value></field>\
        <field name='g'><value-richtext><p>no</p></value-richtext></field>\
        <o:field name='h'><value>no</value></o:field><field><value>no name</value></field>\
        <value>no</value></fields>\
        <annots><text name='i'><fields><field name='j'><value>no</value></field></fields></text>\
        </annots></xfdf>";
    let file = read_file(FormDataFormat::Xfdf, raw.as_bytes()).unwrap();
    assert_eq!(
        file.source.as_deref().and_then(base_name).as_deref(),
        Some("form.pdf")
    );
    let found: Vec<_> = file
        .fields
        .iter()
        .map(|field| (field.name.as_deref(), field.value.as_deref()))
        .collect();
    assert_eq!(
        found,
        [
            (Some("a"), Some("1 <\u{738B}<&")),
            (Some("b.c"), Some("")),
            (Some("b"), Some("2")),
            (Some("e"), None),
            (Some("g"), None),
            (None, Some("no name")),
        ]
    );
}

#[test]
fn a_value_that_is_only_read_in_part_is_no_value() {
    let one_xfdf = |inside: &str| {
        read_xfdf(&format!("<field name='a'>{inside}</field>"))
            .unwrap()
            .into_iter()
            .map(|(_, value)| value)
            .collect::<Vec<_>>()
    };
    let some = |value: &str| vec![Some(value.to_owned())];
    // A word of it would be lost.
    let marked = "<value>Total <b>not</b> due</value>";
    assert_eq!(one_xfdf(marked), [None]);
    assert_eq!(one_xfdf("<value>Total<br/> due</value>"), [None]);
    // Rich text beside the plain value of the same words is not needed; alone it is not read.
    let rich = "<value-richtext><p>rich</p></value-richtext>";
    assert_eq!(
        one_xfdf(&format!("<value>plain</value>{rich}")),
        some("plain")
    );
    assert_eq!(
        one_xfdf(&format!("{rich}<value>plain</value>")),
        some("plain")
    );
    assert_eq!(one_xfdf(rich), [None]);
    // Neither a comment nor what the import does not know is part of the value.
    assert_eq!(
        one_xfdf("<value>a<!-- b -->c</value><other>d</other>"),
        some("ac")
    );
    assert_eq!(one_xfdf("<other>d</other>"), []);

    // In XML a field may be inside another, but not in the middle of a value.
    let xml = |inside: &str| read_xml(&format!("<fields><a>{inside}</a></fields>")).unwrap();
    let field = |name: &str, value: Option<&str>| (Some(name.to_owned()), value.map(str::to_owned));
    assert_eq!(
        xml("Total <b>not</b> due"),
        [field("a.b", Some("not")), field("a", None)]
    );
    assert_eq!(
        xml("<b>1</b>&#65;"),
        [field("a.b", Some("1")), field("a", None)]
    );
    assert_eq!(xml("\n<b>1</b>\n"), [field("a.b", Some("1"))]);
}

#[test]
fn xml_reads_acrobat_export_data() {
    assert_eq!(
        read_xml(
            "<fields xmlns:xfdf='http://ns.adobe.com/xfdf-transition/'>\n\
             <a>1</a>\n<b>own\n<c> 2 </c>\n<_3d xfdf:original='3.d'></_3d></b>\n\
             <e original='no'><f/></e></fields>"
        ),
        Ok([
            ("a", "1"),
            ("b.c", " 2 "),
            ("b.3.d", ""),
            ("b", "own"),
            ("e.f", ""),
        ]
        .map(|(name, value)| (Some(name.to_owned()), Some(value.to_owned())))
        .to_vec())
    );
}

#[test]
fn xml_that_breaks_a_rule_is_refused() {
    let data = "<fields><a>1</a></fields>";
    for (raw, expected) in [
        (String::new(), Refusal::Malformed),
        ("  ".to_owned(), Refusal::Malformed),
        (format!("{data}{data}"), Refusal::Malformed),
        (format!("{data}<fields/>"), Refusal::Malformed),
        (format!("text{data}"), Refusal::Malformed),
        (format!("{data}&lt;"), Refusal::Malformed),
        (format!("{data}<![CDATA[]]>"), Refusal::Malformed),
        (format!("{data}<?xml version='1.0'?>"), Refusal::Malformed),
        (format!("<?xml version='1.1'?>{data}"), Refusal::Malformed),
        (
            format!("<?xml version='1.0' encoding='Big5'?>{data}"),
            Refusal::UnsupportedEncoding,
        ),
        (format!("{data}<!DOCTYPE a>"), Refusal::DocTypeForbidden),
        ("<fields><a>1</b></fields>".to_owned(), Refusal::Malformed),
        ("<fields><a>1".to_owned(), Refusal::Malformed),
        (
            "<fields><a>1&#0;</a></fields>".to_owned(),
            Refusal::Malformed,
        ),
        (
            "<fields><a>\u{1}</a></fields>".to_owned(),
            Refusal::Malformed,
        ),
        (
            "<fields><a>1 & 2</a></fields>".to_owned(),
            Refusal::EntityForbidden,
        ),
        (
            "<fields><a b='1' b='2'/></fields>".to_owned(),
            Refusal::Malformed,
        ),
        (
            "<fields><a b='&x;'/></fields>".to_owned(),
            Refusal::EntityForbidden,
        ),
        (
            "<fields><a>&x;</a></fields>".to_owned(),
            Refusal::EntityForbidden,
        ),
        ("<fields><x:a/></fields>".to_owned(), Refusal::Malformed),
        (
            "<fields><a x:b='1'/></fields>".to_owned(),
            Refusal::Malformed,
        ),
        ("<other><a>1</a></other>".to_owned(), Refusal::NotFormData),
        (xfdf(""), Refusal::NotFormData),
        (
            "<fields xmlns='http://example.invalid/'/>".to_owned(),
            Refusal::NotFormData,
        ),
    ] {
        assert_eq!(read_xml(&raw), Err(expected), "{raw:?}");
    }
    for raw in [
        data,
        "<xfdf xmlns='http://example.invalid/'/>",
        "<x:xfdf xmlns:x='http://example.invalid/'/>",
    ] {
        assert_eq!(
            fields(FormDataFormat::Xfdf, raw.as_bytes()),
            Err(Refusal::NotFormData),
            "{raw}"
        );
    }
}

#[test]
fn xml_depth_and_attributes_have_limits() {
    let nested = |depth: usize| {
        let inside = depth - 1;
        read_xml(&format!(
            "<fields>{}{}</fields>",
            "<a>".repeat(inside),
            "</a>".repeat(inside)
        ))
    };
    assert_eq!(nested(MAX_XFDF_DEPTH).unwrap().len(), 1);
    assert_eq!(nested(MAX_XFDF_DEPTH + 1), Err(Refusal::DepthExceeded));

    let attributes = |count: usize| {
        let all: String = (0..count).map(|index| format!(" b{index}='1'")).collect();
        read_xml(&format!("<fields><a{all}>1</a></fields>"))
    };
    assert_eq!(attributes(64), Ok(one("a", "1")));
    assert_eq!(attributes(65), Err(Refusal::TooMuchData));
}

#[test]
fn csv_is_two_rows_of_rfc_4180() {
    let two = |a: &str, b: &str| {
        Ok(vec![
            (Some("a".to_owned()), Some(a.to_owned())),
            (Some("b".to_owned()), Some(b.to_owned())),
        ])
    };
    assert_eq!(read_csv("a,b\r\n1,2\r\n"), two("1", "2"));
    assert_eq!(read_csv("\u{FEFF}\"a\",b\n1,2"), two("1", "2"));
    assert_eq!(read_csv("a,b\n,\n"), two("", ""));
    assert_eq!(
        read_csv("a,b\n\"1,\"\"2\"\"\n\",\"\""),
        two("1,\"2\"\n", "")
    );
    // The guard against formulas (ADR 0043).
    assert_eq!(read_csv("'=a,b\n'-1,'x"), {
        Ok(vec![
            (Some("=a".to_owned()), Some("-1".to_owned())),
            (Some("b".to_owned()), Some("'x".to_owned())),
        ])
    });

    for (raw, expected) in [
        ("", Refusal::NotOneRow),
        ("a,b", Refusal::NotOneRow),
        ("a,b\r\n", Refusal::NotOneRow),
        ("a,b\n1,2\n\n", Refusal::NotOneRow),
        ("a,b\n1,2\n3,4", Refusal::NotOneRow),
        ("a,b\n1", Refusal::UnevenRows),
        ("a,b\n1,2,3", Refusal::UnevenRows),
        ("a,b\r1,2", Refusal::Malformed),
        ("a,b\n1\"2\",3", Refusal::Malformed),
        ("a,b\n\"1\"2,3", Refusal::Malformed),
        ("a,b\n\"1,2", Refusal::Malformed),
        ("a,a\n1,2", Refusal::DuplicateField),
    ] {
        assert_eq!(read_csv(raw), Err(expected), "{raw:?}");
    }
    assert_eq!(
        fields(FormDataFormat::Csv, b"a\n\xFF"),
        Err(Refusal::UnsupportedEncoding)
    );
    assert_eq!(
        fields(FormDataFormat::Csv, b"\xFF\xFEa\0"),
        Err(Refusal::UnsupportedEncoding)
    );
}
