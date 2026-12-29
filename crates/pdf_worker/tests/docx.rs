//! A Word document of some pages (B3-02), through the real worker in the real sandbox: the worker
//! reads the pages it was opened with, makes the document in memory and writes it through a
//! write-only handle to a file the main process created. It never writes anything else.
#![cfg(windows)]

mod common;

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use ipc_contract::types::DocumentId;
use ipc_contract::worker::{WorkerErrorCode, WorkerResponse};
use mupdf::TextPageFlags;
use pdf_worker::engine::PdfDocument;
use sha2::{Digest, Sha256};
use worker_host::{HostConfig, HostError, WorkerHost};

fn host() -> WorkerHost {
    WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    )
}

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn open(host: &mut WorkerHost, path: &Path) -> DocumentId {
    match host.open(path).expect("open") {
        (doc, WorkerResponse::Opened { .. }) => doc,
        other => panic!("{other:?}"),
    }
}

/// A new, empty file to write into, as the main process creates it.
fn new_file(name: &str) -> (PathBuf, File) {
    let path = std::env::temp_dir().join(format!("pdf-worker-{}-{name}.docx", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create");
    (path, file)
}

fn has(bytes: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    bytes.windows(needle.len()).any(|window| window == needle)
}

fn write_temp_pdf(name: &str, content: &str) -> PathBuf {
    write_temp_pdf_pages(name, &[content])
}

fn write_temp_pdf_pages(name: &str, pages: &[&str]) -> PathBuf {
    let kids: Vec<String> = (0..pages.len())
        .map(|page| format!("{} 0 R", 5 + 2 * page))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".to_owned(),
    ];
    for (page, content) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> >>",
            6 + 2 * page
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (number, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", number + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    let path = std::env::temp_dir().join(format!("pdf-worker-{}-{name}.pdf", std::process::id()));
    std::fs::write(&path, &pdf).expect("write temp pdf");
    path
}

/// Parses a Stored ZIP archive and asserts Stored method (0), 1980-01-01 timestamps, consistent
/// local/central headers, no `docProps`, and well-formed UTF-8 XML for every `.xml`/`.rels` entry.
fn read_and_check_docx_zip(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
    let u16_at = |at: usize| u16::from_le_bytes([zip[at], zip[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes([zip[at], zip[at + 1], zip[at + 2], zip[at + 3]]);

    let eocd = zip
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .expect("end of central directory");
    let count = usize::from(u16_at(eocd + 10));
    let mut at = u32_at(eocd + 16) as usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        assert_eq!(&zip[at..at + 4], b"PK\x01\x02");
        assert_eq!(u16_at(at + 10), 0, "Stored ZIP required");
        assert_eq!(u16_at(at + 12), 0, "1980-01-01 00:00:00 time required");
        assert_eq!(u16_at(at + 14), 0x0021, "1980-01-01 date required");
        let size = u32_at(at + 20) as usize;
        assert_eq!(size, u32_at(at + 24) as usize);
        let name_len = usize::from(u16_at(at + 28));
        let extra_len = usize::from(u16_at(at + 30));
        let comment_len = usize::from(u16_at(at + 32));
        let local_offset = u32_at(at + 42) as usize;
        let name = std::str::from_utf8(&zip[at + 46..at + 46 + name_len])
            .expect("UTF-8 entry name")
            .to_owned();
        assert!(
            !name.to_lowercase().contains("docprops"),
            "docProps forbidden: {name}"
        );

        assert_eq!(&zip[local_offset..local_offset + 4], b"PK\x03\x04");
        assert_eq!(u16_at(local_offset + 8), 0, "local header Stored required");
        assert_eq!(u16_at(local_offset + 10), 0);
        assert_eq!(u16_at(local_offset + 12), 0x0021);
        let local_name_len = usize::from(u16_at(local_offset + 26));
        let local_extra_len = usize::from(u16_at(local_offset + 28));
        let data_start = local_offset + 30 + local_name_len + local_extra_len;
        let data = zip[data_start..data_start + size].to_vec();
        if name.ends_with(".xml") || name.ends_with(".rels") {
            let xml = std::str::from_utf8(&data).expect("UTF-8 XML");
            let mut reader = quick_xml::Reader::from_str(xml);
            let mut buf = Vec::new();
            loop {
                match reader.read_event_into(&mut buf) {
                    Ok(quick_xml::events::Event::Eof) => break,
                    Ok(_) => buf.clear(),
                    Err(err) => panic!("malformed XML in {name}: {err}"),
                }
            }
        }
        entries.push((name, data));
        at += 46 + name_len + extra_len + comment_len;
    }
    entries
}

fn mupdf_read_back_text(docx: &[u8]) -> String {
    let doc = mupdf::Document::from_bytes(
        docx,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    )
    .expect("MuPDF opens exported docx");
    let mut out = String::new();
    for idx in 0..doc.page_count().expect("pages") {
        let page = doc.load_page(idx).expect("page");
        out.push_str(
            &page
                .to_text_page(TextPageFlags::empty())
                .unwrap()
                .to_text()
                .unwrap(),
        );
        out.push('\n');
    }
    out
}

fn document_xml(entries: &[(String, Vec<u8>)]) -> String {
    let (_, bytes) = entries
        .iter()
        .find(|(name, _)| name == "word/document.xml")
        .expect("word/document.xml");
    String::from_utf8(bytes.clone()).expect("UTF-8 document.xml")
}

#[test]
fn the_worker_writes_the_pages_as_a_word_document_through_its_handle_and_leaves_the_document_alone()
{
    let mut host = host();
    let doc = open(&mut host, &corpus("benign/multi-page-10.pdf"));
    let (path, file) = new_file("pages");
    let response = host
        .export_docx(doc, &[3, 0], false, &file)
        .expect("exported");
    drop(file);
    let WorkerResponse::Saved {
        bytes, incremental, ..
    } = response
    else {
        panic!("{response:?}");
    };
    assert!(!incremental);
    let written = std::fs::read(&path).expect("read");
    assert_eq!(written.len() as u64, bytes);
    // A ZIP file with its parts, and the words of the pages, in the order asked.
    assert_eq!(&written[..4], b"PK\x03\x04");
    for part in [
        "[Content_Types].xml",
        "word/document.xml",
        "word/styles.xml",
        "word/settings.xml",
    ] {
        assert!(has(&written, part), "{part}");
    }
    let at = |text: &str| {
        written
            .windows(text.len())
            .position(|window| window == text.as_bytes())
            .unwrap_or_else(|| panic!("{text} is in the document"))
    };
    let (first, second) = (at("Page 4 of 10"), at("Page 1 of 10"));
    assert!(first < second, "page 4 was asked for first");

    // The document is where it was: another export of the same pages is the same size.
    let (again, second_file) = new_file("pages-again");
    let WorkerResponse::Saved {
        bytes: again_bytes, ..
    } = host
        .export_docx(doc, &[3, 0], false, &second_file)
        .expect("exported")
    else {
        panic!("a saved response");
    };
    assert_eq!(again_bytes, bytes);
    for file in [path, again] {
        let _ = std::fs::remove_file(file);
    }
}

#[test]
fn the_worker_keeps_paragraphs_and_tables_when_keep_layout_is_true_and_omits_tables_when_false() {
    let mut host = host();

    // 1. Paragraphs: alignment, indents, spacing, and divider rules.
    let para_doc = open(&mut host, &corpus("benign/docx-paragraphs.pdf"));
    let (para_path, para_file) = new_file("layout-paragraphs");
    host.export_docx(para_doc, &[0], true, &para_file)
        .expect("exported");
    drop(para_file);
    let para_bytes = std::fs::read(&para_path).expect("read");
    let para_xml = document_xml(&read_and_check_docx_zip(&para_bytes));
    for marker in [
        "<w:jc w:val=\"left\"/>",
        "<w:jc w:val=\"center\"/>",
        "<w:jc w:val=\"right\"/>",
        "<w:jc w:val=\"both\"/>",
        "<w:ind ",
        "<w:spacing ",
        "<w:pBdr>",
    ] {
        assert!(para_xml.contains(marker), "missing {marker}");
    }
    assert!(!para_xml.contains("<w:tbl>"));
    let para_back = mupdf_read_back_text(&para_bytes);
    assert!(
        para_back.contains("Annual Compliance Summary"),
        "{para_back}"
    );
    assert!(para_back.contains("Dated: 2026-12-22"), "{para_back}");
    let _ = std::fs::remove_file(para_path);

    let (para_plain_path, para_plain_file) = new_file("plain-paragraphs");
    host.export_docx(para_doc, &[0], false, &para_plain_file)
        .expect("exported");
    drop(para_plain_file);
    let para_plain_bytes = std::fs::read(&para_plain_path).expect("read");
    let para_plain_xml = document_xml(&read_and_check_docx_zip(&para_plain_bytes));
    assert!(!para_plain_xml.contains("<w:tbl>"));
    assert!(mupdf_read_back_text(&para_plain_bytes).contains("Annual Compliance Summary"));
    let _ = std::fs::remove_file(para_plain_path);

    // 2. Bordered tables: grid, shading, gridSpan, vMerge when true; no w:tbl when false.
    let bordered_doc = open(&mut host, &corpus("benign/docx-bordered-table.pdf"));
    let (bordered_layout_path, bordered_layout_file) = new_file("layout-bordered");
    host.export_docx(bordered_doc, &[0, 1], true, &bordered_layout_file)
        .expect("exported");
    drop(bordered_layout_file);
    let bordered_layout = std::fs::read(&bordered_layout_path).expect("read");
    let bordered_xml = document_xml(&read_and_check_docx_zip(&bordered_layout));
    for marker in [
        "<w:tbl>",
        "<w:tblGrid>",
        "<w:tcW ",
        "<w:tcBorders>",
        "<w:shd ",
        "<w:gridSpan w:val=\"3\"/>",
        "<w:vMerge w:val=\"restart\"/>",
        "<w:vMerge/>",
    ] {
        assert!(bordered_xml.contains(marker), "missing {marker}");
    }
    assert!(
        !bordered_xml.contains("<w:cols "),
        "bordered table must not become columns"
    );
    let bordered_back = mupdf_read_back_text(&bordered_layout);
    for phrase in ["Total Approved Budget", "$4,850", "APAC", "Taipei", "Tokyo"] {
        assert!(bordered_back.contains(phrase), "missing {phrase}");
    }

    let (bordered_plain_path, bordered_plain_file) = new_file("plain-bordered");
    host.export_docx(bordered_doc, &[0, 1], false, &bordered_plain_file)
        .expect("exported");
    drop(bordered_plain_file);
    let bordered_plain = std::fs::read(&bordered_plain_path).expect("read");
    let bordered_plain_xml = document_xml(&read_and_check_docx_zip(&bordered_plain));
    assert!(!bordered_plain_xml.contains("<w:tbl>"));
    assert!(mupdf_read_back_text(&bordered_plain).contains("Total Approved Budget"));
    let _ = std::fs::remove_file(bordered_layout_path);
    let _ = std::fs::remove_file(bordered_plain_path);

    // 3. Borderless table: native borderless table when true; no w:tbl when false.
    let borderless_doc = open(&mut host, &corpus("benign/docx-borderless-table.pdf"));
    let (borderless_layout_path, borderless_layout_file) = new_file("layout-borderless");
    host.export_docx(borderless_doc, &[0], true, &borderless_layout_file)
        .expect("exported");
    drop(borderless_layout_file);
    let borderless_layout = std::fs::read(&borderless_layout_path).expect("read");
    let borderless_xml = document_xml(&read_and_check_docx_zip(&borderless_layout));
    assert!(borderless_xml.contains("<w:tbl>"));
    assert!(borderless_xml.contains("w:val=\"none\""));
    assert!(
        !borderless_xml.contains("<w:cols "),
        "borderless table must not become columns"
    );
    assert!(mupdf_read_back_text(&borderless_layout).contains("worker-01"));

    let (borderless_plain_path, borderless_plain_file) = new_file("plain-borderless");
    host.export_docx(borderless_doc, &[0], false, &borderless_plain_file)
        .expect("exported");
    drop(borderless_plain_file);
    let borderless_plain = std::fs::read(&borderless_plain_path).expect("read");
    let borderless_plain_xml = document_xml(&read_and_check_docx_zip(&borderless_plain));
    assert!(!borderless_plain_xml.contains("<w:tbl>"));
    assert!(mupdf_read_back_text(&borderless_plain).contains("worker-01"));
    let _ = std::fs::remove_file(borderless_layout_path);
    let _ = std::fs::remove_file(borderless_plain_path);

    // 4. Two-column article must not be misclassified as a table.
    let mut two_col = String::from("BT /F2 16 Tf 160 740 Td (Two-Column Article Sample) Tj ET\n");
    for (i, line) in [
        "PDF files place glyphs at explicit page",
        "coordinates without semantic columns.",
        "When exported linearly, left and right",
        "columns must not become a borderless",
        "table when columns hold long prose.",
    ]
    .iter()
    .enumerate()
    {
        let y = 680 - (i as i32) * 15;
        let _ = writeln!(two_col, "BT /F1 10.5 Tf 72 {y} Td ({line}) Tj ET");
    }
    for (i, line) in [
        "Right column prose lines sit beside the",
        "left column across a wide gutter gap.",
        "Conservative borderless table guards",
        "keep multi-column prose as editable",
        "paragraphs rather than table cells.",
    ]
    .iter()
    .enumerate()
    {
        let y = 680 - (i as i32) * 15;
        let _ = writeln!(two_col, "BT /F1 10.5 Tf 324 {y} Td ({line}) Tj ET");
    }
    let two_col_pdf = write_temp_pdf("two-col", &two_col);
    let two_col_doc = open(&mut host, &two_col_pdf);
    let (two_col_out, two_col_file) = new_file("two-col");
    host.export_docx(two_col_doc, &[0], true, &two_col_file)
        .expect("exported");
    drop(two_col_file);
    let two_col_bytes = std::fs::read(&two_col_out).expect("read");
    let two_col_xml = document_xml(&read_and_check_docx_zip(&two_col_bytes));
    assert!(!two_col_xml.contains("<w:tbl>"), "{two_col_xml}");
    assert!(two_col_xml.contains("<w:cols w:num=\"2\""), "{two_col_xml}");
    let two_col_back: String = mupdf_read_back_text(&two_col_bytes)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(two_col_back.contains("Two-Column Article Sample"));
    assert!(two_col_back.contains("Right column prose lines"));
    let _ = std::fs::remove_file(two_col_pdf);
    let _ = std::fs::remove_file(two_col_out);

    // 5. Over-limit grid (> 32 columns) falls back cleanly to paragraphs.
    let mut wide_grid = String::from("0.5 w 0 0 0 RG\n");
    for row_y in [700, 680, 660] {
        let _ = writeln!(wide_grid, "40 {row_y} m {} {row_y} l S", 40 + 34 * 16);
    }
    for c in 0..=34 {
        let x = 40 + c * 16;
        let _ = writeln!(wide_grid, "{x} 700 m {x} 660 l S");
    }
    wide_grid.push_str("BT /F1 10 Tf 48 686 Td (Over-limit page falls back) Tj ET\n");
    let over_limit_pdf = write_temp_pdf("over-limit", &wide_grid);
    let over_limit_doc = open(&mut host, &over_limit_pdf);
    let (over_limit_out, over_limit_file) = new_file("over-limit");
    host.export_docx(over_limit_doc, &[0], true, &over_limit_file)
        .expect("exported");
    drop(over_limit_file);
    let over_limit_bytes = std::fs::read(&over_limit_out).expect("read");
    let over_limit_xml = document_xml(&read_and_check_docx_zip(&over_limit_bytes));
    assert!(!over_limit_xml.contains("<w:tbl>"), "{over_limit_xml}");
    assert!(mupdf_read_back_text(&over_limit_bytes).contains("Over-limit page falls back"));
    let _ = std::fs::remove_file(over_limit_pdf);
    let _ = std::fs::remove_file(over_limit_out);
}

/// Older Chinese files name their layers and structure tags in Big5 or GBK. MuPDF hands such names
/// on as the bytes of the file, and the layout export reads them while it collects the drawings.
#[test]
fn layer_tag_and_alternate_text_names_that_are_not_utf8_do_not_stop_the_layout_export() {
    let page = |catalog: &str, resources: &str, begin: &str, extra: &[String]| {
        let content =
            format!("{begin} BDC BT /F1 14 Tf 72 640 Td (Kept text) Tj ET 72 600 200 20 re S EMC");
        let mut objects = vec![
            format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>"),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /StructParents 0 /Resources << /Font << /F1 5 0 R >> {resources} >> >>"
            ),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        objects.extend_from_slice(extra);
        common::build_pdf(&objects)
    };
    let layer = |name: &str| {
        page(
            "/OCProperties << /OCGs [6 0 R] /D << /Order [6 0 R] >> >>",
            "/Properties << /OC1 6 0 R >>",
            "/OC /OC1",
            &[format!("<< /Type /OCG /Name {name} >>")],
        )
    };
    let tagged = |tag: &str, properties: &str| {
        page(
            "/StructTreeRoot 6 0 R /MarkInfo << /Marked true >>",
            "",
            &format!("/P << /MCID 0 {properties} >>"),
            &[
                format!(
                    "<< /Type /StructTreeRoot /K 7 0 R /ParentTree << /Nums [0 [7 0 R]] >> /RoleMap << {tag} /P >> >>"
                ),
                format!("<< /Type /StructElem /S {tag} /P 6 0 R /Pg 3 0 R /K 0 >>"),
            ],
        )
    };

    let mut host = host();
    for (name, pdf) in [
        ("utf16-layer", layer("<FEFF91CD9EDE>")),
        ("big5-layer", layer("<ADABC249>")),
        ("big5-layer-name", layer("/#AD#AB#C2I")),
        ("gbk-tag", tagged("/#D5#FD#CE#C4", "")),
        ("actual-text", tagged("/Body", "/ActualText (co\\255op)")),
        ("alt", tagged("/Body", "/Alt (co\\255op)")),
    ] {
        let pdf = common::temp_pdf(name, &pdf);
        let doc = open(&mut host, &pdf);
        let (path, file) = new_file(name);
        host.export_docx(doc, &[0], true, &file)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        drop(file);
        let written = std::fs::read(&path).expect("read");
        let _ = std::fs::remove_file(&path);
        read_and_check_docx_zip(&written);
        // /ActualText stands in for the text it covers; the other pages keep their own words.
        if name != "actual-text" {
            assert!(
                mupdf_read_back_text(&written).contains("Kept text"),
                "{name}"
            );
        }
        assert!(host.is_running(), "{name}");
    }
}

#[test]
fn the_worker_keeps_columns_headers_footers_and_mixed_orientations_when_keep_layout_is_true() {
    let mut host = host();

    let find_entry = |entries: &[(String, Vec<u8>)], name: &str| -> Option<String> {
        entries
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, b)| String::from_utf8(b.clone()).expect("UTF-8"))
    };

    // 1. Two-column article corpus sample.
    let col_doc = open(&mut host, &corpus("benign/docx-two-column.pdf"));
    let (col_path, col_file) = new_file("card-b-two-col");
    host.export_docx(col_doc, &[0], true, &col_file)
        .expect("exported");
    drop(col_file);
    let col_bytes = std::fs::read(&col_path).expect("read");
    let col_entries = read_and_check_docx_zip(&col_bytes);
    let col_xml = document_xml(&col_entries);
    assert!(col_xml.contains("<w:cols w:num=\"2\""));
    assert!(col_xml.contains("<w:type w:val=\"continuous\"/>"));
    assert!(col_xml.contains("<w:br w:type=\"column\"/>"));
    assert!(!col_xml.contains("<w:tbl>"));
    assert!(
        col_xml.find("1.1 Reading Order").unwrap()
            < col_xml.find("2. Right Column Analysis").unwrap()
    );
    let _ = std::fs::remove_file(col_path);

    // 2. Repeating header/footer with PAGE/NUMPAGES and valid OPC Content_Types/rels.
    let hf_doc = open(&mut host, &corpus("benign/docx-header-footer.pdf"));
    let (hf_path, hf_file) = new_file("card-b-hf");
    host.export_docx(hf_doc, &[0, 1, 2], true, &hf_file)
        .expect("exported");
    drop(hf_file);
    let hf_bytes = std::fs::read(&hf_path).expect("read");
    let hf_entries = read_and_check_docx_zip(&hf_bytes);
    let hf_xml = document_xml(&hf_entries);
    let hf_ct = find_entry(&hf_entries, "[Content_Types].xml").expect("content types");
    let hf_rels = find_entry(&hf_entries, "word/_rels/document.xml.rels").expect("rels");
    let hf_hdr = find_entry(&hf_entries, "word/header1.xml").expect("header1");
    let hf_ftr = find_entry(&hf_entries, "word/footer1.xml").expect("footer1");
    assert!(hf_ct.contains("/word/header1.xml"));
    assert!(hf_ct.contains("/word/footer1.xml"));
    assert!(hf_rels.contains("Target=\"header1.xml\""));
    assert!(hf_rels.contains("Target=\"footer1.xml\""));
    assert!(!hf_xml.contains("Technical Specification Draft"));
    assert!(hf_hdr.contains("Technical Specification Draft"));
    assert!(hf_ftr.contains("w:instr=\" PAGE \""));
    assert!(hf_ftr.contains("w:instr=\" NUMPAGES \""));
    let hf_back = mupdf_read_back_text(&hf_bytes);
    assert!(hf_back.contains("Section 1: Architecture Overview"));
    assert!(hf_back.contains("Section 3: Verification Summary"));
    let _ = std::fs::remove_file(hf_path);

    // 3. Mixed paper sizes + landscape + blank unlink on landscape pages without headers/footers.
    let mix_doc = open(&mut host, &corpus("benign/docx-mixed-orientation.pdf"));
    let (mix_path, mix_file) = new_file("card-b-mixed");
    host.export_docx(mix_doc, &[0, 1, 2, 3], true, &mix_file)
        .expect("exported");
    drop(mix_file);
    let mix_bytes = std::fs::read(&mix_path).expect("read");
    let mix_entries = read_and_check_docx_zip(&mix_bytes);
    let mix_xml = document_xml(&mix_entries);
    assert_eq!(mix_xml.matches("w:orient=\"landscape\"").count(), 2);
    assert!(mix_xml.contains("rIdBlankHdr"));
    assert!(mix_xml.contains("rIdBlankFtr"));
    let _ = std::fs::remove_file(mix_path);

    // 4. Anti-examples: varying non-page numbers and distinct headers must never be promoted.
    for (sample, needle) in [
        ("benign/docx-varying-header-numbers.pdf", "Invoice 1002"),
        (
            "benign/docx-distinct-headers.pdf",
            "Department B - Engineering",
        ),
    ] {
        let doc = open(&mut host, &corpus(sample));
        let (path, file) = new_file("card-b-anti");
        host.export_docx(doc, &[0, 1, 2], true, &file)
            .expect("exported");
        drop(file);
        let bytes = std::fs::read(&path).expect("read");
        let entries = read_and_check_docx_zip(&bytes);
        assert!(
            !entries
                .iter()
                .any(|(n, _)| n.contains("header") || n.contains("footer")),
            "{sample} must not create header/footer parts"
        );
        let xml = document_xml(&entries);
        assert!(xml.contains(needle), "missing {needle} in {sample}");
        let _ = std::fs::remove_file(path);
    }

    // 5. Partial contiguous Chinese export uses w:pgNumType w:start and keeps literal total.
    let zh_doc = open(&mut host, &corpus("benign/docx-header-footer-zh.pdf"));
    let (zh_path, zh_file) = new_file("card-b-zh-partial");
    host.export_docx(zh_doc, &[1, 2, 3], true, &zh_file)
        .expect("exported");
    drop(zh_file);
    let zh_bytes = std::fs::read(&zh_path).expect("read");
    let zh_entries = read_and_check_docx_zip(&zh_bytes);
    let zh_xml = document_xml(&zh_entries);
    let zh_ftr = find_entry(&zh_entries, "word/footer1.xml").expect("zh footer1");
    assert!(zh_xml.contains("<w:pgNumType w:start=\"2\"/>"));
    assert!(zh_ftr.contains("w:instr=\" PAGE \""));
    assert!(!zh_ftr.contains("w:instr=\" NUMPAGES \""));
    let _ = std::fs::remove_file(zh_path);
}

/// The border of a table right below a repeating header (or above a footer) is not the divider of
/// the header: the table keeps all its rows. A divider of its own still goes with the header.
#[test]
fn a_table_right_next_to_a_header_or_footer_keeps_its_border() {
    let text = |x: u32, y: u32, words: &str| format!("BT /F1 10 Tf {x} {y} Td ({words}) Tj ET\n");
    // Horizontal lines at `ys`, and three vertical ones over all of them.
    let drawn = |ys: &[u32]| {
        let (top, bottom) = (ys[0], ys[ys.len() - 1]);
        let mut out = String::from("0.75 w\n");
        for y in ys {
            out += &format!("72 {y} m 540 {y} l S\n");
        }
        for x in [72, 280, 540] {
            out += &format!("{x} {top} m {x} {bottom} l S\n");
        }
        out
    };
    // The same table as a frame and thin filled bars, as Word writes its borders.
    let bars = "0.75 w 72 620 468 80 re S\n0 0 0 rg 72 649.5 468 1 re f 279.5 620 1 80 re f\n";
    let header = |table: &str, extra: &str, page: usize| {
        text(72, 717, "Repeating Header")
            + table
            + extra
            + &text(80, 670, "Col A")
            + &text(288, 670, "Col B")
            + &text(80, 630, &format!("Row of page {page}"))
            + &text(288, 630, "Val")
    };
    let footer = |page: usize| {
        text(72, 720, &format!("Body of page {page}"))
            + &drawn(&[150, 100, 58])
            + &text(80, 120, "Col A")
            + &text(288, 120, "Col B")
            + &text(80, 80, &format!("Row of page {page}"))
            + &text(288, 80, "Val")
            + &text(72, 42, "Repeating Footer")
    };
    // The heading of the table is where a header would be, and the same on every page.
    let heading = |page: usize| {
        text(72, 750, "Repeating Header")
            + &drawn(&[735, 710, 660])
            + &text(80, 718, "Col A")
            + &text(288, 718, "Col B")
            + &text(80, 670, &format!("Row of page {page}"))
            + &text(288, 670, "Val")
    };
    let divider = "0.75 w 72 712 m 540 712 l S\n";
    let near = "0.75 w 72 703 m 540 703 l S\n";
    // A small table at the right, at the height of the divider of the header at the left.
    let beside = |page: usize| {
        let mut lines = String::from("0.75 w\n72 735 m 350 735 l S\n");
        for y in [740, 710, 680] {
            lines += &format!("400 {y} m 540 {y} l S\n");
        }
        for x in [400, 470, 540] {
            lines += &format!("{x} 740 m {x} 680 l S\n");
        }
        text(72, 750, "Repeating Header")
            + &lines
            + &text(405, 720, "Col A")
            + &text(475, 720, "Col B")
            + &text(405, 690, &format!("Row of page {page}"))
            + &text(490, 690, "Val")
    };
    // The left border goes up beside the header, and ends in a short line.
    let tick = |page: usize| {
        text(120, 740, "Repeating Header")
            + &drawn(&[500, 450, 400])
            + "72 500 m 72 760 l S 72 760 m 90 760 l S\n"
            + &text(80, 470, "Col A")
            + &text(288, 470, "Col B")
            + &text(80, 420, &format!("Row of page {page}"))
            + &text(288, 420, "Val")
    };
    let cases = [
        (
            "hdr-near",
            [1, 2].map(|page| header(&drawn(&[700, 650, 620]), near, page)),
            "header1",
            true,
        ),
        ("hdr-beside", [1, 2].map(beside), "header1", true),
        ("hdr-tick", [1, 2].map(tick), "header1", false),
        (
            "hdr-lines",
            [1, 2].map(|page| header(&drawn(&[700, 650, 620]), "", page)),
            "header1",
            false,
        ),
        (
            "hdr-bars",
            [1, 2].map(|page| header(bars, "", page)),
            "header1",
            false,
        ),
        (
            "hdr-divider",
            [1, 2].map(|page| header(&drawn(&[700, 650, 620]), divider, page)),
            "header1",
            true,
        ),
        ("hdr-heading", [1, 2].map(heading), "header1", false),
        ("ftr-lines", [1, 2].map(footer), "footer1", false),
    ];
    let mut host = host();
    for (name, pages, part, has_divider) in cases {
        let pdf = write_temp_pdf_pages(name, &[&pages[0], &pages[1]]);
        let doc = open(&mut host, &pdf);
        let (path, file) = new_file(name);
        host.export_docx(doc, &[0, 1], true, &file)
            .expect("exported");
        drop(file);
        let entries = read_and_check_docx_zip(&std::fs::read(&path).expect("read"));
        let xml = document_xml(&entries);
        let (_, part) = entries
            .iter()
            .find(|(entry, _)| entry.contains(part))
            .unwrap_or_else(|| panic!("{name}: no {part}"));
        assert!(has(part, "Repeating"), "{name}");
        assert_eq!(has(part, "<w:pBdr>"), has_divider, "{name}");
        assert_eq!(xml.matches("<w:tbl>").count(), 2, "{name}");
        assert_eq!(
            xml.matches("<w:tr>").count() + xml.matches("<w:tr ").count(),
            4,
            "{name}"
        );
        let table = &xml[xml.find("<w:tbl>").unwrap()..xml.find("</w:tbl>").unwrap()];
        for cell in ["Col A", "Col B", "Row of page 1", "Val"] {
            assert!(
                table.contains(cell),
                "{name}: {cell} is not in the table: {}",
                xml
            );
        }
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(pdf);
    }
}

#[test]
fn the_worker_writes_lists_floating_pictures_and_vertical_text_when_keep_layout_is_true() {
    let mut host = host();
    let mut export = |sample: &str, pages: &[u32], keep_layout: bool| {
        let doc = open(&mut host, &corpus(sample));
        let (path, file) = new_file("card-c");
        host.export_docx(doc, pages, keep_layout, &file)
            .expect("exported");
        drop(file);
        let bytes = std::fs::read(&path).expect("read");
        let _ = std::fs::remove_file(path);
        read_and_check_docx_zip(&bytes)
    };
    let names = |entries: &[(String, Vec<u8>)]| {
        entries
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };
    let numbering = "word/numbering.xml".to_owned();

    // 1. Lists: the bullets and numbers are Word's, not text, and text again without the layout.
    let list = export("benign/docx-list.pdf", &[0], true);
    assert!(names(&list).contains(&numbering));
    let xml = document_xml(&list);
    assert_eq!(xml.matches("<w:numPr>").count(), 6);
    assert!(!xml.contains('•') && !xml.contains(">1."), "{xml}");
    let plain = export("benign/docx-list.pdf", &[0], false);
    assert!(!names(&plain).contains(&numbering));
    let xml = document_xml(&plain);
    assert!(xml.contains('•') && !xml.contains("<w:numPr>"), "{xml}");

    // 2. What only looks like a list is none.
    let none = export("benign/docx-not-a-list.pdf", &[0], true);
    assert!(!names(&none).contains(&numbering));
    assert!(document_xml(&none).contains("2026. The year"));

    // 3. A picture beside its text, and in a paragraph of its own without the layout.
    let picture = export("benign/docx-picture-beside-text.pdf", &[0], true);
    assert!(names(&picture).contains(&"word/media/image1.png".to_owned()));
    let xml = document_xml(&picture);
    assert_eq!(xml.matches("<wp:anchor ").count(), 1);
    assert!(xml.contains("<wp:wrapSquare wrapText=\"right\"/>") && !xml.contains("<wp:inline "));
    let xml = document_xml(&export("benign/docx-picture-beside-text.pdf", &[0], false));
    assert!(xml.contains("<wp:inline ") && !xml.contains("<wp:anchor "));

    // 4. Vertical writing: the title, then the columns from right to left.
    let xml = document_xml(&export("benign/docx-vertical-zh.pdf", &[0], true));
    let places = ["中文直書一頁", "直書中文排版測試", "從右到左直行閱讀"].map(|text| {
        xml.find(text)
            .unwrap_or_else(|| panic!("no {text} in {xml}"))
    });
    assert!(places.is_sorted(), "{places:?}");
    // The one more is what Word needs after a table.
    assert_eq!(xml.matches("<w:p>").count(), 4);
    assert_eq!(xml.matches("<w:textDirection w:val=\"tbRlV\"/>").count(), 1);

    // 5. Pages of vertical writing: two are sections of it, the rows on the others are in cells.
    let xml = document_xml(&export(
        "benign/docx-vertical-pages-zh.pdf",
        &[0, 1, 2, 3],
        true,
    ));
    let sections: Vec<bool> = xml
        .split("<w:sectPr>")
        .skip(1)
        .map(|section| section.contains("<w:textDirection w:val=\"tbRl\"/>"))
        .collect();
    assert_eq!(sections, [true, true, false, false]);
    assert_eq!(xml.matches("<w:textDirection w:val=\"tbRlV\"/>").count(), 3);
    let xml = document_xml(&export(
        "benign/docx-vertical-pages-zh.pdf",
        &[0, 1, 2, 3],
        false,
    ));
    assert!(!xml.contains("textDirection"));
}

#[test]
fn what_is_not_a_request_for_pages_is_refused_and_the_worker_goes_on() {
    let mut host = host();
    let doc = open(&mut host, &corpus("benign/multi-page-10.pdf"));
    let (path, file) = new_file("refused");
    for (pages, code) in [
        (vec![], WorkerErrorCode::InvalidRequest),
        (vec![99], WorkerErrorCode::PageOutOfRange),
        (vec![1, 1], WorkerErrorCode::InvalidRequest),
    ] {
        match host.export_docx(doc, &pages, true, &file) {
            Err(HostError::Worker(error)) => assert_eq!(error.code, code, "{pages:?}"),
            other => panic!("{pages:?}: {other:?}"),
        }
    }
    // Nothing was written, and the worker is still there.
    assert_eq!(std::fs::metadata(&path).expect("file").len(), 0);
    assert!(matches!(
        host.export_docx(doc, &[0], true, &file),
        Ok(WorkerResponse::Saved { .. })
    ));
    let _ = std::fs::remove_file(path);
}

#[test]
fn text_only_is_what_it_was_before_877_but_for_its_settings() {
    // Baseline byte counts and SHA-256 digests captured from main before #877 (commit 0068e1f9), and
    // again for #947, which adds `word/settings.xml` and the two mentions of it to every package
    // (657 bytes) and changes nothing else: without those three, the files are those from before.
    // If the text-only ("keep_layout = false") Word export output is intentionally changed in the
    // future, update these expected values in the same PR and explain the reason for the change.
    let cases: &[(&str, &[u32], usize, &str)] = &[
        (
            "benign/single-page.pdf",
            &[0],
            3857,
            "a82a2865e09c684ffa49b0d5a317b57fa0765fd6c405e87adce85e1273da4498",
        ),
        (
            "benign/mixed-text-zh-en.pdf",
            &[0],
            4055,
            "4cadc9ab0cf6ad87c88282e5ebff739ce0b7da29b921ee6b39728e51e1dad7e9",
        ),
        (
            "benign/image-only.pdf",
            &[0],
            12446,
            "992b1556acbf66ecc88565a08624d299c0f1edd6208531850b2d8a7312ed8ae7",
        ),
        (
            "benign/docx-paragraphs.pdf",
            &[0],
            5659,
            "d052bdd3a40cd7ab6f6eed738cdad97ebac34151a3f35d8c665b0d8bd55a1449",
        ),
        (
            "benign/docx-bordered-table.pdf",
            &[0, 1],
            7177,
            "7d3162c1975a3e814927d19f4d38476ffe733850217194f4b412517c9a859221",
        ),
        (
            "benign/docx-bordered-table.pdf",
            &[1, 0],
            7177,
            "16a2524bf2e4d1b1024ebc85cd34a53e413a9f6150705db3ed65ff1f0bc1352f",
        ),
        (
            "benign/docx-borderless-table.pdf",
            &[0],
            5304,
            "70817074ca56e4f77c21060037cd99a5412143e69361ee02866c72f70867f18c",
        ),
    ];

    for &(sample, pages, expected_bytes, expected_sha256) in cases {
        let pdf = std::fs::read(corpus(sample)).unwrap_or_else(|e| panic!("{sample}: {e}"));
        let doc = PdfDocument::from_bytes(&pdf).unwrap_or_else(|e| panic!("{sample}: {e}"));
        let mut out = Vec::new();
        let written = doc
            .docx(pages, false, &mut out)
            .unwrap_or_else(|e| panic!("{sample} {pages:?}: {e}"));
        assert_eq!(written, out.len() as u64, "{sample} {pages:?} written len");
        let mut actual_sha256 = String::with_capacity(64);
        for byte in Sha256::digest(&out) {
            let _ = write!(actual_sha256, "{byte:02x}");
        }
        assert_eq!(out.len(), expected_bytes, "{sample} {pages:?} byte count");
        assert_eq!(actual_sha256, expected_sha256, "{sample} {pages:?} sha256");
    }
}
